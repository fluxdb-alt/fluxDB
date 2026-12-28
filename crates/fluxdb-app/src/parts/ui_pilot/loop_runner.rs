// UI Pilot 单轮循环：观察 → 决策 → 校验 → 执行 → 重观察。
//
// - 每拍只执行一个动作；动作发出前消费 action_id，Stale 只重观察不重放；
// - 预算有界、可取消；连续 3 次无页面变化且非控制动作判无进展；
// - Jev 作为快速通道（primary），任何不可用/非法/低置信自动降级到 LLM（fallback）；
//   两者都不可用时返回 Unavailable，不执行动作。

use super::broker::PageBroker;
use super::decision::{
    DecisionError, PageDecisionProvider, PageDecisionRequest, PilotDriver, PilotDriverState,
    check_confidence, decision_needs_helper_args, filter_candidates_by_query, focus_candidates,
};
use super::protocol::{
    ActionId, CandidateEffect, PageAction, PageCandidate, PageId, PageKind, PagePublication,
    PageReceipt, PageRevision, ReceiptOutcome,
};
use super::validate::{
    PageDecision, PilotError, is_control_op, parse_query_args, validate_decision,
};

/// 默认单轮动作上限（参考 jev-ultrafast 的有界循环）。
pub const DEFAULT_MAX_ACTIONS: u32 = 40;
/// 默认单轮决策/模型请求上限。
pub const DEFAULT_MAX_DECISIONS: u32 = 80;
/// 连续多少次无页面变化后停止。
pub const MAX_NO_PROGRESS: u32 = 3;
const MAX_FOCUSED_CANDIDATES: usize = 120;
/// 页面加载/提交时等待新快照的上限与轮询间隔；等待可取消且不消耗决策次数。
const BUSY_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
const BUSY_WAIT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(40);
/// 单轮 helper 结果缓存上限；只在完整输入相同时复用，避免无界增长。
const MAX_HELPER_CACHE_ENTRIES: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PilotBudget {
    pub max_actions: u32,
    pub max_decisions: u32,
}

impl Default for PilotBudget {
    fn default() -> Self {
        Self {
            max_actions: DEFAULT_MAX_ACTIONS,
            max_decisions: DEFAULT_MAX_DECISIONS,
        }
    }
}

/// 本轮循环内生效的候选文本筛选；页面/revision 变化或执行实际动作后清除。
#[derive(Clone, Debug)]
struct ActiveQuery {
    page: PageId,
    revision: PageRevision,
    text: String,
    limit: usize,
}

/// 桌面端执行器：把已校验动作映射到本地 UI 操作并返回事实回执。
pub trait PageActionExecutor {
    fn execute(&mut self, action: &PageAction, cancel: &fluxdb_core::CancelFlag) -> PageReceipt;

