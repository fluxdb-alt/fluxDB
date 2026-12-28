// 页面决策提供者：Jev（快速通道）与 LLM 驱动模式共用同一候选表与输出结构。
//
// Jev 不可用、未配置、熔断、超时、返回非法或低置信时由循环降级到 LLM 驱动；
// 两者都不接受时明确返回 Unavailable，不执行任何界面动作。

use std::sync::atomic::{AtomicU8, Ordering};

use super::protocol::{PageCandidate, PageId, PagePublication, PageRevision};
use super::validate::{PageDecision, PilotError};

#[derive(Clone, Debug)]
pub struct PageDecisionRequest {
    pub goal: String,
    pub publication: PagePublication,
    /// 最近动作摘要（脱敏、有界），帮助模型避免重复无效操作。
    pub recent_actions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionError {
    Unavailable(String),
    Timeout,
    Invalid(String),
    LowConfidence,
    Cancelled,
}

impl std::fmt::Display for DecisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(f, "决策模型不可用: {reason}"),
            Self::Timeout => f.write_str("决策模型超时"),
            Self::Invalid(reason) => write!(f, "决策响应无效: {reason}"),
            Self::LowConfidence => f.write_str("决策置信度不足"),
            Self::Cancelled => f.write_str("决策已取消"),
        }
    }
}

impl std::error::Error for DecisionError {}

pub trait PageDecisionProvider: Send + Sync {
    fn decide(
        &self,
        request: &PageDecisionRequest,
        cancel: &fluxdb_core::CancelFlag,
    ) -> Result<PageDecision, DecisionError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PilotDriver {
    Jev,
    Llm,
    Unavailable,
}

impl PilotDriver {
    pub fn label(self) -> &'static str {
        match self {
            Self::Jev => "Jev",
            Self::Llm => "LLM",
            Self::Unavailable => "不可用",
        }
    }
}

/// 线程安全的驱动状态；UI 只读展示，不在消息里切模式。
#[derive(Default)]
pub struct PilotDriverState(AtomicU8);

impl PilotDriverState {
    pub fn get(&self) -> PilotDriver {
        match self.0.load(Ordering::Relaxed) {
            1 => PilotDriver::Jev,
            2 => PilotDriver::Llm,
            _ => PilotDriver::Unavailable,
        }
    }

    pub fn set(&self, driver: PilotDriver) {
        self.0.store(
            match driver {
                PilotDriver::Unavailable => 0,
                PilotDriver::Jev => 1,
                PilotDriver::Llm => 2,
            },
            Ordering::Relaxed,
        );
    }
}

/// 生成给 LLM/日志看的候选表文本；候选只含当前页真实可做的操作。
pub fn candidate_table(publication: &PagePublication) -> String {
    let mut out = format!(
        "页面: {} ({:?}) revision {}\n状态: {}\n候选:\n",
        publication.snapshot.title,
        publication.kind,
        publication.revision.0,
        publication.snapshot.state
    );
    for candidate in &publication.candidates {
        let target = candidate
            .target
            .as_ref()
            .map(|id| id.0.as_str())
            .unwrap_or("none");
        out.push_str(&format!(
            "{}  {}  [{}]  {}\n",
            candidate.id.0, candidate.op, target, candidate.title
        ));
    }
    if publication.truncated {
        out.push_str("（候选超出上限，已截断）\n");
    }
    out
}

/// LLM 驱动模式提示词：要求只返回严格 JSON，不生成 selector/坐标/命令。
pub fn llm_decision_prompt(request: &PageDecisionRequest) -> String {
    let mut prompt = String::from(
        "你是界面操控选择器。只能从下列候选里选一个，输出严格 JSON：\
         {\"candidate_id\":\"...\",\"args\":{...},\"confidence\":0.0}。\
         不得输出候选之外的 id、selector、坐标、SQL 或命令；答案不需要文本时 args 为空对象。\
         目标完成用 done，信息不足用 ask_user，无法继续用 blocked。\n",
    );
    prompt.push_str(&candidate_table(&request.publication));
    prompt.push_str(&format!("目标: {}\n", request.goal));
    if !request.recent_actions.is_empty() {
        prompt.push_str("最近动作:\n");
        for action in request.recent_actions.iter().rev().take(8) {
            prompt.push_str("- ");
            prompt.push_str(action);
            prompt.push('\n');
        }
    }
    prompt
}

