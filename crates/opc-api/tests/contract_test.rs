use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use opc_api::build_router;
use opc_api::config::AppConfig;
use opc_api::state::AppState;
use opc_db::{bootstrap_founder, connect, seed_defaults};
use opc_types::{PermissionLevel, ToolExecutionStatus};
use tower::ServiceExt;

async fn setup_app() -> (axum::Router, AppState) {
    let mut cfg = AppConfig::from_env().unwrap();
    cfg.db_provider = "sqlite".into();
    cfg.database_url = "sqlite::memory:".into();
    cfg.jwt_secret = "test-contract-secret".into();
    cfg.founder_email = "founder@test.local".into();
    cfg.founder_password = "Password123!".into();
    cfg.external_db = None;
    cfg.datasource_env_path = None;

    let repos = connect(&cfg.db_provider, &cfg.database_url).await.unwrap();
    seed_defaults(&repos).await.unwrap();
    bootstrap_founder(&repos, &cfg.founder_email, &cfg.founder_password)
        .await
        .unwrap();

    let state = AppState::new(cfg, repos).await;
    let router = build_router(state.clone());
    (router, state)
}

async fn json_body(resp: axum::response::Response) -> serde_json::Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

async fn send_json(
    app: &axum::Router,
    method: &str,
    uri: &str,
    auth_header: Option<&str>,
    body: Option<serde_json::Value>,
) -> axum::response::Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(auth) = auth_header {
        builder = builder.header("authorization", auth);
    }
    let req_body = match body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    app.clone().oneshot(builder.body(req_body).unwrap()).await.unwrap()
}

