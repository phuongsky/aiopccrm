use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use opc_core::{default_rbac_matrix, hash_password};
use opc_db::CompanySettingsPatch;
use opc_integrations::external_db::{
    persist_external_db_config_to_env, sanitize_external_db_config,
};
use opc_integrations::test_external_db_connection;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use opc_llm::{fetch_custom_llm_models, resolve_provider, sanitize_provider_error};
use opc_types::{ExternalDbConfig, NotificationPreferences, SystemLookup};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};
use crate::middleware::AuthedUser;
use crate::state::AppState;

// ---- /api/settings -------------------------------------------------------

pub fn settings_router() -> Router<AppState> {
    Router::new()
        .route("/", get(get_settings).put(update_settings))
        .route("/llm", get(get_llm_settings).put(update_llm_settings))
        .route("/llm/reset", post(reset_llm_settings))
        .route("/custom-llm-models", post(custom_llm_models))
        .route("/test-llm", post(test_llm))
        .route("/reset-company-cost", post(reset_company_cost))
        .route("/lookups", get(list_lookups).post(create_lookup))
        .route("/lookups/{id}", put(update_lookup).delete(delete_lookup))
        .route("/lookups/reset-defaults", post(reset_lookups))
        .route("/logs", get(get_logs).delete(clear_logs))
        .route("/rbac", get(get_rbac).put(update_rbac))
        .route("/rbac/reset-defaults", post(reset_rbac))
        .route("/datasource", get(get_datasource).put(update_datasource))
        .route("/datasource/test", post(test_datasource))
        .route("/auth-channels", get(get_auth_channels).put(update_auth_channels))
        .route("/cockpit-nav", get(get_cockpit_nav).put(update_cockpit_nav))
        .route("/accounts", get(list_accounts).post(create_account))
        .route("/accounts/{id}", put(update_account).delete(delete_account))
        .route("/accounts/{id}/password", put(update_account_password))
}

