// 页面快照 broker：只保留每个页面最新一份发布（latest-wins），不排队旧快照。
//
// 动作回执按 action_id 存放，由循环取走；重复执行同一 action_id 直接视为过期，
// 对应参考实现里"决策执行前先消费"的防重复语义。

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::protocol::{
    ActionId, MAX_CANDIDATES, MAX_STATE_BYTES, PageId, PagePublication, PageReceipt,
};

/// 回执/动作记录只保留最近有限条，避免长会话无界增长。
const MAX_RECEIPTS: usize = 256;
const MAX_TRACKED_ACTIONS: usize = 1024;

#[derive(Default)]
pub struct PageBroker {
    inner: Mutex<BrokerState>,
}

#[derive(Default)]
struct BrokerState {
    pages: BTreeMap<PageId, PagePublication>,
    active: Option<PageId>,
    receipts: BTreeMap<ActionId, PageReceipt>,
    consumed_actions: std::collections::BTreeSet<ActionId>,
    expired_actions: std::collections::BTreeSet<ActionId>,
}

impl PageBroker {
    pub fn new() -> Self {
        Self::default()
    }

    /// 发布新快照；候选或状态超限时截断并标记 `truncated`，不保留旧快照。
    pub fn publish(&self, mut publication: PagePublication) {
        if publication.candidates.len() > MAX_CANDIDATES {
            publication.candidates.truncate(MAX_CANDIDATES);
            publication.truncated = true;
        }
        if serde_json::to_vec(&publication.snapshot.state)
            .is_ok_and(|bytes| bytes.len() > MAX_STATE_BYTES)
        {
            tracing::warn!(
                page = %publication.page.0,
                "页面快照状态超过上限，替换为截断标记"
            );
            publication.snapshot.state = serde_json::json!({
                "truncated": true,
                "reason": "state_too_large",
            });
            publication.truncated = true;
        }
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.active = Some(publication.page.clone());
        state.pages.insert(publication.page.clone(), publication);
    }

    /// 当前用户正在看的页面；桌面端发布新快照时更新。
    pub fn active_page(&self) -> Option<PageId> {
        self.inner.lock().ok()?.active.clone()
    }

    /// 页面关闭/离开业务页时清除发布，避免操控旧页。
    pub fn clear(&self, page: &PageId) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.pages.remove(page);
        if state.active.as_ref() == Some(page) {
            state.active = None;
        }
    }

    pub fn latest(&self, page: &PageId) -> Option<PagePublication> {
        self.inner.lock().ok()?.pages.get(page).cloned()
    }

    pub fn all(&self) -> Vec<PagePublication> {
        self.inner
            .lock()
            .map(|state| state.pages.values().cloned().collect())
            .unwrap_or_default()
    }

    /// 登记桌面端执行回执；调用方必须先 `consume_action` 成功。
    pub fn complete(&self, receipt: PageReceipt) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.receipts.insert(receipt.action_id.clone(), receipt);
        while state.receipts.len() > MAX_RECEIPTS {
            state.receipts.pop_first();
        }
    }

    pub fn take_receipt(&self, action_id: &ActionId) -> Option<PageReceipt> {
        self.inner.lock().ok()?.receipts.remove(action_id)
    }

    /// 消费一次动作：同一 action_id 不能执行第二次。
    pub fn consume_action(&self, action_id: &ActionId) -> bool {
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        let inserted = state.consumed_actions.insert(action_id.clone());
        while state.consumed_actions.len() > MAX_TRACKED_ACTIONS {
            state.consumed_actions.pop_first();
        }
        inserted
    }

    /// 超时/取消后标记动作失效，防止排队中的桌面动作迟到执行。
    pub fn expire_action(&self, action_id: &ActionId) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.expired_actions.insert(action_id.clone());
        while state.expired_actions.len() > MAX_TRACKED_ACTIONS {
            state.expired_actions.pop_first();
        }
    }

    pub fn is_action_expired(&self, action_id: &ActionId) -> bool {
        self.inner
            .lock()
            .map(|state| state.expired_actions.contains(action_id))
            .unwrap_or(true)
    }
}

#[cfg(test)]
mod ui_pilot_broker_tests {
    use super::*;
    use crate::ui_pilot::protocol::{
        PageId, PageKind, PagePublication, PageRevision, PageSnapshot, ReceiptOutcome,
    };

    fn publication(page: &str) -> PagePublication {
        PagePublication {
            page: PageId::new(page),
            kind: PageKind::DataTable,
            revision: PageRevision(1),
            snapshot: PageSnapshot {
                page: PageId::new(page),
                kind: PageKind::DataTable,
                title: page.into(),
                revision: PageRevision(1),
                busy: false,
                state: serde_json::json!({}),
            },
            targets: BTreeMap::new(),
            candidates: Vec::new(),
            truncated: false,
        }
    }

    #[test]
    fn action_consumed_once_and_expired_actions_stay_marked() {
        let broker = PageBroker::new();
        broker.publish(publication("p1"));
        assert_eq!(broker.active_page(), Some(PageId::new("p1")));
        let id = ActionId("a1".into());
        assert!(broker.consume_action(&id));
        assert!(!broker.consume_action(&id));
        broker.expire_action(&id);
        assert!(broker.is_action_expired(&id));
        assert!(!broker.is_action_expired(&ActionId("a2".into())));
        broker.complete(PageReceipt {
            action_id: id.clone(),
            outcome: ReceiptOutcome::Ok,
            detail: String::new(),
            revision_after: None,
            page_after: None,
        });
        assert!(broker.take_receipt(&id).is_some());
        assert!(broker.take_receipt(&id).is_none());
    }

    #[test]
    fn oversized_state_is_replaced_with_truncated_marker() {
        let broker = PageBroker::new();
        let mut oversized = publication("p1");
        oversized.snapshot.state = serde_json::json!({
            "blob": "x".repeat(MAX_STATE_BYTES + 1),
        });
        broker.publish(oversized);
        let latest = broker.latest(&PageId::new("p1")).expect("latest");
        assert!(latest.truncated);
        assert_eq!(latest.snapshot.state["reason"], "state_too_large");
    }
}