/// 解析 LLM 返回的选择 JSON（允许代码围栏）；未知字段直接拒绝。
pub fn parse_decision_json(raw: &str) -> Result<PageDecision, PilotError> {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|value| value.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|_| PilotError::InvalidDecision("不是合法 JSON".into()))?;
    let object = value
        .as_object()
        .ok_or_else(|| PilotError::InvalidDecision("响应必须是对象".into()))?;
    if let Some(extra) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "candidate_id" | "args" | "confidence"))
    {
        return Err(PilotError::InvalidDecision(format!("含未知字段: {extra}")));
    }
    let candidate_id = object
        .get("candidate_id")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| PilotError::InvalidDecision("缺少 candidate_id".into()))?;
    if candidate_id.len() > 128 {
        return Err(PilotError::InvalidDecision("candidate_id 过长".into()));
    }
    let args = object
        .get("args")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    if !args.is_object() {
        return Err(PilotError::InvalidDecision("args 必须是对象".into()));
    }
    let confidence = match object.get("confidence") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => value
            .as_f64()
            .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
            .map(|value| value as f32)
            .ok_or_else(|| PilotError::InvalidDecision("confidence 必须在 [0,1]".into()))
            .map(Some)?,
    };
    Ok(PageDecision {
        candidate_id: super::protocol::CandidateId(candidate_id.to_string()),
        args,
        confidence,
    })
}

/// 低置信门槛与 ai_jev 一致；LLM 模式同样要求达到最低置信度。
pub const MIN_DECISION_CONFIDENCE: f32 = 0.34;

pub fn check_confidence(decision: &PageDecision) -> Result<(), DecisionError> {
    if let Some(confidence) = decision.confidence
        && confidence < MIN_DECISION_CONFIDENCE
    {
        return Err(DecisionError::LowConfidence);
    }
    Ok(())
}

/// 候选量太多时只保留与目标关键词有交集的项，避免提示无限增长；控制候选始终保留。
pub fn focus_candidates(publication: &mut PagePublication, goal: &str, limit: usize) {
    if publication.candidates.len() <= limit {
        return;
    }
    let keywords: Vec<String> = goal
        .split(|c: char| !c.is_ascii_alphanumeric() && !('\u{4e00}'..='\u{9fff}').contains(&c))
        .filter(|part| part.chars().count() >= 2)
        .map(|part| part.to_ascii_lowercase())
        .collect();
    let score = |candidate: &PageCandidate| -> usize {
        let haystack =
            format!("{} {} {}", candidate.op, candidate.title, candidate.id.0).to_ascii_lowercase();
        keywords
            .iter()
            .filter(|keyword| haystack.contains(keyword.as_str()))
            .count()
    };
    let mut ranked: Vec<PageCandidate> = publication.candidates.clone();
    ranked.sort_by_key(|candidate| std::cmp::Reverse(score(candidate)));
    // 控制候选永远保留，其余按相关度截断；名额只约束普通候选。
    let mut kept: Vec<PageCandidate> = Vec::new();
    let mut kept_non_control = 0usize;
    for candidate in ranked {
        let control = super::validate::is_control_op(&candidate.op);
        if control || kept_non_control < limit {
            if !control {
                kept_non_control += 1;
            }
            kept.push(candidate);
        }
    }
    kept.sort_by(|left, right| left.id.cmp(&right.id));
    publication.candidates = kept;
    publication.truncated = true;
}

/// 按文本筛选当前发布候选：大小写不敏感匹配公开字段（id/op/title/target/object），
/// 保留全部控制候选（各一次），普通候选最多保留 `limit` 个；返回匹配总数。
pub fn filter_candidates_by_query(
    publication: &mut PagePublication,
    text: &str,
    limit: usize,
) -> usize {
    let needle = text.trim().to_lowercase();
    if needle.is_empty() {
        return 0;
    }
    let limit = limit.clamp(1, super::validate::MAX_QUERY_LIMIT);
    let mut kept = Vec::new();
    let mut kept_non_control = 0usize;
    let mut matched = 0usize;
    for candidate in &publication.candidates {
        if super::validate::is_control_op(&candidate.op) {
            kept.push(candidate.clone());
            continue;
        }
        if !candidate_matches_query(publication, candidate, &needle) {
            continue;
        }
        matched += 1;
        if kept_non_control < limit {
            kept.push(candidate.clone());
            kept_non_control += 1;
        }
    }
    if matched > limit {
        publication.truncated = true;
    }
    publication.candidates = kept;
    matched
}

