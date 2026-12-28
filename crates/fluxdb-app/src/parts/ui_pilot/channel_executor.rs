// 通过既有有界 `UiAction` 通道把已校验页面动作交给桌面端，并等待桌面端回执。
//
// 后台 actor 线程轮询回执（分片等待，可取消、有超时），不阻塞 UI 线程；
// 桌面端执行后调用 `PageBroker::complete`。

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::broker::PageBroker;
use super::loop_runner::PageActionExecutor;
use super::page_security::{PageActionAuthorization, PageActionIdentity, PageActionSecurity};
use super::protocol::{PageAction, PagePublication, PageReceipt, ReceiptOutcome};

const DEFAULT_ACTION_TIMEOUT: Duration = Duration::from_secs(5);
/// 需要人工审批的动作允许用户阅读确认卡，仍受总上限与取消约束。
const APPROVAL_ACTION_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_SLICE: Duration = Duration::from_millis(10);

pub struct ChannelPageExecutor {
    actions: Arc<dyn crate::UiActionSink>,
    broker: Arc<PageBroker>,
    timeout: Duration,
    /// 本轮第一次动作执行前的页面状态，用于 `done` 的独立变化校验。
    before_state: Option<serde_json::Value>,
    /// 页面动作安全门；未装配时 fail closed，不向桌面端提交动作。
    security: Option<Arc<PageActionSecurity>>,
    identity: Option<PageActionIdentity>,
    action_sequence: u64,
}

impl ChannelPageExecutor {
    pub fn new(actions: Arc<dyn crate::UiActionSink>, broker: Arc<PageBroker>) -> Self {
        Self {
            actions,
            broker,
            timeout: DEFAULT_ACTION_TIMEOUT,
            before_state: None,
            security: None,
            identity: None,
            action_sequence: 0,
        }
    }

    /// 装配逐动作审计与 `ExecutionSecurity` 授权所需的快照和外层调用身份。
    pub fn with_security(
        mut self,
        security: Arc<PageActionSecurity>,
        identity: PageActionIdentity,
    ) -> Self {
        self.security = Some(security);
        self.identity = Some(identity);
        self
    }
}

impl PageActionExecutor for ChannelPageExecutor {
    fn execute(&mut self, action: &PageAction, cancel: &fluxdb_core::CancelFlag) -> PageReceipt {
        if cancel.is_cancelled() {
            self.broker.expire_action(&action.action_id);
            return cancelled(action);
        }
        if self.before_state.is_none() {
            self.before_state = self
                .broker
                .latest(&action.page)
                .map(|publication| publication.snapshot.state);
        }
        // 每次提交桌面端前，必须基于最新发布做强制审计与内核授权；
        // 缺少安全上下文或任一判定为拒绝都直接写回 Denied 回执，不提交桌面端。
        let latest = self.broker.latest(&action.page);
        self.action_sequence = self.action_sequence.saturating_add(1);
        let sequence = self.action_sequence;
        let authorization = match (self.security.as_ref(), self.identity.as_ref()) {
            (Some(security), Some(identity)) => {
                security.authorize_action(action, latest.as_ref(), identity, sequence, cancel)
            }
            _ => PageActionAuthorization::Deny {
                detail: "页面动作缺少安全上下文，未执行".into(),
            },
        };
        let authorization_requires_approval =
            matches!(&authorization, PageActionAuthorization::RequireApproval);
        if let PageActionAuthorization::Deny { detail } = authorization {
            let receipt = PageReceipt {
                action_id: action.action_id.clone(),
                outcome: ReceiptOutcome::Denied,
                detail,
                revision_after: None,
                page_after: None,
            };
            self.broker.complete(receipt.clone());
            return receipt;
        }
        if let Err(error) = self
            .actions
            .submit(crate::UiAction::PageAction(action.clone()))
        {
            return PageReceipt {
                action_id: action.action_id.clone(),
                outcome: ReceiptOutcome::Failed,
                detail: error.message().into(),
                revision_after: None,
                page_after: None,
            };
        }
        let needs_approval = authorization_requires_approval
            || self
                .broker
                .latest(&action.page)
                .and_then(|publication| publication.candidate(&action.candidate_id).cloned())
                .is_some_and(|candidate| {
                    candidate.requires_approval
                        || matches!(
                            candidate.effect,
                            super::protocol::CandidateEffect::Mutating
                                | super::protocol::CandidateEffect::ExternalSideEffect
                        )
                });
        let deadline = Instant::now()
            + if needs_approval {
                APPROVAL_ACTION_TIMEOUT
            } else {
                self.timeout
            };
        loop {
            if let Some(receipt) = self.broker.take_receipt(&action.action_id) {
                return receipt;
            }
            if cancel.is_cancelled() {
                self.broker.expire_action(&action.action_id);
                return cancelled(action);
            }
            if Instant::now() >= deadline {
                self.broker.expire_action(&action.action_id);
                return PageReceipt {
                    action_id: action.action_id.clone(),
                    outcome: ReceiptOutcome::Failed,
                    detail: "页面动作执行超时".into(),
                    revision_after: None,
                    page_after: None,
                };
            }
            std::thread::sleep(POLL_SLICE);
        }
    }

