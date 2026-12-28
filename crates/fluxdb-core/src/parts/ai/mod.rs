// AI 领域 DTO 与能力契约（设计 §8、§20，T002）。
//
// 分层约定：
// - 本文件只放**无副作用**的数据类型与 trait，不依赖 GPUI、HTTP 客户端或任何具体驱动；
// - 运行时是多实现能力（真实 Provider / scripted Provider / 各种工具），所以用 `dyn` 访问；
// - 凭据明文类型不在这里定义：`SecretInput` 已由 storage 的模型凭据模块提供
//   （不可序列化、Debug 脱敏），避免出现第二份"明文包装"实现。

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// 异步能力返回类型；`Send` 让运行时可以把它交给后台线程池。
pub type AiFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = Result<T>> + Send + 'a>>;

/// 跨线程取消标志：UI/控制队列置位，Provider 与工具在等待期间轮询。
#[derive(Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求取消（幂等）。
    pub fn request(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

impl std::fmt::Debug for CancelFlag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelFlag")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// 模型能力声明（用于路由与校验，不允许"能力靠猜"）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelCapabilities {
    /// 是否支持流式增量。
    pub streaming: bool,
    /// 是否支持 tool calling。
    pub tool_calling: bool,
    /// 是否支持 reasoning summary 之类的公开摘要。
    pub reasoning_summary: bool,
}

/// 对话角色（Provider 边界投影；应用内部消息不直接等于它）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelRole {
    System,
    User,
    Assistant,
    Tool,
}

/// 发给 Provider 的单条消息（只含公开内容，不含私有 CoT）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelMessage {
    pub role: ModelRole,
    pub text: String,
    /// 工具结果的配对 ID（仅 `role=Tool`）：无状态重放时协议要求它与 assistant 的调用一一对应。
    #[serde(default)]
    pub tool_call_id: Option<String>,
    /// 工具名（仅 `role=Tool`；部分协议用它做展示或校验）。
    #[serde(default)]
    pub tool_name: Option<String>,
    /// assistant 回合里模型请求的工具调用（按顺序）；无状态协议必须原样重放才能配对结果。
    #[serde(default)]
    pub tool_calls: Vec<ModelToolCall>,
}

/// assistant 请求过的一次工具调用（用于下一轮重放）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelToolCall {
    pub provider_call_id: String,
    pub tool_id: String,
    pub arguments_json: String,
}

impl ModelMessage {
    pub fn new(role: ModelRole, text: impl Into<String>) -> Self {
        Self {
            role,
            text: text.into(),
            tool_call_id: None,
            tool_name: None,
            tool_calls: Vec::new(),
        }
    }

    /// 工具结果消息：带上配对 ID，协议层才能把它与 assistant 的调用连起来。
    pub fn tool_result(
        provider_call_id: impl Into<String>,
        tool_id: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            role: ModelRole::Tool,
            text: text.into(),
            tool_call_id: Some(provider_call_id.into()),
            tool_name: Some(tool_id.into()),
            tool_calls: Vec::new(),
        }
    }

    /// assistant 回合：正文 + 本回合请求的工具调用（可能只有工具调用没有正文）。
    pub fn assistant_with_tool_calls(
        text: impl Into<String>,
        tool_calls: Vec<ModelToolCall>,
    ) -> Self {
        Self {
            role: ModelRole::Assistant,
            text: text.into(),
            tool_call_id: None,
            tool_name: None,
            tool_calls,
        }
    }
}

/// 工具风险等级（与设计 §20 的风险分类一致）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolRisk {
    /// 只读、有界。
    Read,
    /// 会改数据，需要授权/审批。
    Write,
    /// 管理类操作，默认不暴露。
    Admin,
}

/// 工具描述（供模型发现；`input_schema_json` 是 JSON Schema 文本）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolDescriptor {
    pub id: String,
    pub version: u32,
    pub description: String,
    pub risk: ToolRisk,
    pub input_schema_json: String,
}

