use async_trait::async_trait;
use chrono::Utc;
use opc_integrations::{pdf_report::write_pdf_report_file, write_report_file};

use super::{DriverContext, ToolDriver};

/// Driver for recording production deployment actions (`tool_deploy_prod`).
pub struct DeployProdDriver;

#[async_trait]
impl ToolDriver for DeployProdDriver {
    fn tool_id(&self) -> &'static str {
        "tool_deploy_prod"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let service = params["service"].as_str().unwrap_or("unknown");
        let version = params["version"].as_str().unwrap_or("latest");
        Ok(serde_json::json!({
            "deployed": true,
            "service": service,
            "version": version,
            "deployedAt": Utc::now().to_rfc3339()
        }))
    }
}

/// Driver for validated bank transfer requests (`tool_bank_transfer`).
pub struct BankTransferDriver;

#[async_trait]
impl ToolDriver for BankTransferDriver {
    fn tool_id(&self) -> &'static str {
        "tool_bank_transfer"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let amount = params["amount"].as_f64().unwrap_or(0.0);
        if amount <= 0.0 {
            return Err("Số tiền chuyển khoản (amount) phải lớn hơn 0".into());
        }
        let recipient = params["recipient"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Thiếu người nhận (recipient) cho tool_bank_transfer".to_string())?;
        let currency = params["currency"].as_str().unwrap_or("VND");
        let description = params["description"].as_str().unwrap_or("");
        Ok(serde_json::json!({
            "transferred": true,
            "amount": amount,
            "currency": currency,
            "recipient": recipient,
            "description": description,
            "executedAt": Utc::now().to_rfc3339()
        }))
    }
}

/// Driver for synchronizing customer records to CRM (`tool_crm_sync`).
pub struct CrmSyncDriver;

#[async_trait]
impl ToolDriver for CrmSyncDriver {
    fn tool_id(&self) -> &'static str {
        "tool_crm_sync"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let customer_id = params["customerId"]
            .as_str()
            .or_else(|| params["id"].as_str())
            .unwrap_or("(chưa rõ)");
        let data = if params["data"].is_null() {
            params.clone()
        } else {
            params["data"].clone()
        };
        Ok(serde_json::json!({
            "synced": true,
            "customerId": customer_id,
            "data": data,
            "timestamp": Utc::now().to_rfc3339(),
            "message": format!("Đã đồng bộ thông tin khách hàng \"{customer_id}\" vào hệ thống CRM.")
        }))
    }
}

/// Driver for generating markdown/text reports into the exports directory (`generate_report`).
pub struct GenerateReportDriver;

#[async_trait]
impl ToolDriver for GenerateReportDriver {
    fn tool_id(&self) -> &'static str {
        "generate_report"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let exports_dir = if ctx.notifier.cfg.exports_dir.trim().is_empty() {
            "exports"
        } else {
            ctx.notifier.cfg.exports_dir.as_str()
        };
        let is_pdf = params["format"]
            .as_str()
            .is_some_and(|f| f.eq_ignore_ascii_case("pdf"))
            || params["filename"]
                .as_str()
                .is_some_and(|f| f.trim().to_ascii_lowercase().ends_with(".pdf"));
        let ext = if is_pdf { "pdf" } else { "md" };
        let default_name = format!("report_{}.{ext}", Utc::now().format("%Y%m%d_%H%M%S"));
        let filename = params["filename"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&default_name);
        let title = params["title"].as_str().unwrap_or("AI-OPC Report");
        let content = params["content"]
            .as_str()
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("# {title}\n\nGenerated at {}\n", Utc::now().to_rfc3339()));

        let saved_name = if is_pdf {
            write_pdf_report_file(exports_dir, filename, title, &content)
                .map_err(|e| e.to_string())?
        } else {
            write_report_file(exports_dir, filename, &content).map_err(|e| e.to_string())?
        };
        Ok(serde_json::json!({
            "generated": true,
            "format": ext,
            "filename": saved_name,
            "downloadPath": format!("/api/reports/download/{saved_name}")
        }))
    }
}
