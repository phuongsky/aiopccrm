use std::env;
use std::path::PathBuf;

use opc_integrations::external_db::load_external_db_config_from_env;
use opc_integrations::IntegrationConfig;
use opc_llm::LlmConfig;
use opc_types::ExternalDbConfig;

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub port: u16,
    pub jwt_secret: String,
    pub cors_origin: String,
    pub db_provider: String,
    pub database_url: String,
    pub founder_email: String,
    pub founder_password: String,
    pub agent_worker_poll_ms: u64,
    pub blocked_task_alert_minutes: i64,
    pub sla_task_running_minutes: i64,
    pub sla_decision_pending_minutes: i64,
    pub exports_dir: String,
    pub node_fallback_url: Option<String>,
    pub external_db: Option<ExternalDbConfig>,
    pub datasource_env_path: Option<PathBuf>,
    pub google_client_id: Option<String>,
    pub google_login_enabled: bool,
    pub zalo_login_enabled: bool,
    pub llm: LlmConfig,
    pub integrations: IntegrationConfig,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, String> {
        let port = env::var("PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(8000);

        let jwt_secret = env::var("JWT_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "dev-jwt-secret-change-in-production".to_string());

        let cors_origin = env::var("CORS_ORIGIN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "http://localhost:3000".to_string());

        let db_provider = env::var("DB_PROVIDER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "sqlite".to_string());

        let database_url = env::var("DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if db_provider.eq_ignore_ascii_case("sqlite") {
                    "file:./data/company_os.db".to_string()
                } else {
                    "postgresql://founder:supersecretpassword@localhost:5432/company_os".to_string()
                }
            });

        let founder_email = env::var("FOUNDER_EMAIL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "phuongtv2c11@gmail.com".to_string());

        let founder_password = env::var("FOUNDER_PASSWORD")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "MatKhauManh123!".to_string());

        let agent_worker_poll_ms = env::var("AGENT_WORKER_POLL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(5000);

        let blocked_task_alert_minutes = env::var("BLOCKED_TASK_ALERT_MINUTES")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(30);

        let sla_task_running_minutes = env::var("SLA_TASK_RUNNING_MINUTES")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(15);

        let sla_decision_pending_minutes = env::var("SLA_DECISION_PENDING_MINUTES")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(60);

        let exports_dir = env::var("EXPORTS_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "./exports".to_string());

        let node_fallback_url = env::var("NODE_FALLBACK_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());

        let llm = LlmConfig {
            forced_provider: opt_env("LLM_PROVIDER"),
            gemini_api_key: opt_env("GEMINI_API_KEY"),
            openai_api_key: opt_env("OPENAI_API_KEY"),
            anthropic_api_key: opt_env("ANTHROPIC_API_KEY"),
            custom_llm_url: opt_env("CUSTOM_LLM_URL"),
            custom_llm_api_key: opt_env("CUSTOM_LLM_API_KEY"),
            custom_llm_model: opt_env("CUSTOM_LLM_MODEL"),
            orchestrator_model: opt_env("ORCHESTRATOR_MODEL"),
            temperature: env::var("LLM_TEMPERATURE")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.2),
            max_retries: env::var("LLM_MAX_RETRIES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1),
            retry_base_ms: env::var("LLM_RETRY_BASE_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1000),
            retry_max_ms: env::var("LLM_RETRY_MAX_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(8000),
            input_cost_per_mtok: env::var("MODEL_INPUT_COST_PER_MTOK")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(3.0),
            output_cost_per_mtok: env::var("MODEL_OUTPUT_COST_PER_MTOK")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(15.0),
        };

        let external_db = load_external_db_config_from_env();
        let datasource_env_path = Some(PathBuf::from(".env"));
        let google_client_id = opt_env("GOOGLE_CLIENT_ID");
        let google_login_enabled = env::var("GOOGLE_LOGIN_ENABLED")
            .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
            .unwrap_or_else(|_| google_client_id.is_some());
        let zalo_login_enabled = env::var("ZALO_LOGIN_ENABLED")
            .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
            .unwrap_or(false);

        let integrations = IntegrationConfig {
            telegram_bot_token: opt_env("TELEGRAM_BOT_TOKEN"),
            telegram_chat_id: opt_env("TELEGRAM_CHAT_ID"),
            zalo_bot_token: opt_env("ZALO_BOT_TOKEN"),
            zalo_bot_chat_id: opt_env("ZALO_CHAT_ID"),
            zalo_sidecar_url: opt_env("ZALO_SIDECAR_URL"),
            exports_dir: exports_dir.clone(),
            sendgrid_api_key: opt_env("SENDGRID_API_KEY"),
            smtp_from: opt_env("SMTP_FROM").or_else(|| opt_env("SMTP_USER")),
            founder_notify_email: opt_env("FOUNDER_NOTIFY_EMAIL"),
        };

        Ok(Self {
            port,
            jwt_secret,
            cors_origin,
            db_provider,
            database_url,
            founder_email,
            founder_password,
            agent_worker_poll_ms,
            blocked_task_alert_minutes,
            sla_task_running_minutes,
            sla_decision_pending_minutes,
            exports_dir,
            node_fallback_url,
            external_db,
            datasource_env_path,
            google_client_id,
            google_login_enabled,
            zalo_login_enabled,
            llm,
            integrations,
        })
    }
}

fn opt_env(key: &str) -> Option<String> {
    env::var(key).ok().filter(|s| !s.trim().is_empty())
}