async fn get_settings(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let settings = state.repos.settings.get().await?;
    Ok(Json(serde_json::json!({
        "monthlyBudgetCapUsd": settings.monthly_budget_cap_usd
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSettingsReq {
    monthly_budget_cap_usd: Option<f64>,
}

async fn update_settings(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<UpdateSettingsReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .settings
        .update(CompanySettingsPatch {
            monthly_budget_cap_usd: Some(body.monthly_budget_cap_usd),
            ..Default::default()
        })
        .await?;
    Ok(Json(serde_json::json!({ "settings": updated })))
}

async fn get_llm_settings(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let cfg = state.llm_cfg.read().await.clone();
    Ok(Json(serde_json::json!({
        "llmProvider": cfg.forced_provider,
        "orchestratorModel": cfg.orchestrator_model,
        "customLlmUrl": cfg.custom_llm_url,
        "temperature": cfg.temperature,
        "hasGeminiKey": cfg.gemini_api_key.as_deref().is_some_and(|s| !s.is_empty()),
        "hasOpenaiKey": cfg.openai_api_key.as_deref().is_some_and(|s| !s.is_empty()),
        "hasAnthropicKey": cfg.anthropic_api_key.as_deref().is_some_and(|s| !s.is_empty()),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateLlmReq {
    llm_provider: Option<String>,
    gemini_api_key: Option<String>,
    openai_api_key: Option<String>,
    anthropic_api_key: Option<String>,
    custom_llm_url: Option<String>,
    custom_llm_api_key: Option<String>,
    orchestrator_model: Option<String>,
    temperature: Option<f64>,
}

async fn update_llm_settings(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<UpdateLlmReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let patch = CompanySettingsPatch {
        llm_provider: body.llm_provider.clone().map(Some),
        gemini_api_key: body.gemini_api_key.clone().map(Some),
        openai_api_key: body.openai_api_key.clone().map(Some),
        anthropic_api_key: body.anthropic_api_key.clone().map(Some),
        custom_llm_url: body.custom_llm_url.clone().map(Some),
        custom_llm_api_key: body.custom_llm_api_key.clone().map(Some),
        orchestrator_model: body.orchestrator_model.clone().map(Some),
        temperature: body.temperature.map(Some),
        ..Default::default()
    };
    let updated = state.repos.settings.update(patch).await?;

    let mut cfg = state.llm_cfg.write().await;
    if let Some(p) = body.llm_provider {
        cfg.forced_provider = Some(p);
    }
    if let Some(k) = body.gemini_api_key {
        cfg.gemini_api_key = Some(k);
    }
    if let Some(k) = body.openai_api_key {
        cfg.openai_api_key = Some(k);
    }
    if let Some(k) = body.anthropic_api_key {
        cfg.anthropic_api_key = Some(k);
    }
    if let Some(u) = body.custom_llm_url {
        cfg.custom_llm_url = Some(u);
    }
    if let Some(k) = body.custom_llm_api_key {
        cfg.custom_llm_api_key = Some(k);
    }
    if let Some(m) = body.orchestrator_model {
        cfg.orchestrator_model = Some(m);
    }
    if let Some(t) = body.temperature {
        cfg.temperature = t;
    }

    Ok(Json(serde_json::json!({ "settings": updated })))
}

async fn reset_llm_settings(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let mut cfg = state.llm_cfg.write().await;
    *cfg = state.config.llm.clone();
    Ok(Json(serde_json::json!({ "reset": true })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CustomModelsReq {
    custom_llm_url: Option<String>,
    custom_llm_api_key: Option<String>,
}

async fn custom_llm_models(
    State(state): State<AppState>,
    _user: AuthedUser,
    body: Option<Json<CustomModelsReq>>,
) -> Json<serde_json::Value> {
    let cfg = state.llm_cfg.read().await.clone();
    let req = body.map(|b| b.0).unwrap_or_default();
    let base_url = req
        .custom_llm_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(cfg.custom_llm_url)
        .unwrap_or_else(|| "http://localhost:11434/v1".to_string());
    let api_key = req
        .custom_llm_api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains("••••"))
        .map(str::to_string)
        .or(cfg.custom_llm_api_key);

    let models = fetch_custom_llm_models(&base_url, api_key.as_deref()).await;
    Json(serde_json::json!({ "baseUrl": base_url, "models": models }))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct TestLlmReq {
    provider: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    custom_llm_url: Option<String>,
    custom_llm_api_key: Option<String>,
    temperature: Option<f64>,
}

async fn test_llm(
    State(state): State<AppState>,
    _user: AuthedUser,
    body: Option<Json<TestLlmReq>>,
) -> impl IntoResponse {
    let start = std::time::Instant::now();
    let mut cfg = state.llm_cfg.read().await.clone();
    let req = body.map(|b| b.0).unwrap_or_default();

    if let Some(p) = req.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cfg.forced_provider = if p.eq_ignore_ascii_case("auto") {
            None
        } else {
            Some(p.to_string())
        };
    }
    if let Some(m) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cfg.orchestrator_model = Some(m.to_string());
        if cfg.forced_provider.as_deref().map(|p| p.eq_ignore_ascii_case("custom")).unwrap_or(false) {
            cfg.custom_llm_model = Some(m.to_string());
        }
    }
    if let Some(k) = req.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty() && !s.contains("••••")) {
        match cfg.forced_provider.as_deref().map(|s| s.to_lowercase()).as_deref() {
            Some("gemini") => cfg.gemini_api_key = Some(k.to_string()),
            Some("openai") => cfg.openai_api_key = Some(k.to_string()),
            Some("anthropic") => cfg.anthropic_api_key = Some(k.to_string()),
            _ => {}
        }
    }
    if let Some(u) = req.custom_llm_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        cfg.custom_llm_url = Some(u.to_string());
    }
    if let Some(k) = req.custom_llm_api_key.as_deref().map(str::trim).filter(|s| !s.is_empty() && !s.contains("••••")) {
        cfg.custom_llm_api_key = Some(k.to_string());
    }
    if let Some(t) = req.temperature {
        cfg.temperature = t;
    }

    // Nếu đang dùng Custom / Local AI mà chưa chỉ định model (hoặc "auto"), tự dò từ /v1/models
    let is_custom = cfg
        .forced_provider
        .as_deref()
        .map(|p| p.eq_ignore_ascii_case("custom"))
        .unwrap_or(false);
    let model_unspecified = req
        .model
        .as_deref()
        .map(str::trim)
        .map(|s| s.is_empty() || s.eq_ignore_ascii_case("auto"))
        .unwrap_or(true);
    if is_custom && model_unspecified {
        if let Some(url) = cfg.custom_llm_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let discovered = fetch_custom_llm_models(url, cfg.custom_llm_api_key.as_deref()).await;
            if let Some(first) = discovered.into_iter().next() {
                cfg.orchestrator_model = Some(first.clone());
                cfg.custom_llm_model = Some(first);
            }
        }
    }

    let provider = match resolve_provider(&cfg) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "success": false,
                    "latencyMs": start.elapsed().as_millis() as u64,
                    "error": e.to_string()
                })),
            );
        }
    };

    let provider_name = provider.name();
    let requested_model = provider.default_model().to_string();

    match provider
        .complete("You are a health check.", "Reply with OK.", None, 0.0)
        .await
    {
        Ok(resp) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "success": true,
                "latencyMs": start.elapsed().as_millis() as u64,
                "provider": provider_name,
                "modelUsed": resp.model,
                "reply": resp.text,
                "tokensUsed": resp.input_tokens + resp.output_tokens
            })),
        ),
        Err(e) => {
            let raw_err = e.to_string();
            let clean_err = sanitize_provider_error(&raw_err);
            let mut available_models = Vec::new();
            let lower = raw_err.to_lowercase();
            if provider_name == "custom"
                && (lower.contains("404") || lower.contains("not found") || lower.contains("does not exist"))
            {
                if let Some(url) = cfg.custom_llm_url.as_deref() {
                    available_models = fetch_custom_llm_models(url, cfg.custom_llm_api_key.as_deref()).await;
                }
            }
            let hint = if !available_models.is_empty() {
                format!("\n\nModel khả dụng trên server: {}", available_models.join(", "))
            } else {
                String::new()
            };
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "success": false,
                    "latencyMs": start.elapsed().as_millis() as u64,
                    "provider": provider_name,
                    "modelUsed": requested_model,
                    "error": format!("{clean_err}{hint}"),
                    "availableModels": available_models
                })),
            )
        }
    }
}

