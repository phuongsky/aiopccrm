use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use opc_types::{
    Agent, AgentStatus, AgentToolPermission, AuditLogEntry, CompanySettings, DecisionPackage,
    DecisionStatus, Department, KnowledgeDocument, PermissionLevel, RiskLevel, SystemLookup, Task,
    TaskStatus, ToolDefinition,
};
use sqlx::{FromRow, Row, SqlitePool};

use crate::error::{DbError, DbResult};
use crate::repos::*;

const SQLITE_INIT_SQL: &str = include_str!("../migrations/sqlite/001_init.sql");

#[derive(Clone)]
pub struct SqliteStore {
    pub pool: SqlitePool,
}

impl SqliteStore {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn migrate(&self) -> DbResult<()> {
        for stmt in SQLITE_INIT_SQL.split(';') {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            sqlx::query(trimmed).execute(&self.pool).await?;
        }
        self.self_heal().await?;
        Ok(())
    }

    /// Idempotently repairs legacy SQLite tables by adding columns introduced in
    /// newer schema revisions (matching Node's startup `selfHealDb`).
    pub async fn self_heal(&self) -> DbResult<()> {
        const EXPECTED_COLUMNS: &[(&str, &str, &str)] = &[
            ("company_settings", "logo_url", "TEXT"),
            ("company_settings", "tax_code", "TEXT"),
            ("company_settings", "address", "TEXT"),
            ("company_settings", "contact_email", "TEXT"),
            ("company_settings", "contact_phone", "TEXT"),
            ("company_settings", "updated_at", "TEXT"),
            ("decision_packages", "priority", "TEXT DEFAULT 'normal'"),
            ("decision_packages", "risk_level", "TEXT DEFAULT 'low'"),
            ("decision_packages", "estimated_cost_usd", "REAL DEFAULT 0"),
            ("founders", "role", "TEXT NOT NULL DEFAULT 'founder'"),
        ];

        for &(table, column, col_def) in EXPECTED_COLUMNS {
            let pragma_sql = format!("PRAGMA table_info({table})");
            let rows = sqlx::query(&pragma_sql).fetch_all(&self.pool).await?;
            if rows.is_empty() {
                continue;
            }
            let has_col = rows.iter().any(|row| {
                row.try_get::<String, _>("name")
                    .map(|n| n.eq_ignore_ascii_case(column))
                    .unwrap_or(false)
            });
            if !has_col {
                let alter_sql = format!("ALTER TABLE {table} ADD COLUMN {column} {col_def}");
                sqlx::query(&alter_sql).execute(&self.pool).await?;
            }
        }
        Ok(())
    }

    pub fn into_repositories(self) -> Repositories {
        let store = Arc::new(self);
        Repositories {
            departments: store.clone(),
            agents: store.clone(),
            tools: store.clone(),
            tasks: store.clone(),
            decisions: store.clone(),
            audits: store.clone(),
            founders: store.clone(),
            knowledge: store.clone(),
            settings: store.clone(),
            lookups: store,
        }
    }
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

// ---- Row Mappers ---------------------------------------------------------

#[derive(FromRow)]
struct DeptRow {
    id: String,
    name: String,
    manager_agent_id: Option<String>,
}

impl From<DeptRow> for Department {
    fn from(r: DeptRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            manager_agent_id: r.manager_agent_id,
        }
    }
}

#[derive(FromRow)]
struct AgentRow {
    id: String,
    name: String,
    title: String,
    department_id: Option<String>,
    reports_to: Option<String>,
    mission: String,
    status: String,
    autonomy_level: i32,
    budget_cap_usd: Option<f64>,
    suspended_reason: Option<String>,
    monthly_cost_usd: f64,
    active: i32,
    created_at: String,
}

impl From<AgentRow> for Agent {
    fn from(r: AgentRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            title: r.title,
            department_id: r.department_id,
            reports_to: r.reports_to,
            mission: r.mission,
            status: AgentStatus::from_str_lossy(&r.status),
            autonomy_level: r.autonomy_level,
            budget_cap_usd: r.budget_cap_usd,
            suspended_reason: r.suspended_reason,
            monthly_cost_usd: r.monthly_cost_usd,
            active: Some(r.active != 0),
            can_control: None,
            can_view: None,
            created_at: r.created_at,
        }
    }
}

#[derive(FromRow)]
struct ToolRow {
    id: String,
    name: String,
    description: Option<String>,
    risk_level: String,
    requires_approval: i32,
}

impl From<ToolRow> for ToolDefinition {
    fn from(r: ToolRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            description: r.description,
            risk_level: RiskLevel::from_str_lossy(&r.risk_level),
            requires_approval: r.requires_approval != 0,
        }
    }
}

#[derive(FromRow)]
struct PermRow {
    agent_id: String,
    tool_id: String,
    permission_level: String,
}

#[derive(FromRow)]
struct TaskRow {
    id: String,
    parent_task_id: Option<String>,
    title: String,
    objective: String,
    assigned_to: Option<String>,
    status: String,
    risk_level: String,
    review_needed_by_role: String,
    internal_review_notes: Option<String>,
    result: Option<String>,
    created_by: String,
    created_at: String,
    completed_at: Option<String>,
}

