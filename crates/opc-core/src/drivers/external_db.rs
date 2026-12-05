use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use opc_db::Repositories;
use opc_integrations::external_db::{
    describe_external_schema, execute_external_read, execute_external_write,
};
use opc_types::{ExternalDbConfig, SystemLookup};
use tokio::sync::RwLock;

use super::{DriverContext, ToolDriver};

/// Extension point implemented by external datasource connectors (e.g., MSSQL/PostgreSQL).
#[async_trait]
pub trait ExternalDbExecutor: Send + Sync {
    async fn execute_read(
        &self,
        tool_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String>;

    async fn execute_write(
        &self,
        tool_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String>;

    async fn describe_schema(
        &self,
        tool_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String>;
}

/// Default fail-closed executor used until an external datasource connector is wired.
pub struct UnconfiguredExternalDbExecutor;

impl UnconfiguredExternalDbExecutor {
    fn unconfigured_error(tool_id: &str) -> String {
        format!(
            "External datasource driver for '{tool_id}' is not configured yet (pending Sub-project 4 tiberius integration)."
        )
    }
}

#[async_trait]
impl ExternalDbExecutor for UnconfiguredExternalDbExecutor {
    async fn execute_read(
        &self,
        tool_id: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        Err(Self::unconfigured_error(tool_id))
    }

    async fn execute_write(
        &self,
        tool_id: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        Err(Self::unconfigured_error(tool_id))
    }

    async fn describe_schema(
        &self,
        tool_id: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        Err(Self::unconfigured_error(tool_id))
    }
}

/// Live external datasource executor backed by dynamic `ExternalDbConfig` and `tiberius`/`sqlx`.
pub struct LiveExternalDbExecutor {
    config: Arc<RwLock<Option<ExternalDbConfig>>>,
    repos: Repositories,
}

impl LiveExternalDbExecutor {
    pub fn new(config: Arc<RwLock<Option<ExternalDbConfig>>>, repos: Repositories) -> Self {
        Self { config, repos }
    }

    async fn require_config(&self) -> Result<ExternalDbConfig, String> {
        let guard = self.config.read().await;
        let Some(cfg) = guard.as_ref() else {
            return Err("External database chưa được cấu hình. Vui lòng vào Cài đặt -> Datasource để cấu hình kết nối.".into());
        };
        if cfg.host.trim().is_empty()
            || cfg.database.trim().is_empty()
            || cfg.user.trim().is_empty()
        {
            return Err("External database chưa được cấu hình đầy đủ (thiếu Host, Database hoặc User).".into());
        }
        Ok(cfg.clone())
    }

    async fn enrich_with_lookups(&self, value: &mut serde_json::Value) {
        let Some(rows) = value.as_array_mut() else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        let Ok(lookups) = self.repos.lookups.list(None).await else {
            return;
        };
        if lookups.is_empty() {
            return;
        }

        let mut by_cat_code: HashMap<(String, i32), &SystemLookup> = HashMap::new();
        for l in &lookups {
            if l.is_active {
                by_cat_code.insert((l.category.to_lowercase(), l.raw_code), l);
            }
        }

        for row in rows.iter_mut() {
            let Some(obj) = row.as_object_mut() else {
                continue;
            };
            let additions: Vec<(String, serde_json::Value)> = obj
                .iter()
                .filter_map(|(k, v)| {
                    let code = v.as_i64()? as i32;
                    let key_lower = k.to_lowercase();
                    let found = by_cat_code.get(&(key_lower, code)).or_else(|| {
                        if k == "Status" {
                            by_cat_code.get(&("reservation_status".into(), code))
                        } else {
                            None
                        }
                    })?;
                    Some((
                        format!("{k}Label"),
                        serde_json::Value::String(found.display_name.clone()),
                    ))
                })
                .collect();
            for (k, v) in additions {
                obj.entry(k).or_insert(v);
            }
        }
    }
}

#[async_trait]
impl ExternalDbExecutor for LiveExternalDbExecutor {
    async fn execute_read(
        &self,
        tool_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let cfg = self.require_config().await?;
        let strict = tool_id.starts_with("tool_hotel_dbs_");
        let mut res = execute_external_read(&cfg, &params, strict).await?;
        self.enrich_with_lookups(&mut res).await;
        Ok(res)
    }

    async fn execute_write(
        &self,
        tool_id: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let cfg = self.require_config().await?;
        let strict = tool_id.starts_with("tool_hotel_dbs_");
        execute_external_write(&cfg, &params, strict).await
    }

    async fn describe_schema(
        &self,
        _tool_id: &str,
        _params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let cfg = self.require_config().await?;
        let tables = describe_external_schema(&cfg).await?;
        serde_json::to_value(tables).map_err(|e| e.to_string())
    }
}

/// Read-query driver delegating to an [`ExternalDbExecutor`].
pub struct ExternalDbReadDriver {
    id: &'static str,
    executor: Arc<dyn ExternalDbExecutor>,
}

impl ExternalDbReadDriver {
    pub fn new(id: &'static str, executor: Arc<dyn ExternalDbExecutor>) -> Self {
        Self { id, executor }
    }
}

#[async_trait]
impl ToolDriver for ExternalDbReadDriver {
    fn tool_id(&self) -> &'static str {
        self.id
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        self.executor.execute_read(self.id, params).await
    }
}

/// Write-query driver delegating to an [`ExternalDbExecutor`].
pub struct ExternalDbWriteDriver {
    id: &'static str,
    executor: Arc<dyn ExternalDbExecutor>,
}

impl ExternalDbWriteDriver {
    pub fn new(id: &'static str, executor: Arc<dyn ExternalDbExecutor>) -> Self {
        Self { id, executor }
    }
}

#[async_trait]
impl ToolDriver for ExternalDbWriteDriver {
    fn tool_id(&self) -> &'static str {
        self.id
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        self.executor.execute_write(self.id, params).await
    }
}

/// Schema-inspection driver delegating to an [`ExternalDbExecutor`].
pub struct ExternalDbSchemaDriver {
    id: &'static str,
    executor: Arc<dyn ExternalDbExecutor>,
}

impl ExternalDbSchemaDriver {
    pub fn new(id: &'static str, executor: Arc<dyn ExternalDbExecutor>) -> Self {
        Self { id, executor }
    }
}

#[async_trait]
impl ToolDriver for ExternalDbSchemaDriver {
    fn tool_id(&self) -> &'static str {
        self.id
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        self.executor.describe_schema(self.id, params).await
    }
}
