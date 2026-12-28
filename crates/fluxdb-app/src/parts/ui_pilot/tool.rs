// 暴露给 chat 模型的 `ui.pilot` 工具：把页面操控委托给独立 UI Pilot 循环。
//
// 模型只提交自然语言目标；页面候选、校验、revision、降级与执行都由循环和桌面
// 适配器负责。写操作由桌面端审批卡逐次确认，拒绝/超时/取消都会写回回执。

use std::sync::Arc;

use super::broker::PageBroker;
use super::channel_executor::ChannelPageExecutor;
use super::decision::PageDecisionProvider;
use super::jev_provider::JevPageDecisionProvider;
use super::llm_provider::LlmPageDecisionProvider;
use super::loop_runner::{PilotBudget, TurnOutcome, run_page_turn};
use super::page_security::{PageActionIdentity, PageActionSecurity};
use super::protocol::PageId;
#[cfg(test)]
use super::protocol::PagePublication;

pub struct UiPilotTool {
    descriptor: fluxdb_core::ToolDescriptor,
    broker: Arc<PageBroker>,
    actions: Arc<dyn crate::UiActionSink>,
    primary: Option<JevPageDecisionProvider>,
    fallback: LlmPageDecisionProvider,
    /// 每轮固定的审计规则与授权快照；未装配时 execute fail closed。
    page_security: Option<Arc<PageActionSecurity>>,
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

impl UiPilotTool {
    pub fn new(
        broker: Arc<PageBroker>,
        actions: Arc<dyn crate::UiActionSink>,
        provider: LlmPageDecisionProvider,
    ) -> Self {
        Self {
            descriptor: fluxdb_core::ToolDescriptor {
                id: "ui.pilot".into(),
                version: 1,
                description: "在当前 fluxDB 页面执行界面操控目标（打开/筛选/切换/编辑草稿等导航或本地界面动作）。\
                    只传自然语言目标，不传 selector、坐标或命令；写数据仍需用户审批。当前页面未接入时返回不可用。"
                    .into(),
                risk: fluxdb_core::ToolRisk::Read,
                input_schema_json: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["goal"],
                    "properties": {
                        "goal": {"type": "string", "minLength": 1, "maxLength": 512}
                    }
                })
                .to_string(),
            },
            broker,
            actions,
            primary: None,
            fallback: provider,
            page_security: None,
        }
    }

    pub fn with_primary(mut self, primary: JevPageDecisionProvider) -> Self {
        self.primary = Some(primary);
        self
    }

    pub fn with_security(mut self, security: Arc<PageActionSecurity>) -> Self {
        self.page_security = Some(security);
        self
    }
}

impl fluxdb_core::AiTool for UiPilotTool {
    fn descriptor(&self) -> &fluxdb_core::ToolDescriptor {
        &self.descriptor
    }