async fn login_founder(app: &axum::Router) -> String {
    let resp = send_json(
        app,
        "POST",
        "/api/auth/login",
        None,
        Some(serde_json::json!({
            "email": "founder@test.local",
            "password": "Password123!"
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let json = json_body(resp).await;
    let token = json["token"].as_str().unwrap();
    format!("Bearer {token}")
}

#[tokio::test]
async fn full_api_contract_and_governance_flow() {
    let (app, state) = setup_app().await;

    // 1. Health check (public)
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["status"], "ok");
    assert_eq!(body["engine"], "rust");

    // 2. Unauthenticated access to /api/tasks is rejected
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tasks")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // 3. Login -> JWT
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "email": "founder@test.local",
                        "password": "Password123!"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let login_json = json_body(resp).await;
    let token = login_json["token"].as_str().unwrap().to_string();
    let auth_header = format!("Bearer {token}");

    // 4. /api/auth/me
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/me")
                .header("authorization", &auth_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let me = json_body(resp).await;
    assert_eq!(me["email"], "founder@test.local");

    // 5. Execute /goal command
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/commands")
                .header("authorization", &auth_header)
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({ "command": "/goal Launch Rust backend" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cmd_json = json_body(resp).await;
    assert_eq!(cmd_json["ok"], true);

    // 6. List tasks
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/tasks")
                .header("authorization", &auth_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let tasks_json = json_body(resp).await;
    assert!(!tasks_json.as_array().unwrap().is_empty());

    // 7. Knowledge ingest + search
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/knowledge")
                .header("authorization", &auth_header)
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "title": "Hotel Policy",
                        "content": "Check-in starts at 14:00 and check-out is before 12:00."
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/knowledge/search?q=check-in")
                .header("authorization", &auth_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let search_json = json_body(resp).await;
    assert_eq!(search_json[0]["title"], "Hotel Policy");

    // 8. Governance ToolGateway: high-risk tool requires approval -> creates DecisionPackage + AuditLog
    state
        .repos
        .agents
        .set_permission("agent_coo", "write_external_db", PermissionLevel::L5)
        .await
        .unwrap();
    let gw_res = state
        .gateway
        .execute_tool(
            "agent_coo",
            None,
            "write_external_db",
            serde_json::json!({ "table": "bookings" }),
            false,
        )
        .await;
    assert_eq!(gw_res.status, ToolExecutionStatus::AwaitingApproval);
    assert!(gw_res.decision_package_id.is_some());

    // 9. Governance ToolGateway: unpermitted tool is blocked
    let blocked = state
        .gateway
        .execute_tool("agent_coo", None, "nonexistent_tool", serde_json::json!({}), false)
        .await;
    assert_eq!(blocked.status, ToolExecutionStatus::Failed);

    // 10. Audit logs recorded both events (GET only)
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/audit-logs")
                .header("authorization", &auth_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let audits = json_body(resp).await;
    assert!(audits.as_array().unwrap().len() >= 2);
}

#[tokio::test]
async fn contract_auth_and_2fa_endpoints() {
    let (app, _state) = setup_app().await;

    let cfg_resp = send_json(&app, "GET", "/api/auth/config", None, None).await;
    assert_eq!(cfg_resp.status(), StatusCode::OK);

    let bad_login = send_json(
        &app,
        "POST",
        "/api/auth/login",
        None,
        Some(serde_json::json!({
            "email": "founder@test.local",
            "password": "WrongPassword!"
        })),
    )
    .await;
    assert_eq!(bad_login.status(), StatusCode::UNAUTHORIZED);

    let auth = login_founder(&app).await;

    let me_resp = send_json(&app, "GET", "/api/auth/me", Some(&auth), None).await;
    assert_eq!(me_resp.status(), StatusCode::OK);
    let me = json_body(me_resp).await;
    assert_eq!(me["email"], "founder@test.local");

    let setup_2fa = send_json(&app, "POST", "/api/auth/setup-2fa", Some(&auth), None).await;
    assert_eq!(setup_2fa.status(), StatusCode::OK);
    let two_fa = json_body(setup_2fa).await;
    assert!(two_fa["secret"].is_string());
}

#[tokio::test]
async fn contract_agents_departments_and_permissions() {
    let (app, _state) = setup_app().await;
    let auth = login_founder(&app).await;

    // Departments list + create
    let depts = send_json(&app, "GET", "/api/departments", Some(&auth), None).await;
    assert_eq!(depts.status(), StatusCode::OK);

    let new_dept = send_json(
        &app,
        "POST",
        "/api/departments",
        Some(&auth),
        Some(serde_json::json!({ "id": "dept_qa", "name": "QA Department" })),
    )
    .await;
    assert!(new_dept.status().is_success());

    // Agents list + create + get
    let agents = send_json(&app, "GET", "/api/agents", Some(&auth), None).await;
    assert_eq!(agents.status(), StatusCode::OK);

    let created_agent = send_json(
        &app,
        "POST",
        "/api/agents",
        Some(&auth),
        Some(serde_json::json!({
            "name": "QA Bot",
            "title": "QA Specialist",
            "departmentId": "dept_qa",
            "mission": "Verify contracts"
        })),
    )
    .await;
    assert!(created_agent.status().is_success());
    let created_agent_json = json_body(created_agent).await;
    let agent_id = created_agent_json["agent"]["id"].as_str().unwrap().to_string();

    let get_agent = send_json(
        &app,
        "GET",
        &format!("/api/agents/{agent_id}"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(get_agent.status(), StatusCode::OK);

    let patch_agent = send_json(
        &app,
        "PATCH",
        &format!("/api/agents/{agent_id}"),
        Some(&auth),
        Some(serde_json::json!({
            "name": "QA Bot Updated",
            "title": "Senior QA Specialist"
        })),
    )
    .await;
    assert_eq!(patch_agent.status(), StatusCode::OK);
    let patch_agent_json = json_body(patch_agent).await;
    assert_eq!(patch_agent_json["agent"]["name"], "QA Bot Updated");

    // Permissions: missing toolId -> 422, valid -> 200, delete -> 200
    let missing_tool = send_json(
        &app,
        "POST",
        &format!("/api/agents/{agent_id}/permissions"),
        Some(&auth),
        Some(serde_json::json!({ "permissionLevel": "L2" })),
    )
    .await;
    assert_eq!(missing_tool.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let grant_ok = send_json(
        &app,
        "POST",
        &format!("/api/agents/{agent_id}/permissions"),
        Some(&auth),
        Some(serde_json::json!({
            "toolId": "knowledge_search",
            "permissionLevel": "L2"
        })),
    )
    .await;
    assert_eq!(grant_ok.status(), StatusCode::OK);

    let del_perm = send_json(
        &app,
        "DELETE",
        &format!("/api/agents/{agent_id}/permissions/knowledge_search"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(del_perm.status(), StatusCode::OK);

    // Fire / rehire / reset-cost
    let fire = send_json(
        &app,
        "POST",
        &format!("/api/agents/{agent_id}/fire"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(fire.status(), StatusCode::OK);
    let rehire = send_json(
        &app,
        "POST",
        &format!("/api/agents/{agent_id}/rehire"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(rehire.status(), StatusCode::OK);
    let reset_cost = send_json(
        &app,
        "POST",
        &format!("/api/agents/{agent_id}/reset-cost"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(reset_cost.status(), StatusCode::OK);
}

#[tokio::test]
async fn contract_tools_and_decisions() {
    let (app, state) = setup_app().await;
    let auth = login_founder(&app).await;

    let create_tool = send_json(
        &app,
        "POST",
        "/api/tools",
        Some(&auth),
        Some(serde_json::json!({
            "id": "tool_contract_sample",
            "name": "Contract Sample Tool",
            "description": "Test tool",
            "riskLevel": "R1",
            "requiresApproval": false
        })),
    )
    .await;
    assert!(create_tool.status().is_success());
    let created_json = json_body(create_tool).await;
    assert_eq!(created_json["tool"]["id"], "tool_contract_sample");

    let list_tools = send_json(&app, "GET", "/api/tools", Some(&auth), None).await;
    assert_eq!(list_tools.status(), StatusCode::OK);
    let list_tools_json = json_body(list_tools).await;
    assert!(list_tools_json.as_array().is_some_and(|arr| arr.iter().any(|t| t["id"] == "tool_contract_sample")));

    let get_tool = send_json(&app, "GET", "/api/tools/tool_contract_sample", Some(&auth), None).await;
    assert_eq!(get_tool.status(), StatusCode::OK);

    let patch_tool = send_json(
        &app,
        "PATCH",
        "/api/tools/tool_contract_sample",
        Some(&auth),
        Some(serde_json::json!({ "name": "Updated Sample Tool" })),
    )
    .await;
    assert_eq!(patch_tool.status(), StatusCode::OK);

    // Trigger decision package via ToolGateway, then reject via HTTP
    state
        .repos
        .agents
        .set_permission("agent_coo", "write_external_db", PermissionLevel::L5)
        .await
        .unwrap();
    let gw = state
        .gateway
        .execute_tool("agent_coo", None, "write_external_db", serde_json::json!({}), false)
        .await;
    let dec_id = gw.decision_package_id.unwrap();

    let list_dec = send_json(&app, "GET", "/api/decisions", Some(&auth), None).await;
    assert_eq!(list_dec.status(), StatusCode::OK);

    let reject_dec = send_json(
        &app,
        "POST",
        &format!("/api/decisions/{dec_id}/reject"),
        Some(&auth),
        Some(serde_json::json!({ "reason": "Contract test reject" })),
    )
    .await;
    assert_eq!(reject_dec.status(), StatusCode::OK);

    // Trigger a second pending decision and approve it via HTTP
    let gw2 = state
        .gateway
        .execute_tool("agent_coo", None, "write_external_db", serde_json::json!({}), false)
        .await;
    let dec_id_2 = gw2.decision_package_id.unwrap();
    let approve_dec = send_json(
        &app,
        "POST",
        &format!("/api/decisions/{dec_id_2}/approve"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(approve_dec.status(), StatusCode::OK);
    let approve_dec_json = json_body(approve_dec).await;
    assert_eq!(approve_dec_json["decision"]["id"], dec_id_2);

    let del_tool = send_json(&app, "DELETE", "/api/tools/tool_contract_sample", Some(&auth), None).await;
    assert_eq!(del_tool.status(), StatusCode::OK);
}

#[tokio::test]
async fn contract_tasks_lifecycle() {
    let (app, _state) = setup_app().await;
    let auth = login_founder(&app).await;

    let cmd = send_json(
        &app,
        "POST",
        "/api/commands",
        Some(&auth),
        Some(serde_json::json!({ "command": "/goal Task lifecycle test" })),
    )
    .await;
    assert_eq!(cmd.status(), StatusCode::OK);

    let tasks_resp = send_json(&app, "GET", "/api/tasks", Some(&auth), None).await;
    assert_eq!(tasks_resp.status(), StatusCode::OK);
    let tasks = json_body(tasks_resp).await;
    let task_id = tasks[0]["id"].as_str().unwrap().to_string();

    let trash_resp = send_json(&app, "POST", &format!("/api/tasks/{task_id}/trash"), Some(&auth), None).await;
    assert_eq!(trash_resp.status(), StatusCode::OK);

    let trash_count = send_json(&app, "GET", "/api/tasks/trash/count", Some(&auth), None).await;
    assert_eq!(trash_count.status(), StatusCode::OK);

    let restore_resp = send_json(&app, "POST", &format!("/api/tasks/{task_id}/restore"), Some(&auth), None).await;
    assert_eq!(restore_resp.status(), StatusCode::OK);

    let requeue_resp = send_json(&app, "POST", &format!("/api/tasks/{task_id}/requeue"), Some(&auth), None).await;
    assert_eq!(requeue_resp.status(), StatusCode::OK);

    let review_resp = send_json(
        &app,
        "POST",
        &format!("/api/tasks/{task_id}/internal-review"),
        Some(&auth),
        Some(serde_json::json!({
            "decision": "approve",
            "notes": "Verified by contract test"
        })),
    )
    .await;
    assert_eq!(review_resp.status(), StatusCode::OK);
    let review_json = json_body(review_resp).await;
    assert_eq!(review_json["task"]["id"], task_id);
}

#[tokio::test]
async fn contract_knowledge_onboarding_settings_notifications() {
    let (app, _state) = setup_app().await;
    let auth = login_founder(&app).await;

    // Knowledge: ingest, list, delete
    let ingest_kb = send_json(
        &app,
        "POST",
        "/api/knowledge",
        Some(&auth),
        Some(serde_json::json!({
            "title": "Contract Test Doc",
            "content": "OPC contract test knowledge document content.",
            "source": "contract_test"
        })),
    )
    .await;
    assert_eq!(ingest_kb.status(), StatusCode::OK);
    let ingest_kb_json = json_body(ingest_kb).await;
    let doc_id = ingest_kb_json["documentId"].as_str().unwrap().to_string();
    assert!(ingest_kb_json["chunkCount"].as_u64().unwrap_or(0) >= 1);

    let list_kb = send_json(&app, "GET", "/api/knowledge", Some(&auth), None).await;
    assert_eq!(list_kb.status(), StatusCode::OK);

    let del_kb = send_json(&app, "DELETE", &format!("/api/knowledge/{doc_id}"), Some(&auth), None).await;
    assert_eq!(del_kb.status(), StatusCode::OK);

    // Onboarding: status, generate-plan (offline fallback), apply-plan
    let onb_status = send_json(&app, "GET", "/api/onboarding/status", Some(&auth), None).await;
    assert_eq!(onb_status.status(), StatusCode::OK);

    let gen_plan = send_json(
        &app,
        "POST",
        "/api/onboarding/generate-plan",
        Some(&auth),
        Some(serde_json::json!({
            "companyDescription": "AI SaaS startup for contract testing",
            "riskTolerance": "balanced"
        })),
    )
    .await;
    assert_eq!(gen_plan.status(), StatusCode::OK);
    let plan_json = json_body(gen_plan).await;
    assert!(plan_json["departments"].is_array());
    assert!(plan_json["agents"].is_array());

    let apply_plan = send_json(
        &app,
        "POST",
        "/api/onboarding/apply-plan",
        Some(&auth),
        Some(plan_json),
    )
    .await;
    assert_eq!(apply_plan.status(), StatusCode::OK);
    let apply_json = json_body(apply_plan).await;
    assert_eq!(apply_json["status"], "OK");
    assert!(apply_json["agentsCreated"].as_u64().unwrap_or(0) >= 1);

    // Settings: general, llm, rbac, datasource, auth-channels, cockpit-nav, logs, accounts, lookups
    let settings_get = send_json(&app, "GET", "/api/settings", Some(&auth), None).await;
    assert_eq!(settings_get.status(), StatusCode::OK);
    let settings_put = send_json(
        &app,
        "PUT",
        "/api/settings",
        Some(&auth),
        Some(serde_json::json!({ "monthlyBudgetCapUsd": 500.0 })),
    )
    .await;
    assert_eq!(settings_put.status(), StatusCode::OK);

    let llm_get = send_json(&app, "GET", "/api/settings/llm", Some(&auth), None).await;
    assert_eq!(llm_get.status(), StatusCode::OK);
    let llm_put = send_json(
        &app,
        "PUT",
        "/api/settings/llm",
        Some(&auth),
        Some(serde_json::json!({ "temperature": 0.3 })),
    )
    .await;
    assert_eq!(llm_put.status(), StatusCode::OK);

    let rbac_get = send_json(&app, "GET", "/api/settings/rbac", Some(&auth), None).await;
    assert_eq!(rbac_get.status(), StatusCode::OK);
    let rbac_json = json_body(rbac_get).await;
    let rbac_put = send_json(&app, "PUT", "/api/settings/rbac", Some(&auth), Some(rbac_json)).await;
    assert_eq!(rbac_put.status(), StatusCode::OK);

    let ds_get = send_json(&app, "GET", "/api/settings/datasource", Some(&auth), None).await;
    assert_eq!(ds_get.status(), StatusCode::OK);
    let ds_put = send_json(
        &app,
        "PUT",
        "/api/settings/datasource",
        Some(&auth),
        Some(serde_json::json!({
            "engine": "postgresql",
            "host": "localhost",
            "port": 5432,
            "database": "testdb",
            "user": "postgres",
            "password": "super-secret",
            "encrypt": false,
            "trustServerCertificate": true
        })),
    )
    .await;
    assert_eq!(ds_put.status(), StatusCode::OK);
    let ds_put_json = json_body(ds_put).await;
    assert!(ds_put_json["config"]["password"].is_null());
    assert_eq!(ds_put_json["config"]["passwordMasked"], "••••••••");

    let ds_get_after = send_json(&app, "GET", "/api/settings/datasource", Some(&auth), None).await;
    assert_eq!(ds_get_after.status(), StatusCode::OK);
    let ds_get_json = json_body(ds_get_after).await;
    assert!(ds_get_json["password"].is_null());
    assert_eq!(ds_get_json["passwordMasked"], "••••••••");

    let ds_test_empty = send_json(
        &app,
        "POST",
        "/api/settings/datasource/test",
        Some(&auth),
        Some(serde_json::json!({
            "engine": "sqlserver",
            "host": "",
            "port": 1433,
            "database": "",
            "user": "",
            "encrypt": false,
            "trustServerCertificate": true
        })),
    )
    .await;
    assert_eq!(ds_test_empty.status(), StatusCode::OK);
    let ds_test_json = json_body(ds_test_empty).await;
    assert_eq!(ds_test_json["success"], false);

    let auth_ch_get = send_json(&app, "GET", "/api/settings/auth-channels", Some(&auth), None).await;
    assert_eq!(auth_ch_get.status(), StatusCode::OK);
    let auth_ch_json = json_body(auth_ch_get).await;
    let auth_ch_put = send_json(
        &app,
        "PUT",
        "/api/settings/auth-channels",
        Some(&auth),
        Some(auth_ch_json),
    )
    .await;
    assert_eq!(auth_ch_put.status(), StatusCode::OK);

    let nav_get = send_json(&app, "GET", "/api/settings/cockpit-nav", Some(&auth), None).await;
    assert_eq!(nav_get.status(), StatusCode::OK);
    let nav_json = json_body(nav_get).await;
    let nav_put = send_json(
        &app,
        "PUT",
        "/api/settings/cockpit-nav",
        Some(&auth),
        Some(nav_json),
    )
    .await;
    assert_eq!(nav_put.status(), StatusCode::OK);

    let logs_get = send_json(&app, "GET", "/api/settings/logs", Some(&auth), None).await;
    assert_eq!(logs_get.status(), StatusCode::OK);

    let accounts_get = send_json(&app, "GET", "/api/settings/accounts", Some(&auth), None).await;
    assert_eq!(accounts_get.status(), StatusCode::OK);

    let lookups_get = send_json(&app, "GET", "/api/settings/lookups", Some(&auth), None).await;
    assert_eq!(lookups_get.status(), StatusCode::OK);
    let lookup_post = send_json(
        &app,
        "POST",
        "/api/settings/lookups",
        Some(&auth),
        Some(serde_json::json!({
            "id": "",
            "category": "status",
            "rawCode": 99,
            "standardKey": "contract_test",
            "displayName": "Contract Test",
            "description": null,
            "isActive": true,
            "updatedAt": "2026-12-04T00:00:00Z"
        })),
    )
    .await;
    assert_eq!(lookup_post.status(), StatusCode::OK);
    let lookup_json = json_body(lookup_post).await;
    let lookup_id = lookup_json["lookup"]["id"].as_str().unwrap().to_string();

    let lookup_put = send_json(
        &app,
        "PUT",
        &format!("/api/settings/lookups/{lookup_id}"),
        Some(&auth),
        Some(serde_json::json!({
            "id": lookup_id,
            "category": "status",
            "rawCode": 99,
            "standardKey": "contract_test",
            "displayName": "Contract Test Updated",
            "description": "Updated",
            "isActive": true,
            "updatedAt": "2026-12-04T00:00:01Z"
        })),
    )
    .await;
    assert_eq!(lookup_put.status(), StatusCode::OK);

    let lookup_del = send_json(
        &app,
        "DELETE",
        &format!("/api/settings/lookups/{lookup_id}"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(lookup_del.status(), StatusCode::OK);

    // Notifications: status, GET/PUT preferences
    let notif_status = send_json(&app, "GET", "/api/notifications/status", Some(&auth), None).await;
    assert_eq!(notif_status.status(), StatusCode::OK);

    let notif_prefs = send_json(&app, "GET", "/api/notifications/preferences", Some(&auth), None).await;
    assert_eq!(notif_prefs.status(), StatusCode::OK);
    let notif_put = send_json(
        &app,
        "PUT",
        "/api/notifications/preferences",
        Some(&auth),
        Some(serde_json::json!({
            "sendToTelegram": true,
            "sendToEmail": false,
            "sendToZalo": false,
            "sendToZaloBot": false,
            "notifyBudgetCapExceeded": true,
            "notifyDecisionRequired": true,
            "notifyBlockedTasks": false,
            "notifyWeeklyReport": false,
            "notifyEmergencyStop": true
        })),
    )
    .await;
    assert_eq!(notif_put.status(), StatusCode::OK);
    let notif_put_json = json_body(notif_put).await;
    assert_eq!(notif_put_json["sendToTelegram"], true);

    let audits = send_json(&app, "GET", "/api/audit-logs", Some(&auth), None).await;
    assert_eq!(audits.status(), StatusCode::OK);
}

#[tokio::test]
async fn contract_google_zalo_logout_and_parse_file() {
    let (app, _state) = setup_app().await;
    let auth = login_founder(&app).await;

    // Google OAuth validation: missing token -> 400, bogus token -> 401
    let g_missing = send_json(&app, "POST", "/api/auth/google", None, Some(serde_json::json!({}))).await;
    assert_eq!(g_missing.status(), StatusCode::BAD_REQUEST);

    let g_bad = send_json(
        &app,
        "POST",
        "/api/auth/google",
        None,
        Some(serde_json::json!({ "idToken": "not-a-valid-token" })),
    )
    .await;
    assert_eq!(g_bad.status(), StatusCode::UNAUTHORIZED);

    // Webhook GET/POST & Zalo session lifecycle
    let wh_get = send_json(
        &app,
        "GET",
        "/api/zalo/webhook?challenge=ping123",
        None,
        None,
    )
    .await;
    assert_eq!(wh_get.status(), StatusCode::OK);
    let wh_get_json = json_body(wh_get).await;
    assert_eq!(wh_get_json["ok"], true);
    assert_eq!(wh_get_json["challenge"], "ping123");

    let wh_post = send_json(
        &app,
        "POST",
        "/api/zalo/webhook",
        None,
        Some(serde_json::json!({
            "event": "qr_scanned",
            "sessionId": "sess-zalo-1",
            "zaloUserId": "z-1001",
            "displayName": "Founder Zalo"
        })),
    )
    .await;
    assert_eq!(wh_post.status(), StatusCode::OK);
    let wh_post_json = json_body(wh_post).await;
    assert_eq!(wh_post_json["received"], true);
    assert_eq!(wh_post_json["session"]["authenticated"], true);

    let check_sess = send_json(
        &app,
        "GET",
        "/api/zalo/check-session?sessionId=sess-zalo-1",
        None,
        None,
    )
    .await;
    assert_eq!(check_sess.status(), StatusCode::OK);
    let check_sess_json = json_body(check_sess).await;
    assert_eq!(check_sess_json["authenticated"], true);
    assert!(check_sess_json["token"].as_str().is_some());

    // Logout clears active Zalo session
    let logout_resp = send_json(&app, "POST", "/api/auth/logout", None, None).await;
    assert_eq!(logout_resp.status(), StatusCode::OK);
    let logout_json = json_body(logout_resp).await;
    assert_eq!(logout_json["loggedOut"], true);

    let check_after_logout = send_json(&app, "GET", "/api/zalo/check-session", None, None).await;
    assert_eq!(check_after_logout.status(), StatusCode::OK);
    assert_eq!(json_body(check_after_logout).await["authenticated"], false);

    // Manual Zalo login issues JWT & sets authenticated session
    let manual_resp = send_json(
        &app,
        "POST",
        "/api/zalo/manual-login",
        None,
        Some(serde_json::json!({
            "sessionId": "manual-1",
            "zaloUserId": "z-manual",
            "displayName": "Manual Founder",
            "email": "founder@test.local"
        })),
    )
    .await;
    assert_eq!(manual_resp.status(), StatusCode::OK);
    let manual_json = json_body(manual_resp).await;
    assert_eq!(manual_json["authenticated"], true);
    assert_eq!(manual_json["provider"], "zalo");
    assert!(manual_json["token"].as_str().is_some());

    // Knowledge parse-file: real base64 parsing + 400 on empty payload
    // Base64 of "# Playbook\nGrow ARR" -> "IyBQbGF5Ym9vawpHcm93IEFSUg=="
    let parse_b64 = send_json(
        &app,
        "POST",
        "/api/knowledge/parse-file",
        Some(&auth),
        Some(serde_json::json!({
            "fileName": "growth-playbook.md",
            "fileBase64": "IyBQbGF5Ym9vawpHcm93IEFSUg=="
        })),
    )
    .await;
    assert_eq!(parse_b64.status(), StatusCode::OK);
    let parse_json = json_body(parse_b64).await;
    assert_eq!(parse_json["title"], "growth-playbook");
    assert_eq!(parse_json["extension"], "md");
    assert_eq!(parse_json["text"], "# Playbook\nGrow ARR");

    let parse_empty = send_json(
        &app,
        "POST",
        "/api/knowledge/parse-file",
        Some(&auth),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(parse_empty.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn contract_cors_allows_lan_preflight_and_rejects_untrusted_public_origin() {
    let (app, _state) = setup_app().await;

    let lan_preflight = Request::builder()
        .method("OPTIONS")
        .uri("/api/settings/cockpit-nav")
        .header("origin", "http://192.168.1.17:3000")
        .header("access-control-request-method", "GET")
        .header("access-control-request-headers", "authorization,content-type")
        .body(Body::empty())
        .unwrap();

    let lan_resp = app.clone().oneshot(lan_preflight).await.unwrap();
    assert_eq!(lan_resp.status(), StatusCode::OK);
    assert_eq!(
        lan_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("http://192.168.1.17:3000")
    );
    assert_eq!(
        lan_resp
            .headers()
            .get("access-control-allow-credentials")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );

    let untrusted_preflight = Request::builder()
        .method("OPTIONS")
        .uri("/api/settings/cockpit-nav")
        .header("origin", "https://evil.example.com")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .unwrap();

    let untrusted_resp = app.oneshot(untrusted_preflight).await.unwrap();
    assert!(untrusted_resp
        .headers()
        .get("access-control-allow-origin")
        .is_none());
}
