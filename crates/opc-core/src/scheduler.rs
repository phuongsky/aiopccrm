use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Datelike, Duration as ChronoDuration, NaiveDateTime, Timelike, Utc, Weekday};
use opc_db::{NewAuditLog, Repositories};
use opc_integrations::Notifier;
use opc_types::{
    AgentStatus, CompanyEvent, CompanyEventType, DecisionStatus, NotificationPreferences, RiskLevel,
    TaskStatus,
};
use tokio::sync::{broadcast, RwLock};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct SchedulerContext {
    pub repos: Repositories,
    pub events: broadcast::Sender<CompanyEvent>,
    pub notifier: Notifier,
    pub notification_prefs: Arc<RwLock<NotificationPreferences>>,
    pub blocked_task_alert_minutes: i64,
    pub sla_task_running_minutes: i64,
    pub sla_decision_pending_minutes: i64,
}

impl SchedulerContext {
    pub fn new(
        repos: Repositories,
        events: broadcast::Sender<CompanyEvent>,
        notifier: Notifier,
        notification_prefs: Arc<RwLock<NotificationPreferences>>,
    ) -> Self {
        Self {
            repos,
            events,
            notifier,
            notification_prefs,
            blocked_task_alert_minutes: 30,
            sla_task_running_minutes: 15,
            sla_decision_pending_minutes: 60,
        }
    }
}

pub fn parse_timestamp_utc(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S") {
        return Some(ndt.and_utc());
    }
    if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S") {
        return Some(ndt.and_utc());
    }
    None
}

pub fn iso_week_key(now: DateTime<Utc>) -> String {
    let iso = now.iso_week();
    format!("{}-W{:02}", iso.year(), iso.week())
}

/// Generate a 7-day executive summary report matching Node `weeklyReport.ts`.
pub async fn generate_weekly_report_text(repos: &Repositories) -> Result<String, String> {
    let now = Utc::now();
    let since = now - ChronoDuration::days(7);

    let tasks = repos.tasks.list(None, true).await.map_err(|e| e.to_string())?;
    let decisions = repos.decisions.list(None).await.map_err(|e| e.to_string())?;
    let agents = repos.agents.list(true).await.map_err(|e| e.to_string())?;

    let completed_tasks = tasks
        .iter()
        .filter(|t| {
            t.status == TaskStatus::Completed
                && t.completed_at
                    .as_deref()
                    .and_then(parse_timestamp_utc)
                    .map(|dt| dt >= since)
                    .unwrap_or(false)
        })
        .count();
    let blocked_tasks_now = tasks
        .iter()
        .filter(|t| t.status == TaskStatus::Blocked)
        .count();

    let pending_decisions = decisions
        .iter()
        .filter(|d| d.status == DecisionStatus::Pending)
        .count();
    let approved_decisions = decisions
        .iter()
        .filter(|d| {
            d.status == DecisionStatus::Approved
                && d.decided_at
                    .as_deref()
                    .and_then(parse_timestamp_utc)
                    .map(|dt| dt >= since)
                    .unwrap_or(false)
        })
        .count();
    let rejected_decisions = decisions
        .iter()
        .filter(|d| {
            d.status == DecisionStatus::Rejected
                && d.decided_at
                    .as_deref()
                    .and_then(parse_timestamp_utc)
                    .map(|dt| dt >= since)
                    .unwrap_or(false)
        })
        .count();

    let total_cost: f64 = agents.iter().map(|a| a.monthly_cost_usd).sum();
    let suspended_agents: Vec<&str> = agents
        .iter()
        .filter(|a| a.status == AgentStatus::Suspended)
        .map(|a| a.name.as_str())
        .collect();

    let mut lines = vec![
        "📊 *Weekly Report — AI-OPC Company OS*".to_string(),
        format!("{} → {}", since.format("%d/%m/%Y"), now.format("%d/%m/%Y")),
        String::new(),
        format!("✅ Task hoàn thành (7 ngày qua): {completed_tasks}"),
        format!("🚫 Task đang Blocked (hiện tại): {blocked_tasks_now}"),
        format!("⏳ Decision chờ duyệt (hiện tại): {pending_decisions}"),
        format!("👍 Decision đã duyệt (7 ngày qua): {approved_decisions}"),
        format!("👎 Decision đã từ chối (7 ngày qua): {rejected_decisions}"),
        format!("💰 Tổng chi phí AI tích luỹ: ${total_cost:.2}"),
    ];

    if !suspended_agents.is_empty() {
        lines.push(String::new());
        lines.push(format!(
            "⚠️ {} Agent đang SUSPENDED: {}",
            suspended_agents.len(),
            suspended_agents.join(", ")
        ));
    }

    Ok(lines.join("\n"))
}

