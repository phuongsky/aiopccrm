use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::Utc;
use opc_core::{execute_founder_command, verify_totp_code};
use opc_types::{
    Agent, AgentStatus, CompanyEvent, CompanyEventType, DecisionStatus, Department,
    PermissionLevel, RiskLevel, TaskStatus,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};
use crate::middleware::{extract_totp_header, AuthedUser};
use crate::state::AppState;

// ---- /api/commands -------------------------------------------------------

pub fn commands_router() -> Router<AppState> {
    Router::new().route("/", post(run_command))
}

#[derive(Deserialize)]
struct CommandRequest {
    command: Option<String>,
    input: Option<String>,
}

async fn run_command(
    State(state): State<AppState>,
    AuthedUser(claims): AuthedUser,
    Json(body): Json<CommandRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let raw = body
        .command
        .or(body.input)
        .ok_or_else(|| ApiError::BadRequest("Missing 'command' or 'input'".into()))?;
    let llm_cfg = state.llm_cfg.read().await.clone();
    let res = execute_founder_command(
        &state.repos,
        &state.events,
        &llm_cfg,
        &state.config.exports_dir,
        &raw,
        &claims.email,
    )
    .await
    .map_err(ApiError::BadRequest)?;
    Ok(Json(serde_json::to_value(res).unwrap_or_default()))
}

// ---- /api/decisions ------------------------------------------------------

pub fn decisions_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_decisions))
        .route("/{id}/approve", post(approve_decision))
        .route("/{id}/reject", post(reject_decision))
}

#[derive(Deserialize)]
struct DecisionQuery {
    status: Option<String>,
}

async fn list_decisions(
    State(state): State<AppState>,
    _user: AuthedUser,
    Query(q): Query<DecisionQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let status = q.status.as_deref().map(DecisionStatus::from_str_lossy);
    let items = state.repos.decisions.list(status).await?;
    Ok(Json(serde_json::to_value(items).unwrap_or_default()))
}

async fn approve_decision(
    State(state): State<AppState>,
    AuthedUser(claims): AuthedUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let pkg = state
        .repos
        .decisions
        .find_by_id(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Decision {id}")))?;

    if pkg.risk_level >= RiskLevel::R3 {
        if let Some(founder) = state.repos.founders.find_by_id(&claims.sub).await? {
            if founder.totp_enabled {
                let code = extract_totp_header(&headers).ok_or_else(|| {
                    ApiError::Forbidden("X-TOTP-Code header required for high-risk decision".into())
                })?;
                let secret = founder.totp_secret.as_deref().unwrap_or_default();
                let ok = verify_totp_code(secret, &code)
                    .map_err(|e| ApiError::Internal(e.to_string()))?;
                if !ok {
                    return Err(ApiError::Forbidden("Invalid X-TOTP-Code".into()));
                }
            }
        }
    }

    let now = Utc::now().to_rfc3339();
    let updated = state
        .repos
        .decisions
        .update_status(&id, DecisionStatus::Approved, &now)
        .await?;

    let mut tool_result = None;
    if let (Some(agent_id), Some(tool_id)) = (&updated.agent_id, &updated.tool_id) {
        let params: serde_json::Value = updated
            .params_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let res = state
            .gateway
            .execute_tool(agent_id, updated.task_id.as_deref(), tool_id, params, true)
            .await;
        tool_result = Some(res);
    }

    if let Some(task_id) = &updated.task_id {
        if let Ok(t) = state
            .repos
            .tasks
            .update_status(task_id, TaskStatus::Completed, Some("Approved by Founder"), Some(&now))
            .await
        {
            let _ = state.events.send(CompanyEvent {
                event_type: CompanyEventType::TaskUpdated,
                payload: serde_json::to_value(&t).unwrap_or_default(),
            });
        }
    }

    Ok(Json(serde_json::json!({
        "decision": updated,
        "toolResult": tool_result
    })))
}

async fn reject_decision(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let now = Utc::now().to_rfc3339();
    let updated = state
        .repos
        .decisions
        .update_status(&id, DecisionStatus::Rejected, &now)
        .await?;
    if let Some(task_id) = &updated.task_id {
        let _ = state
            .repos
            .tasks
            .update_status(task_id, TaskStatus::Blocked, Some("Decision rejected by Founder"), None)
            .await;
    }
    Ok(Json(serde_json::json!({ "decision": updated })))
}

// ---- /api/agents ---------------------------------------------------------

pub fn agents_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_agents).post(create_agent))
        .route("/{id}", get(get_agent).patch(update_agent))
        .route("/{id}/fire", post(fire_agent))
        .route("/{id}/rehire", post(rehire_agent))
        .route("/{id}/tasks", get(agent_tasks))
        .route("/{id}/audit-logs", get(agent_audit_logs))
        .route("/{id}/budget", patch(update_agent_budget))
        .route("/{id}/reset-cost", post(reset_agent_cost))
        .route("/{id}/permissions", post(set_agent_permission))
        .route("/{id}/permissions/{toolId}", delete(delete_agent_permission))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentListQuery {
    include_inactive: Option<bool>,
}

