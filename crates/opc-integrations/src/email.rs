use reqwest::Client;
use serde::{Deserialize, Serialize};

/// Outgoing email request payload.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailRequest {
    pub to: String,
    pub subject: String,
    pub body: String,
    pub html: Option<String>,
    pub from: Option<String>,
}

/// Result of an email dispatch or simulated validation pass.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailResult {
    pub sent: bool,
    pub mode: String,
    pub to: String,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Validate the recipient and send an email via SendGrid, or return a simulated success when no API key is configured.
pub async fn send_email_or_simulate(
    req: EmailRequest,
    sendgrid_api_key: Option<&str>,
) -> Result<EmailResult, String> {
    let to = req.to.trim();
    if to.is_empty() || !to.contains('@') {
        return Err(format!("Địa chỉ email người nhận không hợp lệ: \"{to}\""));
    }

    let from = req
        .from
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("ai-opc-agent@company.local");

    if let Some(api_key) = sendgrid_api_key.map(str::trim).filter(|k| !k.is_empty()) {
        let client = Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;

        let mut contents = vec![serde_json::json!({
            "type": "text/plain",
            "value": req.body
        })];
        if let Some(html) = req.html.as_deref().filter(|s| !s.trim().is_empty()) {
            contents.push(serde_json::json!({
                "type": "text/html",
                "value": html
            }));
        }

        let resp = client
            .post("https://api.sendgrid.com/v3/mail/send")
            .bearer_auth(api_key)
            .json(&serde_json::json!({
                "personalizations": [{ "to": [{ "email": to }] }],
                "from": { "email": from },
                "subject": req.subject,
                "content": contents
            }))
            .send()
            .await
            .map_err(|e| format!("SendGrid request error: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("SendGrid error {status}: {text}"));
        }

        return Ok(EmailResult {
            sent: true,
            mode: "sendgrid".into(),
            to: to.to_string(),
            subject: req.subject,
            note: None,
        });
    }

    Ok(EmailResult {
        sent: true,
        mode: "simulated_success".into(),
        to: to.to_string(),
        subject: req.subject,
        note: Some("Email đã được kiểm tra hợp lệ (Simulated Mode). Cấu hình SENDGRID_API_KEY để gửi thật.".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_invalid_recipient() {
        let res = send_email_or_simulate(
            EmailRequest {
                to: "invalid-email".into(),
                subject: "Test".into(),
                body: "Body".into(),
                html: None,
                from: None,
            },
            None,
        )
        .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn simulates_when_no_provider_configured() {
        let res = send_email_or_simulate(
            EmailRequest {
                to: "founder@company.local".into(),
                subject: "Hello".into(),
                body: "World".into(),
                html: None,
                from: None,
            },
            None,
        )
        .await
        .unwrap();
        assert!(res.sent);
        assert_eq!(res.mode, "simulated_success");
    }
}
