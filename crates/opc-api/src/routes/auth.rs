use std::time::Duration;

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::Utc;
use opc_core::{
    generate_totp_secret, sign_jwt, verify_jwt, verify_password, verify_totp_code,
};
use opc_db::NewAuditLog;
use opc_types::{AuthUser, RbacRoleId, RiskLevel};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};
use crate::middleware::AuthedUser;
use crate::state::{AppState, ZaloSessionRecord};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/config", get(get_auth_config))
        .route("/login", post(login))
        .route("/google", post(google_login))
        .route("/logout", get(logout).post(logout))
        .route("/zalo/logout", get(logout).post(logout))
        .route("/verify-2fa", post(verify_2fa))
        .route("/setup-2fa", post(setup_2fa))
        .route("/enable-2fa", post(enable_2fa))
        .route("/me", get(me))
        .route("/zalo/status", get(zalo_status))
        .route("/status", get(zalo_status))
        .route("/zalo/check-session", get(zalo_check_session))
        .route("/check-session", get(zalo_check_session))
        .route("/zalo/webhook", get(zalo_webhook_get).post(zalo_webhook_post))
        .route("/webhook", get(zalo_webhook_get).post(zalo_webhook_post))
        .route("/zalo/manual-login", post(zalo_manual_login))
        .route("/manual-login", post(zalo_manual_login))
}

