// Jev 快速通道：复用既有 System One 决策 Provider 做页面候选选择。
//
// Jev 负责从当前页面全部候选（含需要参数与控制候选）里选一项，只返回候选 ID 与
// 空参数；需要参数时由外层用 LLM helper 补参。超时、熔断、非法响应或低置信由
// 外层循环降级到 LLM，不重试、不执行。

use std::collections::BTreeMap;
use std::sync::Arc;

use fluxdb_core::{DecisionAnswer, DecisionCandidate, DecisionQuestion, DecisionResponse};

use super::decision::{DecisionError, PageDecisionProvider, PageDecisionRequest, candidate_table};
use super::protocol::{PageCandidate, PagePublication};
use super::validate::{PageDecision, is_control_op, validate_choice_answer};

const MAX_JEV_CANDIDATES: usize = 64;
const JEV_PROMPT_LIMIT_BYTES: usize = 64 * 1024;
const OPERATION_QUESTION_ID: &str = "operation";

/// 目标问题 ID 规则：`<op>_target`，与 operation 问题在一次请求里同时发送。
fn target_question_id(op: &str) -> String {
    format!("{op}_target")
}

/// 目标候选的公开描述：包含标题、目标标签与对象路径（不含凭据）。
fn candidate_description(publication: &PagePublication, candidate: &PageCandidate) -> String {
    let mut parts = Vec::new();
    if !candidate.title.trim().is_empty() {
        parts.push(candidate.title.trim().to_string());
    }
    let mut has_object = false;
    if let Some(target_id) = candidate.target.as_ref() {
        if let Some(target) = publication.targets.get(target_id) {
            if !target.label.trim().is_empty() {
                parts.push(format!("目标 {}", target.label.trim()));
            }
            if let Some(object) = target.object.as_ref() {
                parts.push(format!("对象 {}", object.display_path()));
                has_object = true;
            }
        } else {
            parts.push(format!("目标 {}", target_id.0));
        }
    }
    if !has_object && let Some(object) = candidate.object.as_ref() {
        parts.push(format!("对象 {}", object.display_path()));
    }
    if parts.is_empty() {
        candidate.id.0.clone()
    } else {
        parts.join("；")
    }
}

/// 把单题答案的分数表转成校验用映射；重复候选 ID 直接拒绝。
fn probability_map(answer: &DecisionAnswer) -> Result<BTreeMap<String, f64>, String> {
    let mut probabilities = BTreeMap::new();
    for (id, score) in &answer.scores {
        if probabilities.insert(id.clone(), *score).is_some() {
            return Err("概率表含重复候选".into());
        }
    }
    Ok(probabilities)
}

/// 严格解析双问题响应：只采用选中 operation 对应的 target 答案。
///
/// 任一不一致（缺答案、operation 不在候选、target 不属于该 operation、概率非法）
/// 都返回 `Err`，由调用方记熔断失败并按 `Invalid` 降级。
fn parse_page_decision(
    groups: &BTreeMap<&str, Vec<&PageCandidate>>,
    response: &DecisionResponse,
) -> Result<(String, f32), String> {
    let mut answers: BTreeMap<&str, &DecisionAnswer> = BTreeMap::new();
    for answer in &response.answers {
        if answers
            .insert(answer.question_id.as_str(), answer)
            .is_some()
        {
            return Err("答案包含重复问题 ID".into());
        }
    }
    let operation_answer = answers
        .get(OPERATION_QUESTION_ID)
        .ok_or_else(|| "缺少 operation 答案".to_string())?;
    let operation_ids: Vec<String> = groups.keys().map(|op| (*op).to_string()).collect();
    let chosen_operation = operation_answer
        .chosen
        .as_deref()
        .ok_or_else(|| "operation 缺少 choice".to_string())?;
    if !operation_ids.iter().any(|id| id == chosen_operation) {
        return Err(format!("选中 operation 不存在: {chosen_operation}"));
    }
    let operation_probabilities = probability_map(operation_answer)?;
    let operation_confidence =
        validate_choice_answer(&operation_ids, chosen_operation, &operation_probabilities)
            .map_err(|error| format!("operation 无效: {error}"))?;

    let group = groups
        .get(chosen_operation)
        .ok_or_else(|| format!("选中 operation 不存在: {chosen_operation}"))?;
    let target_question = target_question_id(chosen_operation);
    let target_answer = answers
        .get(target_question.as_str())
        .ok_or_else(|| format!("缺少 {target_question} 答案"))?;
    let chosen_target = target_answer
        .chosen
        .as_deref()
        .ok_or_else(|| format!("{target_question} 缺少 choice"))?;
    let target_ids: Vec<String> = group
        .iter()
        .map(|candidate| candidate.id.0.clone())
        .collect();
    if !target_ids.iter().any(|id| id == chosen_target) {
        return Err(format!("target 不属于选中的 operation: {chosen_target}"));
    }
    let target_probabilities = probability_map(target_answer)?;
    let target_confidence =
        validate_choice_answer(&target_ids, chosen_target, &target_probabilities)
            .map_err(|error| format!("target 无效: {error}"))?;
    // 两个问题的置信度取较低者，任一步低置信都按整体低置信处理。
    Ok((
        chosen_target.to_string(),
        operation_confidence.min(target_confidence),
    ))
}