impl From<TaskRow> for Task {
    fn from(r: TaskRow) -> Self {
        Self {
            id: r.id,
            parent_task_id: r.parent_task_id,
            title: r.title,
            objective: r.objective,
            assigned_to: r.assigned_to,
            status: TaskStatus::from_str_lossy(&r.status),
            risk_level: RiskLevel::from_str_lossy(&r.risk_level),
            review_needed_by_role: Some(r.review_needed_by_role),
            internal_review_notes: r.internal_review_notes,
            result: r.result,
            created_by: r.created_by,
            created_at: r.created_at,
            completed_at: r.completed_at,
        }
    }
}

#[derive(FromRow)]
struct DecisionRow {
    id: String,
    task_id: Option<String>,
    agent_id: Option<String>,
    decision_title: String,
    reason: String,
    evidence: Option<String>,
    risk_level: String,
    ai_recommendation: Option<String>,
    confidence_score: Option<f64>,
    options_json: Option<String>,
    tool_id: Option<String>,
    params_json: Option<String>,
    status: String,
    created_at: Option<String>,
    decided_at: Option<String>,
}

impl From<DecisionRow> for DecisionPackage {
    fn from(r: DecisionRow) -> Self {
        let options: Vec<String> = r
            .options_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        Self {
            id: r.id,
            task_id: r.task_id,
            agent_id: r.agent_id,
            decision_title: r.decision_title,
            reason: r.reason,
            evidence: r.evidence,
            risk_level: RiskLevel::from_str_lossy(&r.risk_level),
            ai_recommendation: r.ai_recommendation,
            confidence_score: r.confidence_score,
            options,
            tool_id: r.tool_id,
            params_json: r.params_json,
            status: DecisionStatus::from_str_lossy(&r.status),
            created_at: r.created_at,
            decided_at: r.decided_at,
        }
    }
}

#[derive(FromRow)]
struct AuditRow {
    id: i64,
    agent_id: Option<String>,
    task_id: Option<String>,
    tool_id: Option<String>,
    action: String,
    input_payload: Option<String>,
    result_summary: Option<String>,
    risk_level: Option<String>,
    timestamp: String,
}

impl From<AuditRow> for AuditLogEntry {
    fn from(r: AuditRow) -> Self {
        Self {
            id: r.id,
            agent_id: r.agent_id,
            task_id: r.task_id,
            tool_id: r.tool_id,
            action: r.action,
            input_payload: r.input_payload.and_then(|s| serde_json::from_str(&s).ok()),
            result_summary: r.result_summary,
            risk_level: r.risk_level.as_deref().map(RiskLevel::from_str_lossy),
            timestamp: r.timestamp,
        }
    }
}

#[derive(FromRow)]
struct FounderRow {
    id: String,
    email: String,
    password_hash: String,
    role: String,
    totp_secret: Option<String>,
    totp_enabled: i32,
    created_at: String,
}

impl From<FounderRow> for FounderRecord {
    fn from(r: FounderRow) -> Self {
        Self {
            id: r.id,
            email: r.email,
            password_hash: r.password_hash,
            role: r.role,
            totp_secret: r.totp_secret,
            totp_enabled: r.totp_enabled != 0,
            created_at: r.created_at,
        }
    }
}

#[derive(FromRow)]
struct KnowledgeDocRow {
    document_id: String,
    title: String,
    source: Option<String>,
    chunk_count: i64,
    created_at: String,
}

#[derive(FromRow)]
struct KnowledgeChunkRow {
    id: String,
    document_id: String,
    title: String,
    content: String,
    embedding: String,
    source: Option<String>,
    created_at: String,
}

#[derive(FromRow)]
struct SettingsRow {
    id: String,
    monthly_budget_cap_usd: Option<f64>,
    llm_provider: Option<String>,
    gemini_api_key: Option<String>,
    openai_api_key: Option<String>,
    anthropic_api_key: Option<String>,
    custom_llm_url: Option<String>,
    custom_llm_api_key: Option<String>,
    orchestrator_model: Option<String>,
    embedding_api_key: Option<String>,
    temperature: Option<f64>,
    updated_at: String,
}

#[derive(FromRow)]
struct LookupRow {
    id: String,
    category: String,
    raw_code: i32,
    standard_key: String,
    display_name: String,
    description: Option<String>,
    is_active: i32,
    updated_at: String,
}

impl From<LookupRow> for SystemLookup {
    fn from(r: LookupRow) -> Self {
        Self {
            id: r.id,
            category: r.category,
            raw_code: r.raw_code,
            standard_key: r.standard_key,
            display_name: r.display_name,
            description: r.description,
            is_active: r.is_active != 0,
            updated_at: r.updated_at,
        }
    }
}

// ---- Trait Implementations -----------------------------------------------

