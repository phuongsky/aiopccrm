use std::collections::HashMap;
use std::sync::Arc;

use opc_db::{NewAuditLog, NewDecisionPackage, Repositories};
use opc_integrations::Notifier;
use opc_types::{
    AgentStatus, CompanyEvent, CompanyEventType, PermissionLevel, RiskLevel, ToolExecutionResult,
    ToolExecutionStatus,
};
use tokio::sync::{broadcast, RwLock};
use uuid::Uuid;

pub use crate::drivers::{DriverContext, ToolDriver};

/// Rulebook Permission Matrix:
/// Maps RiskLevel (R0..R4) to the minimum required PermissionLevel (L0..L6).
pub fn required_permission_for_risk(risk: RiskLevel) -> PermissionLevel {
    match risk {
        RiskLevel::R0 => PermissionLevel::L1,
        RiskLevel::R1 => PermissionLevel::L2,
        RiskLevel::R2 => PermissionLevel::L3,
        RiskLevel::R3 => PermissionLevel::L4,
        RiskLevel::R4 => PermissionLevel::L5,
    }
}

pub fn has_sufficient_permission(granted: PermissionLevel, risk: RiskLevel) -> bool {
    granted != PermissionLevel::L0 && granted >= required_permission_for_risk(risk)
}

pub struct ToolGateway {
    repos: Repositories,
    events: broadcast::Sender<CompanyEvent>,
    drivers: RwLock<HashMap<String, Arc<dyn ToolDriver>>>,
    notifier: Notifier,
}

impl ToolGateway {
    pub fn new(
        repos: Repositories,
        events: broadcast::Sender<CompanyEvent>,
        notifier: Notifier,
    ) -> Self {
        Self {
            repos,
            events,
            drivers: RwLock::new(HashMap::new()),
            notifier,
        }
    }

    pub async fn register_default_drivers(&self) {
        let ext: Arc<dyn crate::drivers::ExternalDbExecutor> =
            Arc::new(crate::drivers::UnconfiguredExternalDbExecutor);
        self.register_default_drivers_with_external_db(ext).await;
    }

    pub async fn register_default_drivers_with_external_db(
        &self,
        ext: Arc<dyn crate::drivers::ExternalDbExecutor>,
    ) {
        let mut map = self.drivers.write().await;
        for drv in crate::drivers::build_default_drivers(ext) {
            map.insert(drv.tool_id().to_string(), drv);
        }
    }

    pub async fn register_driver(&self, driver: Arc<dyn ToolDriver>) {
        self.drivers
            .write()
            .await
            .insert(driver.tool_id().to_string(), driver);
    }