    fn execute(
        &self,
        ctx: fluxdb_core::ToolExecutionContext,
        arguments: String,
    ) -> fluxdb_core::AiFuture<'_, fluxdb_core::ToolReceipt> {
        Box::pin(async move {
            let started_at_ms = epoch_ms();
            let result = (|| -> Result<(serde_json::Value, bool), String> {
                let value: serde_json::Value =
                    serde_json::from_str(&arguments).map_err(|_| "ui_pilot_invalid")?;
                let goal = value
                    .get("goal")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|goal| !goal.is_empty() && goal.len() <= 512)
                    .ok_or("ui_pilot_invalid")?;
                let page: PageId = self
                    .broker
                    .active_page()
                    .ok_or("ui_pilot_page_unavailable")?;
                // 页面动作没有安全快照就不能开始循环，避免绕过逐动作审计与授权。
                let security = self
                    .page_security
                    .as_ref()
                    .ok_or("ui_pilot_security_unavailable")?;
                let mut executor =
                    ChannelPageExecutor::new(Arc::clone(&self.actions), Arc::clone(&self.broker))
                        .with_security(
                            Arc::clone(security),
                            PageActionIdentity {
                                turn_id: ctx.turn_id.clone(),
                                call_id: ctx.call_id.clone(),
                            },
                        );
                let outcome = run_page_turn(
                    goal,
                    &page,
                    &self.broker,
                    self.primary
                        .as_ref()
                        .map(|provider| provider as &dyn PageDecisionProvider),
                    Some(&self.fallback as &dyn PageDecisionProvider),
                    &mut executor,
                    PilotBudget::default(),
                    &ctx.cancel,
                    None,
                );
                let (status, succeeded) = match &outcome.outcome {
                    TurnOutcome::Done { .. } => ("done", true),
                    TurnOutcome::NeedUser { .. } => ("need_user", false),
                    TurnOutcome::Blocked { .. } => ("blocked", false),
                    TurnOutcome::Stopped => ("stopped", false),
                    TurnOutcome::Paused(error) => {
                        tracing::debug!(page=%page.0, error=%error, "UI Pilot 暂停");
                        ("paused", false)
                    }
                };
                let detail = match &outcome.outcome {
                    TurnOutcome::Done { detail }
                    | TurnOutcome::NeedUser { reason: detail }
                    | TurnOutcome::Blocked { reason: detail } => detail.clone(),
                    TurnOutcome::Paused(error) => error.to_string(),
                    TurnOutcome::Stopped => "用户已停止".into(),
                };
                let driver_code = match outcome.driver {
                    crate::PilotDriver::Jev => "jev",
                    crate::PilotDriver::Llm => "llm",
                    crate::PilotDriver::Unavailable => "unavailable",
                };
                let payload = serde_json::json!({
                    "status": status,
                    "detail": detail,
                    "driver": outcome.driver.label(),
                    "driver_code": driver_code,
                    "actions_executed": outcome.actions_executed,
                    "decisions": outcome.decisions,
                    "steps": outcome.steps.iter().map(|step| serde_json::json!({
                        "candidate_id": step.candidate_id,
                        "op": step.op,
                        "outcome": step.outcome.map(|outcome| format!("{outcome:?}")),
                        "detail": step.detail,
                    })).collect::<Vec<_>>(),
                });
                Ok((payload, succeeded))
            })();
            let (status, value, code) = match result {
                Ok((value, true)) => (fluxdb_core::ToolReceiptStatus::Succeeded, value, None),
                Ok((value, false)) => (
                    fluxdb_core::ToolReceiptStatus::Failed,
                    value,
                    Some("ui_pilot_incomplete".into()),
                ),
                Err(code) => (
                    if ctx.cancel.is_cancelled() {
                        fluxdb_core::ToolReceiptStatus::Cancelled
                    } else {
                        fluxdb_core::ToolReceiptStatus::Failed
                    },
                    serde_json::json!({"error": code, "retryable": false}),
                    Some(code),
                ),
            };
            Ok(fluxdb_core::ToolReceipt {
                call_id: ctx.call_id,
                tool_id: self.descriptor.id.clone(),
                status,
                result_json: value.to_string(),
                error_code: code,
                affected_rows: None,
                started_at_ms,
                finished_at_ms: epoch_ms(),
            })
        })
    }
}

/// 装配 `ui.pilot`；模型配置不可用时不注册，避免模型发现一个必然失败的工具。
pub fn add_ui_pilot_tool(
    catalog: &mut crate::ToolCatalog,
    broker: Arc<PageBroker>,
    actions: Arc<dyn crate::UiActionSink>,
    storage: &fluxdb_storage::FileStorage,
    model_profile_id: &str,
) -> fluxdb_core::Result<()> {
    let provider = match LlmPageDecisionProvider::from_storage(storage, model_profile_id) {
        Ok(provider) => provider,
        Err(error) => {
            tracing::warn!(reason = %error.message, "UI Pilot 未注册：模型配置不可用");
            return Ok(());
        }
    };
    // 页面动作审计规则必须在注册时装载成功；失败直接返回错误，不能注册一个绕过审计的工具。
    let security = match PageActionSecurity::from_storage(storage) {
        Ok(security) => Arc::new(security),
        Err(error) => {
            tracing::warn!(reason = %error.message, "UI Pilot 未注册：页面动作安全审计不可用");
            return Err(error);
        }
    };
    let mut tool = UiPilotTool::new(broker, actions, provider).with_security(security);
    match JevPageDecisionProvider::from_storage(storage) {
        Ok(Some(primary)) => tool = tool.with_primary(primary),
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(reason = %error.message, "UI Pilot 的 Jev 快速通道不可用，降级为 LLM 驱动");
        }
    }
    catalog.add_tool_with_shape_and_effect(
        Box::new(tool),
        crate::ToolOutputShape::Opaque,
        Some(crate::EffectClass::LocalUiMutation),
    )?;
    Ok(())
}