    /// 目标达成的独立校验；不能只信决策模型返回 done。
    fn verify_goal(&self, _goal: &str, _publication: &PagePublication) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PilotStep {
    pub candidate_id: String,
    pub op: String,
    pub effect: CandidateEffect,
    pub outcome: Option<ReceiptOutcome>,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnOutcome {
    Done { detail: String },
    NeedUser { reason: String },
    Blocked { reason: String },
    Stopped,
    Paused(PilotError),
}

#[derive(Clone, Debug)]
pub struct PilotTurnResult {
    pub outcome: TurnOutcome,
    pub driver: PilotDriver,
    pub steps: Vec<PilotStep>,
    pub actions_executed: u32,
    pub decisions: u32,
}

#[derive(Default)]
struct ActionSequence(u64);

impl ActionSequence {
    fn next(&mut self, page: &PageId, revision: u64) -> ActionId {
        self.0 = self.0.wrapping_add(1);
        ActionId(format!("{}:{}:{}", page.0, revision, self.0))
    }
}

/// 运行一轮 UI Pilot；`primary` 通常是 Jev 决策适配器，`fallback` 是 LLM 驱动选择器。
#[allow(clippy::too_many_arguments)]
pub fn run_page_turn(
    goal: &str,
    page: &PageId,
    broker: &PageBroker,
    primary: Option<&dyn PageDecisionProvider>,
    fallback: Option<&dyn PageDecisionProvider>,
    executor: &mut dyn PageActionExecutor,
    budget: PilotBudget,
    cancel: &fluxdb_core::CancelFlag,
    driver_state: Option<&PilotDriverState>,
) -> PilotTurnResult {
    let mut steps: Vec<PilotStep> = Vec::new();
    let mut actions_executed = 0u32;
    let mut decisions = 0u32;
    let mut no_progress = 0u32;
    let mut current_page = page.clone();
    let mut sequence = ActionSequence::default();
    let mut helper_cache = HelperCache::default();
    let mut active_query: Option<ActiveQuery> = None;
    let mut active_driver = if primary.is_some() {
        PilotDriver::Jev
    } else if fallback.is_some() {
        PilotDriver::Llm
    } else {
        PilotDriver::Unavailable
    };
    if let Some(state) = driver_state {
        state.set(active_driver);
    }
    let finish = |outcome, driver, steps, actions_executed, decisions| PilotTurnResult {
        outcome,
        driver,
        steps,
        actions_executed,
        decisions,
    };

    if active_driver == PilotDriver::Unavailable {
        return finish(
            TurnOutcome::Paused(PilotError::Unavailable("未配置可用的决策模型".into())),
            active_driver,
            steps,
            0,
            0,
        );
    }

    loop {
        if cancel.is_cancelled() {
            return finish(
                TurnOutcome::Stopped,
                active_driver,
                steps,
                actions_executed,
                decisions,
            );
        }
        if decisions >= budget.max_decisions || actions_executed >= budget.max_actions {
            return finish(
                TurnOutcome::Paused(PilotError::BudgetExhausted),
                active_driver,
                steps,
                actions_executed,
                decisions,
            );
        }
        let Some(publication) = broker.latest(&current_page) else {
            return finish(
                TurnOutcome::Paused(PilotError::Unavailable("目标页面尚未接入界面操控".into())),
                active_driver,
                steps,
                actions_executed,
                decisions,
            );
        };
        if publication.snapshot.busy {
            match wait_for_page_idle(broker, &current_page, publication.revision, cancel) {
                BusyWait::Changed => continue,
                BusyWait::Cancelled => {
                    return finish(
                        TurnOutcome::Stopped,
                        active_driver,
                        steps,
                        actions_executed,
                        decisions,
                    );
                }
                BusyWait::TimedOut => {
                    return finish(
                        TurnOutcome::NeedUser {
                            reason: "页面仍在加载或提交，请稍后重试".into(),
                        },
                        active_driver,
                        steps,
                        actions_executed,
                        decisions,
                    );
                }
            }
        }

        if active_query.as_ref().is_some_and(|query| {
            query.page != publication.page || query.revision != publication.revision
        }) {
            active_query = None;
        }
        let mut visible = publication.clone();
        if let Some(query) = active_query.as_ref() {
            filter_candidates_by_query(&mut visible, &query.text, query.limit);
        }
        let recent_actions: Vec<String> = steps
            .iter()
            .rev()
            .take(8)
            .map(|step| format!("{} {} -> {}", step.candidate_id, step.op, step.detail))
            .collect();
        let mut focused = visible.clone();
        focus_candidates(&mut focused, goal, MAX_FOCUSED_CANDIDATES);
        let request = PageDecisionRequest {
            goal: goal.to_string(),
            publication: focused,
            recent_actions,
        };

        decisions += 1;
        let decision = match decide_with_fallback(
            &request,
            cancel,
            primary,
            fallback,
            &mut active_driver,
            driver_state,
            &mut helper_cache,
        ) {
            Ok(decision) => decision,
            Err(error) => {
                let outcome = match error {
                    DecisionError::Unavailable(reason) => {
                        TurnOutcome::Paused(PilotError::Unavailable(reason))
                    }
                    DecisionError::Timeout => {
                        TurnOutcome::Paused(PilotError::Unavailable("决策请求超时".into()))
                    }
                    DecisionError::Invalid(reason) => {
                        TurnOutcome::Paused(PilotError::InvalidDecision(reason))
                    }
                    DecisionError::LowConfidence => TurnOutcome::NeedUser {
                        reason: "决策置信度不足，需要用户确认下一步".into(),
                    },
                    DecisionError::Cancelled => TurnOutcome::Stopped,
                };
                return finish(outcome, active_driver, steps, actions_executed, decisions);
            }
        };

        // 动作前校验：必须属于当前可见发布、revision 一致、参数符合 schema。
        let action = match validate_decision(
            &visible,
            publication.revision,
            &decision,
            sequence.next(&current_page, publication.revision.0),
        ) {
            Ok(action) => action,
            Err(error) => {
                let outcome = match error {
                    PilotError::StaleRevision { .. } => {
                        // 陈旧只触发下一次重观察，不执行动作。
                        steps.push(PilotStep {
                            candidate_id: decision.candidate_id.0.clone(),
                            op: "validate".into(),
                            effect: CandidateEffect::Control,
                            outcome: Some(ReceiptOutcome::Stale),
                            detail: "页面版本已变化，重新观察".into(),
                        });
                        continue;
                    }
                    PilotError::UnknownCandidate(_)
                    | PilotError::InvalidTarget(_)
                    | PilotError::InvalidArgs(_) => {
                        TurnOutcome::Paused(PilotError::InvalidDecision(error.to_string()))
                    }
                    other => TurnOutcome::Paused(other),
                };
                return finish(outcome, active_driver, steps, actions_executed, decisions);
            }
        };
        let candidate = visible
            .candidate(&decision.candidate_id)
            .cloned()
            .expect("validate_decision 已确认候选存在");

        if is_control_op(&candidate.op) {
            if candidate.op == "query" {
                let (text, limit) = match parse_query_args(&action.args) {
                    Ok(parsed) => parsed,
                    Err(reason) => {
                        steps.push(PilotStep {
                            candidate_id: candidate.id.0.clone(),
                            op: candidate.op.clone(),
                            effect: CandidateEffect::Control,
                            outcome: Some(ReceiptOutcome::Rejected),
                            detail: reason.clone(),
                        });
                        return finish(
                            TurnOutcome::Paused(PilotError::InvalidDecision(
                                PilotError::InvalidArgs(reason).to_string(),
                            )),
                            active_driver,
                            steps,
                            actions_executed,
                            decisions,
                        );
                    }
                };
                // 重新从原始发布筛选，允许连续 query 收窄或放宽；不消耗动作预算。
                let mut filtered = publication.clone();
                let matched = filter_candidates_by_query(&mut filtered, &text, limit);
                active_query = Some(ActiveQuery {
                    page: publication.page.clone(),
                    revision: publication.revision,
                    text: text.clone(),
                    limit,
                });
                steps.push(PilotStep {
                    candidate_id: candidate.id.0.clone(),
                    op: candidate.op.clone(),
                    effect: CandidateEffect::Control,
                    outcome: None,
                    detail: format!("query {text} -> {matched} 个匹配"),
                });
                continue;
            }
            steps.push(PilotStep {
                candidate_id: candidate.id.0.clone(),
                op: candidate.op.clone(),
                effect: CandidateEffect::Control,
                outcome: None,
                detail: candidate.title.clone(),
            });
            match candidate.op.as_str() {
                "reobserve" => {
                    no_progress += 1;
                    if no_progress >= MAX_NO_PROGRESS {
                        return finish(
                            TurnOutcome::Blocked {
                                reason: "多次重新观察仍无进展".into(),
                            },
                            active_driver,
                            steps,
                            actions_executed,
                            decisions,
                        );
                    }
                    continue;
                }
                "ask_user" => {
                    return finish(
                        TurnOutcome::NeedUser {
                            reason: candidate.title,
                        },
                        active_driver,
                        steps,
                        actions_executed,
                        decisions,
                    );
                }
                "blocked" => {
                    return finish(
                        TurnOutcome::Blocked {
                            reason: candidate.title,
                        },
                        active_driver,
                        steps,
                        actions_executed,
                        decisions,
                    );
                }
                "done" => {
                    if executor.verify_goal(goal, &publication) {
                        return finish(
                            TurnOutcome::Done {
                                detail: candidate.title,
                            },
                            active_driver,
                            steps,
                            actions_executed,
                            decisions,
                        );
                    }
                    return finish(
                        TurnOutcome::NeedUser {
                            reason: "模型声称完成，但当前页面状态未通过校验".into(),
                        },
                        active_driver,
                        steps,
                        actions_executed,
                        decisions,
                    );
                }
                _ => continue,
            }
        }

        if !broker.consume_action(&action.action_id) {
            steps.push(PilotStep {
                candidate_id: candidate.id.0.clone(),
                op: candidate.op.clone(),
                effect: candidate.effect,
                outcome: Some(ReceiptOutcome::Stale),
                detail: "动作已消费，不重复执行".into(),
            });
            continue;
        }

        let receipt = executor.execute(&action, cancel);
        // 实际动作可能改变当前页面内容；旧 query 过滤不延续到动作之后。
        active_query = None;
        let page_changed = receipt
            .page_after
            .as_ref()
            .is_some_and(|next| next != &publication.page);
        if let Some(next_page) = receipt.page_after.clone() {
            current_page = next_page;
        }
        broker.complete(receipt.clone());
        actions_executed += 1;
        let detail = receipt.detail.clone();
        let outcome = receipt.outcome;
        steps.push(PilotStep {
            candidate_id: candidate.id.0.clone(),
            op: candidate.op.clone(),
            effect: candidate.effect,
            outcome: Some(outcome),
            detail: detail.clone(),
        });
        match outcome {
            ReceiptOutcome::Ok => {
                let changed = page_changed
                    || receipt
                        .revision_after
                        .is_some_and(|revision| revision != publication.revision);
                if changed {
                    no_progress = 0;
                } else {
                    no_progress += 1;
                    if no_progress >= MAX_NO_PROGRESS {
                        return finish(
                            TurnOutcome::Blocked {
                                reason: "连续多次操作后页面无变化".into(),
                            },
                            active_driver,
                            steps,
                            actions_executed,
                            decisions,
                        );
                    }
                }
            }
            ReceiptOutcome::Stale => {
                // 过期只重新观察，不自动重放。
                no_progress += 1;
                if no_progress >= MAX_NO_PROGRESS {
                    return finish(
                        TurnOutcome::Blocked {
                            reason: "页面持续变化，未能稳定执行".into(),
                        },
                        active_driver,
                        steps,
                        actions_executed,
                        decisions,
                    );
                }
            }
            ReceiptOutcome::Cancelled => {
                return finish(
                    TurnOutcome::Stopped,
                    active_driver,
                    steps,
                    actions_executed,
                    decisions,
                );
            }
            ReceiptOutcome::Rejected | ReceiptOutcome::Denied | ReceiptOutcome::Failed => {
                return finish(
                    TurnOutcome::Paused(PilotError::Unavailable(detail)),
                    active_driver,
                    steps,
                    actions_executed,
                    decisions,
                );
            }
        }
    }
}

enum BusyWait {
    Changed,
    Cancelled,
    TimedOut,
}

fn wait_for_page_idle(
    broker: &PageBroker,
    page: &PageId,
    revision: super::protocol::PageRevision,
    cancel: &fluxdb_core::CancelFlag,
) -> BusyWait {
    let started = std::time::Instant::now();
    loop {
        if cancel.is_cancelled() {
            return BusyWait::Cancelled;
        }
        match broker.latest(page) {
            Some(latest) if latest.revision != revision || !latest.snapshot.busy => {
                return BusyWait::Changed;
            }
            None => return BusyWait::Changed,
            Some(_) => {}
        }
        if started.elapsed() >= BUSY_WAIT_TIMEOUT {
            return BusyWait::TimedOut;
        }
        std::thread::sleep(BUSY_WAIT_INTERVAL);
    }
}

/// helper 缓存键：完整 helper 输入（目标、选中候选、schema/固定参数与页面公开状态）。
/// 不含最近动作与任何凭据，避免复用不同输入或把敏感信息带入缓存。
#[derive(Clone, Debug, PartialEq, Eq)]
struct HelperCacheKey {
    goal: String,
    candidate_id: String,
    args_schema: String,
    fixed_args: String,
    page: String,
    kind: PageKind,
    revision: u64,
    state: String,
}

impl HelperCacheKey {
    fn new(request: &PageDecisionRequest, candidate: &PageCandidate) -> Self {
        Self {
            goal: request.goal.clone(),
            candidate_id: candidate.id.0.clone(),
            args_schema: candidate.args_schema.to_string(),
            fixed_args: candidate.args.to_string(),
            page: request.publication.page.0.clone(),
            kind: request.publication.kind,
            revision: request.publication.revision.0,
            state: request.publication.snapshot.state.to_string(),
        }
    }
}

/// 单轮内有效的有界 helper 结果缓存；仅完整输入一致时复用（如 stale 同状态重试）。
#[derive(Default)]
struct HelperCache {
    entries: Vec<(HelperCacheKey, PageDecision)>,
}

impl HelperCache {
    fn get(&self, key: &HelperCacheKey) -> Option<PageDecision> {
        self.entries
            .iter()
            .find(|(cached_key, _)| cached_key == key)
            .map(|(_, decision)| decision.clone())
    }

    fn insert(&mut self, key: HelperCacheKey, decision: PageDecision) {
        self.entries.retain(|(cached_key, _)| cached_key != &key);
        self.entries.insert(0, (key, decision));
        self.entries.truncate(MAX_HELPER_CACHE_ENTRIES);
    }
}

fn set_driver(
    active_driver: &mut PilotDriver,
    driver_state: Option<&PilotDriverState>,
    driver: PilotDriver,
) {
    *active_driver = driver;
    if let Some(state) = driver_state {
        state.set(driver);
    }
}

/// 需要补参时的 LLM helper：只按完整输入缓存，失败/取消不缓存也不执行。
fn helper_decision(
    request: &PageDecisionRequest,
    candidate: &PageCandidate,
    fallback: &dyn PageDecisionProvider,
    cancel: &fluxdb_core::CancelFlag,
    cache: &mut HelperCache,
) -> Result<PageDecision, DecisionError> {
    if cancel.is_cancelled() {
        return Err(DecisionError::Cancelled);
    }
    let key = HelperCacheKey::new(request, candidate);
    if let Some(decision) = cache.get(&key) {
        return Ok(decision);
    }
    let decision = fallback.decide(request, cancel).and_then(|decision| {
        check_confidence(&decision)?;
        Ok(decision)
    })?;
    cache.insert(key, decision.clone());
    Ok(decision)
}

fn decide_with_fallback(
    request: &PageDecisionRequest,
    cancel: &fluxdb_core::CancelFlag,
    primary: Option<&dyn PageDecisionProvider>,
    fallback: Option<&dyn PageDecisionProvider>,
    active_driver: &mut PilotDriver,
    driver_state: Option<&PilotDriverState>,
    helper_cache: &mut HelperCache,
) -> Result<PageDecision, DecisionError> {
    let mut primary_error = None;
    if let Some(provider) = primary {
        match provider.decide(request, cancel).and_then(|decision| {
            check_confidence(&decision)?;
            Ok(decision)
        }) {
            Ok(decision) => {
                // 选中候选需要参数时升级 LLM helper 补参；同候选保留 Jev 驱动，
                // 不同候选则采用 LLM 的完整决策，最终仍走 validate_decision。
                if let Some(candidate) = request.publication.candidate(&decision.candidate_id)
                    && decision_needs_helper_args(candidate, &decision.args)
                    && let Some(fallback) = fallback
                {
                    let helper =
                        helper_decision(request, candidate, fallback, cancel, helper_cache)?;
                    if helper.candidate_id == decision.candidate_id {
                        set_driver(active_driver, driver_state, PilotDriver::Jev);
                        return Ok(PageDecision {
                            candidate_id: decision.candidate_id,
                            args: helper.args,
                            confidence: decision.confidence,
                        });
                    }
                    set_driver(active_driver, driver_state, PilotDriver::Llm);
                    return Ok(helper);
                }
                set_driver(active_driver, driver_state, PilotDriver::Jev);
                return Ok(decision);
            }
            Err(error) => primary_error = Some(error),
        }
    }
    let Some(provider) = fallback else {
        return Err(primary_error
            .unwrap_or_else(|| DecisionError::Unavailable("未配置备用选择模型".into())));
    };
    match provider.decide(request, cancel).and_then(|decision| {
        check_confidence(&decision)?;
        Ok(decision)
    }) {
        Ok(decision) => {
            set_driver(active_driver, driver_state, PilotDriver::Llm);
            Ok(decision)
        }
        Err(error) => Err(match (primary_error, error) {
            (Some(primary), DecisionError::Unavailable(_)) => primary,
            (_, fallback) => fallback,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_pilot::decision::FixedDecisionProvider;
    use crate::ui_pilot::protocol::{
        CandidateId, PageCandidate, PageKind, PageRevision, PageSnapshot, PageTargetId,
    };
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};

    fn candidate(id: &str, op: &str, effect: CandidateEffect) -> PageCandidate {
        PageCandidate {
            id: CandidateId(id.into()),
            op: op.into(),
            title: op.into(),
            target: None,
            args: serde_json::json!({}),
            args_schema: serde_json::Value::Null,
            effect,
            risk: fluxdb_core::ToolRisk::Read,
            requires_approval: false,
            object: None,
        }
    }

    fn publication(revision: u64) -> PagePublication {
        PagePublication {
            page: PageId::new("p"),
            kind: PageKind::DataTable,
            revision: PageRevision(revision),
            snapshot: PageSnapshot {
                page: PageId::new("p"),
                kind: PageKind::DataTable,
                title: "orders".into(),
                revision: PageRevision(revision),
                busy: false,
                state: serde_json::json!({"rows": 7}),
            },
            targets: BTreeMap::<PageTargetId, _>::new(),
            candidates: vec![
                candidate(
                    "set_filter#1",
                    "set_filter",
                    CandidateEffect::LocalUiMutation,
                ),
                candidate("reobserve", "reobserve", CandidateEffect::Control),
                candidate("done", "done", CandidateEffect::Control),
            ],
            truncated: false,
        }
    }

    #[derive(Default)]
    struct RecordingExecutor {
        executed: Arc<Mutex<Vec<PageAction>>>,
        goal_ok: bool,
    }

    impl PageActionExecutor for RecordingExecutor {
        fn execute(
            &mut self,
            action: &PageAction,
            _cancel: &fluxdb_core::CancelFlag,
        ) -> PageReceipt {
            self.executed.lock().expect("lock").push(action.clone());
            PageReceipt {
                action_id: action.action_id.clone(),
                outcome: ReceiptOutcome::Ok,
                detail: "ok".into(),
                revision_after: Some(PageRevision(action.expected_revision.0 + 1)),
                page_after: None,
            }
        }
        fn verify_goal(&self, _goal: &str, _publication: &PagePublication) -> bool {
            self.goal_ok
        }
    }

    fn choose(id: &str) -> FixedDecisionProvider {
        FixedDecisionProvider {
            decision: Ok(PageDecision {
                candidate_id: CandidateId(id.into()),
                args: serde_json::json!({}),
                confidence: Some(0.9),
            }),
        }
    }

    #[test]
    fn primary_jev_is_used_and_done_requires_goal_verification() {
        let broker = PageBroker::new();
        broker.publish(publication(1));
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let result = run_page_turn(
            "筛选",
            &PageId::new("p"),
            &broker,
            Some(&choose("done")),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        assert_eq!(result.driver, PilotDriver::Jev);
    }

    #[test]
    fn page_after_moves_observation_to_new_page() {
        let broker = PageBroker::new();
        broker.publish(PagePublication {
            page: PageId::new("objects:1"),
            kind: PageKind::ObjectList,
            revision: PageRevision(1),
            snapshot: PageSnapshot {
                page: PageId::new("objects:1"),
                kind: PageKind::ObjectList,
                title: "表".into(),
                revision: PageRevision(1),
                busy: false,
                state: serde_json::json!({}),
            },
            targets: BTreeMap::<PageTargetId, _>::new(),
            candidates: vec![candidate(
                "open_table#1",
                "open_table",
                CandidateEffect::Navigation,
            )],
            truncated: false,
        });
        broker.publish(PagePublication {
            page: PageId::new("data:2"),
            kind: PageKind::DataTable,
            revision: PageRevision(1),
            snapshot: PageSnapshot {
                page: PageId::new("data:2"),
                kind: PageKind::DataTable,
                title: "orders".into(),
                revision: PageRevision(1),
                busy: false,
                state: serde_json::json!({"rows": 7}),
            },
            targets: BTreeMap::<PageTargetId, _>::new(),
            candidates: vec![candidate("done", "done", CandidateEffect::Control)],
            truncated: false,
        });

        struct NavigatingExecutor {
            executed: Arc<Mutex<Vec<PageAction>>>,
        }
        impl PageActionExecutor for NavigatingExecutor {
            fn execute(
                &mut self,
                action: &PageAction,
                _cancel: &fluxdb_core::CancelFlag,
            ) -> PageReceipt {
                self.executed.lock().expect("lock").push(action.clone());
                PageReceipt {
                    action_id: action.action_id.clone(),
                    outcome: ReceiptOutcome::Ok,
                    detail: "已打开表".into(),
                    revision_after: Some(PageRevision(1)),
                    page_after: Some(PageId::new("data:2")),
                }
            }
            fn verify_goal(&self, _goal: &str, _publication: &PagePublication) -> bool {
                true
            }
        }

        struct RecordingQueue {
            seen_pages: Arc<Mutex<Vec<PageId>>>,
            decisions: Arc<Mutex<VecDeque<String>>>,
        }
        impl PageDecisionProvider for RecordingQueue {
            fn decide(
                &self,
                request: &PageDecisionRequest,
                _cancel: &fluxdb_core::CancelFlag,
            ) -> Result<PageDecision, DecisionError> {
                self.seen_pages
                    .lock()
                    .expect("lock")
                    .push(request.publication.page.clone());
                let id = self
                    .decisions
                    .lock()
                    .expect("lock")
                    .pop_front()
                    .unwrap_or_else(|| "blocked".into());
                Ok(PageDecision {
                    candidate_id: CandidateId(id),
                    args: serde_json::json!({}),
                    confidence: Some(0.9),
                })
            }
        }

        let executed = Arc::new(Mutex::new(Vec::new()));
        let seen_pages = Arc::new(Mutex::new(Vec::new()));
        let provider = RecordingQueue {
            seen_pages: seen_pages.clone(),
            decisions: Arc::new(Mutex::new(VecDeque::from([
                "open_table#1".to_string(),
                "done".to_string(),
            ]))),
        };
        let mut executor = NavigatingExecutor {
            executed: executed.clone(),
        };
        let result = run_page_turn(
            "打开 orders",
            &PageId::new("objects:1"),
            &broker,
            Some(&provider),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        assert_eq!(executed.lock().expect("lock").len(), 1);
        assert_eq!(
            seen_pages.lock().expect("lock").as_slice(),
            [PageId::new("objects:1"), PageId::new("data:2")]
        );
        assert_eq!(result.steps.len(), 2);
    }

    #[test]
    fn busy_page_waits_for_new_snapshot_before_deciding() {
        let broker = Arc::new(PageBroker::new());
        let mut initial = publication(1);
        initial.snapshot.busy = true;
        broker.publish(initial);
        let publisher = {
            let broker = Arc::clone(&broker);
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(30));
                let mut ready = publication(2);
                ready.snapshot.busy = false;
                broker.publish(ready);
            })
        };
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let result = run_page_turn(
            "筛选",
            &PageId::new("p"),
            &broker,
            Some(&choose("done")),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        publisher.join().expect("publisher");
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        assert_eq!(result.decisions, 1);
    }

    #[test]
    fn primary_failure_falls_back_to_llm() {
        let broker = PageBroker::new();
        broker.publish(publication(1));
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let primary = FixedDecisionProvider {
            decision: Err(DecisionError::Unavailable("no credentials".into())),
        };
        let cancel = fluxdb_core::CancelFlag::new();
        // LLM 返回 set_filter 后页面 revision 变化；测试中直接推进到 done 会一直
        // 使用旧 publication，因此这里验证降级与一次执行即可。
        let fallback = Arc::new(Mutex::new(VecDeque::from([
            "set_filter#1".to_string(),
            "reobserve".to_string(),
        ])));
        struct QueueProvider(Arc<Mutex<VecDeque<String>>>);
        impl PageDecisionProvider for QueueProvider {
            fn decide(
                &self,
                _request: &PageDecisionRequest,
                _cancel: &fluxdb_core::CancelFlag,
            ) -> Result<PageDecision, DecisionError> {
                let id = self
                    .0
                    .lock()
                    .expect("lock")
                    .pop_front()
                    .unwrap_or_else(|| "blocked".into());
                Ok(PageDecision {
                    candidate_id: CandidateId(id),
                    args: serde_json::json!({}),
                    confidence: Some(0.9),
                })
            }
        }
        let queue = QueueProvider(fallback);
        let result = run_page_turn(
            "筛选",
            &PageId::new("p"),
            &broker,
            Some(&primary),
            Some(&queue),
            &mut executor,
            PilotBudget {
                max_actions: 1,
                max_decisions: 4,
            },
            &cancel,
            None,
        );
        assert_eq!(result.actions_executed, 1);
        assert_eq!(result.driver, PilotDriver::Llm);
        assert_eq!(executor.executed.lock().expect("lock").len(), 1);
    }

    #[test]
    fn mutating_candidate_is_forwarded_to_desktop_approval() {
        let broker = PageBroker::new();
        let mut page = publication(1);
        page.candidates.push(candidate(
            "update_rows#1",
            "update_rows",
            CandidateEffect::Mutating,
        ));
        broker.publish(page);
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let provider = Arc::new(Mutex::new(VecDeque::from([
            "update_rows#1".to_string(),
            "done".to_string(),
        ])));
        struct QueueProvider(Arc<Mutex<VecDeque<String>>>);
        impl PageDecisionProvider for QueueProvider {
            fn decide(
                &self,
                _request: &PageDecisionRequest,
                _cancel: &fluxdb_core::CancelFlag,
            ) -> Result<PageDecision, DecisionError> {
                let id = self
                    .0
                    .lock()
                    .expect("lock")
                    .pop_front()
                    .unwrap_or_else(|| "blocked".into());
                Ok(PageDecision {
                    candidate_id: CandidateId(id),
                    args: serde_json::json!({}),
                    confidence: Some(0.9),
                })
            }
        }
        let queue = QueueProvider(provider);
        let result = run_page_turn(
            "更新状态",
            &PageId::new("p"),
            &broker,
            Some(&queue),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        assert_eq!(result.actions_executed, 1);
        let executed = executor.executed.lock().expect("lock");
        assert_eq!(executed.len(), 1);
        assert_eq!(
            executed[0].candidate_id,
            CandidateId("update_rows#1".into())
        );
    }

    #[test]
    fn invalid_candidate_is_not_executed() {
        let broker = PageBroker::new();
        broker.publish(publication(1));
        let mut executor = RecordingExecutor::default();
        let provider = FixedDecisionProvider {
            decision: Ok(PageDecision {
                candidate_id: CandidateId("not-in-list".into()),
                args: serde_json::json!({}),
                confidence: Some(0.9),
            }),
        };
        let result = run_page_turn(
            "x",
            &PageId::new("p"),
            &broker,
            Some(&provider),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Paused(_)));
        assert!(executor.executed.lock().expect("lock").is_empty());
    }

    #[test]
    fn no_provider_is_unavailable_without_actions() {
        let broker = PageBroker::new();
        broker.publish(publication(1));
        let mut executor = RecordingExecutor::default();
        let result = run_page_turn(
            "x",
            &PageId::new("p"),
            &broker,
            None,
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(
            result.outcome,
            TurnOutcome::Paused(PilotError::Unavailable(_))
        ));
        assert_eq!(result.driver, PilotDriver::Unavailable);
    }

    fn args_publication(revision: u64) -> PagePublication {
        let mut page = publication(revision);
        page.candidates[0].args_schema = serde_json::json!({
            "type": "object",
            "required": ["field"],
            "properties": {
                "field": {"type": "string"},
                "value": {"type": "string"}
            }
        });
        page
    }

    fn set_filter_decision(args: serde_json::Value) -> PageDecision {
        PageDecision {
            candidate_id: CandidateId("set_filter#1".into()),
            args,
            confidence: Some(0.9),
        }
    }

    struct CountingProvider {
        decision: Result<PageDecision, DecisionError>,
        calls: Arc<Mutex<u32>>,
    }

    impl CountingProvider {
        fn new(decision: Result<PageDecision, DecisionError>) -> (Self, Arc<Mutex<u32>>) {
            let calls = Arc::new(Mutex::new(0));
            (
                Self {
                    decision,
                    calls: calls.clone(),
                },
                calls,
            )
        }
    }

    impl PageDecisionProvider for CountingProvider {
        fn decide(
            &self,
            _request: &PageDecisionRequest,
            _cancel: &fluxdb_core::CancelFlag,
        ) -> Result<PageDecision, DecisionError> {
            *self.calls.lock().expect("lock") += 1;
            self.decision.clone()
        }
    }

    #[test]
    fn jev_args_candidate_uses_helper_and_keeps_jev_driver() {
        let broker = PageBroker::new();
        broker.publish(args_publication(1));
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let primary = FixedDecisionProvider {
            decision: Ok(set_filter_decision(serde_json::json!({}))),
        };
        let (fallback, helper_calls) = CountingProvider::new(Ok(set_filter_decision(
            serde_json::json!({"field": "amount", "value": "1000"}),
        )));
        let result = run_page_turn(
            "筛选金额大于 1000",
            &PageId::new("p"),
            &broker,
            Some(&primary),
            Some(&fallback),
            &mut executor,
            PilotBudget {
                max_actions: 1,
                max_decisions: 2,
            },
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert_eq!(result.actions_executed, 1);
        assert_eq!(result.driver, PilotDriver::Jev);
        assert_eq!(*helper_calls.lock().expect("lock"), 1);
        let executed = executor.executed.lock().expect("lock");
        assert_eq!(executed.len(), 1);
        assert_eq!(executed[0].candidate_id, CandidateId("set_filter#1".into()));
        assert_eq!(executed[0].args["field"], "amount");
        assert_eq!(executed[0].args["value"], "1000");
    }

    #[test]
    fn zero_arg_jev_candidate_does_not_call_helper() {
        let broker = PageBroker::new();
        broker.publish(args_publication(1));
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let primary = choose("done");
        let (fallback, helper_calls) =
            CountingProvider::new(Err(DecisionError::Invalid("不应调用 helper".into())));
        let result = run_page_turn(
            "完成",
            &PageId::new("p"),
            &broker,
            Some(&primary),
            Some(&fallback),
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        assert_eq!(result.driver, PilotDriver::Jev);
        assert_eq!(*helper_calls.lock().expect("lock"), 0);
        assert!(executor.executed.lock().expect("lock").is_empty());
    }

    #[test]
    fn helper_failure_or_cancel_does_not_execute() {
        for (error, cancelled) in [
            (DecisionError::Invalid("helper 无效".into()), false),
            (DecisionError::Cancelled, true),
        ] {
            let broker = PageBroker::new();
            broker.publish(args_publication(1));
            let mut executor = RecordingExecutor {
                goal_ok: true,
                ..Default::default()
            };
            let primary = FixedDecisionProvider {
                decision: Ok(set_filter_decision(serde_json::json!({}))),
            };
            let (fallback, helper_calls) = CountingProvider::new(Err(error));
            let result = run_page_turn(
                "筛选",
                &PageId::new("p"),
                &broker,
                Some(&primary),
                Some(&fallback),
                &mut executor,
                PilotBudget::default(),
                &fluxdb_core::CancelFlag::new(),
                None,
            );
            if cancelled {
                assert_eq!(result.outcome, TurnOutcome::Stopped);
            } else {
                assert!(matches!(
                    result.outcome,
                    TurnOutcome::Paused(PilotError::InvalidDecision(_))
                ));
            }
            assert_eq!(*helper_calls.lock().expect("lock"), 1);
            assert_eq!(result.actions_executed, 0);
            assert!(executor.executed.lock().expect("lock").is_empty());
        }
    }

    #[test]
    fn args_candidate_without_fallback_is_rejected_without_execution() {
        let broker = PageBroker::new();
        broker.publish(args_publication(1));
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let primary = FixedDecisionProvider {
            decision: Ok(set_filter_decision(serde_json::json!({}))),
        };
        let result = run_page_turn(
            "筛选",
            &PageId::new("p"),
            &broker,
            Some(&primary),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(
            result.outcome,
            TurnOutcome::Paused(PilotError::InvalidDecision(_))
        ));
        assert_eq!(result.driver, PilotDriver::Jev);
        assert_eq!(result.actions_executed, 0);
        assert!(executor.executed.lock().expect("lock").is_empty());
    }

    #[test]
    fn helper_selecting_different_candidate_switches_driver_to_llm() {
        let broker = PageBroker::new();
        broker.publish(args_publication(1));
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let primary = FixedDecisionProvider {
            decision: Ok(set_filter_decision(serde_json::json!({}))),
        };
        let (fallback, helper_calls) = CountingProvider::new(Ok(PageDecision {
            candidate_id: CandidateId("done".into()),
            args: serde_json::json!({}),
            confidence: Some(0.9),
        }));
        let result = run_page_turn(
            "筛选",
            &PageId::new("p"),
            &broker,
            Some(&primary),
            Some(&fallback),
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        assert_eq!(result.driver, PilotDriver::Llm);
        assert_eq!(*helper_calls.lock().expect("lock"), 1);
        assert!(executor.executed.lock().expect("lock").is_empty());
    }

    #[test]
    fn helper_result_cache_is_reused_for_identical_stale_retry() {
        struct StaleExecutor {
            executed: Arc<Mutex<Vec<PageAction>>>,
        }
        impl PageActionExecutor for StaleExecutor {
            fn execute(
                &mut self,
                action: &PageAction,
                _cancel: &fluxdb_core::CancelFlag,
            ) -> PageReceipt {
                self.executed.lock().expect("lock").push(action.clone());
                PageReceipt {
                    action_id: action.action_id.clone(),
                    outcome: ReceiptOutcome::Stale,
                    detail: "stale".into(),
                    revision_after: None,
                    page_after: None,
                }
            }
        }

        let broker = PageBroker::new();
        broker.publish(args_publication(1));
        let executed = Arc::new(Mutex::new(Vec::new()));
        let mut executor = StaleExecutor {
            executed: executed.clone(),
        };
        let primary = FixedDecisionProvider {
            decision: Ok(set_filter_decision(serde_json::json!({}))),
        };
        let (fallback, helper_calls) = CountingProvider::new(Ok(set_filter_decision(
            serde_json::json!({"field": "amount"}),
        )));
        let result = run_page_turn(
            "筛选",
            &PageId::new("p"),
            &broker,
            Some(&primary),
            Some(&fallback),
            &mut executor,
            PilotBudget {
                max_actions: 2,
                max_decisions: 4,
            },
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert_eq!(result.actions_executed, 2);
        assert_eq!(*helper_calls.lock().expect("lock"), 1);
        assert_eq!(executed.lock().expect("lock").len(), 2);
    }

    #[test]
    fn helper_cache_key_requires_exact_input_and_excludes_recent_actions() {
        let page = args_publication(1);
        let candidate = page
            .candidate(&CandidateId("set_filter#1".into()))
            .expect("candidate");
        let base_request = PageDecisionRequest {
            goal: "筛选 amount".into(),
            publication: page.clone(),
            recent_actions: vec!["password=hunter2".into()],
        };
        let key = HelperCacheKey::new(&base_request, candidate);
        // 最近动作不是 helper 输入的一部分：变化不外泄也不同 key。
        let mut other_actions = base_request.clone();
        other_actions.recent_actions = vec!["token=also-secret".into()];
        assert_eq!(key, HelperCacheKey::new(&other_actions, candidate));
        let debug = format!("{key:?}");
        assert!(!debug.contains("hunter2"));
        assert!(!debug.contains("also-secret"));

        let mut changed_goal = base_request.clone();
        changed_goal.goal = "筛选 status".into();
        assert_ne!(key, HelperCacheKey::new(&changed_goal, candidate));
        let mut changed_state = base_request.clone();
        changed_state.publication.snapshot.state = serde_json::json!({"rows": 8});
        assert_ne!(key, HelperCacheKey::new(&changed_state, candidate));
        let mut changed_revision = base_request.clone();
        changed_revision.publication.revision = PageRevision(2);
        assert_ne!(key, HelperCacheKey::new(&changed_revision, candidate));
        let mut changed_schema = candidate.clone();
        changed_schema.args_schema = serde_json::json!({"type": "object", "required": ["other"]});
        assert_ne!(key, HelperCacheKey::new(&base_request, &changed_schema));
        let mut changed_id = candidate.clone();
        changed_id.id = CandidateId("set_filter#2".into());
        assert_ne!(key, HelperCacheKey::new(&base_request, &changed_id));
    }

    #[test]
    fn helper_cache_is_bounded() {
        let page = args_publication(1);
        let candidate = page
            .candidate(&CandidateId("set_filter#1".into()))
            .expect("candidate");
        let decision = set_filter_decision(serde_json::json!({"field": "amount"}));
        let mut cache = HelperCache::default();
        let request_for = |goal: String| PageDecisionRequest {
            goal,
            publication: page.clone(),
            recent_actions: Vec::new(),
        };
        for index in 0..MAX_HELPER_CACHE_ENTRIES + 4 {
            let request = request_for(format!("goal {index}"));
            cache.insert(HelperCacheKey::new(&request, candidate), decision.clone());
        }
        assert_eq!(cache.entries.len(), MAX_HELPER_CACHE_ENTRIES);
        let latest = request_for(format!("goal {}", MAX_HELPER_CACHE_ENTRIES + 3));
        assert!(
            cache
                .get(&HelperCacheKey::new(&latest, candidate))
                .is_some()
        );
        let oldest = request_for("goal 0".into());
        assert!(
            cache
                .get(&HelperCacheKey::new(&oldest, candidate))
                .is_none()
        );
    }

    fn query_candidate() -> PageCandidate {
        PageCandidate {
            id: CandidateId("query".into()),
            op: "query".into(),
            title: "按文本筛选当前页面候选".into(),
            target: None,
            args: serde_json::json!({}),
            args_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": {"type": "string", "minLength": 1, "maxLength": 200},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50}
                }
            }),
            effect: CandidateEffect::Control,
            risk: fluxdb_core::ToolRisk::Read,
            requires_approval: false,
            object: None,
        }
    }

    fn query_controls() -> Vec<PageCandidate> {
        vec![
            candidate("reobserve", "reobserve", CandidateEffect::Control),
            candidate("ask_user", "ask_user", CandidateEffect::Control),
            candidate("blocked", "blocked", CandidateEffect::Control),
            query_candidate(),
            candidate("done", "done", CandidateEffect::Control),
        ]
    }

    fn large_query_publication(revision: u64) -> PagePublication {
        let mut candidates = Vec::new();
        for index in 0..150 {
            let id = format!("item-{index}/open");
            let mut item = candidate(&id, "open", CandidateEffect::Navigation);
            item.title = if (135..140).contains(&index) {
                format!("Target Needle {index}")
            } else {
                format!("条目 {index}")
            };
            candidates.push(item);
        }
        candidates.extend(query_controls());
        let page = PageId::new("p");
        PagePublication {
            page: page.clone(),
            kind: PageKind::DataTable,
            revision: PageRevision(revision),
            snapshot: PageSnapshot {
                page,
                kind: PageKind::DataTable,
                title: "orders".into(),
                revision: PageRevision(revision),
                busy: false,
                state: serde_json::json!({"rows": 150}),
            },
            targets: BTreeMap::<PageTargetId, _>::new(),
            candidates,
            truncated: false,
        }
    }

    struct ScriptedQueryProvider {
        decisions: Mutex<VecDeque<PageDecision>>,
        seen: Mutex<Vec<(Vec<String>, Vec<String>)>>,
    }

    impl PageDecisionProvider for ScriptedQueryProvider {
        fn decide(
            &self,
            request: &PageDecisionRequest,
            _cancel: &fluxdb_core::CancelFlag,
        ) -> Result<PageDecision, DecisionError> {
            self.seen.lock().expect("lock").push((
                request
                    .publication
                    .candidates
                    .iter()
                    .map(|candidate| candidate.id.0.clone())
                    .collect(),
                request.recent_actions.clone(),
            ));
            self.decisions
                .lock()
                .expect("lock")
                .pop_front()
                .ok_or_else(|| DecisionError::Unavailable("脚本决策已用尽".into()))
        }
    }

    #[test]
    fn query_control_filters_candidates_then_executes_target() {
        let broker = PageBroker::new();
        broker.publish(large_query_publication(1));
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let provider = ScriptedQueryProvider {
            decisions: Mutex::new(VecDeque::from([
                PageDecision {
                    candidate_id: CandidateId("query".into()),
                    args: serde_json::json!({"text": "target needle", "limit": 5}),
                    confidence: Some(0.9),
                },
                PageDecision {
                    candidate_id: CandidateId("item-137/open".into()),
                    args: serde_json::json!({}),
                    confidence: Some(0.9),
                },
                PageDecision {
                    candidate_id: CandidateId("done".into()),
                    args: serde_json::json!({}),
                    confidence: Some(0.9),
                },
            ])),
            seen: Mutex::new(Vec::new()),
        };
        let result = run_page_turn(
            "完成",
            &PageId::new("p"),
            &broker,
            Some(&provider),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        let control_count = query_controls().len();
        let seen = provider.seen.lock().expect("lock");
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].0.len(), MAX_FOCUSED_CANDIDATES + control_count);
        assert!(seen[1].0.len() <= 5 + control_count);
        assert!(seen[1].0.contains(&"item-137/open".to_string()));
        assert!(seen[1].0.contains(&"query".to_string()));
        assert!(
            seen[1]
                .1
                .iter()
                .any(|line| line.contains("query") && line.contains("5 个匹配"))
        );
        // 执行实际动作后旧 query 过滤清除。
        assert!(seen[2].0.len() > 5 + control_count);
        assert!(seen[2].0.len() <= MAX_FOCUSED_CANDIDATES + control_count);
        assert_eq!(result.actions_executed, 1);
        assert_eq!(result.decisions, 3);
        let executed = executor.executed.lock().expect("lock");
        assert_eq!(executed.len(), 1);
        assert_eq!(
            executed[0].candidate_id,
            CandidateId("item-137/open".into())
        );
        let query_step = result
            .steps
            .iter()
            .find(|step| step.op == "query")
            .expect("query step");
        assert!(query_step.detail.contains("5 个匹配"));
    }

    #[test]
    fn invalid_query_args_are_rejected_without_action() {
        let invalid_args = [
            serde_json::json!({}),
            serde_json::json!({"text": ""}),
            serde_json::json!({"text": "a".repeat(201)}),
            serde_json::json!({"text": "x", "limit": 0}),
            serde_json::json!({"text": "x", "limit": 51}),
            serde_json::json!({"text": "x", "extra": true}),
            serde_json::json!({"text": "   "}),
        ];
        for args in invalid_args {
            let broker = PageBroker::new();
            let mut page = publication(1);
            page.candidates.push(query_candidate());
            broker.publish(page);
            let mut executor = RecordingExecutor {
                goal_ok: true,
                ..Default::default()
            };
            let provider = FixedDecisionProvider {
                decision: Ok(PageDecision {
                    candidate_id: CandidateId("query".into()),
                    args: args.clone(),
                    confidence: Some(0.9),
                }),
            };
            let result = run_page_turn(
                "完成",
                &PageId::new("p"),
                &broker,
                Some(&provider),
                None,
                &mut executor,
                PilotBudget::default(),
                &fluxdb_core::CancelFlag::new(),
                None,
            );
            assert!(
                matches!(
                    result.outcome,
                    TurnOutcome::Paused(PilotError::InvalidDecision(_))
                ),
                "args={args} outcome={:?}",
                result.outcome
            );
            assert_eq!(result.actions_executed, 0);
            assert!(executor.executed.lock().expect("lock").is_empty());
        }
    }

    #[test]
    fn query_filter_clears_when_page_revision_changes_and_does_not_spend_actions() {
        struct PublishingProvider {
            broker: Arc<PageBroker>,
            next: Mutex<Option<PagePublication>>,
            calls: Mutex<u32>,
            seen: Mutex<Vec<Vec<String>>>,
        }

        impl PageDecisionProvider for PublishingProvider {
            fn decide(
                &self,
                request: &PageDecisionRequest,
                _cancel: &fluxdb_core::CancelFlag,
            ) -> Result<PageDecision, DecisionError> {
                let call = {
                    let mut calls = self.calls.lock().expect("lock");
                    let call = *calls;
                    *calls += 1;
                    call
                };
                self.seen.lock().expect("lock").push(
                    request
                        .publication
                        .candidates
                        .iter()
                        .map(|candidate| candidate.id.0.clone())
                        .collect(),
                );
                if call == 0 {
                    if let Some(next) = self.next.lock().expect("lock").take() {
                        self.broker.publish(next);
                    }
                    return Ok(PageDecision {
                        candidate_id: CandidateId("query".into()),
                        args: serde_json::json!({"text": "目标", "limit": 1}),
                        confidence: Some(0.9),
                    });
                }
                Ok(PageDecision {
                    candidate_id: CandidateId("done".into()),
                    args: serde_json::json!({}),
                    confidence: Some(0.9),
                })
            }
        }

        let broker = Arc::new(PageBroker::new());
        broker.publish(large_query_publication(1));
        let mut next = publication(2);
        next.candidates = vec![
            candidate("new-a", "open", CandidateEffect::Navigation),
            candidate("new-b", "open", CandidateEffect::Navigation),
            candidate("new-c", "open", CandidateEffect::Navigation),
            candidate("reobserve", "reobserve", CandidateEffect::Control),
            candidate("done", "done", CandidateEffect::Control),
        ];
        let provider = PublishingProvider {
            broker: broker.clone(),
            next: Mutex::new(Some(next)),
            calls: Mutex::new(0),
            seen: Mutex::new(Vec::new()),
        };
        let mut executor = RecordingExecutor {
            goal_ok: true,
            ..Default::default()
        };
        let result = run_page_turn(
            "完成",
            &PageId::new("p"),
            &broker,
            Some(&provider),
            None,
            &mut executor,
            PilotBudget::default(),
            &fluxdb_core::CancelFlag::new(),
            None,
        );
        assert!(matches!(result.outcome, TurnOutcome::Done { .. }));
        assert_eq!(result.actions_executed, 0);
        assert_eq!(result.decisions, 2);
        assert!(executor.executed.lock().expect("lock").is_empty());
        let seen = provider.seen.lock().expect("lock");
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[1],
            vec![
                "new-a".to_string(),
                "new-b".to_string(),
                "new-c".to_string(),
                "reobserve".to_string(),
                "done".to_string(),
            ]
        );
    }
}
