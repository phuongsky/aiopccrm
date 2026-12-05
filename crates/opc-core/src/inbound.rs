use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use opc_db::Repositories;
use opc_integrations::Notifier;
use opc_llm::LlmConfig;
use opc_types::{
    CompanyEvent, CompanyEventType, DecisionStatus, FounderCommandType, NotificationPreferences,
    RiskLevel, TaskStatus,
};
use tokio::sync::{broadcast, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use crate::auth::verify_totp_code;
use crate::commands::execute_founder_command;
use crate::governance::ToolGateway;
use crate::scheduler::generate_weekly_report_text;

const TOTP_TTL_MINUTES: i64 = 5;
const MAX_TRACKED_ZALO_IDS: usize = 500;

#[derive(Clone)]
pub struct InboundContext {
    pub repos: Repositories,
    pub events: broadcast::Sender<CompanyEvent>,
    pub gateway: Arc<ToolGateway>,
    pub llm_cfg: Arc<RwLock<LlmConfig>>,
    pub notifier: Notifier,
    pub notification_prefs: Arc<RwLock<NotificationPreferences>>,
    pub exports_dir: String,
    pub founder_email: String,
}

#[derive(Debug, Clone)]
struct PendingTotp {
    decision_id: String,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DecisionIntent {
    ApproveExplicit(String),
    RejectExplicit(String),
    ApproveNatural,
    RejectNatural,
}

pub struct InboundDispatcher {
    ctx: InboundContext,
    pending_totp: Mutex<HashMap<String, PendingTotp>>,
    processed_zalo_ids: Mutex<VecDeque<String>>,
}

impl InboundDispatcher {
    pub fn new(ctx: InboundContext) -> Self {
        Self {
            ctx,
            pending_totp: Mutex::new(HashMap::new()),
            processed_zalo_ids: Mutex::new(VecDeque::with_capacity(MAX_TRACKED_ZALO_IDS)),
        }
    }

    pub async fn is_authorized_telegram_chat(&self, chat_id: i64) -> bool {
        let str_id = chat_id.to_string();
        if self
            .ctx
            .notifier
            .cfg
            .telegram_chat_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            == Some(str_id.as_str())
        {
            return true;
        }
        let prefs = self.ctx.notification_prefs.read().await;
        prefs
            .custom_telegram_chat_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            == Some(str_id.as_str())
    }

    pub fn is_authorized_zalo_chat(&self, chat_id: &str) -> bool {
        let trimmed = chat_id.trim();
        !trimmed.is_empty()
            && self
                .ctx
                .notifier
                .cfg
                .zalo_bot_chat_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                == Some(trimmed)
    }

    async fn mark_zalo_id_if_new(&self, msg_id: &str) -> bool {
        let mut q = self.processed_zalo_ids.lock().await;
        if q.iter().any(|id| id == msg_id) {
            return false;
        }
        if q.len() >= MAX_TRACKED_ZALO_IDS {
            q.pop_front();
        }
        q.push_back(msg_id.to_string());
        true
    }

    async fn founder_totp_secret(&self) -> Option<String> {
        let founder = self
            .ctx
            .repos
            .founders
            .find_by_email(&self.ctx.founder_email)
            .await
            .ok()
            .flatten()?;
        if founder.totp_enabled {
            founder.totp_secret.filter(|s| !s.trim().is_empty())
        } else {
            None
        }
    }

    async fn try_approve_decision(
        &self,
        chat_key: &str,
        decision_id: &str,
        totp_verified: bool,
    ) -> String {
        let pkg = match self.ctx.repos.decisions.find_by_id(decision_id).await {
            Ok(Some(p)) => p,
            Ok(None) => return format!("❌ Không tìm thấy Decision `{decision_id}`."),
            Err(e) => return format!("❌ Lỗi tra cứu Decision: {e}"),
        };

        if pkg.status != DecisionStatus::Pending {
            return format!(
                "ℹ️ Decision `{}` đang ở trạng thái {:?}.",
                pkg.id, pkg.status
            );
        }

        if !totp_verified && pkg.risk_level >= RiskLevel::R3 {
            if self.founder_totp_secret().await.is_some() {
                let mut map = self.pending_totp.lock().await;
                map.insert(
                    chat_key.to_string(),
                    PendingTotp {
                        decision_id: pkg.id.clone(),
                        expires_at: Utc::now() + ChronoDuration::minutes(TOTP_TTL_MINUTES),
                    },
                );
                return format!(
                    "🔐 Decision \"{}\" có mức rủi ro *{}*.\nVui lòng gửi *mã OTP 6 số* từ app Authenticator để xác nhận duyệt (hết hạn sau 5 phút).",
                    pkg.decision_title,
                    pkg.risk_level.as_str()
                );
            }
        }

        let now = Utc::now().to_rfc3339();
        let updated = match self
            .ctx
            .repos
            .decisions
            .update_status(&pkg.id, DecisionStatus::Approved, &now)
            .await
        {
            Ok(d) => d,
            Err(e) => return format!("❌ Lỗi khi duyệt Decision: {e}"),
        };

        let mut tool_summary = String::new();
        if let (Some(agent_id), Some(tool_id)) = (&updated.agent_id, &updated.tool_id) {
            let params = updated
                .params_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            let res = self
                .ctx
                .gateway
                .execute_tool(agent_id, updated.task_id.as_deref(), tool_id, params, true)
                .await;
            tool_summary = format!("\n🔧 Tool `{tool_id}`: {:?}", res.status);
        }

        if let Some(task_id) = &updated.task_id {
            if let Ok(t) = self
                .ctx
                .repos
                .tasks
                .update_status(
                    task_id,
                    TaskStatus::Completed,
                    Some("Approved by Founder"),
                    Some(&now),
                )
                .await
            {
                let _ = self.ctx.events.send(CompanyEvent {
                    event_type: CompanyEventType::TaskUpdated,
                    payload: serde_json::to_value(&t).unwrap_or_default(),
                });
            }
        }

        let _ = self.ctx.events.send(CompanyEvent {
            event_type: CompanyEventType::DecisionRequired,
            payload: serde_json::to_value(&updated).unwrap_or_default(),
        });

        format!(
            "✅ Đã duyệt Decision `{}` ({}).{}",
            updated.id, updated.decision_title, tool_summary
        )
    }

    async fn try_reject_decision(&self, decision_id: &str) -> String {
        let pkg = match self.ctx.repos.decisions.find_by_id(decision_id).await {
            Ok(Some(p)) => p,
            Ok(None) => return format!("❌ Không tìm thấy Decision `{decision_id}`."),
            Err(e) => return format!("❌ Lỗi tra cứu Decision: {e}"),
        };

        if pkg.status != DecisionStatus::Pending {
            return format!(
                "ℹ️ Decision `{}` đang ở trạng thái {:?}.",
                pkg.id, pkg.status
            );
        }

        let now = Utc::now().to_rfc3339();
        let updated = match self
            .ctx
            .repos
            .decisions
            .update_status(&pkg.id, DecisionStatus::Rejected, &now)
            .await
        {
            Ok(d) => d,
            Err(e) => return format!("❌ Lỗi khi từ chối Decision: {e}"),
        };

        if let Some(task_id) = &updated.task_id {
            if let Ok(t) = self
                .ctx
                .repos
                .tasks
                .update_status(
                    task_id,
                    TaskStatus::Blocked,
                    Some("Decision rejected by Founder"),
                    None,
                )
                .await
            {
                let _ = self.ctx.events.send(CompanyEvent {
                    event_type: CompanyEventType::TaskUpdated,
                    payload: serde_json::to_value(&t).unwrap_or_default(),
                });
            }
        }

        let _ = self.ctx.events.send(CompanyEvent {
            event_type: CompanyEventType::DecisionRequired,
            payload: serde_json::to_value(&updated).unwrap_or_default(),
        });

        format!(
            "🚫 Đã từ chối Decision `{}` ({}).",
            updated.id, updated.decision_title
        )
    }

    pub async fn handle_telegram_callback(&self, chat_key: &str, data: &str) -> String {
        let trimmed = data.trim();
        if let Some(id) = trimmed.strip_prefix("approve:") {
            return self.try_approve_decision(chat_key, id.trim(), false).await;
        }
        if let Some(id) = trimmed.strip_prefix("reject:") {
            return self.try_reject_decision(id.trim()).await;
        }
        "⚠️ Callback không hợp lệ.".into()
    }

    pub async fn handle_text_message(&self, _channel: &str, chat_key: &str, text: &str) -> String {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return "Vui lòng nhập lệnh (vd: /status, /goal ..., /report weekly).".into();
        }

        // 1. Check pending 2FA TOTP challenge
        let pending_opt = {
            let mut map = self.pending_totp.lock().await;
            if let Some(p) = map.get(chat_key).cloned() {
                if Utc::now() > p.expires_at {
                    map.remove(chat_key);
                    Some(Err(()))
                } else {
                    Some(Ok(p))
                }
            } else {
                None
            }
        };

        if let Some(state) = pending_opt {
            let pending = match state {
                Err(()) => {
                    return "⏰ Đã hết hạn chờ mã 2FA (5 phút). Vui lòng gửi lại lệnh duyệt.".into();
                }
                Ok(p) => p,
            };
            let is_six_digits =
                trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_digit());
            if !is_six_digits {
                return "🔐 Vui lòng gửi đúng mã OTP 6 số từ app Authenticator.".into();
            }
            let secret = self.founder_totp_secret().await.unwrap_or_default();
            let valid = verify_totp_code(&secret, trimmed).unwrap_or(false);
            if !valid {
                return "❌ Mã 2FA không đúng. Vui lòng thử lại hoặc dùng Web app.".into();
            }
            self.pending_totp.lock().await.remove(chat_key);
            return self
                .try_approve_decision(chat_key, &pending.decision_id, true)
                .await;
        }

        // 2. Weekly report shortcut
        let lower = trimmed.to_lowercase();
        if lower == "/report weekly" || lower == "report weekly" {
            return match generate_weekly_report_text(&self.ctx.repos).await {
                Ok(r) => r,
                Err(e) => format!("❌ Không tạo được Weekly Report: {e}"),
            };
        }

        // 3. Decision approval / rejection intent
        if let Some(intent) = classify_decision_intent(trimmed) {
            return match intent {
                DecisionIntent::ApproveExplicit(id) => {
                    self.try_approve_decision(chat_key, &id, false).await
                }
                DecisionIntent::RejectExplicit(id) => self.try_reject_decision(&id).await,
                DecisionIntent::ApproveNatural | DecisionIntent::RejectNatural => {
                    let approve = matches!(intent, DecisionIntent::ApproveNatural);
                    let pending = match self
                        .ctx
                        .repos
                        .decisions
                        .list(Some(DecisionStatus::Pending))
                        .await
                    {
                        Ok(list) => list,
                        Err(e) => return format!("❌ Lỗi lấy danh sách Decision: {e}"),
                    };
                    if pending.is_empty() {
                        return "ℹ️ Hiện không có Decision nào đang chờ duyệt.".into();
                    }
                    if pending.len() == 1 {
                        let id = pending[0].id.clone();
                        return if approve {
                            self.try_approve_decision(chat_key, &id, false).await
                        } else {
                            self.try_reject_decision(&id).await
                        };
                    }
                    let list_lines: Vec<String> = pending
                        .iter()
                        .enumerate()
                        .map(|(i, d)| {
                            format!(
                                "{}. `{}` — {} ({})",
                                i + 1,
                                d.id,
                                d.decision_title,
                                d.risk_level.as_str()
                            )
                        })
                        .collect();
                    format!(
                        "📋 Có {} Decision đang chờ duyệt:\n{}\n\nHãy gửi `/duyet <mã>` hoặc `/tuchoi <mã>`.",
                        pending.len(),
                        list_lines.join("\n")
                    )
                }
            };
        }

        // 4. Standard Founder Command execution
        let llm_cfg = self.ctx.llm_cfg.read().await.clone();
        match execute_founder_command(
            &self.ctx.repos,
            &self.ctx.events,
            &llm_cfg,
            &self.ctx.exports_dir,
            trimmed,
            &self.ctx.founder_email,
        )
        .await
        {
            Ok(res) => format_command_result(&res.command, &res.message, res.data.as_ref()),
            Err(e) => format!("❌ Lỗi xử lý lệnh: {e}"),
        }
    }
}