/// 模型请求的一次工具调用。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolCallRequest {
    /// Provider 在本次响应里给出的调用 ID（用于回填 tool 消息）。
    pub provider_call_id: String,
    pub tool_id: String,
    pub arguments_json: String,
}

/// 一次主模型推理的请求。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<ModelMessage>,
    pub tools: Vec<ToolDescriptor>,
    pub max_output_tokens: Option<i64>,
}

/// token 用量（会话统计的事实来源，缓存命中包含在输入中）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cached_input_tokens: i64,
}

/// 结束原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    Cancelled,
    Error,
}

/// 流式事件（Provider → 运行时；运行时再投影成 UI 事件与持久化片段）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelEvent {
    /// 文本增量（UI 可按 30–60ms 合并，不进数据库逐字符写）。
    TextDelta(String),
    /// 公开推理摘要（绝不是私有 CoT）。
    ReasoningSummaryDelta(String),
    /// 模型请求调用某个工具。
    ToolCallRequested(ToolCallRequest),
    /// Provider 报出的用量。
    Usage(Usage),
    /// 本次推理结束。
    Finished(FinishReason),
}

/// 真实工具执行回执：不可变事实，Hook 不能改写成功/影响行数。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolReceipt {
    pub call_id: String,
    pub tool_id: String,
    pub status: ToolReceiptStatus,
    /// 面向 UI/模型的结果载荷（已脱敏；大结果只放引用）。
    pub result_json: String,
    pub error_code: Option<String>,
    pub affected_rows: Option<i64>,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
}

impl ToolReceipt {
    /// 是否成功；Hook 不得改写。
    pub fn is_success(&self) -> bool {
        matches!(self.status, ToolReceiptStatus::Succeeded)
    }
}

/// 工具执行状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolReceiptStatus {
    Succeeded,
    Failed,
    Denied,
    Cancelled,
    Unknown,
}

/// 工具进度摘要（由 Connector/工具产生；不携带 SQL 参数或凭据）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolProgressEvent {
    pub returned_rows: u64,
    pub affected_rows: u64,
    pub elapsed_ms: u64,
    pub success: bool,
}

/// 工具执行期间的实时进度接收端。
///
/// 工具在产生进度的那一刻调用 [`ToolProgressSink::report`]，宿主据此立即投递
/// 事件；因此实现必须是**非阻塞、有界**的——不能因为 UI 消费慢就卡住工具，
/// 也不能无界堆积。终态以工具回执为准，进度只是过程快照，允许按既定策略合并。
pub trait ToolProgressSink: Send + Sync + std::fmt::Debug {
    fn report(&self, event: ToolProgressEvent);
}

/// 工具执行上下文（由运行时提供；工具自身不接触 UI/SQLite 锁）。
#[derive(Clone, Debug)]
pub struct ToolExecutionContext {
    /// 宿主已按写入风险评审自动批准本次写入（不再逐次人工确认）。
    pub automatic_approval: bool,
    /// 自动批准时是否走连接器的有界提交路径；连接器给不出有界证明时按普通写入执行。
    pub bounded_write: bool,
    pub session_id: String,
    pub turn_id: String,
    pub iteration: i64,
    /// 本次调用的稳定 ID（与 `ToolReceipt.call_id` 对应）。
    pub call_id: String,
    /// 本轮 Turn 的取消标志；会阻塞/批量的工具必须在检查点轮询它并尽快收尾。
    pub cancel: CancelFlag,
    /// 工具向运行时实时报告阶段性摘要；`None` 表示宿主不订阅进度。
    pub progress: Option<Arc<dyn ToolProgressSink>>,
}

/// 单问题调用的默认问题 ID；响应顶层字段对应第一个问题。
pub const DEFAULT_DECISION_QUESTION_ID: &str = "decision";