pub struct JevPageDecisionProvider {
    provider: Arc<dyn fluxdb_core::DecisionProvider>,
    model_profile_id: String,
}

impl JevPageDecisionProvider {
    pub fn new(
        provider: Arc<dyn fluxdb_core::DecisionProvider>,
        model_profile_id: impl Into<String>,
    ) -> Self {
        Self {
            provider,
            model_profile_id: model_profile_id.into(),
        }
    }

    /// 只有 Jev 在设置中已显式选择可用决策模型时才构造；否则返回 None 走 LLM。
    pub fn from_storage(
        storage: &fluxdb_storage::FileStorage,
    ) -> fluxdb_core::Result<Option<Self>> {
        let status = storage.with_ai_connection(|conn| crate::jev_status(conn, epoch_ms()))?;
        if !status.is_usable() {
            return Ok(None);
        }
        let Some(model_profile_id) = status.model_profile_id else {
            return Ok(None);
        };
        let provider = crate::decision_provider_from_storage(storage, &model_profile_id)?;
        Ok(Some(Self::new(Arc::new(provider), model_profile_id)))
    }

    pub fn model_profile_id(&self) -> &str {
        &self.model_profile_id
    }
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

impl PageDecisionProvider for JevPageDecisionProvider {
    fn decide(
        &self,
        request: &PageDecisionRequest,
        cancel: &fluxdb_core::CancelFlag,
    ) -> Result<PageDecision, DecisionError> {
        if cancel.is_cancelled() {
            return Err(DecisionError::Cancelled);
        }
        let now_ms = epoch_ms();
        if crate::circuit_snapshot(&self.model_profile_id, now_ms).open_until_ms > now_ms {
            return Err(DecisionError::Unavailable("Jev 熔断中".into()));
        }

        // 候选数超限时始终保留控制候选（含 query/reobserve/done 等），其余按发布顺序占位。
        let control_count = request
            .publication
            .candidates
            .iter()
            .filter(|candidate| is_control_op(&candidate.op))
            .count();
        let mut remaining = MAX_JEV_CANDIDATES.saturating_sub(control_count);
        let mut candidates: Vec<&PageCandidate> = Vec::new();
        for candidate in &request.publication.candidates {
            if is_control_op(&candidate.op) {
                candidates.push(candidate);
            } else if remaining > 0 {
                candidates.push(candidate);
                remaining -= 1;
            }
        }
        if candidates.is_empty() {
            return Err(DecisionError::Unavailable("当前页面没有候选".into()));
        }
        // 保持候选 ID 顺序稳定；提示包含完整目标、状态与候选表。
        let mut filtered = request.publication.clone();
        filtered.candidates = candidates.drain(..).cloned().collect();
        // 按 op 分组：operation 问题去重，每个 operation 一个 target 问题（候选只含该 op）。
        let mut groups: BTreeMap<&str, Vec<&PageCandidate>> = BTreeMap::new();
        for candidate in &filtered.candidates {
            groups
                .entry(candidate.op.as_str())
                .or_default()
                .push(candidate);
        }
        let mut prompt = format!(
            "你是界面操控快速选择器。根据目标只从候选中选择一个 ID，不要发明候选。\n{}",
            candidate_table(&filtered)
        );
        prompt.push_str(&format!("目标: {}\n", request.goal));
        if !request.recent_actions.is_empty() {
            prompt.push_str("最近动作:\n");
            for action in request.recent_actions.iter().rev().take(8) {
                prompt.push_str("- ");
                prompt.push_str(action);
                prompt.push('\n');
            }
        }
        if prompt.len() > JEV_PROMPT_LIMIT_BYTES {
            let mut end = JEV_PROMPT_LIMIT_BYTES;
            while !prompt.is_char_boundary(end) && end > 0 {
                end -= 1;
            }
            prompt.truncate(end);
            prompt.push_str("\n…（输入超限已截断；无法判断请选 ask_user）\n");
        }
        let mut questions = Vec::with_capacity(groups.len() + 1);
        questions.push(DecisionQuestion {
            id: OPERATION_QUESTION_ID.to_string(),
            candidates: groups
                .iter()
                .map(|(op, group)| DecisionCandidate {
                    id: (*op).to_string(),
                    description: group
                        .first()
                        .map(|candidate| candidate.title.trim())
                        .filter(|title| !title.is_empty())
                        .map(str::to_string),
                })
                .collect(),
            prompt: Some("从候选中选择一个最合适的操作 ID".into()),
        });
        for (op, group) in &groups {
            questions.push(DecisionQuestion {
                id: target_question_id(op),
                candidates: group
                    .iter()
                    .map(|candidate| DecisionCandidate {
                        id: candidate.id.0.clone(),
                        description: Some(candidate_description(&filtered, candidate)),
                    })
                    .collect(),
                prompt: Some(format!("为操作 {op} 从兼容候选中选择一个最合适的目标 ID")),
            });
        }
        let decision_request = fluxdb_core::DecisionRequest {
            model: self.model_profile_id.clone(),
            prompt,
            questions,
        };
        let response = crate::ai_executor::block_on_cancellable(
            self.provider.decide(decision_request, cancel.clone()),
            cancel,
        )
        .map_err(|error| map_error(&error))?
        .map_err(|error| {
            let mapped = map_error(&error);
            if !matches!(mapped, DecisionError::Cancelled) {
                crate::record_circuit_failure(&self.model_profile_id, &error.message, now_ms);
            }
            mapped
        })?;
        if cancel.is_cancelled() {
            return Err(DecisionError::Cancelled);
        }
        match parse_page_decision(&groups, &response) {
            Ok((chosen, confidence)) => {
                crate::record_circuit_success(&self.model_profile_id);
                Ok(PageDecision {
                    candidate_id: super::protocol::CandidateId(chosen),
                    args: serde_json::json!({}),
                    confidence: Some(confidence),
                })
            }
            Err(reason) => {
                crate::record_circuit_failure(&self.model_profile_id, &reason, now_ms);
                Err(DecisionError::Invalid(reason))
            }
        }
    }
}

fn map_error(error: &fluxdb_core::Error) -> DecisionError {
    match error.kind {
        fluxdb_core::ErrorKind::Timeout => DecisionError::Timeout,
        fluxdb_core::ErrorKind::Cancelled => DecisionError::Cancelled,
        fluxdb_core::ErrorKind::Authentication | fluxdb_core::ErrorKind::Permission => {
            DecisionError::Unavailable("Jev 凭据或权限不可用".into())
        }
        _ => DecisionError::Unavailable("Jev 决策请求失败".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_pilot::protocol::{
        CandidateEffect, CandidateId, ObjectRef, PageId, PageKind, PagePublication, PageRevision,
        PageSnapshot, PageTarget, PageTargetId,
    };
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct FixedDecision {
        response: DecisionResponse,
        requests: Mutex<Vec<fluxdb_core::DecisionRequest>>,
    }

    impl FixedDecision {
        fn new(response: DecisionResponse) -> Self {
            Self {
                response,
                requests: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> Vec<fluxdb_core::DecisionRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl fluxdb_core::DecisionProvider for FixedDecision {
        fn decide(
            &self,
            request: fluxdb_core::DecisionRequest,
            _cancel: fluxdb_core::CancelFlag,
        ) -> fluxdb_core::AiFuture<'_, DecisionResponse> {
            self.requests.lock().unwrap().push(request);
            let response = self.response.clone();
            Box::pin(async move { Ok(response) })
        }
    }

    fn candidate(id: &str, op: &str, schema: serde_json::Value) -> PageCandidate {
        PageCandidate {
            id: CandidateId(id.into()),
            op: op.into(),
            title: op.into(),
            target: None,
            args: serde_json::json!({}),
            args_schema: schema,
            effect: CandidateEffect::Control,
            risk: fluxdb_core::ToolRisk::Read,
            requires_approval: false,
            object: None,
        }
    }

    fn request() -> PageDecisionRequest {
        let page = PageId::new("data:orders");
        let mut candidates = vec![
            candidate(
                "set_filter#1",
                "set_filter",
                serde_json::json!({"type": "object", "required": ["field"]}),
            ),
            candidate("reobserve", "reobserve", serde_json::Value::Null),
            candidate("done", "done", serde_json::Value::Null),
        ];
        candidates[0].effect = CandidateEffect::LocalUiMutation;
        PageDecisionRequest {
            goal: "筛选并完成".into(),
            publication: PagePublication {
                page: page.clone(),
                kind: PageKind::DataTable,
                revision: PageRevision(2),
                snapshot: PageSnapshot {
                    page,
                    kind: PageKind::DataTable,
                    title: "orders".into(),
                    revision: PageRevision(2),
                    busy: false,
                    state: serde_json::json!({}),
                },
                targets: BTreeMap::new(),
                candidates,
                truncated: false,
            },
            recent_actions: Vec::new(),
        }
    }

    fn request_with_targets() -> PageDecisionRequest {
        let page = PageId::new("data:orders");
        let mut open1 = candidate("open#1", "open", serde_json::Value::Null);
        open1.title = "打开 orders".into();
        open1.target = Some(PageTargetId("orders-tab".into()));
        let mut open2 = candidate("open#2", "open", serde_json::Value::Null);
        open2.title = "打开 customers".into();
        open2.target = Some(PageTargetId("customers-tab".into()));
        open2.object = Some(ObjectRef {
            connection_id: "mysql".into(),
            database: Some("shop".into()),
            schema: None,
            object: "customers".into(),
        });
        let mut done = candidate("done", "done", serde_json::Value::Null);
        done.title = "完成".into();
        let mut targets = BTreeMap::new();
        targets.insert(
            PageTargetId("orders-tab".into()),
            PageTarget {
                id: PageTargetId("orders-tab".into()),
                label: "订单页签".into(),
                object: Some(ObjectRef {
                    connection_id: "mysql".into(),
                    database: Some("shop".into()),
                    schema: None,
                    object: "orders".into(),
                }),
            },
        );
        targets.insert(
            PageTargetId("customers-tab".into()),
            PageTarget {
                id: PageTargetId("customers-tab".into()),
                label: "客户页签".into(),
                object: None,
            },
        );
        PageDecisionRequest {
            goal: "打开 orders 并完成".into(),
            publication: PagePublication {
                page: page.clone(),
                kind: PageKind::DataTable,
                revision: PageRevision(4),
                snapshot: PageSnapshot {
                    page,
                    kind: PageKind::DataTable,
                    title: "orders".into(),
                    revision: PageRevision(4),
                    busy: false,
                    state: serde_json::json!({}),
                },
                targets,
                candidates: vec![open1, open2, done],
                truncated: false,
            },
            recent_actions: Vec::new(),
        }
    }

    fn answer(
        question_id: &str,
        chosen: &str,
        scores: Vec<(&str, f64)>,
        confidence: Option<f64>,
    ) -> DecisionAnswer {
        DecisionAnswer {
            question_id: question_id.to_string(),
            chosen: Some(chosen.to_string()),
            scores: scores
                .into_iter()
                .map(|(id, score)| (id.to_string(), score))
                .collect(),
            confidence,
        }
    }

    fn response(answers: Vec<DecisionAnswer>) -> DecisionResponse {
        let first = answers.first().cloned();
        DecisionResponse {
            chosen: first.as_ref().and_then(|answer| answer.chosen.clone()),
            scores: first
                .as_ref()
                .map(|answer| answer.scores.clone())
                .unwrap_or_default(),
            reason: None,
            confidence: first.as_ref().and_then(|answer| answer.confidence),
            usage: None,
            answers,
        }
    }

    #[test]
    fn jev_selects_zero_arg_candidate_and_rejects_invalid_probabilities() {
        let provider = JevPageDecisionProvider::new(
            Arc::new(FixedDecision::new(response(vec![
                answer(
                    "operation",
                    "done",
                    vec![("done", 0.7), ("reobserve", 0.3)],
                    Some(0.04),
                ),
                answer("done_target", "done", vec![("done", 1.0)], None),
                answer(
                    "reobserve_target",
                    "reobserve",
                    vec![("reobserve", 1.0)],
                    None,
                ),
            ]))),
            "jev-model",
        );
        let decision = provider
            .decide(&request(), &fluxdb_core::CancelFlag::new())
            .expect("decision");
        assert_eq!(decision.candidate_id.0, "done");
        assert_eq!(decision.args, serde_json::json!({}));
        assert!((decision.confidence.unwrap_or_default() - 0.7).abs() < 1e-5);

        let invalid = JevPageDecisionProvider::new(
            Arc::new(FixedDecision::new(response(vec![
                answer(
                    "operation",
                    "reobserve",
                    vec![("reobserve", 0.3), ("done", 0.7)],
                    None,
                ),
                answer(
                    "reobserve_target",
                    "reobserve",
                    vec![("reobserve", 1.0)],
                    None,
                ),
                answer("done_target", "done", vec![("done", 1.0)], None),
            ]))),
            "jev-model-invalid-probability",
        );
        assert!(matches!(
            invalid.decide(&request(), &fluxdb_core::CancelFlag::new()),
            Err(DecisionError::Invalid(_))
        ));
    }

    #[test]
    fn jev_builds_operation_and_target_questions_in_one_request() {
        let fixed = Arc::new(FixedDecision::new(response(vec![
            answer(
                "operation",
                "open",
                vec![("open", 0.8), ("done", 0.2)],
                None,
            ),
            answer(
                "open_target",
                "open#2",
                vec![("open#1", 0.25), ("open#2", 0.75)],
                None,
            ),
            answer("done_target", "done", vec![("done", 1.0)], None),
        ])));
        let provider = JevPageDecisionProvider::new(fixed.clone(), "jev-model-dual");
        let decision = provider
            .decide(&request_with_targets(), &fluxdb_core::CancelFlag::new())
            .expect("dual decision");
        assert_eq!(decision.candidate_id.0, "open#2");
        assert!((decision.confidence.unwrap_or_default() - 0.75).abs() < 1e-5);

        let requests = fixed.requests();
        assert_eq!(requests.len(), 1);
        let questions = &requests[0].questions;
        assert_eq!(
            questions
                .iter()
                .map(|question| question.id.as_str())
                .collect::<Vec<_>>(),
            vec!["operation", "done_target", "open_target"]
        );
        let operation = &questions[0];
        assert_eq!(
            operation
                .candidates
                .iter()
                .map(|candidate| candidate.id.as_str())
                .collect::<Vec<_>>(),
            vec!["done", "open"]
        );
        let open_target = &questions[2];
        assert_eq!(
            open_target
                .candidates
                .iter()
                .map(|candidate| candidate.id.as_str())
                .collect::<Vec<_>>(),
            vec!["open#1", "open#2"]
        );
        let first_description = open_target.candidates[0]
            .description
            .as_deref()
            .unwrap_or_default();
        assert!(
            first_description.contains("订单页签"),
            "{first_description}"
        );
        assert!(
            first_description.contains("mysql · shop.orders"),
            "{first_description}"
        );
        let second_description = open_target.candidates[1]
            .description
            .as_deref()
            .unwrap_or_default();
        assert!(
            second_description.contains("客户页签"),
            "{second_description}"
        );
        assert!(
            second_description.contains("mysql · shop.customers"),
            "{second_description}"
        );
    }

    #[test]
    fn jev_rejects_unknown_operation_and_target_outside_operation() {
        let unknown_operation = JevPageDecisionProvider::new(
            Arc::new(FixedDecision::new(response(vec![
                answer("operation", "drop", vec![("drop", 1.0)], None),
                answer("drop_target", "done", vec![("done", 1.0)], None),
            ]))),
            "jev-model-unknown-operation",
        );
        assert!(matches!(
            unknown_operation.decide(&request_with_targets(), &fluxdb_core::CancelFlag::new()),
            Err(DecisionError::Invalid(_))
        ));

        let wrong_target = JevPageDecisionProvider::new(
            Arc::new(FixedDecision::new(response(vec![
                answer(
                    "operation",
                    "open",
                    vec![("open", 0.8), ("done", 0.2)],
                    None,
                ),
                answer("open_target", "done", vec![("done", 1.0)], None),
                answer("done_target", "done", vec![("done", 1.0)], None),
            ]))),
            "jev-model-wrong-target",
        );
        assert!(matches!(
            wrong_target.decide(&request_with_targets(), &fluxdb_core::CancelFlag::new()),
            Err(DecisionError::Invalid(_))
        ));
    }

    #[test]
    fn jev_rejects_missing_answers() {
        let missing_operation = JevPageDecisionProvider::new(
            Arc::new(FixedDecision::new(response(vec![answer(
                "done_target",
                "done",
                vec![("done", 1.0)],
                None,
            )]))),
            "jev-model-missing-operation",
        );
        assert!(matches!(
            missing_operation.decide(&request(), &fluxdb_core::CancelFlag::new()),
            Err(DecisionError::Invalid(_))
        ));

        let missing_target = JevPageDecisionProvider::new(
            Arc::new(FixedDecision::new(response(vec![answer(
                "operation",
                "done",
                vec![("done", 0.7), ("reobserve", 0.3)],
                None,
            )]))),
            "jev-model-missing-target",
        );
        assert!(matches!(
            missing_target.decide(&request(), &fluxdb_core::CancelFlag::new()),
            Err(DecisionError::Invalid(_))
        ));
    }

    #[test]
    fn jev_invalid_dual_answer_records_circuit_failure() {
        let fixed = Arc::new(FixedDecision::new(response(vec![
            answer("operation", "drop", vec![("drop", 1.0)], None),
            answer("drop_target", "done", vec![("done", 1.0)], None),
        ])));
        let provider = JevPageDecisionProvider::new(fixed.clone(), "jev-model-circuit-dual");
        for _ in 0..crate::CIRCUIT_FAILURE_THRESHOLD {
            assert!(matches!(
                provider.decide(&request(), &fluxdb_core::CancelFlag::new()),
                Err(DecisionError::Invalid(_))
            ));
        }
        assert!(matches!(
            provider.decide(&request(), &fluxdb_core::CancelFlag::new()),
            Err(DecisionError::Unavailable(_))
        ));
        assert_eq!(
            fixed.requests().len(),
            crate::CIRCUIT_FAILURE_THRESHOLD as usize
        );
    }

    #[test]
    fn jev_can_select_candidate_requiring_args() {
        let fixed = Arc::new(FixedDecision::new(response(vec![
            answer(
                "operation",
                "set_filter",
                vec![("set_filter", 0.8), ("done", 0.2)],
                None,
            ),
            answer(
                "set_filter_target",
                "set_filter#1",
                vec![("set_filter#1", 1.0)],
                None,
            ),
        ])));
        let provider = JevPageDecisionProvider::new(fixed.clone(), "jev-model-args");
        let decision = provider
            .decide(&request(), &fluxdb_core::CancelFlag::new())
            .expect("args decision");
        assert_eq!(decision.candidate_id.0, "set_filter#1");
        // Jev 只选候选，不生成参数。
        assert_eq!(decision.args, serde_json::json!({}));
        assert!((decision.confidence.unwrap_or_default() - 0.8).abs() < 1e-5);
        let requests = fixed.requests();
        let operation = &requests[0].questions[0];
        assert!(
            operation
                .candidates
                .iter()
                .any(|candidate| candidate.id == "set_filter"),
            "{:?}",
            operation.candidates
        );
        assert!(
            requests[0]
                .questions
                .iter()
                .any(|question| question.id == "set_filter_target")
        );
    }
}
