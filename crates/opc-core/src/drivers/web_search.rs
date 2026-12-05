use async_trait::async_trait;

use super::{DriverContext, ToolDriver};

/// Driver for querying live web search providers (`tool_web_search`).
pub struct WebSearchDriver;

#[async_trait]
impl ToolDriver for WebSearchDriver {
    fn tool_id(&self) -> &'static str {
        "tool_web_search"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        _ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let query = params["query"]
            .as_str()
            .or_else(|| params["q"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Thiếu tham số 'query' cho tool_web_search".to_string())?;

        let tavily = std::env::var("TAVILY_API_KEY").ok();
        let serper = std::env::var("SERPER_API_KEY").ok();
        let res = opc_integrations::web_search::web_search(
            query,
            tavily.as_deref(),
            serper.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())?;

        serde_json::to_value(res).map_err(|e| e.to_string())
    }
}