fn candidate_matches_query(
    publication: &PagePublication,
    candidate: &PageCandidate,
    needle: &str,
) -> bool {
    let matches = |value: &str| value.to_lowercase().contains(needle);
    if matches(&candidate.id.0) || matches(&candidate.op) || matches(&candidate.title) {
        return true;
    }
    if let Some(target_id) = candidate.target.as_ref() {
        if matches(&target_id.0) {
            return true;
        }
        if let Some(target) = publication.targets.get(target_id) {
            if matches(&target.label) {
                return true;
            }
            if target
                .object
                .as_ref()
                .is_some_and(|object| matches(&object.display_path()))
            {
                return true;
            }
        }
    }
    candidate
        .object
        .as_ref()
        .is_some_and(|object| matches(&object.display_path()))
}

/// 判断决策参数是否不足以执行候选：固定参数加决策参数仍无法通过 schema 时，
/// 需要由 LLM helper 补参（最终仍由 `validate_decision` 权威校验）。
pub(crate) fn decision_needs_helper_args(
    candidate: &PageCandidate,
    args: &serde_json::Value,
) -> bool {
    super::validate::merged_args(candidate, args).is_err()
}

/// 测试/嵌入用固定选择器：按 candidate id 直接返回，不依赖网络。
pub struct FixedDecisionProvider {
    pub decision: Result<PageDecision, DecisionError>,
}

impl PageDecisionProvider for FixedDecisionProvider {
    fn decide(
        &self,
        _request: &PageDecisionRequest,
        _cancel: &fluxdb_core::CancelFlag,
    ) -> Result<PageDecision, DecisionError> {
        self.decision.clone()
    }
}

