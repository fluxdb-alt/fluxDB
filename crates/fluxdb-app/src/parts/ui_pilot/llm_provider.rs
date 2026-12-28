// LLM 驱动选择器：复用当前对话模型（GenerationProvider），把同一候选表交给模型
// 做结构化选择。无 Jev 配置时这是 UI Pilot 的默认可运行路径。

use std::sync::Arc;

use super::decision::{
    DecisionError, PageDecisionProvider, PageDecisionRequest, llm_decision_prompt,
    parse_decision_json,
};
use super::validate::PageDecision;

const DECISION_MAX_OUTPUT_TOKENS: i64 = 512;
const DECISION_PROMPT_LIMIT_BYTES: usize = 64 * 1024;

pub struct LlmPageDecisionProvider {
    provider: Arc<dyn fluxdb_core::GenerationProvider>,
    model: String,
    max_output_tokens: Option<i64>,
}

impl LlmPageDecisionProvider {
    pub fn new(
        provider: Arc<dyn fluxdb_core::GenerationProvider>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            provider,
            model: model.into(),
            max_output_tokens: Some(DECISION_MAX_OUTPUT_TOKENS),
        }
    }

    /// 从已保存模型配置构造；凭据仍在 Provider 内部按需解密，不进入 prompt 或日志。
    pub fn from_storage(
        storage: &fluxdb_storage::FileStorage,
        model_profile_id: &str,
    ) -> fluxdb_core::Result<Self> {
        let model = storage.with_ai_connection(|conn| {
            fluxdb_storage::ai_platform::models::load_model(conn, model_profile_id)
        })?;
        let provider = crate::AiConversationProvider::from_storage(storage, model_profile_id)?;
        Ok(Self::new(Arc::new(provider), model.model))
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// 提示词有界：超长时截断快照状态，候选表由发布侧保证上限。
    fn build_request(&self, request: &PageDecisionRequest) -> fluxdb_core::ModelRequest {
        let mut prompt = llm_decision_prompt(request);
        if prompt.len() > DECISION_PROMPT_LIMIT_BYTES {
            let mut end = DECISION_PROMPT_LIMIT_BYTES;
            while !prompt.is_char_boundary(end) && end > 0 {
                end -= 1;
            }
            prompt.truncate(end);
            prompt.push_str("\n…（输入超限已截断；无法判断请选 ask_user）\n");
        }
        fluxdb_core::ModelRequest {
            model: self.model.clone(),
            messages: vec![
                fluxdb_core::ModelMessage::new(
                    fluxdb_core::ModelRole::System,
                    "只返回严格 JSON；不得建议候选之外的界面动作。",
                ),
                fluxdb_core::ModelMessage::new(fluxdb_core::ModelRole::User, prompt),
            ],
            tools: Vec::new(),
            max_output_tokens: self.max_output_tokens,
        }
    }
}

impl PageDecisionProvider for LlmPageDecisionProvider {
    fn decide(
        &self,
        request: &PageDecisionRequest,
        cancel: &fluxdb_core::CancelFlag,
    ) -> Result<PageDecision, DecisionError> {
        if cancel.is_cancelled() {
            return Err(DecisionError::Cancelled);
        }
        let model_request = self.build_request(request);
        let events = crate::ai_executor::block_on_cancellable(
            self.provider.stream(model_request, cancel.clone()),
            cancel,
        )
        .map_err(|error| map_error(&error))?
        .map_err(|error| map_error(&error))?;
        let mut text = String::new();
        for event in events {
            match event {
                fluxdb_core::ModelEvent::TextDelta(delta) => {
                    // 只接受短 JSON 选择，防止模型把长文本塞入页面动作。
                    if text.len().saturating_add(delta.len()) > 8 * 1024 {
                        return Err(DecisionError::Invalid("决策输出超长".into()));
                    }
                    text.push_str(&delta);
                }
                fluxdb_core::ModelEvent::ToolCallRequested(_) => {
                    return Err(DecisionError::Invalid("决策阶段不接受工具调用".into()));
                }
                fluxdb_core::ModelEvent::Finished(fluxdb_core::FinishReason::Length) => {
                    return Err(DecisionError::Invalid("决策输出被截断".into()));
                }
                fluxdb_core::ModelEvent::Finished(fluxdb_core::FinishReason::Cancelled) => {
                    return Err(DecisionError::Cancelled);
                }
                _ => {}
            }
        }
        parse_decision_json(&text).map_err(|error| DecisionError::Invalid(error.to_string()))
    }
}