async fn get_auth_config(State(state): State<AppState>) -> Json<serde_json::Value> {
    let channels = state.auth_channels.read().await.clone();
    let google_enabled = channels["google"]
        .as_bool()
        .unwrap_or(state.config.google_login_enabled);
    let zalo_enabled = channels["zaloQr"]
        .as_bool()
        .unwrap_or(state.config.zalo_login_enabled);
    let google_client_id = channels["googleClientId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| state.config.google_client_id.clone())
        .unwrap_or_default();
    let google_configured = !google_client_id.is_empty();

    Json(serde_json::json!({
        "googleLoginEnabled": google_enabled,
        "googleClientId": google_client_id,
        "googleConfigured": google_configured,
        "zaloLoginEnabled": zalo_enabled,
        "channels": channels
    }))
}

#[derive(Deserialize)]
struct LoginRequest {
    email: String,
    password: String,
}

async fn login(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(body): Json<LoginRequest>,
) -> ApiResult<(CookieJar, Json<serde_json::Value>)> {
    let user = state
        .repos
        .founders
        .find_by_email(&body.email)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("Invalid email or password".into()))?;

    if !verify_password(&body.password, &user.password_hash) {
        return Err(ApiError::Unauthorized("Invalid email or password".into()));
    }

    let auth_user = AuthUser {
        id: user.id.clone(),
        email: user.email.clone(),
        role: RbacRoleId::from_str_lossy(&user.role),
        totp_enabled: user.totp_enabled,
    };

    if user.totp_enabled {
        let temp_token = sign_jwt(&auth_user, &state.config.jwt_secret, true, 1)
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        return Ok((
            jar,
            Json(serde_json::json!({
                "status": "2FA_REQUIRED",
                "pendingToken": temp_token,
                "requires2fa": true,
                "tempToken": temp_token,
                "user": auth_user
            })),
        ));
    }

    let token = sign_jwt(&auth_user, &state.config.jwt_secret, false, 24)
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let cookie = Cookie::build(("ai_opc_token", token.clone()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .build();

    Ok((
        jar.add(cookie),
        Json(serde_json::json!({
            "status": "OK",
            "totpEnabled": user.totp_enabled,
            "requires2fa": false,
            "token": token,
            "user": auth_user
        })),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Verify2faRequest {
    pending_token: Option<String>,
    temp_token: Option<String>,
    code: String,
}

async fn verify_2fa(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(body): Json<Verify2faRequest>,
) -> ApiResult<(CookieJar, Json<serde_json::Value>)> {
    let raw_token = body
        .pending_token
        .or(body.temp_token)
        .ok_or_else(|| ApiError::BadRequest("Missing pendingToken".into()))?;
    let claims = verify_jwt(&raw_token, &state.config.jwt_secret)
        .map_err(|_| ApiError::Unauthorized("Invalid temporary token".into()))?;
    let user = state
        .repos
        .founders
        .find_by_id(&claims.sub)
        .await?
        .ok_or_else(|| ApiError::Unauthorized("User not found".into()))?;

    let secret = user
        .totp_secret
        .as_deref()
        .ok_or_else(|| ApiError::BadRequest("2FA is not configured".into()))?;

    let valid = verify_totp_code(secret, &body.code)
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    if !valid {
        return Err(ApiError::Unauthorized("Invalid 2FA code".into()));
    }

    let auth_user = AuthUser {
        id: user.id,
        email: user.email,
        role: RbacRoleId::from_str_lossy(&user.role),
        totp_enabled: user.totp_enabled,
    };
    let token = sign_jwt(&auth_user, &state.config.jwt_secret, false, 24)
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let cookie = Cookie::build(("ai_opc_token", token.clone()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .build();

    Ok((
        jar.add(cookie),
        Json(serde_json::json!({
            "token": token,
            "user": auth_user
        })),
    ))
}

async fn setup_2fa(
    State(state): State<AppState>,
    AuthedUser(claims): AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let (secret, otpauth_url) =
        generate_totp_secret(&claims.email).map_err(|e| ApiError::Internal(e.to_string()))?;
    state
        .repos
        .founders
        .update_totp(&claims.sub, Some(&secret), false)
        .await?;
    Ok(Json(serde_json::json!({
        "secret": secret,
        "otpauthUrl": otpauth_url
    })))
}

#[derive(Deserialize)]
struct Enable2faRequest {
    code: String,
}

async fn enable_2fa(
    State(state): State<AppState>,
    AuthedUser(claims): AuthedUser,
    Json(body): Json<Enable2faRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let user = state
        .repos
        .founders
        .find_by_id(&claims.sub)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".into()))?;
    let secret = user
        .totp_secret
        .as_deref()
        .ok_or_else(|| ApiError::BadRequest("Run setup-2fa first".into()))?;
    let valid = verify_totp_code(secret, &body.code)
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    if !valid {
        return Err(ApiError::BadRequest("Invalid TOTP code".into()));
    }
    state
        .repos
        .founders
        .update_totp(&claims.sub, Some(secret), true)
        .await?;
    Ok(Json(serde_json::json!({ "enabled": true })))
}

async fn me(
    State(state): State<AppState>,
    AuthedUser(claims): AuthedUser,
) -> ApiResult<Json<AuthUser>> {
    let user = state
        .repos
        .founders
        .find_by_id(&claims.sub)
        .await?
        .ok_or_else(|| ApiError::NotFound("User not found".into()))?;
    Ok(Json(AuthUser {
        id: user.id,
        email: user.email,
        role: RbacRoleId::from_str_lossy(&user.role),
        totp_enabled: user.totp_enabled,
    }))
}

async fn zalo_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let mut session = state.zalo_session.read().await.clone();
    let sidecar_url = state.config.integrations.zalo_sidecar_url.clone();
    let mut connected = session.as_ref().is_some_and(|s| s.connected) || sidecar_url.is_some();

    if let Some(base) = sidecar_url.as_deref() {
        let url = format!("{}/status", base.trim_end_matches('/'));
        if let Ok(resp) = state
            .http_client
            .get(&url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
        {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                if let Some(c) = body["connected"].as_bool() {
                    connected = c;
                }
                if body["authenticated"].as_bool() == Some(true) && session.is_none() {
                    session = Some(ZaloSessionRecord {
                        session_id: body["sessionId"]
                            .as_str()
                            .unwrap_or("sidecar-session")
                            .to_string(),
                        connected,
                        authenticated: true,
                        founder_id: None,
                        founder_email: None,
                        zalo_user_id: body["zaloUserId"].as_str().map(ToString::to_string),
                        display_name: body["displayName"].as_str().map(ToString::to_string),
                        avatar_url: body["avatarUrl"].as_str().map(ToString::to_string),
                        updated_at: Utc::now().to_rfc3339(),
                    });
                }
            }
        }
    }

    Json(serde_json::json!({
        "connected": connected,
        "authenticated": session.as_ref().is_some_and(|s| s.authenticated),
        "mode": "sidecar",
        "sidecarConfigured": sidecar_url.is_some(),
        "session": session
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaloSessionQuery {
    session_id: Option<String>,
}

async fn zalo_check_session(
    State(state): State<AppState>,
    jar: CookieJar,
    Query(query): Query<ZaloSessionQuery>,
) -> ApiResult<(CookieJar, Json<serde_json::Value>)> {
    let session = state.zalo_session.read().await.clone();
    let sidecar_configured = state.config.integrations.zalo_sidecar_url.is_some();

    if let Some(sess) = session.as_ref() {
        let matches_query = query
            .session_id
            .as_deref()
            .filter(|q| !q.is_empty())
            .map(|q| q == sess.session_id)
            .unwrap_or(true);
        if sess.authenticated && matches_query {
            let email = sess
                .founder_email
                .clone()
                .unwrap_or_else(|| state.config.founder_email.clone());
            if let Some(user) = state.repos.founders.find_by_email(&email).await? {
                let auth_user = AuthUser {
                    id: user.id.clone(),
                    email: user.email.clone(),
                    role: RbacRoleId::from_str_lossy(&user.role),
                    totp_enabled: user.totp_enabled,
                };
                let token = sign_jwt(&auth_user, &state.config.jwt_secret, false, 24)
                    .map_err(|e| ApiError::Internal(e.to_string()))?;
                let cookie = Cookie::build(("ai_opc_token", token.clone()))
                    .path("/")
                    .http_only(true)
                    .same_site(SameSite::Lax)
                    .build();
                return Ok((
                    jar.add(cookie),
                    Json(serde_json::json!({
                        "status": "OK",
                        "authenticated": true,
                        "provider": "zalo",
                        "sidecarConfigured": sidecar_configured,
                        "token": token,
                        "user": auth_user,
                        "session": sess
                    })),
                ));
            }
        }
    }

    Ok((
        jar,
        Json(serde_json::json!({
            "authenticated": false,
            "sidecarConfigured": sidecar_configured,
            "session": session
        })),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GoogleLoginRequest {
    id_token: Option<String>,
    credential: Option<String>,
}

async fn google_login(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(body): Json<GoogleLoginRequest>,
) -> ApiResult<(CookieJar, Json<serde_json::Value>)> {
    let raw_token = body
        .id_token
        .or(body.credential)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::BadRequest("Missing Google idToken or credential".into()))?;

    let resp = state
        .http_client
        .get("https://oauth2.googleapis.com/tokeninfo")
        .query(&[("id_token", raw_token.as_str())])
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| ApiError::Unauthorized(format!("Google token verification failed: {e}")))?;

    if !resp.status().is_success() {
        return Err(ApiError::Unauthorized(
            "Invalid or expired Google ID token".into(),
        ));
    }

    let info: serde_json::Value = resp
        .json()
        .await
        .map_err(|_| ApiError::Unauthorized("Malformed Google tokeninfo response".into()))?;

    let email = info["email"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Unauthorized("Google token missing verified email".into()))?
        .to_lowercase();

    let email_verified = info["email_verified"].as_bool() == Some(true)
        || info["email_verified"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if !email_verified {
        return Err(ApiError::Unauthorized(
            "Google account email is not verified".into(),
        ));
    }

    let configured_client_id = {
        let ch = state.auth_channels.read().await;
        ch["googleClientId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| state.config.google_client_id.clone())
    };
    if let Some(expected_aud) = configured_client_id {
        let token_aud = info["aud"].as_str().unwrap_or("");
        if token_aud != expected_aud {
            return Err(ApiError::Unauthorized(
                "Google token audience mismatch".into(),
            ));
        }
    }

    let user = match state.repos.founders.find_by_email(&email).await? {
        Some(existing) => existing,
        None => {
            state
                .repos
                .founders
                .create(
                    &Uuid::new_v4().to_string(),
                    &email,
                    &format!("google-oauth:{}", Uuid::new_v4()),
                    "founder",
                )
                .await?
        }
    };

    let auth_user = AuthUser {
        id: user.id.clone(),
        email: user.email.clone(),
        role: RbacRoleId::from_str_lossy(&user.role),
        totp_enabled: user.totp_enabled,
    };
    let token = sign_jwt(&auth_user, &state.config.jwt_secret, false, 24)
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let _ = state
        .repos
        .audits
        .append(NewAuditLog {
            agent_id: None,
            task_id: None,
            tool_id: None,
            action: "AUTH_GOOGLE_LOGIN".into(),
            input_payload: Some(serde_json::json!({ "email": auth_user.email })),
            result_summary: Some("Authenticated founder via Google ID token".into()),
            risk_level: Some(RiskLevel::R0),
        })
        .await;

    let cookie = Cookie::build(("ai_opc_token", token.clone()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .build();

    Ok((
        jar.add(cookie),
        Json(serde_json::json!({
            "status": "OK",
            "provider": "google",
            "token": token,
            "user": auth_user
        })),
    ))
}

async fn logout(State(state): State<AppState>, jar: CookieJar) -> (CookieJar, Json<serde_json::Value>) {
    *state.zalo_session.write().await = None;

    if let Some(base) = state.config.integrations.zalo_sidecar_url.as_deref() {
        let url = format!("{}/logout", base.trim_end_matches('/'));
        let _ = state
            .http_client
            .post(&url)
            .timeout(Duration::from_secs(2))
            .send()
            .await;
    }

    let cleared = jar.remove(Cookie::build(("ai_opc_token", "")).path("/").build());
    (
        cleared,
        Json(serde_json::json!({
            "status": "OK",
            "loggedOut": true
        })),
    )
}

#[derive(Deserialize)]
struct WebhookVerifyQuery {
    challenge: Option<String>,
}

async fn zalo_webhook_get(
    State(state): State<AppState>,
    Query(query): Query<WebhookVerifyQuery>,
) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "service": "ai-opc-zalo-webhook",
        "challenge": query.challenge,
        "sidecarConfigured": state.config.integrations.zalo_sidecar_url.is_some()
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaloWebhookPayload {
    event: Option<String>,
    session_id: Option<String>,
    zalo_user_id: Option<String>,
    user_id: Option<String>,
    display_name: Option<String>,
    avatar_url: Option<String>,
    email: Option<String>,
    authenticated: Option<bool>,
}

async fn zalo_webhook_post(
    State(state): State<AppState>,
    Json(body): Json<ZaloWebhookPayload>,
) -> Json<serde_json::Value> {
    let zalo_uid = body.zalo_user_id.or(body.user_id);
    let is_auth = body.authenticated.unwrap_or_else(|| {
        matches!(
            body.event.as_deref(),
            Some("authenticated" | "login" | "qr_scanned")
        ) || zalo_uid.is_some()
    });

    let session = ZaloSessionRecord {
        session_id: body
            .session_id
            .unwrap_or_else(|| format!("zalo-{}", Uuid::new_v4())),
        connected: true,
        authenticated: is_auth,
        founder_id: None,
        founder_email: body
            .email
            .or_else(|| Some(state.config.founder_email.clone())),
        zalo_user_id: zalo_uid,
        display_name: body.display_name,
        avatar_url: body.avatar_url,
        updated_at: Utc::now().to_rfc3339(),
    };
    *state.zalo_session.write().await = Some(session.clone());

    Json(serde_json::json!({
        "received": true,
        "event": body.event.unwrap_or_else(|| "webhook".into()),
        "session": session
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManualZaloLoginRequest {
    session_id: Option<String>,
    zalo_user_id: Option<String>,
    display_name: Option<String>,
    email: Option<String>,
}

async fn zalo_manual_login(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(body): Json<ManualZaloLoginRequest>,
) -> ApiResult<(CookieJar, Json<serde_json::Value>)> {
    if body.session_id.is_none() && body.zalo_user_id.is_none() && body.email.is_none() {
        return Err(ApiError::BadRequest(
            "Provide sessionId, zaloUserId, or email for manual Zalo login".into(),
        ));
    }

    if let Some(base) = state.config.integrations.zalo_sidecar_url.as_deref() {
        let url = format!("{}/manual-login", base.trim_end_matches('/'));
        let _ = state
            .http_client
            .post(&url)
            .json(&serde_json::json!({
                "sessionId": body.session_id,
                "zaloUserId": body.zalo_user_id,
                "displayName": body.display_name,
                "email": body.email
            }))
            .timeout(Duration::from_secs(3))
            .send()
            .await;
    }

    let target_email = body
        .email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_else(|| state.config.founder_email.clone());

    let user = match state.repos.founders.find_by_email(&target_email).await? {
        Some(existing) => existing,
        None => {
            state
                .repos
                .founders
                .create(
                    &Uuid::new_v4().to_string(),
                    &target_email,
                    &format!("zalo-session:{}", Uuid::new_v4()),
                    "founder",
                )
                .await?
        }
    };

    let auth_user = AuthUser {
        id: user.id.clone(),
        email: user.email.clone(),
        role: RbacRoleId::from_str_lossy(&user.role),
        totp_enabled: user.totp_enabled,
    };
    let token = sign_jwt(&auth_user, &state.config.jwt_secret, false, 24)
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let session = ZaloSessionRecord {
        session_id: body
            .session_id
            .unwrap_or_else(|| format!("zalo-manual-{}", Uuid::new_v4())),
        connected: true,
        authenticated: true,
        founder_id: Some(user.id.clone()),
        founder_email: Some(user.email.clone()),
        zalo_user_id: body.zalo_user_id,
        display_name: body.display_name,
        avatar_url: None,
        updated_at: Utc::now().to_rfc3339(),
    };
    *state.zalo_session.write().await = Some(session.clone());

    let _ = state
        .repos
        .audits
        .append(NewAuditLog {
            agent_id: None,
            task_id: None,
            tool_id: None,
            action: "AUTH_ZALO_MANUAL_LOGIN".into(),
            input_payload: Some(serde_json::json!({
                "email": auth_user.email,
                "sessionId": session.session_id
            })),
            result_summary: Some("Authenticated founder via Zalo manual/sidecar login".into()),
            risk_level: Some(RiskLevel::R0),
        })
        .await;

    let cookie = Cookie::build(("ai_opc_token", token.clone()))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .build();

    Ok((
        jar.add(cookie),
        Json(serde_json::json!({
            "status": "OK",
            "authenticated": true,
            "provider": "zalo",
            "token": token,
            "user": auth_user,
            "session": session
        })),
    ))
}