/// 校验页面目标与最新 publication 是否对应；供循环快速拒绝错页动作。
pub fn same_page(publication: &PagePublication, page: &PageId, revision: PageRevision) -> bool {
    &publication.page == page && publication.revision == revision
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llm_json_parser_rejects_unknown_fields_and_bad_confidence() {
        let ok = parse_decision_json(
            "```json\n{\"candidate_id\":\"set_filter#1\",\"args\":{\"value\":\"1000\"},\"confidence\":0.8}\n```",
        )
        .expect("合法选择");
        assert_eq!(ok.candidate_id.0, "set_filter#1");
        assert_eq!(ok.args["value"], "1000");

        assert!(parse_decision_json(r##"{"candidate_id":"x","selector":"#btn"}"##).is_err());
        assert!(parse_decision_json(r#"{"candidate_id":"x","confidence":1.5}"#).is_err());
        assert!(parse_decision_json(r#"{"candidate_id":"x","args":[]}"#).is_err());
    }

    #[test]
    fn low_confidence_is_rejected() {
        let decision = PageDecision {
            candidate_id: super::super::protocol::CandidateId("x".into()),
            args: serde_json::json!({}),
            confidence: Some(0.1),
        };
        assert_eq!(
            check_confidence(&decision),
            Err(DecisionError::LowConfidence)
        );
        let ok = PageDecision {
            confidence: Some(0.8),
            ..decision
        };
        assert_eq!(check_confidence(&ok), Ok(()));
    }

    fn filter_publication(candidates: Vec<PageCandidate>) -> PagePublication {
        use super::super::protocol::{PageKind, PageSnapshot, PageTarget, PageTargetId};
        let mut targets = std::collections::BTreeMap::new();
        targets.insert(
            PageTargetId("target-1".into()),
            PageTarget {
                id: PageTargetId("target-1".into()),
                label: "订单列表节点".into(),
                object: None,
            },
        );
        PagePublication {
            page: PageId::new("p"),
            kind: PageKind::DataTable,
            revision: PageRevision(1),
            snapshot: PageSnapshot {
                page: PageId::new("p"),
                kind: PageKind::DataTable,
                title: "页面".into(),
                revision: PageRevision(1),
                busy: false,
                state: serde_json::json!({}),
            },
            targets,
            candidates,
            truncated: false,
        }
    }

    fn filter_candidate(id: &str, op: &str, title: &str) -> PageCandidate {
        PageCandidate {
            id: super::super::protocol::CandidateId(id.into()),
            op: op.into(),
            title: title.into(),
            target: None,
            args: serde_json::json!({}),
            args_schema: serde_json::Value::Null,
            effect: super::super::protocol::CandidateEffect::Navigation,
            risk: fluxdb_core::ToolRisk::Read,
            requires_approval: false,
            object: None,
        }
    }

    fn control_candidates() -> Vec<PageCandidate> {
        ["reobserve", "ask_user", "blocked", "query", "done"]
            .into_iter()
            .map(|op| {
                let mut candidate = filter_candidate(op, op, op);
                candidate.effect = super::super::protocol::CandidateEffect::Control;
                candidate
            })
            .collect()
    }

    #[test]
    fn query_filter_matches_public_text_case_insensitively_and_keeps_controls_once() {
        let mut candidate_by_target = filter_candidate("item/open", "open", "普通项");
        candidate_by_target.target = Some(super::super::protocol::PageTargetId("target-1".into()));
        let mut candidate_by_object = filter_candidate("row/select", "select", "普通项");
        candidate_by_object.object = Some(super::super::protocol::ObjectRef {
            connection_id: "mysql".into(),
            database: Some("shop".into()),
            schema: None,
            object: "Customers".into(),
        });
        let candidate_by_id = filter_candidate("Alpha/Open", "open", "Big Title");
        let unmatched = filter_candidate("other/open", "open", "其他项");
        let mut candidates = control_candidates();
        candidates.extend([
            unmatched,
            candidate_by_target,
            candidate_by_object,
            candidate_by_id,
        ]);

        // 目标 label 命中
        let mut publication = filter_publication(candidates.clone());
        assert_eq!(
            filter_candidates_by_query(&mut publication, "订单列表", 20),
            1
        );
        assert!(
            publication
                .candidate(&super::super::protocol::CandidateId("item/open".into()))
                .is_some()
        );
        // object 路径大小写不敏感命中
        let mut publication = filter_publication(candidates.clone());
        assert_eq!(
            filter_candidates_by_query(&mut publication, "CUSTOMERS", 20),
            1
        );
        assert!(
            publication
                .candidate(&super::super::protocol::CandidateId("row/select".into()))
                .is_some()
        );
        // id 大小写不敏感命中
        let mut publication = filter_publication(candidates.clone());
        assert_eq!(
            filter_candidates_by_query(&mut publication, "alpha/open", 20),
            1
        );
        assert!(
            publication
                .candidate(&super::super::protocol::CandidateId("Alpha/Open".into()))
                .is_some()
        );
        // title 大小写不敏感命中
        let mut publication = filter_publication(candidates.clone());
        assert_eq!(
            filter_candidates_by_query(&mut publication, "BIG title", 20),
            1
        );
        assert!(
            publication
                .candidate(&super::super::protocol::CandidateId("Alpha/Open".into()))
                .is_some()
        );
        // 命中字符不属于普通候选时，只保留控制候选且不重复
        let mut publication = filter_publication(candidates);
        assert_eq!(filter_candidates_by_query(&mut publication, "query", 20), 0);
        assert_eq!(publication.candidates.len(), 5);
        for op in ["reobserve", "ask_user", "blocked", "query", "done"] {
            assert_eq!(
                publication
                    .candidates
                    .iter()
                    .filter(|candidate| candidate.op == op)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn query_filter_caps_non_control_matches_and_marks_truncated() {
        let mut candidates = control_candidates();
        for index in 0..5 {
            candidates.push(filter_candidate(
                &format!("match-{index}/open"),
                "open",
                &format!("匹配项 {index}"),
            ));
        }
        let mut publication = filter_publication(candidates);
        assert_eq!(filter_candidates_by_query(&mut publication, "匹配项", 2), 5);
        assert!(publication.truncated);
        assert_eq!(publication.candidates.len(), 2 + control_candidates().len());
        assert_eq!(
            publication
                .candidates
                .iter()
                .filter(|candidate| !super::super::validate::is_control_op(&candidate.op))
                .count(),
            2
        );
    }
}
