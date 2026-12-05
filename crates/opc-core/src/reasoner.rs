//! Agent Reasoner: prepares context (granted tools, Knowledge Base chunks,
//! step history, internal review notes), builds prompts, invokes the LLM, and
//! parses/recovers structured `AgentAction` decisions.

use std::collections::HashMap;

use opc_db::Repositories;
use opc_llm::{
    complete_with_retry, cosine_similarity, extract_json_value, local_embed, LlmConfig, LlmProvider,
};
use opc_types::{Agent, PermissionLevel, RiskLevel, Task};

/// A tool that has been granted to an agent, enriched with its catalog metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOption {
    pub id: String,
    pub name: String,
    pub description: String,
    pub risk_level: RiskLevel,
    pub permission_level: PermissionLevel,
}

/// Summary of a previously executed tool step within the current task's ReAct loop.
#[derive(Debug, Clone)]
pub struct ToolStepRecord {
    pub step: usize,
    pub tool_id: String,
    pub params: serde_json::Value,
    pub success: bool,
    pub result_summary: String,
}

/// Normalized next action decided by the agent reasoner.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentAction {
    CallTool {
        tool_id: String,
        params: serde_json::Value,
        summary: Option<String>,
    },
    Complete {
        note: String,
    },
    NeedInfo {
        note: String,
    },
}

