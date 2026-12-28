// UI Pilot 页面操控核心：协议、最新快照 broker、目标消歧、候选决策与有界循环。
//
// 桌面端只负责实现页面适配器与执行动作，业务编排与校验都在 app 层完成。

pub mod broker;
pub mod channel_executor;
pub mod decision;
pub mod jev_provider;
pub mod llm_provider;
pub mod loop_runner;
pub mod page_security;
pub mod protocol;
pub mod resolver;
pub mod tool;
pub mod validate;

pub use broker::PageBroker;
pub use channel_executor::ChannelPageExecutor;
pub use decision::{
    DecisionError, FixedDecisionProvider, MIN_DECISION_CONFIDENCE, PageDecisionProvider,
    PageDecisionRequest, PilotDriver, PilotDriverState, candidate_table, llm_decision_prompt,
    parse_decision_json,
};
pub use jev_provider::JevPageDecisionProvider;
pub use llm_provider::LlmPageDecisionProvider;
pub use loop_runner::{
    DEFAULT_MAX_ACTIONS, DEFAULT_MAX_DECISIONS, MAX_NO_PROGRESS, PageActionExecutor, PilotBudget,
    PilotStep, PilotTurnResult, TurnOutcome, run_page_turn,
};
pub use page_security::{PageActionAuthorization, PageActionIdentity, PageActionSecurity};
pub use protocol::{
    ActionId, CandidateEffect, CandidateId, MAX_CANDIDATES, MAX_STATE_BYTES, ObjectRef, PageAction,
    PageCandidate, PageId, PageKind, PagePublication, PageReceipt, PageRevision, PageSnapshot,
    PageTarget, PageTargetId, ReceiptOutcome,
};
pub use resolver::{Resolution, TargetResolver};
pub use tool::{UiPilotTool, add_ui_pilot_tool};
pub use validate::{
    PageDecision, PilotError, is_control_op, merged_args, validate_choice_answer, validate_decision,
};