/// 决策问题中的一个候选项：稳定 ID + 可选公开说明。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionCandidate {
    pub id: String,
    /// 公开说明（不含凭据与私有推理）；缺省时 Provider 使用占位说明。
    pub description: Option<String>,
}

impl DecisionCandidate {
    /// 只有稳定 ID 的候选（单问题调用使用）。
    pub fn id(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            description: None,
        }
    }
}

/// 决策请求中的一个选择问题。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionQuestion {
    /// 请求内唯一的问题 ID；响应按此 ID 返回各题答案。
    pub id: String,
    pub candidates: Vec<DecisionCandidate>,
    /// 问题级说明；`None` 时由 Provider 使用默认说明。
    pub prompt: Option<String>,
}

/// 决策（Jev）请求：只在需要做选择/排序/分类时调用，不参与主模型 tool calling。
///
/// 单问题调用用 [`DecisionRequest::single`]，问题 ID 固定为
/// [`DEFAULT_DECISION_QUESTION_ID`]；需要一次请求问多个问题时在 `questions`
/// 中给出各自的问题 ID 与候选。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionRequest {
    pub model: String,
    /// 公开的决策提示（不含私有推理），多问题时作为公共状态。
    pub prompt: String,
    /// 问题列表（至少一个；第一个为主问题，响应顶层字段对应它）。
    pub questions: Vec<DecisionQuestion>,
}

impl DecisionRequest {
    /// 构造单问题请求，保持既有 `candidates`/`prompt` 调用语义。
    pub fn single(
        model: impl Into<String>,
        candidates: Vec<String>,
        prompt: impl Into<String>,
    ) -> Self {
        Self {
            model: model.into(),
            prompt: prompt.into(),
            questions: vec![DecisionQuestion {
                id: DEFAULT_DECISION_QUESTION_ID.to_string(),
                candidates: candidates.into_iter().map(DecisionCandidate::id).collect(),
                prompt: None,
            }],
        }
    }
}

/// 单个问题的决策结果。
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionAnswer {
    pub question_id: String,
    pub chosen: Option<String>,
    pub scores: Vec<(String, f64)>,
    /// 该问题 Provider 报出的置信度（0–1）；缺失为 `None`。
    pub confidence: Option<f64>,
}

/// 决策响应：稳定 ID + 分数；无法决策时给明确原因。
///
/// `confidence` 与 `usage` 只承载 Provider 明确返回的事实：置信度缺失时是 `None`
/// 而不是伪造 0，`usage` 缺失时调用方必须按 `unknown` 计量，不能当作零消耗。
/// 顶层 `chosen`/`scores`/`confidence` 对应第一个问题；多问题时从 `answers` 按
/// 问题 ID 读取。
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionResponse {
    pub chosen: Option<String>,
    pub scores: Vec<(String, f64)>,
    pub reason: Option<String>,
    /// Provider 报出的整体置信度（0–1）；缺失为 `None`。
    pub confidence: Option<f64>,
    /// 本次决策请求的 token 用量；Provider 未返回时为 `None`。
    pub usage: Option<Usage>,
    /// 每个问题的答案（含主问题）；单问题调用时只有一个元素。
    pub answers: Vec<DecisionAnswer>,
}

/// 生成模型能力（运行时的多实现边界）。
pub trait GenerationProvider: Send + Sync {
    fn capabilities(&self) -> ModelCapabilities;
    /// 收集完整响应，供摘要/标题等不展示中间内容的调用方使用。
    fn stream(&self, request: ModelRequest, cancel: CancelFlag) -> AiFuture<'_, Vec<ModelEvent>>;

