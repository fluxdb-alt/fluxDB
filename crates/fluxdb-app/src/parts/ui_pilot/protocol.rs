// UI Pilot 页面协议：桌面端与 app 层只通过这里的结构交换快照、候选与动作。
//
// 约束：
// - 模型只能选择页面发布的候选 id，不能直接写 selector、坐标、命令或 SQL；
// - 所有动作绑定发布时的 revision，执行前重新校验，过期只重观察不重放；
// - 快照/候选/回执禁止携带连接凭据或密钥明文。

use std::collections::BTreeMap;

#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct PageId(pub String);

impl PageId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct PageRevision(pub u64);

#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct PageTargetId(pub String);

#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct CandidateId(pub String);

#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ActionId(pub String);

/// 结构化对象标识；禁止用裸表名作为动作目标。
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ObjectRef {
    pub connection_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub object: String,
}

impl ObjectRef {
    /// 给用户看的完整路径，用于消歧卡与审批卡；不包含连接配置。
    pub fn display_path(&self) -> String {
        let mut path = self.connection_id.clone();
        if let Some(database) = self.database.as_deref().filter(|v| !v.is_empty()) {
            path.push_str(" · ");
            path.push_str(database);
        }
        if let Some(schema) = self.schema.as_deref().filter(|v| !v.is_empty()) {
            path.push('.');
            path.push_str(schema);
        }
        path.push('.');
        path.push_str(&self.object);
        path
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageKind {
    DataTable,
    ObjectList,
    SqlEditor,
    HttpPanel,
    Knowledge,
    Redis,
    Mongo,
    ErDiagram,
    Settings,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateEffect {
    ReadOnly,
    Navigation,
    LocalUiMutation,
    Mutating,
    ExternalSideEffect,
    /// 控制候选：重观察、询问用户、报告无法继续或完成。
    Control,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PageTarget {
    pub id: PageTargetId,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<ObjectRef>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PageCandidate {
    pub id: CandidateId,
    pub op: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<PageTargetId>,
    /// 初始/固定参数；模型只补充 schema 允许的参数。
    #[serde(default)]
    pub args: serde_json::Value,
    /// 参数校验使用现有 schema 子集；缺失视为不接受额外参数。
    #[serde(default)]
    pub args_schema: serde_json::Value,
    pub effect: CandidateEffect,
    pub risk: fluxdb_core::ToolRisk,
    /// 发布方判定需人工确认；app 只据此选择等待预算，最终由桌面端二次校验。
    #[serde(default)]
    pub requires_approval: bool,
    #[serde(default)]
    pub object: Option<ObjectRef>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PageSnapshot {
    pub page: PageId,
    pub kind: PageKind,
    pub title: String,
    pub revision: PageRevision,
    /// 页面正在加载或提交时循环等待新快照，不消耗决策次数。
    #[serde(default)]
    pub busy: bool,
    /// 有界、脱敏的可见状态。
    pub state: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PagePublication {
    pub page: PageId,
    pub kind: PageKind,
    pub revision: PageRevision,
    pub snapshot: PageSnapshot,
    #[serde(default)]
    pub targets: BTreeMap<PageTargetId, PageTarget>,
    #[serde(default)]
    pub candidates: Vec<PageCandidate>,
    pub truncated: bool,
}

impl PagePublication {
    pub fn candidate(&self, id: &CandidateId) -> Option<&PageCandidate> {
        self.candidates.iter().find(|candidate| &candidate.id == id)
    }
}

/// 代码写入的唯一权威动作；模型只产出 candidate_id + 可选参数。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PageAction {
    pub action_id: ActionId,
    pub page: PageId,
    pub expected_revision: PageRevision,
    pub candidate_id: CandidateId,
    #[serde(default)]
    pub args: serde_json::Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptOutcome {
    Ok,
    Stale,
    Rejected,
    Denied,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PageReceipt {
    pub action_id: ActionId,
    pub outcome: ReceiptOutcome,
    pub detail: String,
    pub revision_after: Option<PageRevision>,
    /// 导航动作改变了前台页面时给出新页面 id，循环据此继续观察新页面。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_after: Option<PageId>,
}

/// 固定候选上限，超出时按发布顺序截断并显式标记。
pub const MAX_CANDIDATES: usize = 250;
/// 单次快照/回执状态文本上限，避免把整页数据塞进决策请求。
pub const MAX_STATE_BYTES: usize = 48 * 1024;