    /// Execute a tool through the governance gate:
    /// 1. Verify agent exists, is active, and is within budget cap.
    /// 2. Verify tool exists and agent has sufficient PermissionLevel for tool RiskLevel.
    /// 3. If tool requires approval (or risk >= R3), create DecisionPackage & pause.
    /// 4. Otherwise execute driver & record immutable AuditLogEntry.
    pub async fn execute_tool(
        &self,
        agent_id: &str,
        task_id: Option<&str>,
        tool_id: &str,
        params: serde_json::Value,
        bypass_approval: bool,
    ) -> ToolExecutionResult {
        let agent = match self.repos.agents.find_by_id(agent_id).await {
            Ok(Some(a)) => a,
            _ => {
                return self
                    .record_and_return(
                        Some(agent_id),
                        task_id,
                        Some(tool_id),
                        "BLOCKED_NO_PERMISSION",
                        Some(params),
                        "Agent not found",
                        Some(RiskLevel::R2),
                        ToolExecutionResult {
                            status: ToolExecutionStatus::BlockedNoPermission,
                            data: None,
                            decision_package_id: None,
                            message: Some(format!("Agent '{agent_id}' not found")),
                        },
                    )
                    .await;
            }
        };

        if agent.status == AgentStatus::Suspended || agent.active == Some(false) {
            return self
                .record_and_return(
                    Some(agent_id),
                    task_id,
                    Some(tool_id),
                    "BLOCKED_SUSPENDED",
                    Some(params),
                    "Agent is suspended or inactive",
                    Some(RiskLevel::R2),
                    ToolExecutionResult {
                        status: ToolExecutionStatus::BlockedNoPermission,
                        data: None,
                        decision_package_id: None,
                        message: Some("Agent is suspended or inactive".into()),
                    },
                )
                .await;
        }

        if let Some(cap) = agent.budget_cap_usd {
            if agent.monthly_cost_usd >= cap {
                return self
                    .record_and_return(
                        Some(agent_id),
                        task_id,
                        Some(tool_id),
                        "BLOCKED_BUDGET_CAP",
                        Some(params),
                        "Agent monthly budget cap exceeded",
                        Some(RiskLevel::R2),
                        ToolExecutionResult {
                            status: ToolExecutionStatus::BlockedNoPermission,
                            data: None,
                            decision_package_id: None,
                            message: Some("Agent monthly budget cap exceeded".into()),
                        },
                    )
                    .await;
            }
        }

        let tool = match self.repos.tools.find_by_id(tool_id).await {
            Ok(Some(t)) => t,
            _ => {
                return self
                    .record_and_return(
                        Some(agent_id),
                        task_id,
                        Some(tool_id),
                        "FAILED",
                        Some(params),
                        "Tool not registered",
                        Some(RiskLevel::R1),
                        ToolExecutionResult {
                            status: ToolExecutionStatus::Failed,
                            data: None,
                            decision_package_id: None,
                            message: Some(format!("Tool '{tool_id}' not registered")),
                        },
                    )
                    .await;
            }
        };

        let granted = self
            .repos
            .agents
            .get_permission(agent_id, tool_id)
            .await
            .ok()
            .flatten()
            .unwrap_or(PermissionLevel::L0);

        if !has_sufficient_permission(granted, tool.risk_level) {
            let msg = format!(
                "Agent '{agent_id}' has {:?}, requires {:?} for tool '{tool_id}' ({:?})",
                granted,
                required_permission_for_risk(tool.risk_level),
                tool.risk_level
            );
            return self
                .record_and_return(
                    Some(agent_id),
                    task_id,
                    Some(tool_id),
                    "BLOCKED_NO_PERMISSION",
                    Some(params),
                    &msg.clone(),
                    Some(tool.risk_level),
                    ToolExecutionResult {
                        status: ToolExecutionStatus::BlockedNoPermission,
                        data: None,
                        decision_package_id: None,
                        message: Some(msg),
                    },
                )
                .await;
        }

        if !bypass_approval && (tool.requires_approval || tool.risk_level >= RiskLevel::R3) {
            let pkg_id = format!("dec_{}", Uuid::new_v4());
            let params_json = serde_json::to_string(&params).ok();
            let created = self
                .repos
                .decisions
                .create(NewDecisionPackage {
                    id: pkg_id.clone(),
                    task_id: task_id.map(ToString::to_string),
                    agent_id: Some(agent_id.to_string()),
                    decision_title: format!("Approve {} ({})", tool.name, tool.risk_level.as_str()),
                    reason: format!(
                        "Agent '{}' requested high-risk tool '{}'",
                        agent.name, tool.name
                    ),
                    evidence: params_json.clone(),
                    risk_level: tool.risk_level,
                    ai_recommendation: Some("Review parameters before approving".into()),
                    confidence_score: Some(85.0),
                    options: vec!["Approve".into(), "Reject".into()],
                    tool_id: Some(tool_id.to_string()),
                    params_json,
                })
                .await;

            if let Ok(pkg) = created {
                let _ = self.events.send(CompanyEvent {
                    event_type: CompanyEventType::DecisionRequired,
                    payload: serde_json::to_value(&pkg).unwrap_or_default(),
                });
            }

            return self
                .record_and_return(
                    Some(agent_id),
                    task_id,
                    Some(tool_id),
                    "AWAITING_APPROVAL",
                    Some(params),
                    &format!("Decision package {pkg_id} created"),
                    Some(tool.risk_level),
                    ToolExecutionResult {
                        status: ToolExecutionStatus::AwaitingApproval,
                        data: None,
                        decision_package_id: Some(pkg_id),
                        message: Some("Awaiting Founder approval".into()),
                    },
                )
                .await;
        }

        // Execute registered native driver (no fallback stub)
        let driver_opt = self.drivers.read().await.get(tool_id).cloned();
        let ctx = DriverContext {
            repos: &self.repos,
            notifier: &self.notifier,
        };
        let exec_res = match driver_opt {
            Some(driver) => driver.execute(params.clone(), &ctx).await,
            None => Err(format!("No native driver registered for tool '{tool_id}'")),
        };

        match exec_res {
            Ok(data) => {
                self.record_and_return(
                    Some(agent_id),
                    task_id,
                    Some(tool_id),
                    "SUCCESS",
                    Some(params),
                    "Tool executed successfully",
                    Some(tool.risk_level),
                    ToolExecutionResult {
                        status: ToolExecutionStatus::Success,
                        data: Some(data),
                        decision_package_id: None,
                        message: None,
                    },
                )
                .await
            }
            Err(err) => {
                self.record_and_return(
                    Some(agent_id),
                    task_id,
                    Some(tool_id),
                    "FAILED",
                    Some(params),
                    &err.clone(),
                    Some(tool.risk_level),
                    ToolExecutionResult {
                        status: ToolExecutionStatus::Failed,
                        data: None,
                        decision_package_id: None,
                        message: Some(err),
                    },
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_and_return(
        &self,
        agent_id: Option<&str>,
        task_id: Option<&str>,
        tool_id: Option<&str>,
        action: &str,
        input_payload: Option<serde_json::Value>,
        summary: &str,
        risk_level: Option<RiskLevel>,
        result: ToolExecutionResult,
    ) -> ToolExecutionResult {
        if let Ok(entry) = self
            .repos
            .audits
            .append(NewAuditLog {
                agent_id: agent_id.map(ToString::to_string),
                task_id: task_id.map(ToString::to_string),
                tool_id: tool_id.map(ToString::to_string),
                action: action.to_string(),
                input_payload,
                result_summary: Some(summary.to_string()),
                risk_level,
            })
            .await
        {
            let _ = self.events.send(CompanyEvent {
                event_type: CompanyEventType::AuditLog,
                payload: serde_json::to_value(&entry).unwrap_or_default(),
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opc_db::{connect, seed_defaults};
    use opc_integrations::IntegrationConfig;
    use opc_types::ToolDefinition;

    async fn setup_gateway(cfg: IntegrationConfig) -> (Repositories, ToolGateway) {
        let repos = connect("sqlite", "sqlite::memory:").await.unwrap();
        seed_defaults(&repos).await.unwrap();
        let (tx, _) = broadcast::channel(32);
        let gateway = ToolGateway::new(repos.clone(), tx, Notifier::new(cfg));
        gateway.register_default_drivers().await;
        (repos, gateway)
    }

    #[test]
    fn permission_matrix_enforces_rulebook() {
        assert!(!has_sufficient_permission(PermissionLevel::L0, RiskLevel::R0));
        assert!(has_sufficient_permission(PermissionLevel::L1, RiskLevel::R0));
        assert!(!has_sufficient_permission(PermissionLevel::L1, RiskLevel::R1));
        assert!(has_sufficient_permission(PermissionLevel::L2, RiskLevel::R1));
        assert!(has_sufficient_permission(PermissionLevel::L5, RiskLevel::R4));
    }

    #[tokio::test]
    async fn unregistered_tool_driver_fails_without_stub() {
        let (repos, gateway) = setup_gateway(IntegrationConfig::default()).await;
        repos
            .tools
            .upsert(ToolDefinition {
                id: "custom_no_driver".into(),
                name: "Custom No Driver".into(),
                description: None,
                risk_level: RiskLevel::R0,
                requires_approval: false,
            })
            .await
            .unwrap();
        repos
            .agents
            .set_permission("agent_coo", "custom_no_driver", PermissionLevel::L1)
            .await
            .unwrap();

        let res = gateway
            .execute_tool(
                "agent_coo",
                None,
                "custom_no_driver",
                serde_json::json!({}),
                false,
            )
            .await;

        assert_eq!(res.status, ToolExecutionStatus::Failed);
        assert!(
            res.message
                .as_deref()
                .unwrap_or("")
                .contains("No native driver registered"),
            "unexpected message: {:?}",
            res.message
        );

        let logs = repos.audits.list(Some("agent_coo"), None, 10).await.unwrap();
        assert!(
            logs.iter()
                .any(|log| log.action == "FAILED" && log.tool_id.as_deref() == Some("custom_no_driver")),
            "expected FAILED audit log for custom_no_driver, got: {logs:?}"
        );
    }

    #[tokio::test]
    async fn tool_db_read_and_send_email_execute_real_drivers() {
        let (repos, gateway) = setup_gateway(IntegrationConfig::default()).await;
        repos
            .tools
            .upsert(ToolDefinition {
                id: "tool_db_read".into(),
                name: "System DB Read".into(),
                description: None,
                risk_level: RiskLevel::R1,
                requires_approval: false,
            })
            .await
            .unwrap();
        repos
            .agents
            .set_permission("agent_coo", "tool_db_read", PermissionLevel::L2)
            .await
            .unwrap();

        repos
            .tools
            .upsert(ToolDefinition {
                id: "tool_send_email".into(),
                name: "Send Email".into(),
                description: None,
                risk_level: RiskLevel::R2,
                requires_approval: false,
            })
            .await
            .unwrap();
        repos
            .agents
            .set_permission("agent_coo", "tool_send_email", PermissionLevel::L3)
            .await
            .unwrap();

        let db_res = gateway
            .execute_tool("agent_coo", None, "tool_db_read", serde_json::json!({}), false)
            .await;
        assert_eq!(db_res.status, ToolExecutionStatus::Success);
        let db_data = db_res.data.expect("db_read data");
        assert!(
            db_data["agentCount"].as_u64().unwrap_or(0) >= 1,
            "expected agentCount >= 1, got {db_data}"
        );

        let email_ok = gateway
            .execute_tool(
                "agent_coo",
                None,
                "tool_send_email",
                serde_json::json!({
                    "to": "founder@company.local",
                    "subject": "Status Update",
                    "body": "Everything is running."
                }),
                false,
            )
            .await;
        assert_eq!(email_ok.status, ToolExecutionStatus::Success);
        let email_data = email_ok.data.expect("email data");
        assert_eq!(email_data["mode"], "simulated_success");

        let email_bad = gateway
            .execute_tool(
                "agent_coo",
                None,
                "tool_send_email",
                serde_json::json!({
                    "to": "invalid-email",
                    "subject": "Status Update",
                    "body": "Should fail."
                }),
                false,
            )
            .await;
        assert_eq!(email_bad.status, ToolExecutionStatus::Failed);
    }

    #[tokio::test]
    async fn external_db_returns_unconfigured_error_instead_of_stub() {
        let (repos, gateway) = setup_gateway(IntegrationConfig::default()).await;
        repos
            .agents
            .set_permission("agent_coo", "read_external_db", PermissionLevel::L2)
            .await
            .unwrap();

        let res = gateway
            .execute_tool(
                "agent_coo",
                None,
                "read_external_db",
                serde_json::json!({ "query": "SELECT 1" }),
                false,
            )
            .await;

        assert_eq!(res.status, ToolExecutionStatus::Failed);
        assert!(
            res.message
                .as_deref()
                .unwrap_or("")
                .contains("not configured yet"),
            "unexpected message: {:?}",
            res.message
        );
    }

    #[tokio::test]
    async fn generate_report_writes_file_to_exports_dir() {
        let temp_dir =
            std::env::temp_dir().join(format!("opc_test_exports_{}", Uuid::new_v4()));
        let cfg = IntegrationConfig {
            exports_dir: temp_dir.to_string_lossy().to_string(),
            ..Default::default()
        };
        let (_repos, gateway) = setup_gateway(cfg).await;

        let res = gateway
            .execute_tool(
                "agent_coo",
                None,
                "generate_report",
                serde_json::json!({
                    "filename": "daily_summary.md",
                    "title": "Daily Summary",
                    "content": "# Report\n\nAll good.\n"
                }),
                false,
            )
            .await;

        assert_eq!(res.status, ToolExecutionStatus::Success);
        let data = res.data.expect("generate_report data");
        assert_eq!(data["generated"], true);
        assert_eq!(data["filename"], "daily_summary.md");

        let report_path = temp_dir.join("daily_summary.md");
        assert!(report_path.exists(), "expected report file at {report_path:?}");
        let contents = std::fs::read_to_string(&report_path).unwrap();
        assert_eq!(contents, "# Report\n\nAll good.\n");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn tool_bank_transfer_validates_amount_and_recipient() {
        let (repos, gateway) = setup_gateway(IntegrationConfig::default()).await;
        repos
            .tools
            .upsert(ToolDefinition {
                id: "tool_bank_transfer".into(),
                name: "Bank Transfer".into(),
                description: None,
                risk_level: RiskLevel::R4,
                requires_approval: true,
            })
            .await
            .unwrap();
        repos
            .agents
            .set_permission("agent_coo", "tool_bank_transfer", PermissionLevel::L5)
            .await
            .unwrap();

        for bad_amount in [serde_json::json!(0), serde_json::json!(-500)] {
            let res = gateway
                .execute_tool(
                    "agent_coo",
                    None,
                    "tool_bank_transfer",
                    serde_json::json!({
                        "amount": bad_amount,
                        "recipient": "Vendor A"
                    }),
                    true,
                )
                .await;
            assert_eq!(res.status, ToolExecutionStatus::Failed);
        }

        for bad_params in [
            serde_json::json!({ "amount": 500000 }),
            serde_json::json!({ "amount": 500000, "recipient": "   " }),
        ] {
            let res = gateway
                .execute_tool("agent_coo", None, "tool_bank_transfer", bad_params, true)
                .await;
            assert_eq!(res.status, ToolExecutionStatus::Failed);
        }

        let ok_res = gateway
            .execute_tool(
                "agent_coo",
                None,
                "tool_bank_transfer",
                serde_json::json!({
                    "amount": 500000,
                    "recipient": "Vendor A"
                }),
                true,
            )
            .await;
        assert_eq!(ok_res.status, ToolExecutionStatus::Success);
        let data = ok_res.data.expect("bank transfer data");
        assert_eq!(data["transferred"], true);
        assert_eq!(data["amount"], 500000.0);
        assert_eq!(data["recipient"], "Vendor A");
    }

    #[tokio::test]
    async fn live_external_db_executor_fails_clearly_when_unconfigured() {
        let repos = opc_db::connect("sqlite", "sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");
        opc_db::seed_defaults(&repos).await.expect("seed defaults");
        let (events, _) = broadcast::channel(64);
        let gateway = ToolGateway::new(
            repos.clone(),
            events,
            opc_integrations::Notifier::new(opc_integrations::IntegrationConfig::default()),
        );
        let cfg_lock = Arc::new(tokio::sync::RwLock::new(None));
        let ext = Arc::new(crate::drivers::LiveExternalDbExecutor::new(
            cfg_lock,
            repos.clone(),
        ));
        gateway.register_default_drivers_with_external_db(ext).await;
        repos
            .agents
            .set_permission("agent_coo", "read_external_db", PermissionLevel::L2)
            .await
            .unwrap();

        let res = gateway
            .execute_tool(
                "agent_coo",
                None,
                "read_external_db",
                serde_json::json!({ "table": "tbl_Rooms" }),
                false,
            )
            .await;
        assert_eq!(res.status, ToolExecutionStatus::Failed);
        assert!(res
            .message
            .as_deref()
            .unwrap_or("")
            .contains("chưa được cấu hình"));
    }

    #[tokio::test]
    async fn live_external_db_executor_enforces_hotel_whitelist_before_connecting() {
        let repos = opc_db::connect("sqlite", "sqlite::memory:")
            .await
            .expect("connect in-memory sqlite");
        opc_db::seed_defaults(&repos).await.expect("seed defaults");
        for (id, risk) in [
            ("tool_hotel_dbs_read", RiskLevel::R1),
            ("tool_hotel_dbs_write", RiskLevel::R3),
        ] {
            repos
                .tools
                .upsert(opc_types::ToolDefinition {
                    id: id.into(),
                    name: id.into(),
                    description: None,
                    risk_level: risk,
                    requires_approval: risk >= RiskLevel::R3,
                })
                .await
                .unwrap();
        }
        repos
            .agents
            .set_permission("agent_coo", "tool_hotel_dbs_read", PermissionLevel::L2)
            .await
            .unwrap();
        repos
            .agents
            .set_permission("agent_coo", "tool_hotel_dbs_write", PermissionLevel::L5)
            .await
            .unwrap();

        let (events, _) = broadcast::channel(64);
        let gateway = ToolGateway::new(
            repos.clone(),
            events,
            opc_integrations::Notifier::new(opc_integrations::IntegrationConfig::default()),
        );
        let dummy_cfg = opc_types::ExternalDbConfig {
            engine: opc_types::ExternalDbEngine::Sqlserver,
            host: "192.0.2.1".into(),
            port: 1433,
            database: "hotel_dbs".into(),
            user: "sa".into(),
            password: Some("pw".into()),
            password_masked: None,
            encrypt: false,
            trust_server_certificate: true,
            is_configured: Some(true),
        };
        let cfg_lock = Arc::new(tokio::sync::RwLock::new(Some(dummy_cfg)));
        let ext = Arc::new(crate::drivers::LiveExternalDbExecutor::new(
            cfg_lock,
            repos.clone(),
        ));
        gateway.register_default_drivers_with_external_db(ext).await;

        let bad_table = gateway
            .execute_tool(
                "agent_coo",
                None,
                "tool_hotel_dbs_read",
                serde_json::json!({ "table": "secret_non_whitelisted_table" }),
                false,
            )
            .await;
        assert_eq!(bad_table.status, ToolExecutionStatus::Failed);
        assert!(bad_table
            .message
            .as_deref()
            .unwrap_or("")
            .contains("whitelist"));

        let readonly_write = gateway
            .execute_tool(
                "agent_coo",
                None,
                "tool_hotel_dbs_write",
                serde_json::json!({
                    "table": "tbl_Rooms",
                    "operation": "insert",
                    "data": { "RoomNo": "101" }
                }),
                true,
            )
            .await;
        assert_eq!(readonly_write.status, ToolExecutionStatus::Failed);
        assert!(readonly_write
            .message
            .as_deref()
            .unwrap_or("")
            .contains("không được phép"));
    }
}
