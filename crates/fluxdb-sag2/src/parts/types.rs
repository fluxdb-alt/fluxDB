/// 检索候选项（对应 SAG-Wiki protocol `Candidate` 的知识库精简结构）。
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub id: i64,
    pub document_id: String,
    pub title: String,
    pub heading: String,
    pub chunk_index: usize,
    pub content: String,
    pub score: f64,
    pub order: usize,
}

/// 本地知识库检索命中。
#[derive(Clone, Debug)]
pub struct SagHit {
    pub document_id: String,
    pub document_title: String,
    pub chunk_index: usize,
    pub heading: String,
    pub content: String,
    pub score: f64,
}

/// 交给决策模型评分的候选片段。
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreCandidate {
    pub id: i64,
    pub title: String,
    pub heading: String,
    pub content: String,
    /// 仅第二轮 evidence 携带上一轮分数，用于提示模型重新评估。
    pub previous_score: Option<f64>,
}

/// 一轮检索的决策模型评分请求（对应 SAG-Wiki 的 pool + evidence）。
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreRequest {
    pub query: String,
    pub candidates: Vec<ScoreCandidate>,
    pub evidence: Vec<ScoreCandidate>,
}

pub(crate) type ScoreFn<'a> = dyn FnMut(&ScoreRequest) -> Option<Vec<(i64, f64)>> + 'a;
