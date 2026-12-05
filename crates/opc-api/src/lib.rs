pub mod config;
pub mod error;
pub mod middleware;
pub mod routes;
pub mod state;
pub mod ws;

use axum::extract::State;
use axum::http::{header, HeaderValue, Method};
use axum::routing::get;
use axum::{Json, Router};
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;

use crate::state::AppState;

fn is_allowed_cors_origin(origin: &str, configured: &str) -> bool {
    if configured
        .split(',')
        .map(str::trim)
        .any(|allowed| !allowed.is_empty() && (allowed == "*" || allowed == origin))
    {
        return true;
    }

    const LOCAL_PREFIXES: &[&str] = &[
        "http://localhost",
        "https://localhost",
        "http://127.0.0.1",
        "https://127.0.0.1",
        "http://[::1]",
        "https://[::1]",
        "tauri://",
        "http://tauri.localhost",
        "https://tauri.localhost",
        "asset://",
        "app://",
    ];
    if LOCAL_PREFIXES.iter().any(|p| origin.starts_with(p)) {
        return true;
    }

    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    if let Some(authority) = rest {
        let host_port = authority.split('/').next().unwrap_or("");
        let host = host_port.split(':').next().unwrap_or("");
        if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
            return ip.is_private() || ip.is_loopback();
        }
    }

    false
}

pub fn build_router(state: AppState) -> Router {
    let cors_origin = state.config.cors_origin.clone();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin: &HeaderValue, _| {
            origin
                .to_str()
                .map(|s| is_allowed_cors_origin(s, &cors_origin))
                .unwrap_or(false)
        }))
        .allow_credentials(true)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::CONTENT_TYPE,
            header::AUTHORIZATION,
            header::ACCEPT,
            header::HeaderName::from_static("x-totp-code"),
        ]);

    let exports_dir = state.config.exports_dir.clone();

    Router::new()
        .route("/health", get(health))
        .route("/ws", get(ws::ws_handler))
        .nest_service("/api/reports/download", ServeDir::new(&exports_dir))
        .nest_service("/exports", ServeDir::new(&exports_dir))
        .nest("/api/auth", routes::auth::router())
        .nest("/api/zalo", routes::auth::router())
        .nest("/api/commands", routes::core_ops::commands_router())
        .nest("/api/decisions", routes::core_ops::decisions_router())
        .nest("/api/agents", routes::core_ops::agents_router())
        .nest("/api/departments", routes::core_ops::departments_router())
        .nest("/api/tasks", routes::core_ops::tasks_router())
        .nest("/api/tools", routes::governance_ops::tools_router())
        .nest("/api/audit-logs", routes::governance_ops::audit_logs_router())
        .nest("/api/knowledge", routes::governance_ops::knowledge_router())
        .nest("/api/onboarding", routes::governance_ops::onboarding_router())
        .nest("/api/settings", routes::admin_ops::settings_router())
        .nest("/api/notifications", routes::admin_ops::notifications_router())
        .fallback(routes::strangler_fallback)
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "dbProvider": state.config.db_provider,
        "engine": "rust"
    }))
}