async fn list_agents(
    State(state): State<AppState>,
    _user: AuthedUser,
    Query(q): Query<AgentListQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let agents = state
        .repos
        .agents
        .list(q.include_inactive.unwrap_or(false))
        .await?;
    Ok(Json(serde_json::to_value(agents).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAgentReq {
    name: String,
    title: String,
    department_id: Option<String>,
    reports_to: Option<String>,
    mission: String,
    autonomy_level: Option<i32>,
    budget_cap_usd: Option<f64>,
}

async fn create_agent(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<CreateAgentReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let agent = Agent {
        id: format!("agent_{}", &Uuid::new_v4().to_string()[..8]),
        name: body.name,
        title: body.title,
        department_id: body.department_id,
        reports_to: body.reports_to,
        mission: body.mission,
        status: AgentStatus::Ready,
        autonomy_level: body.autonomy_level.unwrap_or(1),
        budget_cap_usd: body.budget_cap_usd,
        suspended_reason: None,
        monthly_cost_usd: 0.0,
        active: Some(true),
        can_control: Some(true),
        can_view: Some(true),
        created_at: Utc::now().to_rfc3339(),
    };
    let created = state.repos.agents.create(agent).await?;
    Ok(Json(serde_json::json!({ "agent": created })))
}

async fn get_agent(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let agent = state
        .repos
        .agents
        .find_by_id(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Agent {id}")))?;
    let permissions = state.repos.agents.list_permissions(&id).await?;
    let tools = state.repos.tools.list().await?;
    let tool_map: std::collections::HashMap<String, _> =
        tools.into_iter().map(|t| (t.id.clone(), t)).collect();
    let enriched_permissions: Vec<serde_json::Value> = permissions
        .into_iter()
        .map(|p| {
            let tool_val = match tool_map.get(&p.tool_id) {
                Some(t) => serde_json::to_value(t).unwrap_or_default(),
                None => serde_json::json!({
                    "id": p.tool_id,
                    "name": p.tool_id,
                    "description": null,
                    "riskLevel": "R1",
                    "requiresApproval": false
                }),
            };
            serde_json::json!({
                "agentId": p.agent_id,
                "toolId": p.tool_id,
                "permissionLevel": p.permission_level,
                "tool": tool_val
            })
        })
        .collect();
    let tasks = state.repos.tasks.list_by_agent(&id).await?;
    let audits = state.repos.audits.list(Some(&id), None, 5000).await?;
    let departments = state.repos.departments.list().await?;

    let mut tasks_by_status: std::collections::HashMap<&'static str, i64> =
        std::collections::HashMap::new();
    for t in &tasks {
        *tasks_by_status.entry(t.status.as_str()).or_insert(0) += 1;
    }

    let mut audit_by_action: std::collections::HashMap<String, i64> =
        std::collections::HashMap::new();
    for a in &audits {
        *audit_by_action.entry(a.action.clone()).or_insert(0) += 1;
    }

    let department = agent
        .department_id
        .as_deref()
        .and_then(|did| departments.into_iter().find(|d| d.id == did));

    let mut obj = match serde_json::to_value(&agent) {
        Ok(serde_json::Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    obj.insert("department".to_string(), serde_json::to_value(department).unwrap_or(serde_json::Value::Null));
    obj.insert("toolPermissions".to_string(), serde_json::Value::Array(enriched_permissions));
    obj.insert("canView".to_string(), serde_json::Value::Bool(true));
    obj.insert("canControl".to_string(), serde_json::Value::Bool(true));
    obj.insert(
        "stats".to_string(),
        serde_json::json!({
            "tasksByStatus": tasks_by_status,
            "auditByAction": audit_by_action,
            "totalAuditEntries": audits.len(),
        }),
    );

    Ok(Json(serde_json::Value::Object(obj)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAgentReq {
    name: Option<String>,
    title: Option<String>,
    mission: Option<String>,
    status: Option<AgentStatus>,
    autonomy_level: Option<i32>,
}

async fn update_agent(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateAgentReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .agents
        .update_fields(
            &id,
            body.name.as_deref(),
            body.title.as_deref(),
            body.mission.as_deref(),
            body.status,
            body.autonomy_level,
            None,
            None,
        )
        .await?;
    Ok(Json(serde_json::json!({ "agent": updated })))
}

async fn fire_agent(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .agents
        .set_active(&id, false, AgentStatus::Suspended, Some("Fired by Founder"))
        .await?;
    Ok(Json(serde_json::json!({ "agent": updated })))
}

async fn rehire_agent(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .agents
        .set_active(&id, true, AgentStatus::Ready, None)
        .await?;
    Ok(Json(serde_json::json!({ "agent": updated })))
}

async fn agent_tasks(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let tasks = state.repos.tasks.list_by_agent(&id).await?;
    Ok(Json(serde_json::to_value(tasks).unwrap_or_default()))
}

async fn agent_audit_logs(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let logs = state.repos.audits.list(Some(&id), None, 100).await?;
    Ok(Json(serde_json::to_value(logs).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BudgetReq {
    budget_cap_usd: Option<f64>,
}

async fn update_agent_budget(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<BudgetReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .agents
        .update_budget_cap(&id, body.budget_cap_usd)
        .await?;
    Ok(Json(serde_json::json!({ "agent": updated })))
}

async fn reset_agent_cost(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state.repos.agents.reset_cost(&id).await?;
    Ok(Json(serde_json::json!({ "agent": updated })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPermReq {
    tool_id: String,
    permission_level: PermissionLevel,
}

async fn set_agent_permission(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<SetPermReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let perm = state
        .repos
        .agents
        .set_permission(&id, &body.tool_id, body.permission_level)
        .await?;
    Ok(Json(serde_json::json!({ "permission": perm })))
}

async fn delete_agent_permission(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path((id, tool_id)): Path<(String, String)>,
) -> ApiResult<Json<serde_json::Value>> {
    state.repos.agents.delete_permission(&id, &tool_id).await?;
    Ok(Json(serde_json::json!({ "deleted": true })))
}

// ---- /api/departments ----------------------------------------------------

pub fn departments_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_departments).post(create_department))
        .route("/{id}", patch(update_department))
}

async fn list_departments(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let departments = state.repos.departments.list().await?;
    Ok(Json(serde_json::to_value(departments).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateDeptReq {
    id: Option<String>,
    name: String,
    manager_agent_id: Option<String>,
}

async fn create_department(
    State(state): State<AppState>,
    _user: AuthedUser,
    Json(body): Json<CreateDeptReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let dept = Department {
        id: body
            .id
            .unwrap_or_else(|| format!("dept_{}", &Uuid::new_v4().to_string()[..8])),
        name: body.name,
        manager_agent_id: body.manager_agent_id,
    };
    let created = state.repos.departments.create(dept).await?;
    Ok(Json(serde_json::json!({ "department": created })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateDeptReq {
    name: Option<String>,
    manager_agent_id: Option<String>,
}

async fn update_department(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateDeptReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .departments
        .update(
            &id,
            body.name.as_deref(),
            body.manager_agent_id.as_deref().map(Some),
        )
        .await?;
    Ok(Json(serde_json::json!({ "department": updated })))
}

// ---- /api/tasks ----------------------------------------------------------

pub fn tasks_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_tasks))
        .route("/trash/list", get(list_trash))
        .route("/trash/count", get(count_trash))
        .route("/trash/empty", post(empty_trash))
        .route("/trash/all", post(trash_all))
        .route("/{id}", get(get_task).delete(delete_task))
        .route("/{id}/internal-review", post(internal_review))
        .route("/{id}/requeue", post(requeue_task))
        .route("/{id}/notify", post(notify_task))
        .route("/{id}/deliverable", patch(update_deliverable))
        .route("/{id}/trash", post(trash_task))
        .route("/{id}/restore", post(restore_task))
}

#[derive(Deserialize)]
struct TaskQuery {
    status: Option<String>,
}

async fn list_tasks(
    State(state): State<AppState>,
    _user: AuthedUser,
    Query(q): Query<TaskQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let status = q.status.as_deref().map(TaskStatus::from_str_lossy);
    let tasks = state.repos.tasks.list(status, true).await?;
    Ok(Json(serde_json::to_value(tasks).unwrap_or_default()))
}

async fn list_trash(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let tasks = state.repos.tasks.list(Some(TaskStatus::Trash), false).await?;
    Ok(Json(serde_json::to_value(tasks).unwrap_or_default()))
}

async fn count_trash(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let count = state.repos.tasks.count_trash().await?;
    Ok(Json(serde_json::json!({ "count": count })))
}

async fn empty_trash(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let deleted = state.repos.tasks.empty_trash().await?;
    Ok(Json(serde_json::json!({ "deleted": deleted })))
}

async fn trash_all(
    State(state): State<AppState>,
    _user: AuthedUser,
) -> ApiResult<Json<serde_json::Value>> {
    let moved = state.repos.tasks.trash_all_non_trash().await?;
    Ok(Json(serde_json::json!({ "moved": moved })))
}

async fn get_task(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let task = state
        .repos
        .tasks
        .find_by_id(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Task {id}")))?;
    Ok(Json(serde_json::to_value(task).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InternalReviewReq {
    decision: String,
    notes: Option<String>,
}

async fn internal_review(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<InternalReviewReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let next_status = if body.decision.eq_ignore_ascii_case("approve") {
        TaskStatus::Completed
    } else {
        TaskStatus::Assigned
    };
    let updated = state
        .repos
        .tasks
        .update_internal_review(&id, next_status, body.notes.as_deref(), Some("none"))
        .await?;
    let _ = state.events.send(CompanyEvent {
        event_type: CompanyEventType::TaskUpdated,
        payload: serde_json::to_value(&updated).unwrap_or_default(),
    });
    Ok(Json(serde_json::json!({ "task": updated })))
}

async fn requeue_task(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .tasks
        .update_status(&id, TaskStatus::Assigned, None, None)
        .await?;
    let _ = state.events.send(CompanyEvent {
        event_type: CompanyEventType::TaskUpdated,
        payload: serde_json::to_value(&updated).unwrap_or_default(),
    });
    Ok(Json(serde_json::json!({ "task": updated })))
}

async fn notify_task(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let task = state
        .repos
        .tasks
        .find_by_id(&id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("Task {id}")))?;
    let prefs = state.notification_prefs.read().await.clone();
    let results = state
        .notifier
        .dispatch(&prefs, &format!("Task [{}] {}: {:?}", task.id, task.title, task.status))
        .await;
    Ok(Json(serde_json::json!({ "results": results })))
}

#[derive(Deserialize)]
struct DeliverableReq {
    result: String,
}

async fn update_deliverable(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
    Json(body): Json<DeliverableReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state.repos.tasks.update_deliverable(&id, &body.result).await?;
    Ok(Json(serde_json::json!({ "task": updated })))
}

async fn trash_task(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .tasks
        .update_status(&id, TaskStatus::Trash, None, None)
        .await?;
    Ok(Json(serde_json::json!({ "task": updated })))
}

async fn restore_task(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let updated = state
        .repos
        .tasks
        .update_status(&id, TaskStatus::Assigned, None, None)
        .await?;
    Ok(Json(serde_json::json!({ "task": updated })))
}

async fn delete_task(
    State(state): State<AppState>,
    _user: AuthedUser,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    state.repos.tasks.delete(&id).await?;
    Ok(Json(serde_json::json!({ "deleted": true })))
}
