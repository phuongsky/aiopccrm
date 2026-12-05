use std::collections::VecDeque;
use std::sync::Arc;

use opc_core::{default_rbac_matrix, LiveExternalDbExecutor, ToolGateway};
use opc_db::Repositories;
use opc_integrations::Notifier;
use opc_llm::LlmConfig;
use opc_types::{CompanyEvent, ExternalDbConfig, NotificationPreferences, SystemLogEntry};
use reqwest::Client;
use tokio::sync::{broadcast, RwLock};

use crate::config::AppConfig;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZaloSessionRecord {
    pub session_id: String,
    pub connected: bool,
    pub authenticated: bool,
    pub founder_id: Option<String>,
    pub founder_email: Option<String>,
    pub zalo_user_id: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub updated_at: String,
}

#[derive(Clone)]
pub struct AppState {
    pub config: AppConfig,
    pub repos: Repositories,
    pub events: broadcast::Sender<CompanyEvent>,
    pub gateway: Arc<ToolGateway>,
    pub llm_cfg: Arc<RwLock<LlmConfig>>,
    pub notifier: Notifier,
    pub notification_prefs: Arc<RwLock<NotificationPreferences>>,
    pub rbac_matrix: Arc<RwLock<serde_json::Value>>,
    pub external_db: Arc<RwLock<Option<ExternalDbConfig>>>,
    pub auth_channels: Arc<RwLock<serde_json::Value>>,
    pub zalo_session: Arc<RwLock<Option<ZaloSessionRecord>>>,
    pub cockpit_nav: Arc<RwLock<serde_json::Value>>,
    pub system_logs: Arc<RwLock<VecDeque<SystemLogEntry>>>,
    pub http_client: Client,
}

impl AppState {
    pub async fn new(config: AppConfig, repos: Repositories) -> Self {
        let (events, _) = broadcast::channel(512);
        let notifier = Notifier::new(config.integrations.clone());
        let external_db = Arc::new(RwLock::new(config.external_db.clone()));
        let gateway = Arc::new(ToolGateway::new(
            repos.clone(),
            events.clone(),
            notifier.clone(),
        ));
        let ext_executor = Arc::new(LiveExternalDbExecutor::new(
            external_db.clone(),
            repos.clone(),
        ));
        gateway
            .register_default_drivers_with_external_db(ext_executor)
            .await;

        let google_client_id = config.google_client_id.clone().unwrap_or_default();
        let google_login_enabled = config.google_login_enabled;
        let zalo_login_enabled = config.zalo_login_enabled;

        // Sync LLM config from DB if present
        let mut llm_cfg = config.llm.clone();
        if let Ok(raw) = repos.settings.get_llm_raw().await {
            if raw.llm_provider.is_some() {
                llm_cfg.forced_provider = raw.llm_provider;
            }
            if raw.gemini_api_key.is_some() {
                llm_cfg.gemini_api_key = raw.gemini_api_key;
            }
            if raw.openai_api_key.is_some() {
                llm_cfg.openai_api_key = raw.openai_api_key;
            }
            if raw.anthropic_api_key.is_some() {
                llm_cfg.anthropic_api_key = raw.anthropic_api_key;
            }
            if raw.custom_llm_url.is_some() {
                llm_cfg.custom_llm_url = raw.custom_llm_url;
            }
            if raw.custom_llm_api_key.is_some() {
                llm_cfg.custom_llm_api_key = raw.custom_llm_api_key;
            }
            if raw.orchestrator_model.is_some() {
                llm_cfg.orchestrator_model = raw.orchestrator_model;
            }
            if let Some(temp) = raw.temperature {
                llm_cfg.temperature = temp;
            }
        }

        Self {
            config,
            repos,
            events,
            gateway,
            llm_cfg: Arc::new(RwLock::new(llm_cfg)),
            notifier,
            notification_prefs: Arc::new(RwLock::new(NotificationPreferences::default())),
            rbac_matrix: Arc::new(RwLock::new(default_rbac_matrix())),
            external_db,
            auth_channels: Arc::new(RwLock::new(serde_json::json!({
                "password": true,
                "google": google_login_enabled,
                "zaloQr": zalo_login_enabled,
                "googleClientId": google_client_id
            }))),
            zalo_session: Arc::new(RwLock::new(None)),
            cockpit_nav: Arc::new(RwLock::new(serde_json::json!({
                "items": ["cockpit", "agents", "decisions", "knowledge", "audit", "settings"]
            }))),
            system_logs: Arc::new(RwLock::new(VecDeque::with_capacity(500))),
            http_client: Client::new(),
        }
    }
}