async fn reset_company_cost(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let affected = state.repos.agents.reset_all_costs().await?;
    Ok(Json(serde_json::json!({ "resetAgents": affected })))
}

async fn list_lookups(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let items = state.repos.lookups.list(None).await?;
    Ok(Json(serde_json::json!({ "items": items, "toolDescription": "" })))
}

async fn create_lookup(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(mut body): Json<SystemLookup>,
) -> ApiResult<Json<serde_json::Value>> {
    if body.id.is_empty() {
        body.id = Uuid::new_v4().to_string();
    }
    let saved = state.repos.lookups.upsert(body).await?;
    Ok(Json(serde_json::json!({ "lookup": saved })))
}

async fn update_lookup(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(mut body): Json<SystemLookup>,
) -> ApiResult<Json<serde_json::Value>> {
    body.id = id;
    let saved = state.repos.lookups.upsert(body).await?;
    Ok(Json(serde_json::json!({ "lookup": saved })))
}

async fn delete_lookup(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    state.repos.lookups.delete(&id).await?;
    Ok(Json(serde_json::json!({ "deleted": true })))
}

async fn reset_lookups(_user: AuthedUser) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "reset": true }))
}

async fn get_logs(State(state): State<AppState>, _user: AuthedUser) -> Json<serde_json::Value> {
    let logs = state.system_logs.read().await;
    let vec: Vec<_> = logs.iter().cloned().collect();
    Json(serde_json::json!({ "logs": vec }))
}

async fn clear_logs(State(state): State<AppState>, _user: AuthedUser) -> Json<serde_json::Value> {
    state.system_logs.write().await.clear();
    Json(serde_json::json!({ "cleared": true }))
}

async fn get_rbac(State(state): State<AppState>, _user: AuthedUser) -> Json<serde_json::Value> {
    let matrix = state.rbac_matrix.read().await.clone();
    Json(matrix)
}

async fn update_rbac(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    *state.rbac_matrix.write().await = body.clone();
    Json(body)
}

