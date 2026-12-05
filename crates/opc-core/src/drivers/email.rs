use async_trait::async_trait;
use opc_integrations::email::{send_email_or_simulate, EmailRequest};

use super::{DriverContext, ToolDriver};

/// Driver for sending or simulating outgoing emails (`tool_send_email`).
pub struct SendEmailDriver;

#[async_trait]
impl ToolDriver for SendEmailDriver {
    fn tool_id(&self) -> &'static str {
        "tool_send_email"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let to = params["to"]
            .as_str()
            .or_else(|| params["recipient"].as_str())
            .unwrap_or("")
            .to_string();
        let subject = params["subject"]
            .as_str()
            .unwrap_or("(Không có tiêu đề)")
            .to_string();
        let body = params["body"]
            .as_str()
            .or_else(|| params["content"].as_str())
            .or_else(|| params["message"].as_str())
            .unwrap_or("")
            .to_string();
        let html = params["html"].as_str().map(ToString::to_string);
        let from = std::env::var("SMTP_FROM")
            .ok()
            .or_else(|| std::env::var("SMTP_USER").ok());
        let sendgrid_key = std::env::var("SENDGRID_API_KEY").ok();

        let result = send_email_or_simulate(
            EmailRequest {
                to,
                subject,
                body,
                html,
                from,
            },
            sendgrid_key.as_deref(),
        )
        .await?;

        serde_json::to_value(result).map_err(|e| e.to_string())
    }
}

/// Driver for dispatching Telegram/alert notifications (`send_notification`).
pub struct NotificationDriver;

#[async_trait]
impl ToolDriver for NotificationDriver {
    fn tool_id(&self) -> &'static str {
        "send_notification"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let msg = params["message"]
            .as_str()
            .or_else(|| params["text"].as_str())
            .unwrap_or("Notification from AI-OPC");
        let _ = ctx.notifier.send_telegram(None, None, msg).await;
        Ok(serde_json::json!({ "dispatched": true, "message": msg }))
    }
}
