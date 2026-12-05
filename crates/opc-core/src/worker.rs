use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use opc_db::{NewAuditLog, Repositories};
use opc_llm::{calculate_cost_usd, resolve_provider, LlmConfig, LlmProvider};
use opc_types::{
    Agent, AgentStatus, CompanyEvent, CompanyEventType, RiskLevel, Task, TaskStatus,
    ToolExecutionResult, ToolExecutionStatus,
};
use tokio::sync::{broadcast, RwLock, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::governance::ToolGateway;
use crate::reasoner::{decide_agent_action, AgentAction, ToolStepRecord};

const MAX_STEPS_PER_TASK: usize = 5;
const MAX_TOOL_RESULT_CHARS: usize = 4000;

#[derive(Clone)]
pub struct WorkerContext {
    pub repos: Repositories,
    pub events: broadcast::Sender<CompanyEvent>,
    pub gateway: Arc<ToolGateway>,
    pub llm_cfg: Arc<RwLock<LlmConfig>>,
    pub poll_ms: u64,
    pub max_concurrency: usize,
}

pub fn spawn_agent_worker(ctx: WorkerContext, cancel: CancellationToken) {
    tokio::spawn(async move {
        let sem = Arc::new(Semaphore::new(ctx.max_concurrency.max(1)));
        let poll_dur = Duration::from_millis(ctx.poll_ms.max(500));
        tracing::info!(
            poll_ms = ctx.poll_ms,
            max_concurrency = ctx.max_concurrency,
            "AgentWorker loop started"
        );

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    tracing::info!("AgentWorker shutting down gracefully");
                    break;
                }
                _ = tokio::time::sleep(poll_dur) => {
                    let Ok(permit) = sem.clone().try_acquire_owned() else {
                        continue;
                    };
                    match ctx.repos.tasks.claim_next_runnable().await {
                        Ok(Some(task)) => {
                            let worker_ctx = ctx.clone();
                            tokio::spawn(async move {
                                let _permit = permit;
                                process_task(worker_ctx, task).await;
                            });
                        }
                        Ok(None) => {
                            drop(permit);
                        }
                        Err(err) => {
                            drop(permit);
                            tracing::warn!("AgentWorker claim_next_runnable error: {err}");
                        }
                    }
                }
            }
        }
    });
}

async fn process_task(ctx: WorkerContext, task: Task) {
    let _ = ctx.events.send(CompanyEvent {
        event_type: CompanyEventType::TaskUpdated,
        payload: serde_json::to_value(&task).unwrap_or_default(),
    });

    let Some(agent_id) = task.assigned_to.clone() else {
        let _ = transition_task(&ctx, &task, TaskStatus::Blocked, Some("No agent assigned")).await;
        return;
    };

    let agent = match ctx.repos.agents.find_by_id(&agent_id).await {
        Ok(Some(agent)) => agent,
        Ok(None) => {
            let _ = transition_task(
                &ctx,
                &task,
                TaskStatus::Blocked,
                Some("Assigned agent not found"),
            )
            .await;
            return;
        }
        Err(err) => {
            let msg = format!("Failed to load assigned agent: {err}");
            let _ = transition_task(&ctx, &task, TaskStatus::Blocked, Some(&msg)).await;
            return;
        }
    };

    if agent.status == AgentStatus::Suspended || agent.active == Some(false) {
        let _ = transition_task(
            &ctx,
            &task,
            TaskStatus::Blocked,
            Some("Assigned agent is suspended or inactive"),
        )
        .await;
        return;
    }

    if let Some(cap) = agent.budget_cap_usd {
        if agent.monthly_cost_usd >= cap {
            suspend_agent_for_budget(&ctx, &agent_id).await;
            let msg = format!(
                "Agent monthly budget cap exceeded (${:.4} >= ${:.4})",
                agent.monthly_cost_usd, cap
            );
            let _ = transition_task(&ctx, &task, TaskStatus::Blocked, Some(&msg)).await;
            return;
        }
    }

    set_agent_status(&ctx, &agent_id, AgentStatus::Running).await;

    let llm_cfg = ctx.llm_cfg.read().await.clone();
    match resolve_provider(&llm_cfg) {
        Ok(provider) => {
            run_react_loop(&ctx, provider.as_ref(), &llm_cfg, &agent, &task).await;
        }
        Err(_) => {
            // No LLM configured: mark task as AWAITING_INTERNAL_REVIEW with helpful note
            let note = "No LLM provider configured in .env or CompanySettings; task queued for manual/external review.";
            let _ =
                transition_task(&ctx, &task, TaskStatus::AwaitingInternalReview, Some(note)).await;
        }
    }

    restore_agent_ready_if_not_suspended(&ctx, &agent_id).await;
}