/// 供测试直接构造发布快照的辅助；不改变生产路径。
#[cfg(test)]
pub(crate) fn test_publication(page: &str, revision: u64) -> PagePublication {
    use super::protocol::{PageKind, PageRevision, PageSnapshot};
    PagePublication {
        page: PageId::new(page),
        kind: PageKind::DataTable,
        revision: PageRevision(revision),
        snapshot: PageSnapshot {
            page: PageId::new(page),
            kind: PageKind::DataTable,
            title: page.into(),
            revision: PageRevision(revision),
            busy: false,
            state: serde_json::json!({}),
        },
        targets: std::collections::BTreeMap::new(),
        candidates: Vec::new(),
        truncated: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_pilot::page_security::test_support::{
        cleanup, connection_config, seed_tool_call, temp_storage,
    };
    use crate::ui_pilot::protocol::{
        CandidateEffect, CandidateId, ObjectRef, PageCandidate, PageTarget, PageTargetId,
    };
    use fluxdb_core::AiTool;
    use fluxdb_storage::Storage as _;
    use std::sync::Mutex;

    #[derive(Default)]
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
    fn tool_requires_active_page_and_never_executes_without_one() {
        let broker = Arc::new(PageBroker::new());
        let sink = Arc::new(CapturingSink::default());
        let provider = LlmPageDecisionProvider::new(
            Arc::new(crate::ScriptedGenerationProvider::text_only("{}")),
            "test",
        );
        let tool = UiPilotTool::new(broker, sink, provider);
        let receipt = crate::ai_executor::block_on(tool.execute(
            fluxdb_core::ToolExecutionContext {
                automatic_approval: false,
                bounded_write: false,
                session_id: "s".into(),
                turn_id: "t".into(),
                iteration: 0,
                call_id: "c".into(),
                cancel: fluxdb_core::CancelFlag::new(),
                progress: None,
            },
            r#"{"goal":"打开 orders"}"#.into(),
        ))
        .expect("future")
        .expect("receipt");
        assert_eq!(receipt.status, fluxdb_core::ToolReceiptStatus::Failed);
        assert_eq!(
            receipt.error_code.as_deref(),
            Some("ui_pilot_page_unavailable")
        );
    }

    #[test]
    fn mutating_candidate_is_dispatched_for_desktop_approval() {
        let storage = temp_storage("tool-mutation");
        seed_tool_call(&storage, "s", "t", "c");
        storage
            .save_connections(&[connection_config(1, false)])
            .expect("save connections");
        let broker = Arc::new(PageBroker::new());
        let mut publication = test_publication("data:orders", 1);
        let target = PageTargetId("rows".into());
        publication.targets.insert(
            target.clone(),
            PageTarget {
                id: target.clone(),
                label: "行".into(),
                object: None,
            },
        );
        publication.candidates.push(PageCandidate {
            id: CandidateId("update_rows#1".into()),
            op: "update_rows".into(),
            title: "更新行".into(),
            target: Some(target),
            args: serde_json::json!({}),
            args_schema: serde_json::Value::Null,
            effect: CandidateEffect::Mutating,
            risk: fluxdb_core::ToolRisk::Write,
            requires_approval: true,
            object: Some(ObjectRef {
                connection_id: "conn:1".into(),
                database: Some("test".into()),
                schema: None,
                object: "orders".into(),
            }),
        });
        broker.publish(publication);
        struct DenyingSink {
            broker: Arc<PageBroker>,
            actions: Mutex<Vec<crate::UiAction>>,
        }
        impl crate::UiActionSink for DenyingSink {
            fn submit(&self, action: crate::UiAction) -> Result<(), crate::UiActionError> {
                if let crate::UiAction::PageAction(page_action) = &action {
                    self.broker
                        .complete(crate::ui_pilot::protocol::PageReceipt {
                            action_id: page_action.action_id.clone(),
                            outcome: crate::ui_pilot::protocol::ReceiptOutcome::Denied,
                            detail: "用户拒绝".into(),
                            revision_after: None,
                            page_after: None,
                        });
                }
                self.actions.lock().expect("lock").push(action);
                Ok(())
            }
        }
        let sink = Arc::new(DenyingSink {
            broker: Arc::clone(&broker),
            actions: Mutex::new(Vec::new()),
        });
        let scripted = Arc::new(crate::ScriptedGenerationProvider::new(
            fluxdb_core::ModelCapabilities::default(),
            vec![vec![
                fluxdb_core::ModelEvent::TextDelta(
                    r#"{"candidate_id":"update_rows#1","args":{},"confidence":0.9}"#.into(),
                ),
                fluxdb_core::ModelEvent::Finished(fluxdb_core::FinishReason::Stop),
            ]],
        ));
        let provider = LlmPageDecisionProvider::new(scripted, "test");
        let security =
            Arc::new(PageActionSecurity::from_storage(&storage).expect("page action security"));
        let tool = UiPilotTool::new(
            broker,
            Arc::clone(&sink) as Arc<dyn crate::UiActionSink>,
            provider,
        )
        .with_security(security);
        let receipt = crate::ai_executor::block_on(tool.execute(
            fluxdb_core::ToolExecutionContext {
                automatic_approval: false,
                bounded_write: false,
                session_id: "s".into(),
                turn_id: "t".into(),
                iteration: 0,
                call_id: "c".into(),
                cancel: fluxdb_core::CancelFlag::new(),
                progress: None,
            },
            r#"{"goal":"更新状态"}"#.into(),
        ))
        .expect("future")
        .expect("receipt");
        assert_eq!(receipt.status, fluxdb_core::ToolReceiptStatus::Failed);
        let actions = sink.actions.lock().expect("lock");
        assert_eq!(actions.len(), 1);
        assert!(matches!(actions[0], crate::UiAction::PageAction(_)));
        drop(actions);
        assert!(receipt.result_json.contains("\"status\":\"paused\""));
        assert!(receipt.result_json.contains("update_rows#1"));
        cleanup(&storage);
    }
}
