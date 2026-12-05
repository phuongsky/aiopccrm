pub mod email;
pub mod external_db;
pub mod knowledge;
pub mod operations;
pub mod system_db;
pub mod web_search;

use std::sync::Arc;

use async_trait::async_trait;
use opc_db::Repositories;
use opc_integrations::Notifier;

pub use external_db::{
    ExternalDbExecutor, LiveExternalDbExecutor, UnconfiguredExternalDbExecutor,
};

/// Shared runtime dependencies passed to every [`ToolDriver`] invocation.
pub struct DriverContext<'a> {
    pub repos: &'a Repositories,
    pub notifier: &'a Notifier,
}

/// Unified interface for native Rust tool execution drivers.
#[async_trait]
pub trait ToolDriver: Send + Sync {
    /// Canonical tool identifier (matches `tool_definitions.id`).
    fn tool_id(&self) -> &'static str;

    /// Execute the tool with JSON parameters and shared driver context.
    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String>;
}

/// Build the default set of native tool drivers wired with the supplied external DB executor.
pub fn build_default_drivers(
    external_db: Arc<dyn ExternalDbExecutor>,
) -> Vec<Arc<dyn ToolDriver>> {
    vec![
        Arc::new(knowledge::KnowledgeSearchDriver),
        Arc::new(knowledge::KnowledgeIngestDriver),
        Arc::new(web_search::WebSearchDriver),
        Arc::new(email::SendEmailDriver),
        Arc::new(email::NotificationDriver),
        Arc::new(system_db::DbReadDriver),
        Arc::new(system_db::DbWriteDriver),
        Arc::new(operations::DeployProdDriver),
        Arc::new(operations::BankTransferDriver),
        Arc::new(operations::CrmSyncDriver),
        Arc::new(operations::GenerateReportDriver),
        Arc::new(external_db::ExternalDbReadDriver::new(
            "read_external_db",
            external_db.clone(),
        )),
        Arc::new(external_db::ExternalDbWriteDriver::new(
            "write_external_db",
            external_db.clone(),
        )),
        Arc::new(external_db::ExternalDbReadDriver::new(
            "tool_hotel_dbs_read",
            external_db.clone(),
        )),
        Arc::new(external_db::ExternalDbWriteDriver::new(
            "tool_hotel_dbs_write",
            external_db.clone(),
        )),
        Arc::new(external_db::ExternalDbSchemaDriver::new(
            "tool_hotel_dbs_describe_schema",
            external_db,
        )),
    ]
}