async fn run_react_loop(
    ctx: &WorkerContext,
    provider: &dyn LlmProvider,
    llm_cfg: &LlmConfig,
    agent: &Agent,
    task: &Task,
) {
    let mut step_history: Vec<ToolStepRecord> = Vec::new();
    let mut executed_high_risk_tool = false;
    let mut current_agent = agent.clone();

    for step in 1..=MAX_STEPS_PER_TASK {
        let outcome = match decide_agent_action(
            &ctx.repos,
            provider,
            llm_cfg,
            &current_agent,
            task,
            &step_history,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(err) => {
                let msg = format!("LLM execution error: {err}");
                let _ = transition_task(ctx, task, TaskStatus::Blocked, Some(&msg)).await;
                return;
            }
        };

        let cost = calculate_cost_usd(
            outcome.input_tokens,
            outcome.output_tokens,
            llm_cfg.input_cost_per_mtok,
            llm_cfg.output_cost_per_mtok,
        );
        if cost > 0.0 {
            if let Ok(updated_agent) = ctx.repos.agents.add_cost(&current_agent.id, cost).await {
                current_agent = updated_agent;
                if let Some(cap) = current_agent.budget_cap_usd {
                    if current_agent.monthly_cost_usd >= cap {
                        suspend_agent_for_budget(ctx, &current_agent.id).await;
                        let msg = format!(
                            "Agent monthly budget cap exceeded (${:.4} >= ${:.4})",
                            current_agent.monthly_cost_usd, cap
                        );
                        let _ = transition_task(ctx, task, TaskStatus::Blocked, Some(&msg)).await;
                        return;
                    }
                }
            }
        }

        match outcome.action {
            AgentAction::Complete { note } => {
                conclude_task(ctx, &current_agent.id, task, &note, executed_high_risk_tool).await;
                return;
            }
            AgentAction::NeedInfo { note } => {
                append_audit(
                    ctx,
                    NewAuditLog {
                        agent_id: Some(current_agent.id.clone()),
                        task_id: Some(task.id.clone()),
                        tool_id: None,
                        action: "NEED_INFO".to_string(),
                        input_payload: None,
                        result_summary: Some(note.clone()),
                        risk_level: Some(task.risk_level),
                    },
                )
                .await;
                let _ = transition_task(ctx, task, TaskStatus::Blocked, Some(&note)).await;
                return;
            }
            AgentAction::CallTool {
                tool_id, params, ..
            } => {
                if let Ok(Some(tool_def)) = ctx.repos.tools.find_by_id(&tool_id).await {
                    if tool_def.risk_level >= RiskLevel::R3 {
                        executed_high_risk_tool = true;
                    }
                }

                let tool_res = ctx
                    .gateway
                    .execute_tool(&current_agent.id, Some(&task.id), &tool_id, params.clone(), false)
                    .await;

                match tool_res.status {
                    ToolExecutionStatus::AwaitingApproval => {
                        let msg = tool_res
                            .message
                            .as_deref()
                            .unwrap_or("Awaiting Founder approval for tool execution");
                        let _ =
                            transition_task(ctx, task, TaskStatus::AwaitingApproval, Some(msg))
                                .await;
                        return;
                    }
                    ToolExecutionStatus::BlockedNoPermission => {
                        let msg = tool_res
                            .message
                            .as_deref()
                            .unwrap_or("Tool execution blocked: insufficient permission");
                        let _ = transition_task(ctx, task, TaskStatus::Blocked, Some(msg)).await;
                        return;
                    }
                    ToolExecutionStatus::Success => {
                        step_history.push(ToolStepRecord {
                            step,
                            tool_id,
                            params,
                            success: true,
                            result_summary: format_tool_result(&tool_res),
                        });
                    }
                    ToolExecutionStatus::Failed => {
                        step_history.push(ToolStepRecord {
                            step,
                            tool_id,
                            params,
                            success: false,
                            result_summary: format_tool_result(&tool_res),
                        });
                    }
                }
            }
        }
    }

    if step_history.iter().any(|s| s.success) {
        let summary = step_history
            .iter()
            .map(|s| {
                format!(
                    "Step {} ({}) [{}]: {}",
                    s.step,
                    s.tool_id,
                    if s.success { "ok" } else { "failed" },
                    s.result_summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        conclude_task(
            ctx,
            &current_agent.id,
            task,
            &summary,
            executed_high_risk_tool,
        )
        .await;
    } else {
        let reason = step_history
            .last()
            .map(|s| format!("Tool {} failed: {}", s.tool_id, s.result_summary))
            .unwrap_or_else(|| "Task exceeded maximum reasoning steps without completion".into());
        let _ = transition_task(ctx, task, TaskStatus::Blocked, Some(&reason)).await;
    }
}

async fn conclude_task(
    ctx: &WorkerContext,
    agent_id: &str,
    task: &Task,
    note: &str,
    executed_high_risk_tool: bool,
) {
    let review_role = task.review_needed_by_role.as_deref().unwrap_or("none");
    let has_review_role =
        !review_role.trim().is_empty() && !review_role.eq_ignore_ascii_case("none");
    let needs_internal_review =
        executed_high_risk_tool || task.risk_level >= RiskLevel::R3 || has_review_role;

    if needs_internal_review {
        let target_role = if has_review_role {
            review_role
        } else {
            "founder"
        };
        if !task
            .status
            .can_transition_to(TaskStatus::AwaitingInternalReview)
        {
            tracing::warn!(
                task_id = %task.id,
                from = ?task.status,
                to = ?TaskStatus::AwaitingInternalReview,
                "Invalid task state transition blocked"
            );
            return;
        }
        if let Ok(updated) = ctx
            .repos
            .tasks
            .update_internal_review(
                &task.id,
                TaskStatus::AwaitingInternalReview,
                Some(note),
                Some(target_role),
            )
            .await
        {
            let _ = ctx.events.send(CompanyEvent {
                event_type: CompanyEventType::TaskUpdated,
                payload: serde_json::to_value(&updated).unwrap_or_default(),
            });
            append_audit(
                ctx,
                NewAuditLog {
                    agent_id: Some(agent_id.to_string()),
                    task_id: Some(task.id.clone()),
                    tool_id: None,
                    action: "AWAITING_INTERNAL_REVIEW".to_string(),
                    input_payload: None,
                    result_summary: Some(format!("Routed to {target_role}: {note}")),
                    risk_level: Some(task.risk_level),
                },
            )
            .await;
        }
    } else {
        if transition_task(ctx, task, TaskStatus::Completed, Some(note))
            .await
            .is_ok()
        {
            append_audit(
                ctx,
                NewAuditLog {
                    agent_id: Some(agent_id.to_string()),
                    task_id: Some(task.id.clone()),
                    tool_id: None,
                    action: "TASK_COMPLETED".to_string(),
                    input_payload: None,
                    result_summary: Some(note.to_string()),
                    risk_level: Some(task.risk_level),
                },
            )
            .await;
        }
    }
}

async fn set_agent_status(ctx: &WorkerContext, agent_id: &str, status: AgentStatus) {
    if let Ok(updated) = ctx
        .repos
        .agents
        .update_fields(agent_id, None, None, None, Some(status), None, None, None)
        .await
    {
        let _ = ctx.events.send(CompanyEvent {
            event_type: CompanyEventType::AgentStatus,
            payload: serde_json::to_value(&updated).unwrap_or_default(),
        });
    }
}

async fn suspend_agent_for_budget(ctx: &WorkerContext, agent_id: &str) {
    if let Ok(updated) = ctx
        .repos
        .agents
        .set_active(
            agent_id,
            false,
            AgentStatus::Suspended,
            Some("BUDGET_CAP_EXCEEDED"),
        )
        .await
    {
        let _ = ctx.events.send(CompanyEvent {
            event_type: CompanyEventType::AgentStatus,
            payload: serde_json::to_value(&updated).unwrap_or_default(),
        });
    }
}

async fn restore_agent_ready_if_not_suspended(ctx: &WorkerContext, agent_id: &str) {
    if let Ok(Some(agent)) = ctx.repos.agents.find_by_id(agent_id).await {
        if agent.status != AgentStatus::Suspended && agent.active != Some(false) {
            set_agent_status(ctx, agent_id, AgentStatus::Ready).await;
        }
    }
}

async fn append_audit(ctx: &WorkerContext, entry: NewAuditLog) {
    let _ = ctx.repos.audits.append(entry).await;
}

fn format_tool_result(res: &ToolExecutionResult) -> String {
    let raw = serde_json::to_string_pretty(res)
        .or_else(|_| serde_json::to_string(res))
        .unwrap_or_else(|_| res.message.clone().unwrap_or_default());
    if raw.chars().count() <= MAX_TOOL_RESULT_CHARS {
        raw
    } else {
        let truncated: String = raw.chars().take(MAX_TOOL_RESULT_CHARS).collect();
        format!("{truncated}...[truncated]")
    }
}

async fn transition_task(
    ctx: &WorkerContext,
    task: &Task,
    next: TaskStatus,
    result: Option<&str>,
) -> Result<(), ()> {
    if !task.status.can_transition_to(next) {
        tracing::warn!(
            task_id = %task.id,
            from = ?task.status,
            to = ?next,
            "Invalid task state transition blocked"
        );
        return Err(());
    }
    let completed_at = if next == TaskStatus::Completed {
        Some(Utc::now().to_rfc3339())
    } else {
        None
    };
    if let Ok(updated) = ctx
        .repos
        .tasks
        .update_status(&task.id, next, result, completed_at.as_deref())
        .await
    {
        let _ = ctx.events.send(CompanyEvent {
            event_type: CompanyEventType::TaskUpdated,
            payload: serde_json::to_value(&updated).unwrap_or_default(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use opc_db::{connect, seed_defaults, NewKnowledgeChunk, NewTask};
    use opc_integrations::{IntegrationConfig, Notifier};
    use opc_llm::{LlmError, LlmResponse};
    use opc_types::{DecisionStatus, PermissionLevel, ToolDefinition};
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct MockLlmProvider {
        responses: Mutex<VecDeque<LlmResponse>>,
        captured_user_prompts: Mutex<Vec<String>>,
    }

    impl MockLlmProvider {
        fn new(responses: Vec<LlmResponse>) -> Self {
            Self {
                responses: Mutex::new(VecDeque::from(responses)),
                captured_user_prompts: Mutex::new(Vec::new()),
            }
        }

        fn captured_prompts(&self) -> Vec<String> {
            self.captured_user_prompts.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmProvider for MockLlmProvider {
        fn name(&self) -> &'static str {
            "mock"
        }

        fn default_model(&self) -> &str {
            "mock-model"
        }

        async fn complete(
            &self,
            _system_prompt: &str,
            user_prompt: &str,
            _model_override: Option<&str>,
            _temperature: f64,
        ) -> Result<LlmResponse, LlmError> {
            self.captured_user_prompts
                .lock()
                .unwrap()
                .push(user_prompt.to_string());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| LlmError::Parse("MockLlmProvider ran out of responses".into()))
        }
    }

    fn mock_resp(text: &str, input_tokens: u64, output_tokens: u64) -> LlmResponse {
        LlmResponse {
            text: text.to_string(),
            model: "mock-model".to_string(),
            input_tokens,
            output_tokens,
        }
    }

    async fn setup_worker_ctx() -> WorkerContext {
        let repos = connect("sqlite", "sqlite::memory:").await.unwrap();
        seed_defaults(&repos).await.unwrap();
        let (tx, _) = broadcast::channel(64);
        let gateway = Arc::new(ToolGateway::new(
            repos.clone(),
            tx.clone(),
            Notifier::new(IntegrationConfig::default()),
        ));
        gateway.register_default_drivers().await;
        WorkerContext {
            repos,
            events: tx,
            gateway,
            llm_cfg: Arc::new(RwLock::new(LlmConfig::default())),
            poll_ms: 500,
            max_concurrency: 2,
        }
    }

    async fn create_test_agent(
        ctx: &WorkerContext,
        id: &str,
        status: AgentStatus,
        budget_cap_usd: Option<f64>,
        monthly_cost_usd: f64,
    ) -> Agent {
        let agent = Agent {
            id: id.to_string(),
            name: format!("Agent {id}"),
            title: "Test Agent".to_string(),
            department_id: None,
            reports_to: None,
            mission: "Execute assigned tasks".to_string(),
            status,
            autonomy_level: 2,
            budget_cap_usd,
            suspended_reason: None,
            monthly_cost_usd,
            active: Some(status != AgentStatus::Suspended),
            can_control: Some(true),
            can_view: Some(true),
            created_at: Utc::now().to_rfc3339(),
        };
        ctx.repos.agents.create(agent).await.unwrap()
    }

    async fn create_running_task(
        ctx: &WorkerContext,
        id: &str,
        agent_id: &str,
        risk_level: RiskLevel,
        review_needed_by_role: &str,
    ) -> Task {
        ctx.repos
            .tasks
            .create(NewTask {
                id: id.to_string(),
                parent_task_id: None,
                title: format!("Task {id}"),
                objective: "Perform test objective".to_string(),
                assigned_to: Some(agent_id.to_string()),
                status: TaskStatus::Running,
                risk_level,
                review_needed_by_role: review_needed_by_role.to_string(),
                created_by: "founder".to_string(),
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn suspended_agent_blocks_task() {
        let ctx = setup_worker_ctx().await;
        create_test_agent(&ctx, "agent_susp", AgentStatus::Suspended, None, 0.0).await;
        let task = create_running_task(&ctx, "task_susp", "agent_susp", RiskLevel::R1, "none").await;

        process_task(ctx.clone(), task).await;

        let updated = ctx.repos.tasks.find_by_id("task_susp").await.unwrap().unwrap();
        assert_eq!(updated.status, TaskStatus::Blocked);
    }

    #[tokio::test]
    async fn budget_exceeded_auto_suspends_agent_and_blocks_task() {
        let ctx = setup_worker_ctx().await;
        create_test_agent(&ctx, "agent_budget", AgentStatus::Ready, Some(1.0), 1.5).await;
        let task =
            create_running_task(&ctx, "task_budget", "agent_budget", RiskLevel::R1, "none").await;

        process_task(ctx.clone(), task).await;

        let updated_task = ctx
            .repos
            .tasks
            .find_by_id("task_budget")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_task.status, TaskStatus::Blocked);

        let updated_agent = ctx
            .repos
            .agents
            .find_by_id("agent_budget")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_agent.status, AgentStatus::Suspended);
        assert_eq!(updated_agent.active, Some(false));
        assert_eq!(
            updated_agent.suspended_reason.as_deref(),
            Some("BUDGET_CAP_EXCEEDED")
        );
    }

    #[tokio::test]
    async fn no_llm_configured_moves_task_to_awaiting_internal_review() {
        let ctx = setup_worker_ctx().await;
        create_test_agent(&ctx, "agent_nollm", AgentStatus::Ready, None, 0.0).await;
        let task =
            create_running_task(&ctx, "task_nollm", "agent_nollm", RiskLevel::R1, "none").await;

        process_task(ctx.clone(), task).await;

        let updated_task = ctx
            .repos
            .tasks
            .find_by_id("task_nollm")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_task.status, TaskStatus::AwaitingInternalReview);

        let updated_agent = ctx
            .repos
            .agents
            .find_by_id("agent_nollm")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_agent.status, AgentStatus::Ready);
    }

    #[tokio::test]
    async fn conclude_task_routes_r3_to_internal_review_and_r1_to_completed() {
        let ctx = setup_worker_ctx().await;
        create_test_agent(&ctx, "agent_conclude", AgentStatus::Running, None, 0.0).await;

        let r3_task =
            create_running_task(&ctx, "task_r3", "agent_conclude", RiskLevel::R3, "none").await;
        conclude_task(&ctx, "agent_conclude", &r3_task, "R3 deliverable", false).await;

        let updated_r3 = ctx.repos.tasks.find_by_id("task_r3").await.unwrap().unwrap();
        assert_eq!(updated_r3.status, TaskStatus::AwaitingInternalReview);
        assert_eq!(updated_r3.review_needed_by_role.as_deref(), Some("founder"));
        let r3_audits = ctx
            .repos
            .audits
            .list(None, Some("task_r3"), 10)
            .await
            .unwrap();
        assert!(r3_audits
            .iter()
            .any(|a| a.action == "AWAITING_INTERNAL_REVIEW"));

        let r1_task =
            create_running_task(&ctx, "task_r1", "agent_conclude", RiskLevel::R1, "none").await;
        conclude_task(&ctx, "agent_conclude", &r1_task, "R1 deliverable", false).await;

        let updated_r1 = ctx.repos.tasks.find_by_id("task_r1").await.unwrap().unwrap();
        assert_eq!(updated_r1.status, TaskStatus::Completed);
        assert!(updated_r1.completed_at.is_some());
        let r1_audits = ctx
            .repos
            .audits
            .list(None, Some("task_r1"), 10)
            .await
            .unwrap();
        assert!(r1_audits.iter().any(|a| a.action == "TASK_COMPLETED"));
    }

    #[tokio::test]
    async fn react_loop_multi_step_call_tool_then_complete() {
        let ctx = setup_worker_ctx().await;
        let agent =
            create_test_agent(&ctx, "agent_react_ok", AgentStatus::Running, None, 0.0).await;
        ctx.repos
            .tools
            .upsert(ToolDefinition {
                id: "tool_db_read".into(),
                name: "System DB Read".into(),
                description: Some("Read system database summary".into()),
                risk_level: RiskLevel::R1,
                requires_approval: false,
            })
            .await
            .unwrap();
        ctx.repos
            .agents
            .set_permission(&agent.id, "tool_db_read", PermissionLevel::L2)
            .await
            .unwrap();
        let task = create_running_task(
            &ctx,
            "task_react_ok",
            &agent.id,
            RiskLevel::R1,
            "none",
        )
        .await;

        let provider = MockLlmProvider::new(vec![
            mock_resp(
                r#"{"action":"CALL_TOOL","toolId":"tool_db_read","params":{}}"#,
                100,
                50,
            ),
            mock_resp(
                r#"{"action":"NONE","note":"Executive summary complete"}"#,
                150,
                60,
            ),
        ]);

        run_react_loop(&ctx, &provider, &LlmConfig::default(), &agent, &task).await;
        restore_agent_ready_if_not_suspended(&ctx, &agent.id).await;

        let prompts = provider.captured_prompts();
        assert_eq!(prompts.len(), 2);
        assert!(
            prompts[1].contains("Previous Steps"),
            "step 2 prompt missing Previous Steps: {}",
            prompts[1]
        );
        assert!(
            prompts[1].contains("tool_db_read"),
            "step 2 prompt missing tool_db_read: {}",
            prompts[1]
        );

        let updated_task = ctx
            .repos
            .tasks
            .find_by_id("task_react_ok")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_task.status, TaskStatus::Completed);
        assert_eq!(
            updated_task.result.as_deref(),
            Some("Executive summary complete")
        );

        let updated_agent = ctx
            .repos
            .agents
            .find_by_id(&agent.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_agent.status, AgentStatus::Ready);

        let audits = ctx
            .repos
            .audits
            .list(Some(&agent.id), Some("task_react_ok"), 20)
            .await
            .unwrap();
        assert!(audits
            .iter()
            .any(|a| a.tool_id.as_deref() == Some("tool_db_read") && a.action == "SUCCESS"));
    }

    #[tokio::test]
    async fn react_loop_mid_loop_cost_exceeds_budget_suspends_agent_and_blocks_task() {
        let ctx = setup_worker_ctx().await;
        let agent = create_test_agent(
            &ctx,
            "agent_mid_budget",
            AgentStatus::Running,
            Some(0.01),
            0.0,
        )
        .await;
        let task = create_running_task(
            &ctx,
            "task_mid_budget",
            &agent.id,
            RiskLevel::R1,
            "none",
        )
        .await;

        let llm_cfg = LlmConfig {
            input_cost_per_mtok: 10.0,
            output_cost_per_mtok: 30.0,
            ..LlmConfig::default()
        };
        let provider = MockLlmProvider::new(vec![mock_resp(
            r#"{"action":"NONE","note":"Should halt on budget cap"}"#,
            1_000,
            1_000,
        )]);

        run_react_loop(&ctx, &provider, &llm_cfg, &agent, &task).await;
        restore_agent_ready_if_not_suspended(&ctx, &agent.id).await;

        let updated_agent = ctx
            .repos
            .agents
            .find_by_id(&agent.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_agent.status, AgentStatus::Suspended);
        assert_eq!(updated_agent.active, Some(false));
        assert_eq!(
            updated_agent.suspended_reason.as_deref(),
            Some("BUDGET_CAP_EXCEEDED")
        );
        assert!(updated_agent.monthly_cost_usd >= 0.01);

        let updated_task = ctx
            .repos
            .tasks
            .find_by_id("task_mid_budget")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_task.status, TaskStatus::Blocked);
    }

    #[tokio::test]
    async fn react_loop_need_info_records_audit_and_blocks_task() {
        let ctx = setup_worker_ctx().await;
        let agent =
            create_test_agent(&ctx, "agent_need_info", AgentStatus::Running, None, 0.0).await;
        let task = create_running_task(
            &ctx,
            "task_need_info",
            &agent.id,
            RiskLevel::R1,
            "none",
        )
        .await;

        let provider = MockLlmProvider::new(vec![mock_resp(
            r#"{"action":"NEED_INFO","note":"Need customer ID"}"#,
            50,
            25,
        )]);

        run_react_loop(&ctx, &provider, &LlmConfig::default(), &agent, &task).await;

        let updated_task = ctx
            .repos
            .tasks
            .find_by_id("task_need_info")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_task.status, TaskStatus::Blocked);
        assert_eq!(updated_task.result.as_deref(), Some("Need customer ID"));

        let audits = ctx
            .repos
            .audits
            .list(Some(&agent.id), Some("task_need_info"), 10)
            .await
            .unwrap();
        assert!(audits
            .iter()
            .any(|a| a.action == "NEED_INFO" && a.result_summary.as_deref() == Some("Need customer ID")));
    }

    #[tokio::test]
    async fn react_loop_high_risk_call_tool_creates_decision_package_and_awaits_approval() {
        let ctx = setup_worker_ctx().await;
        let agent =
            create_test_agent(&ctx, "agent_r3_tool", AgentStatus::Running, None, 0.0).await;
        ctx.repos
            .agents
            .set_permission(&agent.id, "write_external_db", PermissionLevel::L5)
            .await
            .unwrap();
        let task = create_running_task(
            &ctx,
            "task_r3_approval",
            &agent.id,
            RiskLevel::R1,
            "none",
        )
        .await;

        let provider = MockLlmProvider::new(vec![mock_resp(
            r#"{"action":"CALL_TOOL","toolId":"write_external_db","params":{"table":"bookings"}}"#,
            80,
            40,
        )]);

        run_react_loop(&ctx, &provider, &LlmConfig::default(), &agent, &task).await;

        let updated_task = ctx
            .repos
            .tasks
            .find_by_id("task_r3_approval")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated_task.status, TaskStatus::AwaitingApproval);

        let pending_decisions = ctx
            .repos
            .decisions
            .list(Some(DecisionStatus::Pending))
            .await
            .unwrap();
        assert!(pending_decisions.iter().any(|d| {
            d.tool_id.as_deref() == Some("write_external_db")
                && d.task_id.as_deref() == Some("task_r3_approval")
        }));
    }

    #[tokio::test]
    async fn decide_agent_action_fetches_knowledge_context_into_prompt() {
        let ctx = setup_worker_ctx().await;
        let agent =
            create_test_agent(&ctx, "agent_kb_ctx", AgentStatus::Running, None, 0.0).await;
        ctx.repos
            .knowledge
            .insert_chunks(vec![NewKnowledgeChunk {
                id: "chunk_kb_1".into(),
                document_id: "doc_kb_1".into(),
                title: "Bookings Policy".into(),
                content: "All booking exports require customer verification.".into(),
                embedding: vec![],
                source: Some("policy.md".into()),
            }])
            .await
            .unwrap();

        let kb_ctx = crate::reasoner::fetch_knowledge_context(
            &ctx.repos,
            "booking exports customer verification",
        )
        .await;
        assert!(kb_ctx.contains("Bookings Policy"));

        let mut task = create_running_task(
            &ctx,
            "task_kb_ctx",
            &agent.id,
            RiskLevel::R1,
            "none",
        )
        .await;
        task.title = "Export bookings".into();
        task.objective = "Verify booking exports customer verification policy".into();

        let provider = MockLlmProvider::new(vec![mock_resp(
            r#"{"action":"NONE","note":"Checked policy"}"#,
            40,
            20,
        )]);

        let outcome = decide_agent_action(
            &ctx.repos,
            &provider,
            &LlmConfig::default(),
            &agent,
            &task,
            &[],
        )
        .await
        .unwrap();
        assert_eq!(
            outcome.action,
            AgentAction::Complete {
                note: "Checked policy".into()
            }
        );
        let prompts = provider.captured_prompts();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains("Knowledge Context:"));
        assert!(prompts[0].contains("Bookings Policy"));
    }
}
