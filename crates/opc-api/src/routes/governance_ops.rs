use axum::extract::{Path, Query, State};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Utc;
use opc_db::{NewAuditLog, NewKnowledgeChunk};
use opc_integrations::{chunk_text, file_parser::parse_file_base64};
use opc_llm::{cosine_similarity, extract_json_value, local_embed, resolve_provider};
use opc_types::{
    Agent, AgentStatus, Department, KnowledgeSearchResult, PermissionLevel, RiskLevel,
    ToolDefinition,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};
use crate::middleware::AuthedUser;
use crate::state::AppState;

// ---- /api/tools ----------------------------------------------------------

pub fn tools_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_tools).post(upsert_tool))
        .route("/{id}", get(get_tool).patch(patch_tool).delete(delete_tool))
}

async fn list_tools(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let tools = state.repos.tools.list().await?;
    Ok(Json(serde_json::to_value(tools).unwrap_or_default()))
}

async fn get_tool(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let tool = state
        .repos
        .tools
        .find_by_id(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Tool {id}")))?;
    Ok(Json(serde_json::to_value(tool).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolReq {
    id: String,
    name: String,
    description: Option<String>,
    risk_level: RiskLevel,
    requires_approval: Option<bool>,
}

async fn upsert_tool(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<ToolReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let tool = ToolDefinition {
        id: body.id,
        name: body.name,
        description: body.description,
        risk_level: body.risk_level,
        requires_approval: body.requires_approval.unwrap_or(false),
    };
    let saved = state.repos.tools.upsert(tool).await?;
    Ok(Json(serde_json::json!({ "tool": saved })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchToolReq {
    name: Option<String>,
    description: Option<String>,
    risk_level: Option<RiskLevel>,
    requires_approval: Option<bool>,
}

async fn patch_tool(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<PatchToolReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let mut tool = state
        .repos
        .tools
        .find_by_id(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Tool {id}")))?;
    if let Some(n) = body.name {
        tool.name = n;
    }
    if let Some(d) = body.description {
        tool.description = Some(d);
    }
    if let Some(r) = body.risk_level {
        tool.risk_level = r;
    }
    if let Some(req) = body.requires_approval {
        tool.requires_approval = req;
    }
    let saved = state.repos.tools.upsert(tool).await?;
    Ok(Json(serde_json::json!({ "tool": saved })))
}

async fn delete_tool(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    state.repos.tools.delete(&id).await?;
    Ok(Json(serde_json::json!({ "deleted": true })))
}

// ---- /api/audit-logs (Immutable: GET only) -------------------------------

pub fn audit_logs_router() -> Router<AppState> {
    Router::new().route("/", get(list_audit_logs))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuditQuery {
    agent_id: Option<String>,
    task_id: Option<String>,
    limit: Option<i64>,
}

async fn list_audit_logs(
    State(state): State<AppState>,
    _user: AuthedUser,
    Query(q): Query<AuditQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let logs = state
        .repos
        .audits
        .list(
            q.agent_id.as_deref(),
            q.task_id.as_deref(),
            q.limit.unwrap_or(100),
        )
        .await?;
    Ok(Json(serde_json::to_value(logs).unwrap_or_default()))
}

// ---- /api/knowledge ------------------------------------------------------

pub fn knowledge_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_knowledge).post(ingest_knowledge))
        .route("/parse-file", post(parse_file))
        .route("/search", get(search_knowledge))
        .route("/{documentId}", delete(delete_knowledge))
}

async fn list_knowledge(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let documents = state.repos.knowledge.list_documents().await?;
    Ok(Json(serde_json::to_value(documents).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParseFileReq {
    file_name: Option<String>,
    file_base64: Option<String>,
    content: Option<String>,
    title: Option<String>,
}

async fn parse_file(
    _user: AuthedUser,
    Json(body): Json<ParseFileReq>,
) -> ApiResult<Json<serde_json::Value>> {
    if let Some(b64) = body.file_base64.as_deref().filter(|s| !s.trim().is_empty()) {
        let fname = body
            .file_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("document.txt");
        let parsed = parse_file_base64(fname, b64).map_err(ApiError::BadRequest)?;
        let title = body
            .title
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(parsed.title);
        return Ok(Json(serde_json::json!({
            "title": title,
            "text": parsed.text,
            "fileName": parsed.file_name,
            "extension": parsed.extension,
            "charCount": parsed.char_count
        })));
    }

    if let Some(content) = body.content {
        let char_count = content.chars().count();
        return Ok(Json(serde_json::json!({
            "title": body.title.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "Untitled".into()),
            "text": content,
            "charCount": char_count
        })));
    }

    Err(ApiError::BadRequest(
        "Provide fileBase64 (+ fileName) or content".into(),
    ))
}

#[derive(Deserialize)]
struct IngestReq {
    title: String,
    content: String,
    source: Option<String>,
}

async fn ingest_knowledge(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<IngestReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let doc_id = format!("doc_{}", &Uuid::new_v4().to_string()[..8]);
    let chunks = chunk_text(&body.content, 800, 120)
        .into_iter()
        .map(|c| NewKnowledgeChunk {
            id: Uuid::new_v4().to_string(),
            document_id: doc_id.clone(),
            title: body.title.clone(),
            embedding: local_embed(&c),
            content: c,
            source: body.source.clone(),
        })
        .collect::<Vec<_>>();
    let count = state.repos.knowledge.insert_chunks(chunks).await?;
    Ok(Json(serde_json::json!({
        "documentId": doc_id,
        "chunkCount": count
    })))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
}

async fn search_knowledge(
    State(state): State<AppState>,
    _user: AuthedUser,
    Query(q): Query<SearchQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let text = q.q.or(q.query).unwrap_or_default();
    let top_k = q.limit.unwrap_or(5);
    let q_vec = local_embed(&text);
    let chunks = state.repos.knowledge.list_all_chunks().await?;
    let mut results: Vec<KnowledgeSearchResult> = chunks
        .into_iter()
        .map(|c| KnowledgeSearchResult {
            title: c.title,
            content: c.content,
            source: c.source,
            score: cosine_similarity(&q_vec, &c.embedding),
        })
        .collect();
    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    results.truncate(top_k);
    Ok(Json(serde_json::to_value(results).unwrap_or_default()))
}

async fn delete_knowledge(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(doc_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let deleted = state.repos.knowledge.delete_document(&doc_id).await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

// ---- /api/onboarding -----------------------------------------------------

pub fn onboarding_router() -> Router<AppState> {
    Router::new()
        .route("/status", get(onboarding_status))
        .route("/generate-plan", post(generate_plan))
        .route("/apply-plan", post(apply_plan))
}

async fn onboarding_status(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let agents = state.repos.agents.list(false).await?;
    let depts = state.repos.departments.list().await?;
    Ok(Json(serde_json::json!({
        "needsOnboarding": agents.len() <= 1,
        "completed": !agents.is_empty() && !depts.is_empty(),
        "agentCount": agents.len(),
        "departmentCount": depts.len()
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OnboardingPlanReq {
    company_description: Option<String>,
    risk_tolerance: Option<String>,
}

async fn generate_plan(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<OnboardingPlanReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let desc = body
        .company_description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::BadRequest("Thiếu companyDescription".into()))?;
    let risk = body.risk_tolerance.as_deref().unwrap_or("balanced");
    let autonomy = match risk {
        "conservative" => 1,
        "bold" => 3,
        _ => 2,
    };

    let llm_cfg = state.llm_cfg.read().await.clone();
    if let Ok(provider) = resolve_provider(&llm_cfg) {
        let sys = "You are AI-COO Onboarding Planner. Given a company description and risk tolerance, propose departments and specialized AI agents. Return ONLY JSON: {\"departments\":[\"...\"],\"agents\":[{\"name\":\"...\",\"title\":\"...\",\"departmentName\":\"...\",\"mission\":\"...\",\"autonomyLevel\":2,\"toolPermissions\":[{\"toolId\":\"knowledge_search\",\"permissionLevel\":\"L2\"}]}]}";
        let user = format!("Company description: {desc}\nRisk tolerance: {risk}");
        if let Ok(resp) = provider.complete(sys, &user, None, 0.2).await {
            if let Ok(json) = extract_json_value(&resp.text) {
                if json["departments"].is_array() && json["agents"].is_array() {
                    return Ok(Json(json));
                }
            }
        }
    }

    Ok(Json(serde_json::json!({
        "departments": ["Operations", "Finance & Audit", "Customer & Growth"],
        "agents": [
            {
                "name": "Ops Analyst",
                "title": "Operations Specialist",
                "departmentName": "Operations",
                "mission": format!("Execute daily operations and reporting for: {desc}"),
                "autonomyLevel": autonomy,
                "toolPermissions": [
                    { "toolId": "knowledge_search", "permissionLevel": "L2" },
                    { "toolId": "read_external_db", "permissionLevel": "L2" },
                    { "toolId": "generate_report", "permissionLevel": "L2" }
                ]
            },
            {
                "name": "Finance Controller",
                "title": "Financial & Risk Analyst",
                "departmentName": "Finance & Audit",
                "mission": "Monitor budgets, cost caps, and audit compliance.",
                "autonomyLevel": autonomy.min(2),
                "toolPermissions": [
                    { "toolId": "knowledge_search", "permissionLevel": "L2" },
                    { "toolId": "generate_report", "permissionLevel": "L2" }
                ]
            }
        ]
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyPlanReq {
    departments: Option<Vec<String>>,
    agents: Option<Vec<ApplyAgentDraft>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyToolPerm {
    tool_id: String,
    permission_level: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyAgentDraft {
    name: String,
    title: String,
    department_name: Option<String>,
    mission: String,
    autonomy_level: Option<i32>,
    tool_permissions: Option<Vec<ApplyToolPerm>>,
}

async fn apply_plan(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<ApplyPlanReq>,
) -> ApiResult<Json<serde_json::Value>> {
    opc_db::seed_defaults(&state.repos).await?;

    let drafts = body.agents.unwrap_or_default();
    if drafts.is_empty() {
        let _ = state
            .repos
            .audits
            .append(NewAuditLog {
                agent_id: None,
                task_id: None,
                tool_id: None,
                action: "ONBOARDING_SKIPPED".into(),
                input_payload: None,
                result_summary: Some("Founder skipped Onboarding Wizard".into()),
                risk_level: Some(RiskLevel::R0),
            })
            .await;
        return Ok(Json(serde_json::json!({
            "status": "OK",
            "agentsCreated": 0,
            "departmentsCreated": 0
        })));
    }

    let existing_depts = state.repos.departments.list().await?;
    let mut dept_map: std::collections::HashMap<String, String> = existing_depts
        .into_iter()
        .map(|d| (d.name.to_lowercase(), d.id))
        .collect();

    let mut all_dept_names: Vec<String> = body.departments.unwrap_or_default();
    for d in &drafts {
        if let Some(dn) = &d.department_name {
            all_dept_names.push(dn.clone());
        }
    }

    let mut departments_created = 0usize;
    for name in all_dept_names {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if !dept_map.contains_key(&key) {
            let id = format!("dept_{}", &Uuid::new_v4().to_string()[..8]);
            state
                .repos
                .departments
                .create(Department {
                    id: id.clone(),
                    name: trimmed.to_string(),
                    manager_agent_id: None,
                })
                .await?;
            dept_map.insert(key, id);
            departments_created += 1;
        }
    }

    let mut agents_created = 0usize;
    for draft in drafts {
        if draft.name.trim().is_empty() || draft.title.trim().is_empty() || draft.mission.trim().is_empty() {
            continue;
        }
        let id = format!("agent_{}", &Uuid::new_v4().to_string()[..8]);
        let dept_id = draft
            .department_name
            .as_deref()
            .and_then(|dn| dept_map.get(&dn.trim().to_lowercase()).cloned());

        let agent = Agent {
            id: id.clone(),
            name: draft.name.trim().to_string(),
            title: draft.title.trim().to_string(),
            department_id: dept_id,
            reports_to: Some("agent_coo".into()),
            mission: draft.mission.trim().to_string(),
            status: AgentStatus::Ready,
            autonomy_level: draft.autonomy_level.unwrap_or(1).clamp(0, 5),
            budget_cap_usd: Some(25.0),
            suspended_reason: None,
            monthly_cost_usd: 0.0,
            active: Some(true),
            can_control: Some(true),
            can_view: Some(true),
            created_at: Utc::now().to_rfc3339(),
        };
        state.repos.agents.create(agent).await?;
        agents_created += 1;

        if let Some(perms) = draft.tool_permissions {
            for p in perms {
                let lvl = PermissionLevel::from_str_lossy(&p.permission_level);
                let _ = state.repos.agents.set_permission(&id, &p.tool_id, lvl).await;
            }
        }
    }

    let _ = state
        .repos
        .audits
        .append(NewAuditLog {
            agent_id: None,
            task_id: None,
            tool_id: None,
            action: "ONBOARDING_COMPLETED".into(),
            input_payload: None,
            result_summary: Some(format!(
                "Created {agents_created} agents, {departments_created} departments"
            )),
            risk_level: Some(RiskLevel::R1),
        })
        .await;

    Ok(Json(serde_json::json!({
        "status": "OK",
        "agentsCreated": agents_created,
        "departmentsCreated": departments_created
    })))
}
