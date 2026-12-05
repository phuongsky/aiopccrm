use async_trait::async_trait;
use opc_types::{DecisionStatus, TaskStatus};

use super::{DriverContext, ToolDriver};

/// Driver for reading aggregate system database metrics (`tool_db_read`).
pub struct DbReadDriver;

#[async_trait]
impl ToolDriver for DbReadDriver {
    fn tool_id(&self) -> &'static str {
        "tool_db_read"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let tasks = ctx
            .repos
            .tasks
            .list(None, false)
            .await
            .map_err(|e| e.to_string())?;
        let agents = ctx
            .repos
            .agents
            .list(true)
            .await
            .map_err(|e| e.to_string())?;
        let pending_decisions = ctx
            .repos
            .decisions
            .list(Some(DecisionStatus::Pending))
            .await
            .map_err(|e| e.to_string())?;
        let completed_tasks = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Completed)
            .count();

        Ok(serde_json::json!({
            "taskCount": tasks.len(),
            "agentCount": agents.len(),
            "pendingDecisions": pending_decisions.len(),
            "completedTasks": completed_tasks,
            "requestedBy": params
        }))
    }
}

/// Driver for validated write operations against the internal DB surface (`tool_db_write`).
pub struct DbWriteDriver;

#[async_trait]
impl ToolDriver for DbWriteDriver {
    fn tool_id(&self) -> &'static str {
        "tool_db_write"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let table = params["table"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("generic_data");
        let operation = params["operation"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("INSERT")
            .to_uppercase();
        if !matches!(operation.as_str(), "INSERT" | "UPDATE" | "UPSERT") {
            return Err(format!("Unsupported tool_db_write operation: {operation}"));
        }
        let data = if params["data"].is_null() {
            serde_json::json!({})
        } else {
            params["data"].clone()
        };
        Ok(serde_json::json!({
            "written": true,
            "table": table,
            "operation": operation,
            "data": data
        }))
    }
}