/// Output of a single reasoning step, including token usage for cost tracking.
#[derive(Debug, Clone)]
pub struct ReasonerOutcome {
    pub action: AgentAction,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Load all tools granted to `agent_id` joined with the global tool catalog.
pub async fn load_tool_options(
    repos: &Repositories,
    agent_id: &str,
) -> Result<Vec<ToolOption>, String> {
    let permissions = repos
        .agents
        .list_permissions(agent_id)
        .await
        .map_err(|e| e.to_string())?;
    let catalog = repos.tools.list().await.map_err(|e| e.to_string())?;

    let by_id: HashMap<&str, _> = catalog.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut options = Vec::new();
    for perm in permissions {
        if let Some(def) = by_id.get(perm.tool_id.as_str()) {
            if !crate::governance::has_sufficient_permission(perm.permission_level, def.risk_level)
            {
                continue;
            }
            options.push(ToolOption {
                id: def.id.clone(),
                name: def.name.clone(),
                description: def.description.clone().unwrap_or_default(),
                risk_level: def.risk_level,
                permission_level: perm.permission_level,
            });
        }
    }
    Ok(options)
}

/// Retrieve up to 3 most relevant Knowledge Base chunks for `query` using local embeddings.
pub async fn fetch_knowledge_context(repos: &Repositories, query: &str) -> String {
    let Ok(chunks) = repos.knowledge.list_all_chunks().await else {
        return String::new();
    };
    if chunks.is_empty() || query.trim().is_empty() {
        return String::new();
    }

    let query_vec = local_embed(query);
    let mut scored: Vec<(f64, &opc_db::KnowledgeChunkRecord)> = chunks
        .iter()
        .map(|chunk| {
            let emb = if chunk.embedding.len() == query_vec.len() {
                chunk.embedding.clone()
            } else {
                local_embed(&chunk.content)
            };
            let score = cosine_similarity(&query_vec, &emb);
            (score, chunk)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(3);

    scored
        .into_iter()
        .enumerate()
        .map(|(idx, (_, chunk))| format!("[{}] {}: {}", idx + 1, chunk.title, chunk.content))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Build the system prompt establishing the agent's persona and JSON response schema.
pub fn build_system_prompt(agent: &Agent) -> String {
    format!(
        "You are {name} ({title}), an autonomous AI-OPC agent.\n\
         Mission: {mission}\n\n\
         Decide the single best next action for the assigned task. \
         Respond ONLY with a valid JSON object matching one of these schemas:\n\
         1) Invoke a granted tool:\n\
         {{\"action\":\"CALL_TOOL\",\"toolId\":\"<tool_id>\",\"params\":{{...}},\"summary\":\"<why>\"}}\n\
         2) Conclude the task when you have enough information:\n\
         {{\"action\":\"NONE\",\"note\":\"<concise executive deliverable or summary>\"}}\n\
         3) Request missing information or report a blocker:\n\
         {{\"action\":\"NEED_INFO\",\"note\":\"<what is missing or blocking>\"}}",
        name = agent.name,
        title = agent.title,
        mission = agent.mission
    )
}

/// Build the user prompt containing task details, review notes, KB context, granted tools, and step history.
pub fn build_user_prompt(
    task: &Task,
    tool_options: &[ToolOption],
    previous_steps: &[ToolStepRecord],
    knowledge_context: &str,
) -> String {
    let mut sections = Vec::new();
    sections.push(format!("Task Title: {}\nObjective: {}", task.title, task.objective));

    if let Some(notes) = task.internal_review_notes.as_deref().map(str::trim) {
        if !notes.is_empty() {
            sections.push(format!("Internal Review Notes:\n{notes}"));
        }
    }

    if !knowledge_context.trim().is_empty() {
        sections.push(format!("Knowledge Context:\n{}", knowledge_context.trim()));
    }

    if tool_options.is_empty() {
        sections.push("Available Granted Tools: (none)".to_string());
    } else {
        let tools_text = tool_options
            .iter()
            .map(|t| {
                let desc = if t.description.trim().is_empty() {
                    "No description"
                } else {
                    t.description.trim()
                };
                format!(
                    "- id: {} | name: {} | riskLevel: {} | permissionLevel: {} | description: {}",
                    t.id,
                    t.name,
                    t.risk_level.as_str(),
                    t.permission_level.as_str(),
                    desc
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("Available Granted Tools:\n{tools_text}"));
    }

    if !previous_steps.is_empty() {
        let steps_text = previous_steps
            .iter()
            .map(|s| {
                let status = if s.success { "SUCCESS" } else { "FAILED" };
                format!(
                    "Step {} [{}] tool={} params={}\nResult: {}",
                    s.step, status, s.tool_id, s.params, s.result_summary
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        sections.push(format!("Previous Steps:\n{steps_text}"));
    }

    sections.join("\n\n")
}

/// Parse raw LLM output into a validated `AgentAction`, with intent recovery fallbacks.
pub fn parse_agent_action(
    raw: &str,
    task: &Task,
    tool_options: &[ToolOption],
    previous_steps: &[ToolStepRecord],
) -> AgentAction {
    if let Ok(json) = extract_json_value(raw) {
        if let Some(action) = parse_json_action(&json, tool_options) {
            return action;
        }
    }

    // Fallback recovery when LLM did not return valid/recognized JSON.
    if previous_steps.is_empty() {
        if let Some(tool_id) = find_mentioned_tool(raw, task, tool_options) {
            let params = if matches!(tool_id.as_str(), "knowledge_search" | "tool_web_search") {
                serde_json::json!({ "query": task.objective })
            } else {
                serde_json::json!({})
            };
            return AgentAction::CallTool {
                tool_id,
                params,
                summary: Some("Recovered tool call from context".to_string()),
            };
        }
    } else if raw.trim().len() > 20 {
        return AgentAction::Complete {
            note: raw.trim().to_string(),
        };
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        AgentAction::NeedInfo {
            note: "LLM returned an empty response.".to_string(),
        }
    } else {
        AgentAction::NeedInfo {
            note: format!("Could not parse agent action from response: {trimmed}"),
        }
    }
}

fn parse_json_action(json: &serde_json::Value, tool_options: &[ToolOption]) -> Option<AgentAction> {
    if let Some(action_str) = json.get("action").and_then(|v| v.as_str()) {
        match action_str.trim().to_uppercase().as_str() {
            "CALL_TOOL" => {
                let tool_id = json
                    .get("toolId")
                    .or_else(|| json.get("tool_id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                let params = json
                    .get("params")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                let summary = json
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                return Some(validate_tool_call(tool_id, params, summary, tool_options));
            }
            "NONE" | "COMPLETE" => {
                let note = extract_note(json).unwrap_or_else(|| "Task completed.".to_string());
                return Some(AgentAction::Complete { note });
            }
            "NEED_INFO" => {
                let note = extract_note(json)
                    .unwrap_or_else(|| "Additional information is required.".to_string());
                return Some(AgentAction::NeedInfo { note });
            }
            _ => {}
        }
    }

    // Legacy format: {"toolCall": {"toolId": "...", "params": {...}}, "summary": "..."}
    if let Some(tool_call) = json.get("toolCall") {
        let tool_id = tool_call
            .get("toolId")
            .or_else(|| tool_call.get("tool_id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let params = tool_call
            .get("params")
            .filter(|v| !v.is_null())
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let summary = json
            .get("summary")
            .or_else(|| tool_call.get("summary"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        return Some(validate_tool_call(tool_id, params, summary, tool_options));
    }

    None
}

fn extract_note(json: &serde_json::Value) -> Option<String> {
    json.get("note")
        .or_else(|| json.get("summary"))
        .or_else(|| json.get("reason"))
        .or_else(|| json.get("result"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn validate_tool_call(
    tool_id: &str,
    params: serde_json::Value,
    summary: Option<String>,
    tool_options: &[ToolOption],
) -> AgentAction {
    if tool_options.iter().any(|t| t.id == tool_id) {
        AgentAction::CallTool {
            tool_id: tool_id.to_string(),
            params,
            summary,
        }
    } else {
        AgentAction::NeedInfo {
            note: format!(
                "Requested tool '{tool_id}' is not in the agent's granted permissions."
            ),
        }
    }
}

fn find_mentioned_tool(raw: &str, task: &Task, tool_options: &[ToolOption]) -> Option<String> {
    let haystack = format!("{} {} {}", raw, task.title, task.objective).to_lowercase();
    tool_options
        .iter()
        .find(|t| haystack.contains(&t.id.to_lowercase()))
        .map(|t| t.id.clone())
}

/// Run one reasoning step for `agent` on `task` given `previous_steps`.
pub async fn decide_agent_action(
    repos: &Repositories,
    provider: &dyn LlmProvider,
    llm_cfg: &LlmConfig,
    agent: &Agent,
    task: &Task,
    previous_steps: &[ToolStepRecord],
) -> Result<ReasonerOutcome, String> {
    let tool_options = load_tool_options(repos, &agent.id).await?;
    let kb_query = format!("{} {}", task.title, task.objective);
    let knowledge_context = fetch_knowledge_context(repos, &kb_query).await;

    let system_prompt = build_system_prompt(agent);
    let user_prompt = build_user_prompt(task, &tool_options, previous_steps, &knowledge_context);

    let resp = complete_with_retry(provider, &system_prompt, &user_prompt, None, llm_cfg)
        .await
        .map_err(|e| e.to_string())?;
    let action = parse_agent_action(&resp.text, task, &tool_options, previous_steps);

    Ok(ReasonerOutcome {
        action,
        input_tokens: resp.input_tokens,
        output_tokens: resp.output_tokens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opc_types::TaskStatus;

    fn sample_task() -> Task {
        Task {
            id: "task-1".to_string(),
            parent_task_id: None,
            title: "Check CRM databases".to_string(),
            objective: "List available CRM databases".to_string(),
            assigned_to: Some("agent-1".to_string()),
            status: TaskStatus::Running,
            risk_level: RiskLevel::R1,
            review_needed_by_role: None,
            internal_review_notes: None,
            result: None,
            created_by: "founder".to_string(),
            created_at: "2026-12-04T00:00:00Z".to_string(),
            completed_at: None,
        }
    }

    fn sample_tools() -> Vec<ToolOption> {
        vec![ToolOption {
            id: "tool_crm_read_dbs".to_string(),
            name: "Read CRM DBs".to_string(),
            description: "Inspect configured CRM database tables".to_string(),
            risk_level: RiskLevel::R1,
            permission_level: PermissionLevel::L2,
        }]
    }

    #[test]
    fn user_prompt_includes_granted_tools_and_descriptions() {
        let task = sample_task();
        let tools = sample_tools();
        let prompt = build_user_prompt(&task, &tools, &[], "");

        assert!(prompt.contains("tool_crm_read_dbs"));
        assert!(prompt.contains("Inspect configured CRM database tables"));
        assert!(prompt.contains("R1"));
        assert!(prompt.contains("L2"));
    }

    #[test]
    fn parse_agent_action_handles_call_tool_and_legacy_tool_call() {
        let task = sample_task();
        let tools = sample_tools();

        let modern_raw = r#"{"action":"CALL_TOOL","toolId":"tool_crm_read_dbs","params":{"limit":10},"summary":"Read DBs"}"#;
        let modern = parse_agent_action(modern_raw, &task, &tools, &[]);
        assert_eq!(
            modern,
            AgentAction::CallTool {
                tool_id: "tool_crm_read_dbs".to_string(),
                params: serde_json::json!({ "limit": 10 }),
                summary: Some("Read DBs".to_string()),
            }
        );

        let legacy_raw = r#"```json
{"toolCall":{"toolId":"tool_crm_read_dbs","params":{"schema":"public"}},"summary":"Legacy call"}
```"#;
        let legacy = parse_agent_action(legacy_raw, &task, &tools, &[]);
        assert_eq!(
            legacy,
            AgentAction::CallTool {
                tool_id: "tool_crm_read_dbs".to_string(),
                params: serde_json::json!({ "schema": "public" }),
                summary: Some("Legacy call".to_string()),
            }
        );
    }

    #[test]
    fn parse_agent_action_rejects_ungranted_tool_and_recovers_after_steps() {
        let task = sample_task();
        let tools = sample_tools();

        let ungranted_raw = r#"{"action":"CALL_TOOL","toolId":"tool_drop_database","params":{}}"#;
        let rejected = parse_agent_action(ungranted_raw, &task, &tools, &[]);
        match rejected {
            AgentAction::NeedInfo { note } => {
                assert!(note.contains("tool_drop_database"));
                assert!(note.contains("not in the agent's granted permissions"));
            }
            other => panic!("Expected NeedInfo for ungranted tool, got {other:?}"),
        }

        let steps = vec![ToolStepRecord {
            step: 1,
            tool_id: "tool_crm_read_dbs".to_string(),
            params: serde_json::json!({}),
            success: true,
            result_summary: "Found 3 tables".to_string(),
        }];
        let free_text = "Summary: The CRM database contains 3 active tables ready for reporting.";
        let recovered = parse_agent_action(free_text, &task, &tools, &steps);
        assert_eq!(
            recovered,
            AgentAction::Complete {
                note: free_text.to_string(),
            }
        );
    }

    #[test]
    fn parse_agent_action_handles_none_need_info_and_null_params() {
        let task = sample_task();
        let tools = sample_tools();

        let none_raw = r#"{"action":"NONE","note":"All requested CRM metrics gathered."}"#;
        assert_eq!(
            parse_agent_action(none_raw, &task, &tools, &[]),
            AgentAction::Complete {
                note: "All requested CRM metrics gathered.".to_string(),
            }
        );

        let need_info_raw = r#"{"action":"NEED_INFO","note":"Missing database credentials."}"#;
        assert_eq!(
            parse_agent_action(need_info_raw, &task, &tools, &[]),
            AgentAction::NeedInfo {
                note: "Missing database credentials.".to_string(),
            }
        );

        let null_params_raw = r#"{"action":"CALL_TOOL","toolId":"tool_crm_read_dbs","params":null,"summary":"List DBs"}"#;
        assert_eq!(
            parse_agent_action(null_params_raw, &task, &tools, &[]),
            AgentAction::CallTool {
                tool_id: "tool_crm_read_dbs".to_string(),
                params: serde_json::json!({}),
                summary: Some("List DBs".to_string()),
            }
        );

        let legacy_null_params_raw =
            r#"{"toolCall":{"toolId":"tool_crm_read_dbs","params":null},"summary":"Legacy list"}"#;
        assert_eq!(
            parse_agent_action(legacy_null_params_raw, &task, &tools, &[]),
            AgentAction::CallTool {
                tool_id: "tool_crm_read_dbs".to_string(),
                params: serde_json::json!({}),
                summary: Some("Legacy list".to_string()),
            }
        );
    }

    #[tokio::test]
    async fn load_tool_options_filters_l0_and_underprivileged_tools() {
        use opc_db::{connect, seed_defaults};
        use opc_types::ToolDefinition;

        let repos = connect("sqlite", "sqlite::memory:").await.unwrap();
        seed_defaults(&repos).await.unwrap();

        repos
            .tools
            .upsert(ToolDefinition {
                id: "tool_test_r0".into(),
                name: "Test R0".into(),
                description: Some("R0 tool".into()),
                risk_level: RiskLevel::R0,
                requires_approval: false,
            })
            .await
            .unwrap();
        repos
            .tools
            .upsert(ToolDefinition {
                id: "tool_test_r2_denied".into(),
                name: "Test R2 Denied".into(),
                description: Some("R2 tool with L2".into()),
                risk_level: RiskLevel::R2,
                requires_approval: false,
            })
            .await
            .unwrap();
        repos
            .tools
            .upsert(ToolDefinition {
                id: "tool_test_r1_allowed".into(),
                name: "Test R1 Allowed".into(),
                description: Some("R1 tool with L2".into()),
                risk_level: RiskLevel::R1,
                requires_approval: false,
            })
            .await
            .unwrap();

        // L0 is always denied (even for R0).
        repos
            .agents
            .set_permission("agent_coo", "tool_test_r0", PermissionLevel::L0)
            .await
            .unwrap();
        // R2 requires L3, so L2 is under-privileged.
        repos
            .agents
            .set_permission("agent_coo", "tool_test_r2_denied", PermissionLevel::L2)
            .await
            .unwrap();
        // R1 requires L2, so L2 is sufficient.
        repos
            .agents
            .set_permission("agent_coo", "tool_test_r1_allowed", PermissionLevel::L2)
            .await
            .unwrap();

        let options = load_tool_options(&repos, "agent_coo").await.unwrap();
        let ids: Vec<&str> = options.iter().map(|t| t.id.as_str()).collect();
        assert!(!ids.contains(&"tool_test_r0"));
        assert!(!ids.contains(&"tool_test_r2_denied"));
        assert!(ids.contains(&"tool_test_r1_allowed"));
    }
}
