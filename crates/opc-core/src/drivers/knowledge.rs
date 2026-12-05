use async_trait::async_trait;
use opc_integrations::chunk_text;
use opc_llm::{cosine_similarity, local_embed};
use uuid::Uuid;

use super::{DriverContext, ToolDriver};

/// Driver for semantic vector search over ingested knowledge chunks (`knowledge_search`).
pub struct KnowledgeSearchDriver;

#[async_trait]
impl ToolDriver for KnowledgeSearchDriver {
    fn tool_id(&self) -> &'static str {
        "knowledge_search"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let query = params["query"].as_str().unwrap_or_default();
        let top_k = params["topK"].as_u64().unwrap_or(5) as usize;
        let q_vec = local_embed(query);
        let chunks = ctx
            .repos
            .knowledge
            .list_all_chunks()
            .await
            .map_err(|e| e.to_string())?;

        let mut scored: Vec<_> = chunks
            .into_iter()
            .map(|c| {
                let score = cosine_similarity(&q_vec, &c.embedding);
                serde_json::json!({
                    "title": c.title,
                    "content": c.content,
                    "source": c.source,
                    "score": score
                })
            })
            .collect();
        scored.sort_by(|a, b| {
            b["score"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&a["score"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        scored.truncate(top_k);
        Ok(serde_json::Value::Array(scored))
    }
}

/// Driver for chunking, embedding, and storing knowledge documents (`knowledge_ingest`).
pub struct KnowledgeIngestDriver;

#[async_trait]
impl ToolDriver for KnowledgeIngestDriver {
    fn tool_id(&self) -> &'static str {
        "knowledge_ingest"
    }

    async fn execute(
        &self,
        params: serde_json::Value,
        ctx: &DriverContext<'_>,
    ) -> Result<serde_json::Value, String> {
        let title = params["title"].as_str().unwrap_or("Untitled").to_string();
        let content = params["content"].as_str().unwrap_or_default();
        let source = params["source"].as_str().map(ToString::to_string);
        let doc_id = Uuid::new_v4().to_string();
        let chunks = chunk_text(content, 800, 120)
            .into_iter()
            .map(|c| opc_db::NewKnowledgeChunk {
                id: Uuid::new_v4().to_string(),
                document_id: doc_id.clone(),
                title: title.clone(),
                embedding: local_embed(&c),
                content: c,
                source: source.clone(),
            })
            .collect::<Vec<_>>();
        let inserted = ctx
            .repos
            .knowledge
            .insert_chunks(chunks)
            .await
            .map_err(|e| e.to_string())?;
        Ok(serde_json::json!({ "documentId": doc_id, "chunks": inserted }))
    }
}