fn classify_decision_intent(raw: &str) -> Option<DecisionIntent> {
    let trimmed = raw.trim();
    let lower = trimmed.to_lowercase();

    for prefix in ["/duyet ", "duyệt ", "duyet ", "/approve ", "approve "] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let id = trimmed[trimmed.len() - rest.len()..].trim();
            if !id.is_empty() {
                return Some(DecisionIntent::ApproveExplicit(id.to_string()));
            }
        }
    }
    for prefix in [
        "/tuchoi ",
        "từ chối ",
        "tu choi ",
        "/reject ",
        "reject ",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let id = trimmed[trimmed.len() - rest.len()..].trim();
            if !id.is_empty() {
                return Some(DecisionIntent::RejectExplicit(id.to_string()));
            }
        }
    }

    const APPROVE_KW: &[&str] = &[
        "ok", "oke", "okie", "duyet", "duyệt", "approve", "y", "yes", "dong y", "đồng ý",
        "duoc", "được", "thực hiện", "thuc hien", "chấp nhận", "chap nhan", "like",
        "👍", "❤️", "👌", "✅", "/-strong", "/-heart", "/-ok", "/-yes", "/-like",
    ];
    if APPROVE_KW.contains(&lower.as_str()) {
        return Some(DecisionIntent::ApproveNatural);
    }

    const REJECT_KW: &[&str] = &[
        "no", "tuchoi", "từ chối", "reject", "n", "huy", "hủy", "không", "khong",
        "hủy bỏ", "huy bo", "dislike", "👎", "❌", "🚫", "/-weak", "/-no",
    ];
    if REJECT_KW.contains(&lower.as_str()) {
        return Some(DecisionIntent::RejectNatural);
    }

    None
}