/// Check month rollover (`YYYY-MM`) and reset all agents' `monthlyCostUsd` to 0 with AuditLog + WS broadcast.
pub async fn check_and_reset_monthly_cost(
    ctx: &SchedulerContext,
    last_checked_month: &mut String,
    current_month: &str,
) -> Result<bool, String> {
    if current_month == last_checked_month.as_str() {
        return Ok(false);
    }

    let agents = ctx.repos.agents.list(true).await.map_err(|e| e.to_string())?;
    let total_cost: f64 = agents.iter().map(|a| a.monthly_cost_usd).sum();

    let summary = format!(
        "Tự động kết chuyển chi phí tháng {last_checked_month} sang tháng {current_month}: Tổng chi phí đã ghi nhận là ${total_cost:.4} USD qua {} Agent.",
        agents.len()
    );

    ctx.repos
        .audits
        .append(NewAuditLog {
            agent_id: None,
            task_id: None,
            tool_id: None,
            action: "MONTHLY_COST_ROLLOVER".into(),
            input_payload: None,
            result_summary: Some(summary),
            risk_level: Some(RiskLevel::R1),
        })
        .await
        .map_err(|e| e.to_string())?;

    ctx.repos
        .agents
        .reset_all_costs()
        .await
        .map_err(|e| e.to_string())?;

    let updated_agents = ctx.repos.agents.list(true).await.map_err(|e| e.to_string())?;
    for agent in updated_agents {
        let _ = ctx.events.send(CompanyEvent {
            event_type: CompanyEventType::AgentStatus,
            payload: serde_json::to_value(&agent).unwrap_or_default(),
        });
    }

    *last_checked_month = current_month.to_string();
    Ok(true)
}

async fn notify_founder(ctx: &SchedulerContext, title: &str, message: &str) {
    let prefs = ctx.notification_prefs.read().await.clone();
    let full = format!("*{title}*\n\n{message}");
    let _ = ctx.notifier.dispatch(&prefs, &full).await;
}

/// Job 1: Alert Founder once if a task stays BLOCKED beyond `blocked_task_alert_minutes`.
pub async fn check_blocked_tasks(ctx: &SchedulerContext, now: DateTime<Utc>) {
    let cutoff = now - ChronoDuration::minutes(ctx.blocked_task_alert_minutes.max(1));
    let Ok(tasks) = ctx.repos.tasks.list(Some(TaskStatus::Blocked), true).await else {
        return;
    };
    let prefs = ctx.notification_prefs.read().await.clone();

    for task in tasks {
        let Some(updated) = parse_timestamp_utc(&task.created_at) else {
            continue;
        };
        if updated > cutoff {
            continue;
        }
        let already = ctx
            .repos
            .audits
            .list(None, Some(&task.id), 50)
            .await
            .map(|entries| entries.iter().any(|e| e.action == "BLOCKED_TASK_ALERT"))
            .unwrap_or(false);
        if already {
            continue;
        }

        if prefs.notify_blocked_tasks {
            notify_founder(
                ctx,
                &format!("Task bị Blocked quá {} phút", ctx.blocked_task_alert_minutes),
                &format!(
                    "\"{}\"\n\n{}\n\nAgent phụ trách: {}",
                    task.title,
                    task.objective,
                    task.assigned_to.as_deref().unwrap_or("chưa gán")
                ),
            )
            .await;
        }

        let _ = ctx
            .repos
            .audits
            .append(NewAuditLog {
                agent_id: task.assigned_to.clone(),
                task_id: Some(task.id.clone()),
                tool_id: None,
                action: "BLOCKED_TASK_ALERT".into(),
                input_payload: None,
                result_summary: Some("Đã báo Founder — task bị Blocked quá lâu chưa xử lý".into()),
                risk_level: Some(task.risk_level),
            })
            .await;
    }
}