async fn reset_rbac(State(state): State<AppState>, _user: AuthedUser) -> Json<serde_json::Value> {
    let m = default_rbac_matrix();
    *state.rbac_matrix.write().await = m.clone();
    Json(m)
}

async fn get_datasource(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> Json<serde_json::Value> {
    let ds = state.external_db.read().await.clone();
    match ds {
        Some(cfg) => Json(serde_json::to_value(sanitize_external_db_config(&cfg)).unwrap_or_default()),
        None => Json(serde_json::json!({
            "engine": "sqlserver",
            "host": "",
            "port": 1433,
            "database": "",
            "user": "",
            "passwordMasked": "",
            "encrypt": false,
            "trustServerCertificate": true,
            "isConfigured": false
        })),
    }
}

async fn update_datasource(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(mut body): Json<ExternalDbConfig>,
) -> Json<serde_json::Value> {
    let prev_pw = state
        .external_db
        .read()
        .await
        .as_ref()
        .and_then(|c| c.password.clone());
    let incoming_pw = body.password.as_deref().map(str::trim).unwrap_or("");
    if incoming_pw.is_empty() || incoming_pw == "••••••••" {
        body.password = prev_pw;
    }
    body.is_configured = Some(
        !body.host.trim().is_empty()
            && !body.database.trim().is_empty()
            && !body.user.trim().is_empty(),
    );
    *state.external_db.write().await = Some(body.clone());

    if let Some(env_path) = &state.config.datasource_env_path {
        if let Err(err) = persist_external_db_config_to_env(env_path, &body) {
            tracing::warn!(error = %err, "Failed to persist datasource config to .env");
        }
    }

    let sanitized = sanitize_external_db_config(&body);

    Json(serde_json::json!({
        "status": "OK",
        "message": "Đã lưu cấu hình External Database thành công!",
        "config": sanitized
    }))
}

async fn test_datasource(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(mut body): Json<ExternalDbConfig>,
) -> Json<serde_json::Value> {
    let incoming_pw = body.password.as_deref().map(str::trim).unwrap_or("");
    if incoming_pw.is_empty() || incoming_pw == "••••••••" {
        body.password = state
            .external_db
            .read()
            .await
            .as_ref()
            .and_then(|c| c.password.clone());
    }
    let res = test_external_db_connection(&body).await;
    Json(serde_json::to_value(res).unwrap_or_default())
}

async fn get_auth_channels(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> Json<serde_json::Value> {
    Json(state.auth_channels.read().await.clone())
}

async fn update_auth_channels(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    let mut current = state.auth_channels.read().await.clone();
    let password = body["password"]
        .as_bool()
        .or_else(|| current["password"].as_bool())
        .unwrap_or(true);
    let google = body["google"]
        .as_bool()
        .or_else(|| body["googleLoginEnabled"].as_bool())
        .or_else(|| current["google"].as_bool())
        .unwrap_or(false);
    let zalo_qr = body["zaloQr"]
        .as_bool()
        .or_else(|| body["zaloLoginEnabled"].as_bool())
        .or_else(|| current["zaloQr"].as_bool())
        .unwrap_or(false);
    let google_client_id = body["googleClientId"]
        .as_str()
        .map(str::trim)
        .map(ToString::to_string)
        .unwrap_or_else(|| current["googleClientId"].as_str().unwrap_or("").to_string());

    current = serde_json::json!({
        "password": password,
        "google": google,
        "zaloQr": zalo_qr,
        "googleClientId": google_client_id
    });
    *state.auth_channels.write().await = current.clone();
    Json(serde_json::json!({
        "status": "OK",
        "password": password,
        "google": google,
        "zaloQr": zalo_qr,
        "googleLoginEnabled": google,
        "zaloLoginEnabled": zalo_qr,
        "googleClientId": current["googleClientId"],
        "config": current
    }))
}

async fn get_cockpit_nav(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> Json<serde_json::Value> {
    Json(state.cockpit_nav.read().await.clone())
}

async fn update_cockpit_nav(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<serde_json::Value>,
) -> Json<serde_json::Value> {
    *state.cockpit_nav.write().await = body.clone();
    Json(body)
}

async fn list_accounts(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let users = state.repos.founders.list_all().await?;
    let safe: Vec<_> = users
        .into_iter()
        .map(|u| {
            serde_json::json!({
                "id": u.id,
                "email": u.email,
                "role": u.role,
                "totpEnabled": u.totp_enabled,
                "isPrimaryFounder": u.id == "founder_1",
                "createdAt": u.created_at
            })
        })
        .collect();
    Ok(Json(serde_json::to_value(safe).unwrap_or_default()))
}

#[derive(Deserialize)]
struct CreateAccountReq {
    email: String,
    password: String,
    role: Option<String>,
}

async fn create_account(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<CreateAccountReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let hash = hash_password(&body.password).map_err(|e| ApiError::Internal(e.to_string()))?;
    let id = format!("user_{}", &Uuid::new_v4().to_string()[..8]);
    let role = body.role.unwrap_or_else(|| "operator".into());
    let created = state
        .repos
        .founders
        .create(&id, &body.email, &hash, &role)
        .await?;
    Ok(Json(serde_json::json!({
        "account": {
            "id": created.id,
            "email": created.email,
            "role": created.role,
            "totpEnabled": created.totp_enabled
        }
    })))
}

#[derive(Deserialize)]
struct UpdateAccountReq {
    role: String,
}

async fn update_account(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateAccountReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state.repos.founders.update_role(&id, &body.role).await?;
    Ok(Json(serde_json::json!({
        "account": { "id": updated.id, "email": updated.email, "role": updated.role }
    })))
}

#[derive(Deserialize)]
struct UpdatePasswordReq {
    password: String,
}

async fn update_account_password(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<UpdatePasswordReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let hash = hash_password(&body.password).map_err(|e| ApiError::Internal(e.to_string()))?;
    state.repos.founders.update_password(&id, &hash).await?;
    Ok(Json(serde_json::json!({ "updated": true })))
}

async fn delete_account(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    state.repos.founders.delete(&id).await?;
    Ok(Json(serde_json::json!({ "deleted": true })))
}

// ---- /api/notifications --------------------------------------------------

pub fn notifications_router() -> Router<AppState> {
    Router::new()
        .route("/status", get(notif_status))
        .route("/preferences", get(get_prefs).put(put_prefs))
        .route("/reset", post(reset_prefs))
        .route("/farewell", post(send_farewell))
        .route("/test", post(test_notif))
}

async fn notif_status(State(state): State<AppState>, _user: AuthedUser) -> Json<serde_json::Value> {
    let email_configured = state.config.integrations.sendgrid_api_key.is_some()
        || state.config.integrations.founder_notify_email.is_some();
    Json(serde_json::json!({
        "telegramConfigured": state.config.integrations.telegram_bot_token.is_some(),
        "zaloBotConfigured": state.config.integrations.zalo_bot_token.is_some(),
        "zaloSidecarConfigured": state.config.integrations.zalo_sidecar_url.is_some(),
        "emailConfigured": email_configured
    }))
}

async fn get_prefs(State(state): State<AppState>, _user: AuthedUser) -> Json<NotificationPreferences> {
    Json(state.notification_prefs.read().await.clone())
}

async fn put_prefs(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<NotificationPreferences>,
) -> Json<NotificationPreferences> {
    *state.notification_prefs.write().await = body.clone();
    Json(body)
}

async fn reset_prefs(State(state): State<AppState>, _user: AuthedUser) -> Json<NotificationPreferences> {
    let def = NotificationPreferences::default();
    *state.notification_prefs.write().await = def.clone();
    Json(def)
}

async fn send_farewell(_user: AuthedUser) -> Json<serde_json::Value> {
    Json(serde_json::json!({ "sent": true }))
}

#[derive(Deserialize)]
struct TestNotifReq {
    message: Option<String>,
}

async fn test_notif(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<TestNotifReq>,
) -> Json<serde_json::Value> {
    let prefs = state.notification_prefs.read().await.clone();
    let msg = body.message.unwrap_or_else(|| "AI-OPC test notification".into());
    let results = state.notifier.dispatch(&prefs, &msg).await;
    Json(serde_json::json!({ "results": results }))
}