fn format_command_result(
    cmd: &FounderCommandType,
    message: &str,
    data: Option<&serde_json::Value>,
) -> String {
    match cmd {
        FounderCommandType::Status => {
            if let Some(d) = data {
                let agents = d["agents"].as_array().map(|a| a.len()).unwrap_or(0);
                let running = d["runningTasks"].as_u64().unwrap_or(0);
                let completed = d["completedTasks"].as_u64().unwrap_or(0);
                return format!(
                    "📊 *Trạng thái công ty*\n• Agents đang hoạt động: {agents}\n• Task đang chạy: {running}\n• Task hoàn thành: {completed}"
                );
            }
            message.to_string()
        }
        FounderCommandType::Stop => "🛑 Đã kích hoạt dừng khẩn cấp toàn bộ Agent.".into(),
        FounderCommandType::Goal => {
            format!("✅ {message}\nTheo dõi tiến độ trên Cockpit hoặc dùng `/status`.")
        }
        _ => message.to_string(),
    }
}

/// Start Telegram long-polling loop (`getUpdates`) if `TELEGRAM_BOT_TOKEN` is configured.
pub fn spawn_telegram_inbound(ctx: InboundContext, cancel: CancellationToken) {
    if ctx
        .notifier
        .cfg
        .telegram_bot_token
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        tracing::info!("Telegram inbound disabled (TELEGRAM_BOT_TOKEN not set)");
        return;
    }

    let dispatcher = Arc::new(InboundDispatcher::new(ctx));
    tokio::spawn(async move {
        let mut offset: i64 = 0;
        tracing::info!("Telegram inbound long-polling started");
        loop {
            if cancel.is_cancelled() {
                tracing::info!("Telegram inbound shutting down gracefully");
                break;
            }

            tokio::select! {
                _ = cancel.cancelled() => {
                    tracing::info!("Telegram inbound shutting down gracefully");
                    break;
                }
                res = dispatcher.ctx.notifier.poll_telegram_updates(offset, 10) => {
                    match res {
                        Ok(updates) => {
                            for u in updates {
                                offset = offset.max(u.update_id + 1);
                                if let Some(msg) = u.message {
                                    let chat_id = msg.chat.id;
                                    if !dispatcher.is_authorized_telegram_chat(chat_id).await {
                                        continue;
                                    }
                                    if let Some(text) = msg.text {
                                        let chat_key = format!("tg:{chat_id}");
                                        let reply = dispatcher.handle_text_message("telegram", &chat_key, &text).await;
                                        let _ = dispatcher.ctx.notifier.reply_telegram(chat_id, &reply).await;
                                    }
                                } else if let Some(cb) = u.callback_query {
                                    let _ = dispatcher.ctx.notifier.answer_telegram_callback(&cb.id, None).await;
                                    if let Some(chat_id) = cb.message.and_then(|m| m.chat).map(|c| c.id) {
                                        if !dispatcher.is_authorized_telegram_chat(chat_id).await {
                                            continue;
                                        }
                                        if let Some(data) = cb.data {
                                            let chat_key = format!("tg:{chat_id}");
                                            let reply = dispatcher.handle_telegram_callback(&chat_key, &data).await;
                                            let _ = dispatcher.ctx.notifier.reply_telegram(chat_id, &reply).await;
                                        }
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!("Telegram inbound poll error (backing off 10s): {err}");
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                            }
                        }
                    }
                }
            }
        }
    });
}

/// Start Zalo Bot polling loop if `ZALO_BOT_TOKEN` is configured.
pub fn spawn_zalo_bot_inbound(ctx: InboundContext, cancel: CancellationToken) {
    if ctx
        .notifier
        .cfg
        .zalo_bot_token
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        tracing::info!("Zalo Bot inbound disabled (ZALO_BOT_TOKEN not set)");
        return;
    }

    let dispatcher = Arc::new(InboundDispatcher::new(ctx));
    tokio::spawn(async move {
        tracing::info!("Zalo Bot inbound polling started");
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    tracing::info!("Zalo Bot inbound shutting down gracefully");
                    break;
                }
                _ = tokio::time::sleep(Duration::from_secs(3)) => {
                    match dispatcher.ctx.notifier.poll_zalo_bot_updates().await {
                        Ok(msgs) => {
                            for m in msgs {
                                if !dispatcher.is_authorized_zalo_chat(&m.chat_id) {
                                    continue;
                                }
                                if !dispatcher.mark_zalo_id_if_new(&m.message_id).await {
                                    continue;
                                }
                                let chat_key = format!("zalo:{}", m.chat_id);
                                let reply = dispatcher.handle_text_message("zalo", &chat_key, &m.text).await;
                                let _ = dispatcher.ctx.notifier.reply_zalo_bot(&m.chat_id, &reply).await;
                            }
                        }
                        Err(err) => {
                            tracing::warn!("Zalo Bot inbound poll error (backing off 10s): {err}");
                            tokio::select! {
                                _ = cancel.cancelled() => break,
                                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                            }
                        }
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::generate_totp_secret;
    use opc_db::NewDecisionPackage;
    use opc_integrations::IntegrationConfig;
    use opc_types::PermissionLevel;
    use totp_rs::{Algorithm, Secret, TOTP};

    async fn setup_inbound(with_totp: bool) -> (InboundDispatcher, Option<String>) {
        let repos = opc_db::connect("sqlite", "sqlite::memory:")
            .await
            .expect("sqlite");
        opc_db::seed_defaults(&repos).await.expect("seed");
        let founder = opc_db::bootstrap_founder(&repos, "founder@test.local", "Password123!")
            .await
            .expect("founder");

        let mut secret_out = None;
        if with_totp {
            let (secret, _) = generate_totp_secret(&founder.email).unwrap();
            repos
                .founders
                .update_totp(&founder.id, Some(&secret), true)
                .await
                .unwrap();
            secret_out = Some(secret);
        }

        let (events, _) = broadcast::channel(64);
        let notifier = Notifier::new(IntegrationConfig {
            telegram_chat_id: Some("1001".into()),
            zalo_bot_chat_id: Some("zalo_owner".into()),
            ..Default::default()
        });
        let gateway = Arc::new(ToolGateway::new(repos.clone(), events.clone(), notifier.clone()));
        gateway.register_default_drivers().await;

        let dispatcher = InboundDispatcher::new(InboundContext {
            repos,
            events,
            gateway,
            llm_cfg: Arc::new(RwLock::new(LlmConfig::default())),
            notifier,
            notification_prefs: Arc::new(RwLock::new(NotificationPreferences::default())),
            exports_dir: "exports".into(),
            founder_email: founder.email,
        });
        (dispatcher, secret_out)
    }

    #[tokio::test]
    async fn unauthorized_chat_ids_are_rejected() {
        let (dispatcher, _) = setup_inbound(false).await;
        assert!(dispatcher.is_authorized_telegram_chat(1001).await);
        assert!(!dispatcher.is_authorized_telegram_chat(9999).await);
        assert!(dispatcher.is_authorized_zalo_chat("zalo_owner"));
        assert!(!dispatcher.is_authorized_zalo_chat("stranger_id"));
    }

    #[tokio::test]
    async fn inbound_handles_status_and_weekly_report_commands() {
        let (dispatcher, _) = setup_inbound(false).await;
        let status_reply = dispatcher
            .handle_text_message("telegram", "tg:1001", "/status")
            .await;
        assert!(status_reply.contains("Trạng thái công ty"));

        let report_reply = dispatcher
            .handle_text_message("telegram", "tg:1001", "/report weekly")
            .await;
        assert!(report_reply.contains("Weekly Report"));
    }

    #[tokio::test]
    async fn zalo_natural_approve_auto_detects_single_pending_decision() {
        let (dispatcher, _) = setup_inbound(false).await;
        dispatcher
            .ctx
            .repos
            .agents
            .set_permission("agent_coo", "read_external_db", PermissionLevel::L2)
            .await
            .unwrap();
        let dec = dispatcher
            .ctx
            .repos
            .decisions
            .create(NewDecisionPackage {
                id: "dec_zalo_1".into(),
                task_id: None,
                agent_id: Some("agent_coo".into()),
                decision_title: "Read DB".into(),
                reason: "Verify".into(),
                evidence: None,
                risk_level: RiskLevel::R1,
                ai_recommendation: None,
                confidence_score: None,
                options: vec!["Approve".into()],
                tool_id: None,
                params_json: None,
            })
            .await
            .unwrap();

        let reply = dispatcher
            .handle_text_message("zalo", "zalo:zalo_owner", "/-strong")
            .await;
        assert!(reply.contains("Đã duyệt"));

        let after = dispatcher
            .ctx
            .repos
            .decisions
            .find_by_id(&dec.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status, DecisionStatus::Approved);
    }

    #[tokio::test]
    async fn high_risk_decision_requires_totp_when_founder_has_2fa_enabled() {
        let (dispatcher, secret_opt) = setup_inbound(true).await;
        let secret = secret_opt.unwrap();

        let dec = dispatcher
            .ctx
            .repos
            .decisions
            .create(NewDecisionPackage {
                id: "dec_r3_1".into(),
                task_id: None,
                agent_id: Some("agent_coo".into()),
                decision_title: "Deploy Prod".into(),
                reason: "High risk".into(),
                evidence: None,
                risk_level: RiskLevel::R3,
                ai_recommendation: None,
                confidence_score: None,
                options: vec!["Approve".into()],
                tool_id: None,
                params_json: None,
            })
            .await
            .unwrap();

        // 1. Initial approve request triggers 2FA challenge without approving
        let step1 = dispatcher
            .handle_text_message("telegram", "tg:1001", "duyệt dec_r3_1")
            .await;
        assert!(step1.contains("OTP 6 số"));
        assert_eq!(
            dispatcher
                .ctx
                .repos
                .decisions
                .find_by_id(&dec.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DecisionStatus::Pending
        );

        // 2. Wrong OTP fails and keeps decision Pending
        let bad_otp = dispatcher
            .handle_text_message("telegram", "tg:1001", "000000")
            .await;
        assert!(bad_otp.contains("không đúng"));
        assert_eq!(
            dispatcher
                .ctx
                .repos
                .decisions
                .find_by_id(&dec.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DecisionStatus::Pending
        );

        // 3. Valid TOTP code completes approval
        let raw_secret = Secret::Encoded(secret).to_bytes().unwrap();
        let totp = TOTP::new(Algorithm::SHA1, 6, 1, 30, raw_secret, None, String::new()).unwrap();
        let valid_code = totp.generate_current().unwrap();

        let step3 = dispatcher
            .handle_text_message("telegram", "tg:1001", &valid_code)
            .await;
        assert!(step3.contains("Đã duyệt"));
        assert_eq!(
            dispatcher
                .ctx
                .repos
                .decisions
                .find_by_id(&dec.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DecisionStatus::Approved
        );
    }
}
