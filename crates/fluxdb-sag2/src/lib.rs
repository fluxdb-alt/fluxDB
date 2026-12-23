//! 本地 SAG2 v10 检索内核。
//!
//! 移植自 [Zleap-AI/SAG-Wiki](https://github.com/Zleap-AI/SAG-Wiki) 的
//! `core/src/sag2_v10.rs`、检索扩展与分词逻辑（MIT License）。
//! 检索支持可选的 Jev 决策模型评分回调；未配置或回调失败时回退本地 FTS5 BM25，
//! 并对扩展轮新召回候选降权，再执行 SAG2 v10 的 DPP 多样性重排。

#[path = "parts/retrieval.rs"]
mod retrieval;
#[path = "parts/sag2_v10.rs"]
mod sag2_v10;
#[path = "parts/store.rs"]
mod store;
#[path = "parts/text.rs"]
mod text;
#[path = "parts/types.rs"]
mod types;

pub use sag2_v10::VERSION as SAG2_VERSION;
pub use store::delete_document;
pub use store::ensure_schema;
pub use store::index_document;
pub use store::search;
pub use store::search_with_scorer;
/// 查询词项：与本地索引检索相同的分词与停用词规则，供结果片段高亮复用。
pub fn highlight_terms(query: &str) -> Vec<String> {
    text::highlight_terms(query)
}
pub use types::{SagHit, ScoreCandidate, ScoreRequest};