fn map_error(error: &fluxdb_core::Error) -> DecisionError {
    match error.kind {
        fluxdb_core::ErrorKind::Timeout => DecisionError::Timeout,
        fluxdb_core::ErrorKind::Cancelled => DecisionError::Cancelled,
        fluxdb_core::ErrorKind::Authentication | fluxdb_core::ErrorKind::Permission => {
            DecisionError::Unavailable("模型凭据或权限不可用".into())
        }
        _ => DecisionError::Unavailable("模型请求失败".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_pilot::protocol::{
        CandidateEffect, CandidateId, PageCandidate, PageId, PageKind, PagePublication,
        PageRevision, PageSnapshot,
    };
    use std::collections::BTreeMap;

    fn request() -> PageDecisionRequest {
        let page = PageId::new("data:orders");
        PageDecisionRequest {
            goal: "筛选金额大于 1000".into(),
            publication: PagePublication {
                page: page.clone(),
                kind: PageKind::DataTable,
                revision: PageRevision(3),
                snapshot: PageSnapshot {
                    page,
                    kind: PageKind::DataTable,
                    title: "orders".into(),
                    revision: PageRevision(3),
                    busy: false,
                    state: serde_json::json!({"rows": 7}),
                },
                targets: BTreeMap::new(),
                candidates: vec![PageCandidate {
                    id: CandidateId("set_filter#1".into()),
                    op: "set_filter".into(),
                    title: "设筛选".into(),
                    target: None,
                    args: serde_json::json!({}),
                    args_schema: serde_json::Value::Null,
                    effect: CandidateEffect::LocalUiMutation,
                    risk: fluxdb_core::ToolRisk::Read,
                    requires_approval: false,
                    object: None,
                }],
                truncated: false,
            },
            recent_actions: Vec::new(),
        }
    }

    #[test]
    fn llm_provider_parses_text_decision_and_rejects_tool_calls() {
        let provider = Arc::new(crate::ScriptedGenerationProvider::new(
            fluxdb_core::ModelCapabilities::default(),
            vec![vec![
                fluxdb_core::ModelEvent::TextDelta(
                    r#"{"candidate_id":"set_filter#1","args":{},"confidence":0.8}"#.into(),
                ),
                fluxdb_core::ModelEvent::Finished(fluxdb_core::FinishReason::Stop),
            ]],
        ));
        let decision = LlmPageDecisionProvider::new(provider, "test-model")
            .decide(&request(), &fluxdb_core::CancelFlag::new())
            .expect("decision");
        assert_eq!(decision.candidate_id.0, "set_filter#1");

        let tool_provider = Arc::new(crate::ScriptedGenerationProvider::new(
            fluxdb_core::ModelCapabilities::default(),
            vec![vec![
                fluxdb_core::ModelEvent::ToolCallRequested(fluxdb_core::ToolCallRequest {
                    provider_call_id: "c1".into(),
                    tool_id: "db.run".into(),
                    arguments_json: "{}".into(),
                }),
                fluxdb_core::ModelEvent::Finished(fluxdb_core::FinishReason::ToolCalls),
            ]],
        ));
        let error = LlmPageDecisionProvider::new(tool_provider, "test-model")
            .decide(&request(), &fluxdb_core::CancelFlag::new())
            .expect_err("不允许工具调用");
        assert!(matches!(error, DecisionError::Invalid(_)));
    }
}