    /// 在事件产生时同步通知宿主，不保留整段事件副本。回调仅在返回的 future 存活期间调用，
    /// 不得阻塞 UI 或无界缓存；工具参数只能在完整结束并通过宿主校验后执行。
    /// 已发出内容后失败允许保留半截回答，调用方不得自动重放并拼接重复正文。
    ///
    /// 默认适配收集型 Provider；网络 Provider 必须覆盖此方法以实现真正的增量交付。
    fn stream_events<'a>(
        &'a self,
        request: ModelRequest,
        cancel: CancelFlag,
        emit: &'a mut (dyn FnMut(&ModelEvent) + Send),
    ) -> AiFuture<'a, ()> {
        Box::pin(async move {
            for event in self.stream(request, cancel.clone()).await? {
                if cancel.is_cancelled() {
                    emit(&ModelEvent::Finished(FinishReason::Cancelled));
                    break;
                }
                emit(&event);
            }
            Ok(())
        })
    }
}

/// 决策模型能力（Jev 等）。
pub trait DecisionProvider: Send + Sync {
    fn decide(
        &self,
        request: DecisionRequest,
        cancel: CancelFlag,
    ) -> AiFuture<'_, DecisionResponse>;
}

/// 审批卡的风险等级。
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRisk {
    #[default]
    Medium,
    High,
    Low,
}

/// 审批卡要展示给用户的计划事实（设计 §31.9 第 3–5 项）。
///
/// 展示规范化计划与风险分类的可见投影，不参与授权判定，也不能改写放行结果；
/// 拿不到就留空，UI 相应显示"未知"，不编造行数或护栏。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApprovalDetails {
    /// 风险等级（高/中/低），由工具风险与命中的护栏共同决定。
    pub risk: ApprovalRisk,
    /// 规范化计划原文（SQL 全文或完整 Redis argv）。展示用，不参与 hash。
    pub statements: Vec<String>,
    /// 内核风险分类已核实的事实，不是用户可改的开关。
    pub guardrails: Vec<String>,
    /// 影响预估的依据；未实际查询时明确写未核实。
    pub impact_basis: String,
    /// 已核实的预计影响行数；`None` = 未核实。
    pub estimated_rows: Option<i64>,
}

/// 工具能力。
pub trait AiTool: Send + Sync {
    /// 写入风险评估的证据：脱敏结构信号 + 允许出站的结构事实（不含 SQL 原文与参数值）。
    /// 默认实现明确不可用，宿主按最高风险处理并转人工；只有真正能评估的写入工具覆写它。
    fn write_risk_facts(&self, _arguments_json: &str) -> Result<WriteRiskFacts> {
        Err(Error::new(ErrorKind::Unsupported, "影响范围或回滚能力无法核实，需要人工审核"))
    }
    fn descriptor(&self) -> &ToolDescriptor;
    /// 本次入参对应的有效风险。
    ///
    /// 多数工具的风险是静态的，默认直接使用 descriptor。SQL/Redis 这类
    /// “同一入口既可读也可写”的工具必须在授权前按入参分类，否则只读调用
    /// 会被强制审批，写调用又可能绕过审批。
    fn effective_risk(&self, _arguments_json: &str) -> ToolRisk {
        self.descriptor().risk
    }
    /// 执行一次调用；返回的回执是事实来源，不能被 Hook 改写。
    fn execute(
        &self,
        ctx: ToolExecutionContext,
        arguments_json: String,
    ) -> AiFuture<'_, ToolReceipt>;

    /// 给审批卡提供展示事实；默认按未核实高风险处理，需要细分的工具各自覆盖。
    ///
    /// 只作为展示投影，不参与授权判定；自动审批还需独立的确定性证据与有界提交能力。
    /// 未覆盖或拿不到判定依据时保持默认高风险，不做安全预设。
    fn approval_details(&self, _arguments_json: &str) -> ApprovalDetails {
        ApprovalDetails {
            risk: ApprovalRisk::High,
            guardrails: vec!["计划风险尚未核实".to_string()],
            ..Default::default()
        }
    }
}

impl std::fmt::Display for ToolRisk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            ToolRisk::Read => "read",
            ToolRisk::Write => "write",
            ToolRisk::Admin => "admin",
        })
    }
}

include!("artifact.rs");
include!("execution_policy.rs");
include!("write_risk.rs");