    fn verify_goal(&self, _goal: &str, publication: &PagePublication) -> bool {
        // 不凭模型自述放行：必须至少有一个页面动作成功执行，且最新可见状态与
        // 本轮开始前不同、当前不处于 loading，才接受 done。
        // ponytail: 语义级目标校验（逐页 verifier）尚未接入，先以可观察状态变化兜底。
        let Some(before) = self.before_state.as_ref() else {
            return false;
        };
        if publication.snapshot.busy
            || publication
                .snapshot
                .state
                .get("loading")
                .and_then(|v| v.as_bool())
                == Some(true)
        {
            return false;
        }
        before != &publication.snapshot.state
    }
}

fn cancelled(action: &PageAction) -> PageReceipt {
    PageReceipt {
        action_id: action.action_id.clone(),
        outcome: ReceiptOutcome::Cancelled,
        detail: "用户已停止".into(),
        revision_after: None,
        page_after: None,
    }
}

#[cfg(test)]
mod ui_pilot_channel_executor_tests {
    use super::*;
    use crate::ui_pilot::page_security::test_support::{cleanup, seed_tool_call, temp_storage};
    use crate::ui_pilot::protocol::{
        ActionId, CandidateEffect, CandidateId, PageAction, PageCandidate, PageId, PageKind,
        PagePublication, PageRevision, PageSnapshot,
    };
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct CapturingSink {
        actions: Mutex<Vec<crate::UiAction>>,
    }

    impl crate::UiActionSink for CapturingSink {
        fn submit(&self, action: crate::UiAction) -> Result<(), crate::UiActionError> {
            self.actions.lock().expect("lock").push(action);
            Ok(())
        }
    }

    #[test]
    fn timed_out_action_is_expired_and_cannot_execute_late() {
        let storage = temp_storage("channel-timeout");
        seed_tool_call(&storage, "timeout-session", "timeout-turn", "timeout-call");
        let broker = Arc::new(PageBroker::new());
        let page = PageId::new("data:1");
        broker.publish(PagePublication {
            page: page.clone(),
            kind: PageKind::DataTable,
            revision: PageRevision(1),
            snapshot: PageSnapshot {
                page: page.clone(),
                kind: PageKind::DataTable,
                title: "orders".into(),
                revision: PageRevision(1),
                busy: false,
                state: serde_json::json!({"loading": false}),
            },
            targets: BTreeMap::new(),
            candidates: vec![PageCandidate {
                id: CandidateId("clear_filters#1".into()),
                op: "clear_filters".into(),
                title: "清空筛选".into(),
                target: None,
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::LocalUiMutation,
                risk: fluxdb_core::ToolRisk::Read,
                requires_approval: false,
                object: None,
            }],
            truncated: false,
        });
        let sink = Arc::new(CapturingSink {
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(
            PageActionSecurity::with_audit_hook(&storage, Arc::new(crate::KernelAuditHook))
                .expect("security"),
        );
        let mut executor = ChannelPageExecutor::new(
            Arc::clone(&sink) as Arc<dyn crate::UiActionSink>,
            Arc::clone(&broker),
        )
        .with_security(
            security,
            PageActionIdentity {
                turn_id: "timeout-turn".into(),
                call_id: "timeout-call".into(),
            },
        );
        executor.timeout = Duration::from_millis(20);
        let action = PageAction {
            action_id: ActionId("a-timeout".into()),
            page,
            expected_revision: PageRevision(1),
            candidate_id: CandidateId("clear_filters#1".into()),
            args: serde_json::json!({}),
        };
        assert!(broker.consume_action(&action.action_id));
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Failed);
        assert!(broker.is_action_expired(&action.action_id));
        assert_eq!(sink.actions.lock().expect("lock").len(), 1);
        cleanup(&storage);
    }
}