#[async_trait]
impl DepartmentRepo for SqliteStore {
    async fn list(&self) -> DbResult<Vec<Department>> {
        let rows: Vec<DeptRow> =
            sqlx::query_as("SELECT id, name, manager_agent_id FROM departments ORDER BY name ASC")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn create(&self, dept: Department) -> DbResult<Department> {
        sqlx::query("INSERT INTO departments (id, name, manager_agent_id) VALUES (?, ?, ?)")
            .bind(&dept.id)
            .bind(&dept.name)
            .bind(&dept.manager_agent_id)
            .execute(&self.pool)
            .await?;
        Ok(dept)
    }

    async fn update(
        &self,
        id: &str,
        name: Option<&str>,
        manager_agent_id: Option<Option<&str>>,
    ) -> DbResult<Department> {
        let existing: Option<DeptRow> =
            sqlx::query_as("SELECT id, name, manager_agent_id FROM departments WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        let mut current: Department = existing
            .ok_or_else(|| DbError::NotFound(format!("Department {id}")))?
            .into();
        if let Some(n) = name {
            current.name = n.to_string();
        }
        if let Some(m) = manager_agent_id {
            current.manager_agent_id = m.map(ToString::to_string);
        }
        sqlx::query("UPDATE departments SET name = ?, manager_agent_id = ? WHERE id = ?")
            .bind(&current.name)
            .bind(&current.manager_agent_id)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(current)
    }
}

#[async_trait]
impl AgentRepo for SqliteStore {
    async fn list(&self, include_inactive: bool) -> DbResult<Vec<Agent>> {
        let sql = if include_inactive {
            "SELECT id, name, title, department_id, reports_to, mission, status, autonomy_level, budget_cap_usd, suspended_reason, monthly_cost_usd, active, created_at FROM agents ORDER BY created_at ASC"
        } else {
            "SELECT id, name, title, department_id, reports_to, mission, status, autonomy_level, budget_cap_usd, suspended_reason, monthly_cost_usd, active, created_at FROM agents WHERE active = 1 ORDER BY created_at ASC"
        };
        let rows: Vec<AgentRow> = sqlx::query_as(sql).fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find_by_id(&self, id: &str) -> DbResult<Option<Agent>> {
        let row: Option<AgentRow> = sqlx::query_as(
            "SELECT id, name, title, department_id, reports_to, mission, status, autonomy_level, budget_cap_usd, suspended_reason, monthly_cost_usd, active, created_at FROM agents WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn create(&self, agent: Agent) -> DbResult<Agent> {
        let active_int = if agent.active.unwrap_or(true) { 1 } else { 0 };
        sqlx::query(
            "INSERT INTO agents (id, name, title, department_id, reports_to, mission, status, autonomy_level, budget_cap_usd, suspended_reason, monthly_cost_usd, active, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&agent.id)
        .bind(&agent.name)
        .bind(&agent.title)
        .bind(&agent.department_id)
        .bind(&agent.reports_to)
        .bind(&agent.mission)
        .bind(agent.status.as_str())
        .bind(agent.autonomy_level)
        .bind(agent.budget_cap_usd)
        .bind(&agent.suspended_reason)
        .bind(agent.monthly_cost_usd)
        .bind(active_int)
        .bind(&agent.created_at)
        .execute(&self.pool)
        .await?;
        Ok(agent)
    }

    async fn update_fields(
        &self,
        id: &str,
        name: Option<&str>,
        title: Option<&str>,
        mission: Option<&str>,
        status: Option<AgentStatus>,
        autonomy_level: Option<i32>,
        department_id: Option<Option<&str>>,
        reports_to: Option<Option<&str>>,
    ) -> DbResult<Agent> {
        let mut agent = AgentRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Agent {id}")))?;
        if let Some(v) = name {
            agent.name = v.to_string();
        }
        if let Some(v) = title {
            agent.title = v.to_string();
        }
        if let Some(v) = mission {
            agent.mission = v.to_string();
        }
        if let Some(v) = status {
            agent.status = v;
        }
        if let Some(v) = autonomy_level {
            agent.autonomy_level = v;
        }
        if let Some(v) = department_id {
            agent.department_id = v.map(ToString::to_string);
        }
        if let Some(v) = reports_to {
            agent.reports_to = v.map(ToString::to_string);
        }

        sqlx::query(
            "UPDATE agents SET name = ?, title = ?, mission = ?, status = ?, autonomy_level = ?, department_id = ?, reports_to = ? WHERE id = ?",
        )
        .bind(&agent.name)
        .bind(&agent.title)
        .bind(&agent.mission)
        .bind(agent.status.as_str())
        .bind(agent.autonomy_level)
        .bind(&agent.department_id)
        .bind(&agent.reports_to)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(agent)
    }

    async fn set_active(
        &self,
        id: &str,
        active: bool,
        status: AgentStatus,
        suspended_reason: Option<&str>,
    ) -> DbResult<Agent> {
        sqlx::query("UPDATE agents SET active = ?, status = ?, suspended_reason = ? WHERE id = ?")
            .bind(if active { 1 } else { 0 })
            .bind(status.as_str())
            .bind(suspended_reason)
            .bind(id)
            .execute(&self.pool)
            .await?;
        AgentRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Agent {id}")))
    }

    async fn update_budget_cap(&self, id: &str, budget_cap_usd: Option<f64>) -> DbResult<Agent> {
        sqlx::query("UPDATE agents SET budget_cap_usd = ? WHERE id = ?")
            .bind(budget_cap_usd)
            .bind(id)
            .execute(&self.pool)
            .await?;
        AgentRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Agent {id}")))
    }

    async fn add_cost(&self, id: &str, delta_usd: f64) -> DbResult<Agent> {
        sqlx::query("UPDATE agents SET monthly_cost_usd = monthly_cost_usd + ? WHERE id = ?")
            .bind(delta_usd)
            .bind(id)
            .execute(&self.pool)
            .await?;
        AgentRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Agent {id}")))
    }

    async fn reset_cost(&self, id: &str) -> DbResult<Agent> {
        sqlx::query("UPDATE agents SET monthly_cost_usd = 0 WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        AgentRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Agent {id}")))
    }

    async fn reset_all_costs(&self) -> DbResult<u64> {
        let res = sqlx::query("UPDATE agents SET monthly_cost_usd = 0")
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    async fn list_permissions(&self, agent_id: &str) -> DbResult<Vec<AgentToolPermission>> {
        let rows: Vec<PermRow> = sqlx::query_as(
            "SELECT agent_id, tool_id, permission_level FROM agent_tool_permissions WHERE agent_id = ?",
        )
        .bind(agent_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| AgentToolPermission {
                agent_id: r.agent_id,
                tool_id: r.tool_id,
                permission_level: PermissionLevel::from_str_lossy(&r.permission_level),
            })
            .collect())
    }

    async fn get_permission(
        &self,
        agent_id: &str,
        tool_id: &str,
    ) -> DbResult<Option<PermissionLevel>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT permission_level FROM agent_tool_permissions WHERE agent_id = ? AND tool_id = ?",
        )
        .bind(agent_id)
        .bind(tool_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(lvl,)| PermissionLevel::from_str_lossy(&lvl)))
    }