/// Job 2: Send Weekly Report on Monday mornings (08:00-10:00 UTC) once per ISO week.
pub async fn check_weekly_report_due(ctx: &SchedulerContext, now: DateTime<Utc>) {
    if now.weekday() != Weekday::Mon || !(8..10).contains(&now.hour()) {
        return;
    }
    let week_key = iso_week_key(now);
    let already = ctx
        .repos
        .audits
        .list(None, None, 200)
        .await
        .map(|entries| {
            entries.iter().any(|e| {
                e.action == "WEEKLY_REPORT_AUTO_SENT"
                    && e.result_summary
                        .as_deref()
                        .map(|s| s.contains(&week_key))
                        .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if already {
        return;
    }

    if let Ok(report_text) = generate_weekly_report_text(&ctx.repos).await {
        let prefs = ctx.notification_prefs.read().await.clone();
        if prefs.notify_weekly_report {
            notify_founder(ctx, "Weekly Report sẵn sàng", &report_text).await;
        }
        let _ = ctx
            .repos
            .audits
            .append(NewAuditLog {
                agent_id: None,
                task_id: None,
                tool_id: None,
                action: "WEEKLY_REPORT_AUTO_SENT".into(),
                input_payload: None,
                result_summary: Some(format!("Tuần {week_key}")),
                risk_level: Some(RiskLevel::R0),
            })
            .await;
    }
}

/// Job 3: SLA for tasks stuck in RUNNING — escalate task and restore RUNNING agent (never touch SUSPENDED).
pub async fn check_stuck_running_tasks(ctx: &SchedulerContext, now: DateTime<Utc>) {
    let cutoff = now - ChronoDuration::minutes(ctx.sla_task_running_minutes.max(1));
    let Ok(tasks) = ctx.repos.tasks.list(Some(TaskStatus::Running), true).await else {
        return;
    };

    for task in tasks {
        let Some(updated) = parse_timestamp_utc(&task.created_at) else {
            continue;
        };
        if updated > cutoff {
            continue;
        }
        let already = ctx
            .repos
            .audits
            .list(None, Some(&task.id), 50)
            .await
            .map(|entries| entries.iter().any(|e| e.action == "TASK_ESCALATED_STUCK"))
            .unwrap_or(false);
        if already {
            continue;
        }

        if let Ok(updated_task) = ctx
            .repos
            .tasks
            .update_status(&task.id, TaskStatus::Escalated, task.result.as_deref(), None)
            .await
        {
            let _ = ctx.events.send(CompanyEvent {
                event_type: CompanyEventType::TaskUpdated,
                payload: serde_json::to_value(&updated_task).unwrap_or_default(),
            });
        }

        if let Some(agent_id) = &task.assigned_to {
            if let Ok(Some(agent)) = ctx.repos.agents.find_by_id(agent_id).await {
                if agent.status == AgentStatus::Running {
                    if let Ok(updated_agent) = ctx
                        .repos
                        .agents
                        .update_fields(
                            agent_id,
                            None,
                            None,
                            None,
                            Some(AgentStatus::Ready),
                            None,
                            None,
                            None,
                        )
                        .await
                    {
                        let _ = ctx.events.send(CompanyEvent {
                            event_type: CompanyEventType::AgentStatus,
                            payload: serde_json::to_value(&updated_agent).unwrap_or_default(),
                        });
                    }
                }
            }
        }

        notify_founder(
            ctx,
            &format!("⏰ Task treo quá {} phút", ctx.sla_task_running_minutes),
            &format!(
                "\"{}\"\n\n{}\n\nAgent: {}\n\nTask đã được chuyển sang ESCALATED.",
                task.title,
                task.objective,
                task.assigned_to.as_deref().unwrap_or("chưa gán")
            ),
        )
        .await;

        let _ = ctx
            .repos
            .audits
            .append(NewAuditLog {
                agent_id: task.assigned_to.clone(),
                task_id: Some(task.id.clone()),
                tool_id: None,
                action: "TASK_ESCALATED_STUCK".into(),
                input_payload: None,
                result_summary: Some(format!(
                    "Task RUNNING quá {} phút không hoàn thành — tự động ESCALATED",
                    ctx.sla_task_running_minutes
                )),
                risk_level: Some(task.risk_level),
            })
            .await;
    }
}

/// Job 4: SLA for PENDING decisions — remind Founder and escalate linked task, NEVER auto-approve/reject.
pub async fn check_stuck_decisions(ctx: &SchedulerContext, now: DateTime<Utc>) {
    let cutoff = now - ChronoDuration::minutes(ctx.sla_decision_pending_minutes.max(1));
    let Ok(decisions) = ctx
        .repos
        .decisions
        .list(Some(DecisionStatus::Pending))
        .await
    else {
        return;
    };
    let existing_audits = ctx.repos.audits.list(None, None, 200).await.unwrap_or_default();
    let prefs = ctx.notification_prefs.read().await.clone();

    for dec in decisions {
        let Some(created) = dec.created_at.as_deref().and_then(parse_timestamp_utc) else {
            continue;
        };
        if created > cutoff {
            continue;
        }
        let already = existing_audits.iter().any(|e| {
            e.action == "DECISION_REMINDER_SENT"
                && e.result_summary
                    .as_deref()
                    .map(|s| s.contains(&dec.id))
                    .unwrap_or(false)
        });
        if already {
            continue;
        }

        if let Some(task_id) = &dec.task_id {
            if let Ok(Some(task)) = ctx.repos.tasks.find_by_id(task_id).await {
                if !matches!(
                    task.status,
                    TaskStatus::Completed | TaskStatus::Escalated | TaskStatus::Trash
                ) {
                    if let Ok(updated_task) = ctx
                        .repos
                        .tasks
                        .update_status(task_id, TaskStatus::Escalated, task.result.as_deref(), None)
                        .await
                    {
                        let _ = ctx.events.send(CompanyEvent {
                            event_type: CompanyEventType::TaskUpdated,
                            payload: serde_json::to_value(&updated_task).unwrap_or_default(),
                        });
                    }
                }
            }
        }

        if prefs.notify_decision_required {
            notify_founder(
                ctx,
                &format!(
                    "Decision chờ duyệt quá {} phút",
                    ctx.sla_decision_pending_minutes
                ),
                &format!(
                    "\"{}\"\nRisk: {}\nMã: {}",
                    dec.decision_title,
                    dec.risk_level.as_str(),
                    dec.id
                ),
            )
            .await;
        }

        let _ = ctx
            .repos
            .audits
            .append(NewAuditLog {
                agent_id: dec.agent_id.clone(),
                task_id: dec.task_id.clone(),
                tool_id: dec.tool_id.clone(),
                action: "DECISION_REMINDER_SENT".into(),
                input_payload: None,
                result_summary: Some(format!(
                    "Nhắc Founder duyệt Decision {} ({})",
                    dec.id, dec.decision_title
                )),
                risk_level: Some(dec.risk_level),
            })
            .await;
    }
}

pub async fn run_periodic_jobs_tick(ctx: &SchedulerContext, now: DateTime<Utc>) {
    check_blocked_tasks(ctx, now).await;
    check_weekly_report_due(ctx, now).await;
    check_stuck_running_tasks(ctx, now).await;
    check_stuck_decisions(ctx, now).await;
}

/// Spawn the background scheduler handling monthly cost rollovers and periodic SLA/report jobs.
pub fn spawn_scheduler(ctx: SchedulerContext, cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut last_month = Utc::now().format("%Y-%m").to_string();
        let mut periodic_interval = tokio::time::interval(Duration::from_secs(60));
        periodic_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut monthly_interval = tokio::time::interval(Duration::from_secs(1800));
        monthly_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        // Consume immediate first ticks cleanly after a short initial delay
        periodic_interval.tick().await;
        monthly_interval.tick().await;

        tracing::info!("Scheduler started (periodic=60s, monthly_cost_check=30m)");

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    tracing::info!("Scheduler shutting down gracefully");
                    break;
                }
                _ = periodic_interval.tick() => {
                    run_periodic_jobs_tick(&ctx, Utc::now()).await;
                }
                _ = monthly_interval.tick() => {
                    let current_month = Utc::now().format("%Y-%m").to_string();
                    if let Err(err) = check_and_reset_monthly_cost(&ctx, &mut last_month, &current_month).await {
                        tracing::warn!("Monthly cost reset check failed: {err}");
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use opc_db::{NewDecisionPackage, NewTask};
    use opc_integrations::IntegrationConfig;

    async fn setup_scheduler_ctx() -> SchedulerContext {
        let repos = opc_db::connect("sqlite", "sqlite::memory:")
            .await
            .expect("sqlite in-memory");
        opc_db::seed_defaults(&repos).await.expect("seed");
        let (events, _) = broadcast::channel(64);
        let notifier = Notifier::new(IntegrationConfig::default());
        let prefs = Arc::new(RwLock::new(NotificationPreferences::default()));
        SchedulerContext::new(repos, events, notifier, prefs)
    }

    #[tokio::test]
    async fn monthly_cost_reset_records_audit_and_zeros_agent_costs() {
        let ctx = setup_scheduler_ctx().await;
        ctx.repos.agents.add_cost("agent_coo", 12.5).await.unwrap();
        let mut last_month = "2026-11".to_string();

        let noop = check_and_reset_monthly_cost(&ctx, &mut last_month, "2026-11")
            .await
            .unwrap();
        assert!(!noop);

        let rolled = check_and_reset_monthly_cost(&ctx, &mut last_month, "2026-12")
            .await
            .unwrap();
        assert!(rolled);
        assert_eq!(last_month, "2026-12");

        let coo = ctx.repos.agents.find_by_id("agent_coo").await.unwrap().unwrap();
        assert_eq!(coo.monthly_cost_usd, 0.0);

        let audits = ctx.repos.audits.list(None, None, 20).await.unwrap();
        assert!(audits
            .iter()
            .any(|a| a.action == "MONTHLY_COST_ROLLOVER"
                && a.result_summary.as_deref().unwrap_or("").contains("12.5000")));
    }

    #[tokio::test]
    async fn check_blocked_tasks_alerts_once_and_deduplicates_via_audit_log() {
        let ctx = setup_scheduler_ctx().await;
        let task = ctx
            .repos
            .tasks
            .create(NewTask {
                id: "task_blk_1".into(),
                parent_task_id: None,
                title: "Blocked task".into(),
                objective: "Needs input".into(),
                assigned_to: Some("agent_coo".into()),
                status: TaskStatus::New,
                risk_level: RiskLevel::R1,
                review_needed_by_role: "none".into(),
                created_by: "FOUNDER".into(),
            })
            .await
            .unwrap();
        ctx.repos
            .tasks
            .update_status(&task.id, TaskStatus::Blocked, Some("Blocked"), None)
            .await
            .unwrap();

        let future = Utc::now() + ChronoDuration::minutes(ctx.blocked_task_alert_minutes + 10);
        check_blocked_tasks(&ctx, future).await;
        check_blocked_tasks(&ctx, future + ChronoDuration::minutes(5)).await;

        let audits = ctx.repos.audits.list(None, Some(&task.id), 20).await.unwrap();
        let alerts = audits
            .iter()
            .filter(|a| a.action == "BLOCKED_TASK_ALERT")
            .count();
        assert_eq!(alerts, 1);
    }

    #[tokio::test]
    async fn check_stuck_running_tasks_escalates_and_preserves_suspended_agent() {
        let ctx = setup_scheduler_ctx().await;
        // Agent running + task stuck running -> task escalated, agent reset to READY
        ctx.repos
            .agents
            .update_fields(
                "agent_coo",
                None,
                None,
                None,
                Some(AgentStatus::Running),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let t1 = ctx
            .repos
            .tasks
            .create(NewTask {
                id: "task_run_1".into(),
                parent_task_id: None,
                title: "Stuck task".into(),
                objective: "Hung LLM".into(),
                assigned_to: Some("agent_coo".into()),
                status: TaskStatus::New,
                risk_level: RiskLevel::R1,
                review_needed_by_role: "none".into(),
                created_by: "FOUNDER".into(),
            })
            .await
            .unwrap();
        ctx.repos
            .tasks
            .update_status(&t1.id, TaskStatus::Running, None, None)
            .await
            .unwrap();

        // Also create a second suspended agent whose task is stuck running -> agent MUST stay Suspended
        ctx.repos
            .agents
            .create(opc_types::Agent {
                id: "agent_susp".into(),
                name: "Suspended Bot".into(),
                title: "Bot".into(),
                department_id: Some("dept_exec".into()),
                reports_to: None,
                mission: "Test".into(),
                status: AgentStatus::Suspended,
                autonomy_level: 1,
                budget_cap_usd: Some(1.0),
                suspended_reason: Some("BUDGET_CAP_EXCEEDED".into()),
                monthly_cost_usd: 2.0,
                active: Some(false),
                can_control: None,
                can_view: None,
                created_at: Utc::now().to_rfc3339(),
            })
            .await
            .unwrap();
        let t2 = ctx
            .repos
            .tasks
            .create(NewTask {
                id: "task_run_2".into(),
                parent_task_id: None,
                title: "Stuck task 2".into(),
                objective: "Test".into(),
                assigned_to: Some("agent_susp".into()),
                status: TaskStatus::New,
                risk_level: RiskLevel::R1,
                review_needed_by_role: "none".into(),
                created_by: "FOUNDER".into(),
            })
            .await
            .unwrap();
        ctx.repos
            .tasks
            .update_status(&t2.id, TaskStatus::Running, None, None)
            .await
            .unwrap();

        let future = Utc::now() + ChronoDuration::minutes(ctx.sla_task_running_minutes + 5);
        check_stuck_running_tasks(&ctx, future).await;

        let t1_after = ctx.repos.tasks.find_by_id(&t1.id).await.unwrap().unwrap();
        assert_eq!(t1_after.status, TaskStatus::Escalated);
        let coo_after = ctx.repos.agents.find_by_id("agent_coo").await.unwrap().unwrap();
        assert_eq!(coo_after.status, AgentStatus::Ready);

        let susp_after = ctx.repos.agents.find_by_id("agent_susp").await.unwrap().unwrap();
        assert_eq!(susp_after.status, AgentStatus::Suspended);
    }

    #[tokio::test]
    async fn check_stuck_decisions_reminds_without_auto_approving_or_rejecting() {
        let ctx = setup_scheduler_ctx().await;
        let t = ctx
            .repos
            .tasks
            .create(NewTask {
                id: "task_dec_1".into(),
                parent_task_id: None,
                title: "Awaiting approval".into(),
                objective: "High risk".into(),
                assigned_to: Some("agent_coo".into()),
                status: TaskStatus::New,
                risk_level: RiskLevel::R3,
                review_needed_by_role: "none".into(),
                created_by: "FOUNDER".into(),
            })
            .await
            .unwrap();
        ctx.repos
            .tasks
            .update_status(&t.id, TaskStatus::AwaitingApproval, None, None)
            .await
            .unwrap();

        let dec = ctx
            .repos
            .decisions
            .create(NewDecisionPackage {
                id: "dec_stuck_1".into(),
                task_id: Some(t.id.clone()),
                agent_id: Some("agent_coo".into()),
                decision_title: "Approve write".into(),
                reason: "Needs founder".into(),
                evidence: None,
                risk_level: RiskLevel::R3,
                ai_recommendation: None,
                confidence_score: None,
                options: vec!["Approve".into(), "Reject".into()],
                tool_id: Some("write_external_db".into()),
                params_json: None,
            })
            .await
            .unwrap();

        let future = Utc::now() + ChronoDuration::minutes(ctx.sla_decision_pending_minutes + 10);
        check_stuck_decisions(&ctx, future).await;

        let dec_after = ctx.repos.decisions.find_by_id(&dec.id).await.unwrap().unwrap();
        assert_eq!(dec_after.status, DecisionStatus::Pending);

        let t_after = ctx.repos.tasks.find_by_id(&t.id).await.unwrap().unwrap();
        assert_eq!(t_after.status, TaskStatus::Escalated);

        let audits = ctx.repos.audits.list(None, None, 20).await.unwrap();
        assert!(audits
            .iter()
            .any(|a| a.action == "DECISION_REMINDER_SENT"
                && a.result_summary.as_deref().unwrap_or("").contains(&dec.id)));
    }

    #[tokio::test]
    async fn generate_weekly_report_text_summarizes_tasks_decisions_and_costs() {
        let ctx = setup_scheduler_ctx().await;
        ctx.repos.agents.add_cost("agent_coo", 3.5).await.unwrap();
        let t = ctx
            .repos
            .tasks
            .create(NewTask {
                id: "task_wk_1".into(),
                parent_task_id: None,
                title: "Done task".into(),
                objective: "Summary".into(),
                assigned_to: Some("agent_coo".into()),
                status: TaskStatus::New,
                risk_level: RiskLevel::R1,
                review_needed_by_role: "none".into(),
                created_by: "FOUNDER".into(),
            })
            .await
            .unwrap();
        let now = Utc::now().to_rfc3339();
        ctx.repos
            .tasks
            .update_status(&t.id, TaskStatus::Completed, Some("Done"), Some(&now))
            .await
            .unwrap();

        let report = generate_weekly_report_text(&ctx.repos).await.unwrap();
        assert!(report.contains("Weekly Report"));
        assert!(report.contains("Task hoàn thành (7 ngày qua): 1"));
        assert!(report.contains("$3.50"));
    }
}
