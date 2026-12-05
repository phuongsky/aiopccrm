//! External integrations for AI-OPC:
//! - Telegram Bot HTTP API
//! - Zalo Bot Platform HTTP API
//! - Zalo zca-js sidecar bridge client (per convert-to-rust.md Step 10)
//! - Text chunker & report exporter

pub mod email;
pub mod external_db;
pub mod file_parser;
pub mod pdf_report;
pub mod web_search;

use opc_types::{ExternalDbConfig, NotificationPreferences};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum IntegrationError {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Integration not configured: {0}")]
    NotConfigured(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Default)]
pub struct IntegrationConfig {
    pub telegram_bot_token: Option<String>,
    pub telegram_chat_id: Option<String>,
    pub zalo_bot_token: Option<String>,
    pub zalo_bot_chat_id: Option<String>,
    pub zalo_sidecar_url: Option<String>,
    pub exports_dir: String,
    pub sendgrid_api_key: Option<String>,
    pub smtp_from: Option<String>,
    pub founder_notify_email: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramChat {
    pub id: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramMessage {
    pub text: Option<String>,
    pub chat: TelegramChat,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramCallbackMessage {
    pub chat: Option<TelegramChat>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramCallbackQuery {
    pub id: String,
    pub data: Option<String>,
    pub message: Option<TelegramCallbackMessage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramUpdate {
    pub update_id: i64,
    pub message: Option<TelegramMessage>,
    pub callback_query: Option<TelegramCallbackQuery>,
}

#[derive(Debug, Clone)]
pub struct ZaloBotInboundMessage {
    pub message_id: String,
    pub chat_id: String,
    pub text: String,
}

#[derive(Clone)]
pub struct Notifier {
    client: Client,
    pub cfg: IntegrationConfig,
}

impl Notifier {
    pub fn new(cfg: IntegrationConfig) -> Self {
        Self {
            client: Client::new(),
            cfg,
        }
    }

    pub async fn send_telegram(
        &self,
        token: Option<&str>,
        chat_id: Option<&str>,
        text: &str,
    ) -> Result<(), IntegrationError> {
        let tok = token
            .or(self.cfg.telegram_bot_token.as_deref())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("TELEGRAM_BOT_TOKEN".into()))?;
        let cid = chat_id
            .or(self.cfg.telegram_chat_id.as_deref())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("TELEGRAM_CHAT_ID".into()))?;

        let url = format!("https://api.telegram.org/bot{tok}/sendMessage");
        self.client
            .post(&url)
            .json(&serde_json::json!({
                "chat_id": cid,
                "text": text,
                "parse_mode": "HTML"
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn send_zalo_bot(
        &self,
        token: Option<&str>,
        chat_id: Option<&str>,
        text: &str,
    ) -> Result<(), IntegrationError> {
        let tok = token
            .or(self.cfg.zalo_bot_token.as_deref())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("ZALO_BOT_TOKEN".into()))?;
        let cid = chat_id
            .or(self.cfg.zalo_bot_chat_id.as_deref())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("ZALO_CHAT_ID".into()))?;

        let url = format!("https://bot-api.zapps.me/bot{tok}/sendMessage");
        self.client
            .post(&url)
            .json(&serde_json::json!({
                "chat_id": cid,
                "text": text
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    /// Calls the optional Node zca-js sidecar bridge if configured.
    pub async fn send_zalo_sidecar(
        &self,
        phone_or_group: &str,
        text: &str,
    ) -> Result<(), IntegrationError> {
        let base = self
            .cfg
            .zalo_sidecar_url
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("ZALO_SIDECAR_URL".into()))?;
        let url = format!("{}/send", base.trim_end_matches('/'));
        self.client
            .post(&url)
            .json(&serde_json::json!({
                "target": phone_or_group,
                "message": text
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn dispatch(
        &self,
        prefs: &NotificationPreferences,
        message: &str,
    ) -> Vec<String> {
        let mut results = Vec::new();
        if prefs.send_to_telegram {
            match self
                .send_telegram(None, prefs.custom_telegram_chat_id.as_deref(), message)
                .await
            {
                Ok(()) => results.push("telegram:ok".into()),
                Err(e) => results.push(format!("telegram:err:{e}")),
            }
        }
        if prefs.send_to_zalo_bot {
            match self.send_zalo_bot(None, None, message).await {
                Ok(()) => results.push("zalo_bot:ok".into()),
                Err(e) => results.push(format!("zalo_bot:err:{e}")),
            }
        }
        if prefs.send_to_email {
            let recipient = prefs
                .custom_email_recipient
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    self.cfg
                        .founder_notify_email
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            match recipient {
                None => results.push("email:err:no_recipient".into()),
                Some(to) => {
                    let req = email::EmailRequest {
                        to: to.to_string(),
                        subject: "AI-OPC Company OS Notification".into(),
                        body: message.to_string(),
                        html: None,
                        from: self.cfg.smtp_from.clone(),
                    };
                    match email::send_email_or_simulate(
                        req,
                        self.cfg.sendgrid_api_key.as_deref(),
                    )
                    .await
                    {
                        Ok(_) => results.push("email:ok".into()),
                        Err(e) => results.push(format!("email:err:{e}")),
                    }
                }
            }
        }
        results
    }

    pub async fn poll_telegram_updates(
        &self,
        offset: i64,
        timeout_secs: u64,
    ) -> Result<Vec<TelegramUpdate>, IntegrationError> {
        let tok = self
            .cfg
            .telegram_bot_token
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("TELEGRAM_BOT_TOKEN".into()))?;
        let url = format!("https://api.telegram.org/bot{tok}/getUpdates");
        let resp = self
            .client
            .post(&url)
            .timeout(std::time::Duration::from_secs(timeout_secs + 5))
            .json(&serde_json::json!({
                "offset": offset,
                "timeout": timeout_secs,
                "limit": 20
            }))
            .send()
            .await?
            .error_for_status()?;
        let body: serde_json::Value = resp.json().await?;
        let updates = body
            .get("result")
            .cloned()
            .and_then(|v| serde_json::from_value::<Vec<TelegramUpdate>>(v).ok())
            .unwrap_or_default();
        Ok(updates)
    }

    pub async fn reply_telegram(
        &self,
        chat_id: i64,
        text: &str,
    ) -> Result<(), IntegrationError> {
        let tok = self
            .cfg
            .telegram_bot_token
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("TELEGRAM_BOT_TOKEN".into()))?;
        let url = format!("https://api.telegram.org/bot{tok}/sendMessage");
        let resp = self
            .client
            .post(&url)
            .json(&serde_json::json!({
                "chat_id": chat_id,
                "text": text,
                "parse_mode": "Markdown"
            }))
            .send()
            .await?;
        let ok = resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v["ok"].as_bool())
            .unwrap_or(false);
        if !ok {
            self.client
                .post(&url)
                .json(&serde_json::json!({
                    "chat_id": chat_id,
                    "text": text
                }))
                .send()
                .await?
                .error_for_status()?;
        }
        Ok(())
    }

    pub async fn answer_telegram_callback(
        &self,
        callback_query_id: &str,
        text: Option<&str>,
    ) -> Result<(), IntegrationError> {
        let tok = self
            .cfg
            .telegram_bot_token
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("TELEGRAM_BOT_TOKEN".into()))?;
        let url = format!("https://api.telegram.org/bot{tok}/answerCallbackQuery");
        self.client
            .post(&url)
            .json(&serde_json::json!({
                "callback_query_id": callback_query_id,
                "text": text.unwrap_or("")
            }))
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }

    pub async fn poll_zalo_bot_updates(&self) -> Result<Vec<ZaloBotInboundMessage>, IntegrationError> {
        let tok = self
            .cfg
            .zalo_bot_token
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| IntegrationError::NotConfigured("ZALO_BOT_TOKEN".into()))?;
        let url = format!("https://bot-api.zapps.me/bot{tok}/getUpdates");
        let resp = self
            .client
            .post(&url)
            .timeout(std::time::Duration::from_secs(15))
            .json(&serde_json::json!({ "timeout": "10" }))
            .send()
            .await?
            .error_for_status()?;
        let body: serde_json::Value = resp.json().await?;
        let Some(result) = body.get("result") else {
            return Ok(Vec::new());
        };

        let raw_items: Vec<&serde_json::Value> = if let Some(arr) = result.as_array() {
            arr.iter().collect()
        } else if result.is_object() {
            vec![result]
        } else {
            Vec::new()
        };

        let mut parsed = Vec::new();
        for item in raw_items {
            let msg = item.get("message").unwrap_or(item);
            let text = msg["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("");
            if text.is_empty() {
                continue;
            }
            let chat_id = msg["chat"]["id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| msg["chat"]["id"].as_i64().map(|n| n.to_string()))
                .or_else(|| msg["from"]["id"].as_str().map(str::to_string))
                .or_else(|| msg["from"]["id"].as_i64().map(|n| n.to_string()))
                .unwrap_or_default();
            if chat_id.is_empty() {
                continue;
            }
            let message_id = msg["message_id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| msg["message_id"].as_i64().map(|n| n.to_string()))
                .or_else(|| item["update_id"].as_i64().map(|n| n.to_string()))
                .unwrap_or_else(|| format!("{chat_id}:{text}"));
            parsed.push(ZaloBotInboundMessage {
                message_id,
                chat_id,
                text: text.to_string(),
            });
        }
        Ok(parsed)
    }

    pub async fn reply_zalo_bot(
        &self,
        chat_id: &str,
        text: &str,
    ) -> Result<(), IntegrationError> {
        self.send_zalo_bot(None, Some(chat_id), text).await
    }
}

/// Split text into overlapping chunks for Knowledge Base indexing (replaces `chunkText.ts`).
pub fn chunk_text(text: &str, max_chars: usize, overlap: usize) -> Vec<String> {
    let clean = text.trim();
    if clean.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= max_chars {
        return vec![clean.to_string()];
    }

    let step = max_chars.saturating_sub(overlap).max(1);
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = (start + max_chars).min(chars.len());
        let slice: String = chars[start..end].iter().collect();
        chunks.push(slice.trim().to_string());
        if end == chars.len() {
            break;
        }
        start += step;
    }
    chunks
}

/// Write a markdown/text report into `exports_dir` and return its filename.
pub fn write_report_file(
    exports_dir: &str,
    filename: &str,
    content: &str,
) -> Result<String, IntegrationError> {
    std::fs::create_dir_all(exports_dir)?;
    let safe_name = filename.replace(['/', '\\'], "_");
    let path = std::path::Path::new(exports_dir).join(&safe_name);
    std::fs::write(path, content)?;
    Ok(safe_name)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatasourceTestResult {
    pub success: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_count: Option<u64>,
}

fn format_db_error_hint(cfg: &ExternalDbConfig, raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower.contains("refused") || lower.contains("10061") {
        return format!(
            "Không thể kết nối tới {}:{} (Connection refused). Hãy kiểm tra dịch vụ CSDL đã chạy và mở cổng TCP {} chưa.",
            cfg.host, cfg.port, cfg.port
        );
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return format!(
            "Kết nối tới {}:{} quá thời gian chờ (timeout). Hãy kiểm tra lại địa chỉ Host/Port hoặc Firewall.",
            cfg.host, cfg.port
        );
    }
    if lower.contains("login failed") || lower.contains("18456") || lower.contains("password authentication failed") {
        return format!(
            "Đăng nhập thất bại với tài khoản '{}'. Vui lòng kiểm tra lại User hoặc Password.",
            cfg.user
        );
    }
    if lower.contains("cannot open database") || lower.contains("4060") || lower.contains("does not exist") {
        return format!(
            "Không tìm thấy cơ sở dữ liệu '{}' trên máy chủ {}:{}.",
            cfg.database, cfg.host, cfg.port
        );
    }
    if lower.contains("certificate") || lower.contains("tls") || lower.contains("ssl") {
        return format!(
            "Lỗi bắt tay SSL/TLS khi kết nối tới {}:{}. Hãy thử bật 'Tin cậy chứng chỉ máy chủ (Trust Server Certificate)' hoặc tắt 'Encrypt'. Chi tiết: {}",
            cfg.host, cfg.port, raw
        );
    }
    format!("Lỗi kết nối tới {}:{}/{}: {}", cfg.host, cfg.port, cfg.database, raw)
}

async fn test_sqlserver(cfg: &ExternalDbConfig) -> Result<Option<String>, String> {
    use tokio_util::compat::TokioAsyncWriteCompatExt;

    let mut config = tiberius::Config::new();
    config.host(cfg.host.trim());
    config.port(cfg.port);
    config.database(cfg.database.trim());
    config.authentication(tiberius::AuthMethod::sql_server(
        cfg.user.trim(),
        cfg.password.as_deref().unwrap_or(""),
    ));
    if cfg.encrypt {
        config.encryption(tiberius::EncryptionLevel::Required);
    } else {
        config.encryption(tiberius::EncryptionLevel::Off);
    }
    if cfg.trust_server_certificate {
        config.trust_cert();
    }

    let addr = format!("{}:{}", cfg.host.trim(), cfg.port);
    let tcp = tokio::net::TcpStream::connect(&addr)
        .await
        .map_err(|e| e.to_string())?;
    tcp.set_nodelay(true).ok();

    let mut client = tiberius::Client::connect(config, tcp.compat_write())
        .await
        .map_err(|e| e.to_string())?;

    let stream = client
        .simple_query("SELECT CAST(@@VERSION AS NVARCHAR(256))")
        .await
        .map_err(|e| e.to_string())?;
    let row = stream.into_row().await.map_err(|e| e.to_string())?;
    let version = row
        .and_then(|r| r.get::<&str, _>(0).map(|s| s.lines().next().unwrap_or(s).trim().to_string()));
    Ok(version)
}

async fn test_postgres(cfg: &ExternalDbConfig) -> Result<Option<String>, String> {
    use sqlx::postgres::{PgConnectOptions, PgSslMode};
    use sqlx::Connection;

    let ssl_mode = if !cfg.encrypt {
        PgSslMode::Prefer
    } else if cfg.trust_server_certificate {
        PgSslMode::Require
    } else {
        PgSslMode::VerifyCa
    };

    let opts = PgConnectOptions::new()
        .host(cfg.host.trim())
        .port(cfg.port)
        .username(cfg.user.trim())
        .password(cfg.password.as_deref().unwrap_or(""))
        .database(cfg.database.trim())
        .ssl_mode(ssl_mode);

    let mut conn = sqlx::PgConnection::connect_with(&opts)
        .await
        .map_err(|e| e.to_string())?;
    let version: String = sqlx::query_scalar("SELECT version()")
        .fetch_one(&mut conn)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(version))
}

async fn test_mysql_tcp(cfg: &ExternalDbConfig) -> Result<Option<String>, String> {
    let addr = format!("{}:{}", cfg.host.trim(), cfg.port);
    tokio::net::TcpStream::connect(&addr)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(format!("TCP handshake OK ({addr})")))
}

pub async fn test_external_db_connection(cfg: &ExternalDbConfig) -> DatasourceTestResult {
    let start = std::time::Instant::now();
    if cfg.host.trim().is_empty() || cfg.database.trim().is_empty() || cfg.user.trim().is_empty() {
        return DatasourceTestResult {
            success: false,
            message: "Thiếu thông tin bắt buộc: Host, Database hoặc User.".into(),
            version: None,
            latency_ms: 0,
            table_count: None,
        };
    }

    let timeout = std::time::Duration::from_secs(6);
    let outcome = tokio::time::timeout(timeout, async {
        match cfg.engine {
            opc_types::ExternalDbEngine::Sqlserver => test_sqlserver(cfg).await,
            opc_types::ExternalDbEngine::Postgresql => test_postgres(cfg).await,
            opc_types::ExternalDbEngine::Mysql => test_mysql_tcp(cfg).await,
        }
    })
    .await;

    let latency_ms = start.elapsed().as_millis() as u64;
    match outcome {
        Ok(Ok(version)) => {
            let table_count = tokio::time::timeout(
                std::time::Duration::from_secs(4),
                external_db::count_external_tables(cfg),
            )
            .await
            .ok()
            .flatten();
            DatasourceTestResult {
                success: true,
                message: format!(
                    "Kết nối thành công tới {:?} ({}:{}/{})",
                    cfg.engine, cfg.host, cfg.port, cfg.database
                ),
                version,
                latency_ms,
                table_count,
            }
        }
        Ok(Err(raw)) => DatasourceTestResult {
            success: false,
            message: format_db_error_hint(cfg, &raw),
            version: None,
            latency_ms,
            table_count: None,
        },
        Err(_) => DatasourceTestResult {
            success: false,
            message: format!(
                "Kết nối tới {}:{} quá thời gian chờ (6s timeout).",
                cfg.host, cfg.port
            ),
            version: None,
            latency_ms,
            table_count: None,
        },
    }
}

pub fn validate_external_db_config(cfg: &ExternalDbConfig) -> DatasourceTestResult {
    if cfg.host.trim().is_empty() || cfg.database.trim().is_empty() || cfg.user.trim().is_empty() {
        return DatasourceTestResult {
            success: false,
            message: "Thiếu thông tin bắt buộc: Host, Database hoặc User.".into(),
            version: None,
            latency_ms: 0,
            table_count: None,
        };
    }
    DatasourceTestResult {
        success: true,
        message: format!(
            "Validated {:?} datasource config ({}:{}/{})",
            cfg.engine, cfg.host, cfg.port, cfg.database
        ),
        version: None,
        latency_ms: 0,
        table_count: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_text_splits_with_overlap() {
        let text = "a".repeat(250);
        let chunks = chunk_text(&text, 100, 20);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 100);
    }

    #[tokio::test]
    async fn notifier_dispatch_sends_simulated_email_when_enabled() {
        let notifier = Notifier::new(IntegrationConfig::default());
        let prefs = NotificationPreferences {
            send_to_email: true,
            custom_email_recipient: Some("founder@company.local".into()),
            ..Default::default()
        };
        let results = notifier.dispatch(&prefs, "Test email alert").await;
        assert_eq!(results, vec!["email:ok".to_string()]);
    }
}