    async fn set_permission(
        &self,
        agent_id: &str,
        tool_id: &str,
        level: PermissionLevel,
    ) -> DbResult<AgentToolPermission> {
        sqlx::query(
            "INSERT INTO agent_tool_permissions (agent_id, tool_id, permission_level) VALUES (?, ?, ?)
             ON CONFLICT(agent_id, tool_id) DO UPDATE SET permission_level = excluded.permission_level",
        )
        .bind(agent_id)
        .bind(tool_id)
        .bind(level.as_str())
        .execute(&self.pool)
        .await?;
        Ok(AgentToolPermission {
            agent_id: agent_id.to_string(),
            tool_id: tool_id.to_string(),
            permission_level: level,
        })
    }

    async fn delete_permission(&self, agent_id: &str, tool_id: &str) -> DbResult<()> {
        sqlx::query("DELETE FROM agent_tool_permissions WHERE agent_id = ? AND tool_id = ?")
            .bind(agent_id)
            .bind(tool_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl ToolRepo for SqliteStore {
    async fn list(&self) -> DbResult<Vec<ToolDefinition>> {
        let rows: Vec<ToolRow> = sqlx::query_as(
            "SELECT id, name, description, risk_level, requires_approval FROM tools ORDER BY id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find_by_id(&self, id: &str) -> DbResult<Option<ToolDefinition>> {
        let row: Option<ToolRow> = sqlx::query_as(
            "SELECT id, name, description, risk_level, requires_approval FROM tools WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn upsert(&self, tool: ToolDefinition) -> DbResult<ToolDefinition> {
        sqlx::query(
            "INSERT INTO tools (id, name, description, risk_level, requires_approval) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, description = excluded.description, risk_level = excluded.risk_level, requires_approval = excluded.requires_approval",
        )
        .bind(&tool.id)
        .bind(&tool.name)
        .bind(&tool.description)
        .bind(tool.risk_level.as_str())
        .bind(if tool.requires_approval { 1 } else { 0 })
        .execute(&self.pool)
        .await?;
        Ok(tool)
    }

    async fn delete(&self, id: &str) -> DbResult<()> {
        sqlx::query("DELETE FROM tools WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl TaskRepo for SqliteStore {
    async fn list(&self, status: Option<TaskStatus>, exclude_trash: bool) -> DbResult<Vec<Task>> {
        let rows: Vec<TaskRow> = match (status, exclude_trash) {
            (Some(s), _) => {
                sqlx::query_as(
                    "SELECT id, parent_task_id, title, objective, assigned_to, status, risk_level, review_needed_by_role, internal_review_notes, result, created_by, created_at, completed_at FROM tasks WHERE status = ? ORDER BY created_at DESC",
                )
                .bind(s.as_str())
                .fetch_all(&self.pool)
                .await?
            }
            (None, true) => {
                sqlx::query_as(
                    "SELECT id, parent_task_id, title, objective, assigned_to, status, risk_level, review_needed_by_role, internal_review_notes, result, created_by, created_at, completed_at FROM tasks WHERE status != 'TRASH' ORDER BY created_at DESC",
                )
                .fetch_all(&self.pool)
                .await?
            }
            (None, false) => {
                sqlx::query_as(
                    "SELECT id, parent_task_id, title, objective, assigned_to, status, risk_level, review_needed_by_role, internal_review_notes, result, created_by, created_at, completed_at FROM tasks ORDER BY created_at DESC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn list_by_agent(&self, agent_id: &str) -> DbResult<Vec<Task>> {
        let rows: Vec<TaskRow> = sqlx::query_as(
            "SELECT id, parent_task_id, title, objective, assigned_to, status, risk_level, review_needed_by_role, internal_review_notes, result, created_by, created_at, completed_at FROM tasks WHERE assigned_to = ? AND status != 'TRASH' ORDER BY created_at DESC",
        )
        .bind(agent_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn count_trash(&self) -> DbResult<i64> {
        let (cnt,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tasks WHERE status = 'TRASH'")
            .fetch_one(&self.pool)
            .await?;
        Ok(cnt)
    }

    async fn find_by_id(&self, id: &str) -> DbResult<Option<Task>> {
        let row: Option<TaskRow> = sqlx::query_as(
            "SELECT id, parent_task_id, title, objective, assigned_to, status, risk_level, review_needed_by_role, internal_review_notes, result, created_by, created_at, completed_at FROM tasks WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn create(&self, task: NewTask) -> DbResult<Task> {
        let now = now_iso();
        sqlx::query(
            "INSERT INTO tasks (id, parent_task_id, title, objective, assigned_to, status, risk_level, review_needed_by_role, created_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&task.id)
        .bind(&task.parent_task_id)
        .bind(&task.title)
        .bind(&task.objective)
        .bind(&task.assigned_to)
        .bind(task.status.as_str())
        .bind(task.risk_level.as_str())
        .bind(&task.review_needed_by_role)
        .bind(&task.created_by)
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        TaskRepo::find_by_id(self, &task.id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Task {}", task.id)))
    }

    async fn claim_next_runnable(&self) -> DbResult<Option<Task>> {
        let mut tx = self.pool.begin().await?;
        let row: Option<TaskRow> = sqlx::query_as(
            "SELECT id, parent_task_id, title, objective, assigned_to, status, risk_level, review_needed_by_role, internal_review_notes, result, created_by, created_at, completed_at
             FROM tasks WHERE status IN ('NEW', 'ASSIGNED') AND assigned_to IS NOT NULL
             ORDER BY created_at ASC LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;

        let Some(task_row) = row else {
            tx.commit().await?;
            return Ok(None);
        };

        let now = now_iso();
        let res = sqlx::query(
            "UPDATE tasks SET status = 'RUNNING', updated_at = ? WHERE id = ? AND status IN ('NEW', 'ASSIGNED')",
        )
        .bind(&now)
        .bind(&task_row.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        if res.rows_affected() == 0 {
            return Ok(None);
        }
        let mut task: Task = task_row.into();
        task.status = TaskStatus::Running;
        Ok(Some(task))
    }

    async fn update_status(
        &self,
        id: &str,
        status: TaskStatus,
        result: Option<&str>,
        completed_at: Option<&str>,
    ) -> DbResult<Task> {
        let now = now_iso();
        sqlx::query(
            "UPDATE tasks SET status = ?, result = COALESCE(?, result), completed_at = COALESCE(?, completed_at), updated_at = ? WHERE id = ?",
        )
        .bind(status.as_str())
        .bind(result)
        .bind(completed_at)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        TaskRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Task {id}")))
    }

    async fn update_internal_review(
        &self,
        id: &str,
        status: TaskStatus,
        notes: Option<&str>,
        review_needed_by_role: Option<&str>,
    ) -> DbResult<Task> {
        let now = now_iso();
        sqlx::query(
            "UPDATE tasks SET status = ?, internal_review_notes = COALESCE(?, internal_review_notes), review_needed_by_role = COALESCE(?, review_needed_by_role), updated_at = ? WHERE id = ?",
        )
        .bind(status.as_str())
        .bind(notes)
        .bind(review_needed_by_role)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        TaskRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Task {id}")))
    }

    async fn update_deliverable(&self, id: &str, result: &str) -> DbResult<Task> {
        let now = now_iso();
        sqlx::query("UPDATE tasks SET result = ?, updated_at = ? WHERE id = ?")
            .bind(result)
            .bind(&now)
            .bind(id)
            .execute(&self.pool)
            .await?;
        TaskRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Task {id}")))
    }

    async fn trash_all_non_trash(&self) -> DbResult<u64> {
        let now = now_iso();
        let res = sqlx::query("UPDATE tasks SET status = 'TRASH', updated_at = ? WHERE status != 'TRASH'")
            .bind(&now)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    async fn empty_trash(&self) -> DbResult<u64> {
        let res = sqlx::query("DELETE FROM tasks WHERE status = 'TRASH'")
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    async fn delete(&self, id: &str) -> DbResult<()> {
        sqlx::query("DELETE FROM tasks WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl DecisionRepo for SqliteStore {
    async fn list(&self, status: Option<DecisionStatus>) -> DbResult<Vec<DecisionPackage>> {
        let rows: Vec<DecisionRow> = match status {
            Some(s) => {
                sqlx::query_as(
                    "SELECT id, task_id, agent_id, decision_title, reason, evidence, risk_level, ai_recommendation, confidence_score, options_json, tool_id, params_json, status, created_at, decided_at FROM decision_packages WHERE status = ? ORDER BY created_at DESC",
                )
                .bind(s.as_str())
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT id, task_id, agent_id, decision_title, reason, evidence, risk_level, ai_recommendation, confidence_score, options_json, tool_id, params_json, status, created_at, decided_at FROM decision_packages ORDER BY created_at DESC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn find_by_id(&self, id: &str) -> DbResult<Option<DecisionPackage>> {
        let row: Option<DecisionRow> = sqlx::query_as(
            "SELECT id, task_id, agent_id, decision_title, reason, evidence, risk_level, ai_recommendation, confidence_score, options_json, tool_id, params_json, status, created_at, decided_at FROM decision_packages WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn create(&self, pkg: NewDecisionPackage) -> DbResult<DecisionPackage> {
        let now = now_iso();
        let options_json = serde_json::to_string(&pkg.options).unwrap_or_else(|_| "[]".into());
        sqlx::query(
            "INSERT INTO decision_packages (id, task_id, agent_id, decision_title, reason, evidence, risk_level, ai_recommendation, confidence_score, options_json, tool_id, params_json, status, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'PENDING', ?)",
        )
        .bind(&pkg.id)
        .bind(&pkg.task_id)
        .bind(&pkg.agent_id)
        .bind(&pkg.decision_title)
        .bind(&pkg.reason)
        .bind(&pkg.evidence)
        .bind(pkg.risk_level.as_str())
        .bind(&pkg.ai_recommendation)
        .bind(pkg.confidence_score)
        .bind(&options_json)
        .bind(&pkg.tool_id)
        .bind(&pkg.params_json)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        DecisionRepo::find_by_id(self, &pkg.id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("DecisionPackage {}", pkg.id)))
    }

    async fn update_status(
        &self,
        id: &str,
        status: DecisionStatus,
        decided_at: &str,
    ) -> DbResult<DecisionPackage> {
        sqlx::query("UPDATE decision_packages SET status = ?, decided_at = ? WHERE id = ?")
            .bind(status.as_str())
            .bind(decided_at)
            .bind(id)
            .execute(&self.pool)
            .await?;
        DecisionRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("DecisionPackage {id}")))
    }
}

#[async_trait]
impl AuditRepo for SqliteStore {
    async fn append(&self, entry: NewAuditLog) -> DbResult<AuditLogEntry> {
        let now = now_iso();
        let payload_str = entry
            .input_payload
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        let risk_str = entry.risk_level.map(|r| r.as_str().to_string());

        let res = sqlx::query(
            "INSERT INTO audit_logs (agent_id, task_id, tool_id, action, input_payload, result_summary, risk_level, timestamp) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&entry.agent_id)
        .bind(&entry.task_id)
        .bind(&entry.tool_id)
        .bind(&entry.action)
        .bind(&payload_str)
        .bind(&entry.result_summary)
        .bind(&risk_str)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(AuditLogEntry {
            id: res.last_insert_rowid(),
            agent_id: entry.agent_id,
            task_id: entry.task_id,
            tool_id: entry.tool_id,
            action: entry.action,
            input_payload: entry.input_payload,
            result_summary: entry.result_summary,
            risk_level: entry.risk_level,
            timestamp: now,
        })
    }

    async fn list(
        &self,
        agent_id: Option<&str>,
        task_id: Option<&str>,
        limit: i64,
    ) -> DbResult<Vec<AuditLogEntry>> {
        let lim = limit.clamp(1, 500);
        let rows: Vec<AuditRow> = match (agent_id, task_id) {
            (Some(a), Some(t)) => {
                sqlx::query_as(
                    "SELECT id, agent_id, task_id, tool_id, action, input_payload, result_summary, risk_level, timestamp FROM audit_logs WHERE agent_id = ? AND task_id = ? ORDER BY id DESC LIMIT ?",
                )
                .bind(a)
                .bind(t)
                .bind(lim)
                .fetch_all(&self.pool)
                .await?
            }
            (Some(a), None) => {
                sqlx::query_as(
                    "SELECT id, agent_id, task_id, tool_id, action, input_payload, result_summary, risk_level, timestamp FROM audit_logs WHERE agent_id = ? ORDER BY id DESC LIMIT ?",
                )
                .bind(a)
                .bind(lim)
                .fetch_all(&self.pool)
                .await?
            }
            (None, Some(t)) => {
                sqlx::query_as(
                    "SELECT id, agent_id, task_id, tool_id, action, input_payload, result_summary, risk_level, timestamp FROM audit_logs WHERE task_id = ? ORDER BY id DESC LIMIT ?",
                )
                .bind(t)
                .bind(lim)
                .fetch_all(&self.pool)
                .await?
            }
            (None, None) => {
                sqlx::query_as(
                    "SELECT id, agent_id, task_id, tool_id, action, input_payload, result_summary, risk_level, timestamp FROM audit_logs ORDER BY id DESC LIMIT ?",
                )
                .bind(lim)
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }
}

#[async_trait]
impl FounderRepo for SqliteStore {
    async fn find_by_email(&self, email: &str) -> DbResult<Option<FounderRecord>> {
        let row: Option<FounderRow> = sqlx::query_as(
            "SELECT id, email, password_hash, role, totp_secret, totp_enabled, created_at FROM founders WHERE LOWER(email) = LOWER(?)",
        )
        .bind(email)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn find_by_id(&self, id: &str) -> DbResult<Option<FounderRecord>> {
        let row: Option<FounderRow> = sqlx::query_as(
            "SELECT id, email, password_hash, role, totp_secret, totp_enabled, created_at FROM founders WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    async fn list_all(&self) -> DbResult<Vec<FounderRecord>> {
        let rows: Vec<FounderRow> = sqlx::query_as(
            "SELECT id, email, password_hash, role, totp_secret, totp_enabled, created_at FROM founders ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn create(
        &self,
        id: &str,
        email: &str,
        password_hash: &str,
        role: &str,
    ) -> DbResult<FounderRecord> {
        let now = now_iso();
        sqlx::query(
            "INSERT INTO founders (id, email, password_hash, role, totp_enabled, created_at) VALUES (?, ?, ?, ?, 0, ?)",
        )
        .bind(id)
        .bind(email)
        .bind(password_hash)
        .bind(role)
        .bind(&now)
        .execute(&self.pool)
        .await?;
        FounderRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Founder {id}")))
    }

    async fn update_role(&self, id: &str, role: &str) -> DbResult<FounderRecord> {
        sqlx::query("UPDATE founders SET role = ? WHERE id = ?")
            .bind(role)
            .bind(id)
            .execute(&self.pool)
            .await?;
        FounderRepo::find_by_id(self, id)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("Founder {id}")))
    }

    async fn update_password(&self, id: &str, password_hash: &str) -> DbResult<()> {
        sqlx::query("UPDATE founders SET password_hash = ? WHERE id = ?")
            .bind(password_hash)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn update_totp(&self, id: &str, secret: Option<&str>, enabled: bool) -> DbResult<()> {
        sqlx::query("UPDATE founders SET totp_secret = ?, totp_enabled = ? WHERE id = ?")
            .bind(secret)
            .bind(if enabled { 1 } else { 0 })
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn delete(&self, id: &str) -> DbResult<()> {
        sqlx::query("DELETE FROM founders WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl KnowledgeRepo for SqliteStore {
    async fn list_documents(&self) -> DbResult<Vec<KnowledgeDocument>> {
        let rows: Vec<KnowledgeDocRow> = sqlx::query_as(
            "SELECT document_id, MAX(title) as title, MAX(source) as source, COUNT(*) as chunk_count, MIN(created_at) as created_at FROM knowledge_chunks GROUP BY document_id ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| KnowledgeDocument {
                document_id: r.document_id,
                title: r.title,
                source: r.source,
                chunk_count: r.chunk_count,
                created_at: r.created_at,
            })
            .collect())
    }

    async fn insert_chunks(&self, chunks: Vec<NewKnowledgeChunk>) -> DbResult<usize> {
        let now = now_iso();
        let count = chunks.len();
        for c in chunks {
            let emb_json = serde_json::to_string(&c.embedding).unwrap_or_else(|_| "[]".into());
            sqlx::query(
                "INSERT INTO knowledge_chunks (id, document_id, title, content, embedding, source, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&c.id)
            .bind(&c.document_id)
            .bind(&c.title)
            .bind(&c.content)
            .bind(&emb_json)
            .bind(&c.source)
            .bind(&now)
            .execute(&self.pool)
            .await?;
        }
        Ok(count)
    }

    async fn list_all_chunks(&self) -> DbResult<Vec<KnowledgeChunkRecord>> {
        let rows: Vec<KnowledgeChunkRow> = sqlx::query_as(
            "SELECT id, document_id, title, content, embedding, source, created_at FROM knowledge_chunks",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| KnowledgeChunkRecord {
                id: r.id,
                document_id: r.document_id,
                title: r.title,
                content: r.content,
                embedding: serde_json::from_str(&r.embedding).unwrap_or_default(),
                source: r.source,
                created_at: r.created_at,
            })
            .collect())
    }

    async fn delete_document(&self, document_id: &str) -> DbResult<u64> {
        let res = sqlx::query("DELETE FROM knowledge_chunks WHERE document_id = ?")
            .bind(document_id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }
}

#[async_trait]
impl SettingsRepo for SqliteStore {
    async fn get(&self) -> DbResult<CompanySettings> {
        let row: Option<SettingsRow> = sqlx::query_as(
            "SELECT id, monthly_budget_cap_usd, llm_provider, gemini_api_key, openai_api_key, anthropic_api_key, custom_llm_url, custom_llm_api_key, orchestrator_model, embedding_api_key, temperature, updated_at FROM company_settings WHERE id = 'singleton'",
        )
        .fetch_optional(&self.pool)
        .await?;

        if let Some(r) = row {
            Ok(CompanySettings {
                id: r.id,
                monthly_budget_cap_usd: r.monthly_budget_cap_usd,
                llm_provider: r.llm_provider,
                orchestrator_model: r.orchestrator_model,
                temperature: r.temperature,
                updated_at: r.updated_at,
            })
        } else {
            let now = now_iso();
            sqlx::query("INSERT INTO company_settings (id, updated_at) VALUES ('singleton', ?)")
                .bind(&now)
                .execute(&self.pool)
                .await?;
            Ok(CompanySettings {
                id: "singleton".into(),
                monthly_budget_cap_usd: None,
                llm_provider: None,
                orchestrator_model: None,
                temperature: None,
                updated_at: now,
            })
        }
    }

    async fn get_llm_raw(&self) -> DbResult<LlmSettingsRecord> {
        let _ = self.get().await?;
        let r: SettingsRow = sqlx::query_as(
            "SELECT id, monthly_budget_cap_usd, llm_provider, gemini_api_key, openai_api_key, anthropic_api_key, custom_llm_url, custom_llm_api_key, orchestrator_model, embedding_api_key, temperature, updated_at FROM company_settings WHERE id = 'singleton'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(LlmSettingsRecord {
            llm_provider: r.llm_provider,
            gemini_api_key: r.gemini_api_key,
            openai_api_key: r.openai_api_key,
            anthropic_api_key: r.anthropic_api_key,
            custom_llm_url: r.custom_llm_url,
            custom_llm_api_key: r.custom_llm_api_key,
            orchestrator_model: r.orchestrator_model,
            embedding_api_key: r.embedding_api_key,
            temperature: r.temperature,
        })
    }

    async fn update(&self, patch: CompanySettingsPatch) -> DbResult<CompanySettings> {
        let _ = self.get().await?;
        let mut r: SettingsRow = sqlx::query_as(
            "SELECT id, monthly_budget_cap_usd, llm_provider, gemini_api_key, openai_api_key, anthropic_api_key, custom_llm_url, custom_llm_api_key, orchestrator_model, embedding_api_key, temperature, updated_at FROM company_settings WHERE id = 'singleton'",
        )
        .fetch_one(&self.pool)
        .await?;

        if let Some(v) = patch.monthly_budget_cap_usd {
            r.monthly_budget_cap_usd = v;
        }
        if let Some(v) = patch.llm_provider {
            r.llm_provider = v;
        }
        if let Some(v) = patch.gemini_api_key {
            r.gemini_api_key = v;
        }
        if let Some(v) = patch.openai_api_key {
            r.openai_api_key = v;
        }
        if let Some(v) = patch.anthropic_api_key {
            r.anthropic_api_key = v;
        }
        if let Some(v) = patch.custom_llm_url {
            r.custom_llm_url = v;
        }
        if let Some(v) = patch.custom_llm_api_key {
            r.custom_llm_api_key = v;
        }
        if let Some(v) = patch.orchestrator_model {
            r.orchestrator_model = v;
        }
        if let Some(v) = patch.embedding_api_key {
            r.embedding_api_key = v;
        }
        if let Some(v) = patch.temperature {
            r.temperature = v;
        }
        let now = now_iso();

        sqlx::query(
            "UPDATE company_settings SET monthly_budget_cap_usd = ?, llm_provider = ?, gemini_api_key = ?, openai_api_key = ?, anthropic_api_key = ?, custom_llm_url = ?, custom_llm_api_key = ?, orchestrator_model = ?, embedding_api_key = ?, temperature = ?, updated_at = ? WHERE id = 'singleton'",
        )
        .bind(r.monthly_budget_cap_usd)
        .bind(&r.llm_provider)
        .bind(&r.gemini_api_key)
        .bind(&r.openai_api_key)
        .bind(&r.anthropic_api_key)
        .bind(&r.custom_llm_url)
        .bind(&r.custom_llm_api_key)
        .bind(&r.orchestrator_model)
        .bind(&r.embedding_api_key)
        .bind(r.temperature)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(CompanySettings {
            id: r.id,
            monthly_budget_cap_usd: r.monthly_budget_cap_usd,
            llm_provider: r.llm_provider,
            orchestrator_model: r.orchestrator_model,
            temperature: r.temperature,
            updated_at: now,
        })
    }
}

#[async_trait]
impl LookupRepo for SqliteStore {
    async fn list(&self, category: Option<&str>) -> DbResult<Vec<SystemLookup>> {
        let rows: Vec<LookupRow> = match category {
            Some(cat) => {
                sqlx::query_as(
                    "SELECT id, category, raw_code, standard_key, display_name, description, is_active, updated_at FROM system_lookups WHERE category = ? ORDER BY raw_code ASC",
                )
                .bind(cat)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as(
                    "SELECT id, category, raw_code, standard_key, display_name, description, is_active, updated_at FROM system_lookups ORDER BY category ASC, raw_code ASC",
                )
                .fetch_all(&self.pool)
                .await?
            }
        };
        Ok(rows.into_iter().map(Into::into).collect())
    }

    async fn upsert(&self, lookup: SystemLookup) -> DbResult<SystemLookup> {
        let now = now_iso();
        sqlx::query(
            "INSERT INTO system_lookups (id, category, raw_code, standard_key, display_name, description, is_active, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET category = excluded.category, raw_code = excluded.raw_code, standard_key = excluded.standard_key, display_name = excluded.display_name, description = excluded.description, is_active = excluded.is_active, updated_at = excluded.updated_at",
        )
        .bind(&lookup.id)
        .bind(&lookup.category)
        .bind(lookup.raw_code)
        .bind(&lookup.standard_key)
        .bind(&lookup.display_name)
        .bind(&lookup.description)
        .bind(if lookup.is_active { 1 } else { 0 })
        .bind(&now)
        .execute(&self.pool)
        .await?;
        Ok(SystemLookup {
            updated_at: now,
            ..lookup
        })
    }

    async fn delete(&self, id: &str) -> DbResult<()> {
        sqlx::query("DELETE FROM system_lookups WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn sqlite_self_heal_adds_missing_legacy_columns() {
        let pool = SqlitePoolOptions::new()
            .connect("sqlite::memory:")
            .await
            .unwrap();

        // Simulate legacy tables created without newer optional columns.
        sqlx::query(
            "CREATE TABLE company_settings (id TEXT PRIMARY KEY, monthly_budget_cap_usd REAL NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE founders (id TEXT PRIMARY KEY, email TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE decision_packages (id TEXT PRIMARY KEY, title TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();

        let store = SqliteStore::new(pool.clone());
        store.self_heal().await.unwrap();
        // Calling twice must be idempotent.
        store.self_heal().await.unwrap();

        let cs_cols = sqlx::query("PRAGMA table_info(company_settings)")
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect::<Vec<_>>();
        assert!(cs_cols.contains(&"logo_url".to_string()));
        assert!(cs_cols.contains(&"tax_code".to_string()));
        assert!(cs_cols.contains(&"updated_at".to_string()));

        let founder_cols = sqlx::query("PRAGMA table_info(founders)")
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect::<Vec<_>>();
        assert!(founder_cols.contains(&"role".to_string()));

        let dp_cols = sqlx::query("PRAGMA table_info(decision_packages)")
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get::<String, _>("name"))
            .collect::<Vec<_>>();
        assert!(dp_cols.contains(&"priority".to_string()));
        assert!(dp_cols.contains(&"risk_level".to_string()));
        assert!(dp_cols.contains(&"estimated_cost_usd".to_string()));
    }
}
