// 页面动作安全门：把 UI Pilot 的每个页面动作接入强制审计、内核授权与逐动作审计。
//
// 安全契约：
// - 动作提交桌面端之前，必须基于 broker 最新发布解析候选，先执行
//   `audit_or_fail_closed`，再执行 `ExecutionSecurity::authorize`；任一环节不可用
//   或读取配置失败都按拒绝处理（fail closed）。
// - 只有页面动作本身走这条授权，不重复审批外层 `ui.pilot` 工具。
// - `Deny` 直接产生拒绝结论，不进入桌面执行通道；`RequireApproval` 仍提交桌面端
//   既有审批卡人工确认，不绕过桌面端的 revision/参数/审批校验。
// - 对已解析候选的每次判定（含拒绝）在提交前写一条 append-only `ai_tool_audits` 行
//   并绑定外层 `ui.pilot` 调用行；审计写入失败同样拒绝执行。规则/原因码只来自审计
//   事实，禁止写入动作参数原文或任何凭据。

use std::sync::Arc;

use fluxdb_core::{ConnectionConfig, ConnectionId, Error, ErrorKind};
use fluxdb_storage::ai_platform::audits::{
    AuditDecision, AuditStage, ToolAuditEdit, insert_tool_audit,
};
use fluxdb_storage::{FileStorage, Storage as _};

use super::protocol::{PageAction, PageCandidate, PagePublication};

const PAGE_ACTION_TOOL_ID: &str = "ui.page_action";
const PAGE_ACTION_TOOL_VERSION: u32 = 1;
/// 与内核其他工具保持同一审计规则集版本口径。
const RULESET_VERSION: &str = "kernel-audit-v1";
const AUDIT_HOOK_ID: &str = "kernel.security-audit";
const AUDIT_HOOK_VERSION: &str = "1";

/// 页面动作归属的调用身份；用于把逐动作审计绑定到外层 `ui.pilot` 工具调用行。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageActionIdentity {
    pub turn_id: String,
    pub call_id: String,
}

/// 单个页面动作的安全判定结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageActionAuthorization {
    Allow,
    /// 仍需桌面端既有审批卡人工确认。
    RequireApproval,
    Deny {
        detail: String,
    },
}

/// 一轮内复用的页面动作安全快照。
///
/// 审计规则、连接快照与 `ExecutionSecurity` 在工具装配时固定，避免逐动作重读配置；
/// 连接变更由 `ExecutionSecurity` 在授权收尾时对照存储复核。
pub struct PageActionSecurity {
    storage: FileStorage,
    audit: Arc<dyn crate::SecurityAuditHook>,
    security: crate::ExecutionSecurity,
    connections: Vec<ConnectionConfig>,
}

impl PageActionSecurity {
    /// 从存储装载安全审计规则并构造本轮快照；规则读不出来时返回错误（不注册/不执行）。
    pub fn from_storage(storage: &FileStorage) -> fluxdb_core::Result<Self> {
        let audit: Arc<dyn crate::SecurityAuditHook> =
            Arc::new(crate::ConfiguredAuditHook::from_storage(storage)?);
        Self::with_audit_hook(storage, audit)
    }

    /// 使用指定审计 Hook 构造快照；供测试与需要注入审计实现的调用方使用。
    pub fn with_audit_hook(
        storage: &FileStorage,
        audit: Arc<dyn crate::SecurityAuditHook>,
    ) -> fluxdb_core::Result<Self> {
        // 连接快照必须从存储读取成功；读取失败时无法证明连接权限，不能继续放行。
        let connections = storage.load_connections()?;
        Ok(Self {
            storage: storage.clone(),
            audit,
            // 页面可能跨连接操作，按存储快照授权并在执行前后复核。
            security: crate::ExecutionSecurity::new(storage.clone()),
            connections,
        })
    }

    /// 对单个页面动作做审计、内核授权并落一条逐动作审计行。
    ///
    /// `publication` 必须是 broker 当前最新发布；候选不存在或发布缺失直接拒绝。
    pub fn authorize_action(
        &self,
        action: &PageAction,
        publication: Option<&PagePublication>,
        identity: &PageActionIdentity,
        sequence: u64,
        cancel: &fluxdb_core::CancelFlag,
    ) -> PageActionAuthorization {
        let Some(publication) = publication else {
            return PageActionAuthorization::Deny {
                detail: "目标页面尚未发布或已关闭，未执行".into(),
            };
        };
        let Some(candidate) = publication.candidate(&action.candidate_id) else {
            return PageActionAuthorization::Deny {
                detail: "页面候选不存在或已过期，未执行".into(),
            };
        };
        if identity.turn_id.trim().is_empty() || identity.call_id.trim().is_empty() {
            return PageActionAuthorization::Deny {
                detail: "页面动作缺少调用标识，未执行".into(),
            };
        }

        let config = resolve_connection(&self.connections, candidate, publication);
        let policy = crate::kernel_policy_for_connection(config);
        let mut target = serde_json::json!({
            "page": &action.page.0,
            "revision": action.expected_revision.0,
            "candidate_id": &candidate.id.0,
            "op": &candidate.op,
            "target": candidate.target.as_ref().map(|target| &target.0),
            "object": candidate.object.as_ref(),
            "effect": candidate.effect,
            "risk": candidate.risk,
        });
        // 只有连接在快照内时才写入数值 connection_id：让 ExecutionSecurity 复核该连接，
        // 同时避免未登记连接把本可只读的页面动作提前挡在连接校验（写仍会被策略拒绝）。
        if let Some(config) = config {
            target["connection_id"] = serde_json::json!(config.id.0);
        }
        let target_json = target.to_string();
        let normalized_arguments_json = crate::canonical_json_str(&action.args.to_string());
        // 连接复核只认候选解析出的 connection_id；剥离参数里的 target，
        // 防止模型借参数把连接校验重定向到另一条可用连接。
        let mut authorization_args = action.args.clone();
        if let Some(object) = authorization_args.as_object_mut() {
            object.remove("target");
        }
        let authorization_arguments_json =
            crate::canonical_json_str(&authorization_args.to_string());
        let hash = crate::plan_hash(
            PAGE_ACTION_TOOL_ID,
            PAGE_ACTION_TOOL_VERSION,
            &target_json,
            &normalized_arguments_json,
            None,
        );

        let audit_input = crate::AuditInput {
            tool_id: PAGE_ACTION_TOOL_ID.into(),
            tool_version: PAGE_ACTION_TOOL_VERSION,
            plan_hash: hash.clone(),
            target_json: target_json.clone(),
            normalized_arguments_json: normalized_arguments_json.clone(),
            ruleset_version: RULESET_VERSION.into(),
        };
        let mut facts = crate::audit_or_fail_closed(self.audit.as_ref(), &audit_input);
        facts.risk = candidate.risk.to_string();

        let authorize_input = crate::AuthorizeInput {
            tool_id: PAGE_ACTION_TOOL_ID.into(),
            tool_version: PAGE_ACTION_TOOL_VERSION,
            risk: candidate.risk,
            target_json,
            normalized_arguments_json: authorization_arguments_json,
            plugin_digest: None,
            globally_disabled_tools: std::collections::BTreeSet::new(),
            agent_allowed_tools: Vec::new(),
            policy,
            audit: Some(facts.outcome),
        };
        let (mut decision, mut detail) = match self.security.settings() {
            Ok((settings, _)) => match self.security.authorize(
                &authorize_input,
                settings.tools_default,
                || {
                    // 页面能力无法给出可评分的写入风险证据：不能伪造低风险，
                    // 让 AiApproval 退回到人工审批而不是自动放行。
                    Err(Error::new(
                        ErrorKind::Unsupported,
                        "页面动作不提供可评分的写入风险证据",
                    ))
                },
                cancel,
            ) {
                Ok(authorized) => match authorized.decision {
                    crate::PermissionDecision::Allow { .. } => (AuditDecision::Allow, None),
                    crate::PermissionDecision::RequireApproval { .. } => {
                        (AuditDecision::RequireApproval, None)
                    }
                    crate::PermissionDecision::Deny { reason, .. } => {
                        (AuditDecision::Deny, Some(reason))
                    }
                },
                Err(error) => (AuditDecision::Deny, Some(error.message)),
            },
            Err(error) => (AuditDecision::Deny, Some(error.message)),
        };
        // 授权要求人工审批时必须有桌面端审批卡兜底；没有审批入口的动作不能直接执行。
        let desktop_requires_approval = candidate.requires_approval
            || matches!(
                candidate.effect,
                super::protocol::CandidateEffect::Mutating
                    | super::protocol::CandidateEffect::ExternalSideEffect
            );
        if matches!(decision, AuditDecision::RequireApproval) && !desktop_requires_approval {
            decision = AuditDecision::Deny;
            detail = Some("授权策略要求人工审批，但该页面动作没有审批入口，未执行".into());
        }

        let call_row = crate::ai_tool_call_row_id(&identity.turn_id, &identity.call_id);
        let edit = ToolAuditEdit {
            // 同一外层调用行内按动作序号与 action_id 稳定唯一。
            id: format!("{call_row}-page-action-{sequence}-{}", action.action_id.0),
            tool_call_id: Some(call_row),
            mcp_request_id: None,
            stage: AuditStage::PreExecute,
            hook_id: AUDIT_HOOK_ID.into(),
            hook_version: AUDIT_HOOK_VERSION.into(),
            ruleset_version: facts.ruleset_version.clone(),
            plan_hash: hash,
            decision,
            risk: candidate.risk.to_string(),
            rule_ids: facts.rule_ids.clone(),
            reason_codes: facts.reason_codes.clone(),
        };
        let mut final_decision = decision;
        let mut final_detail = detail;
        if let Err(error) = self
            .storage
            .with_ai_connection(|conn| insert_tool_audit(conn, crate::ai_chat_now(), &edit))
        {
            // 审计写不出来就不能执行；即使此前判定放行也必须改为拒绝。
            tracing::warn!(
                action_id = %action.action_id.0,
                page = %action.page.0,
                reason = %error.message,
                "页面动作审计记录写入失败，已拒绝执行"
            );
            final_decision = AuditDecision::Deny;
            final_detail = Some(format!(
                "页面动作审计记录写入失败，未执行（{}）",
                error.message
            ));
        }

        match final_decision {
            AuditDecision::Allow => PageActionAuthorization::Allow,
            AuditDecision::RequireApproval => PageActionAuthorization::RequireApproval,
            AuditDecision::Deny => PageActionAuthorization::Deny {
                detail: final_detail.unwrap_or_else(|| "页面动作被授权策略拒绝，未执行".into()),
            },
        }
    }
}

fn parse_connection_id(raw: &str) -> Option<ConnectionId> {
    let head = raw.trim().split('/').next().unwrap_or_default().trim();
    let digits = head
        .strip_prefix("conn:")
        .or_else(|| head.strip_prefix("connection:"))
        .unwrap_or(head);
    digits.parse::<u64>().ok().map(ConnectionId)
}

fn state_connection_id(publication: &PagePublication) -> Option<ConnectionId> {
    match publication.snapshot.state.get("connection_id")? {
        serde_json::Value::Number(number) => number.as_u64().map(ConnectionId),
        serde_json::Value::String(text) => parse_connection_id(text),
        _ => None,
    }
}

fn resolve_connection<'a>(
    connections: &'a [ConnectionConfig],
    candidate: &PageCandidate,
    publication: &PagePublication,
) -> Option<&'a ConnectionConfig> {
    let raw_object_connection = candidate
        .object
        .as_ref()
        .map(|object| object.connection_id.trim())
        .filter(|id| !id.is_empty());
    // 对象明确给了连接标识时以它为唯一依据；解析失败不能改用页面状态里的其他连接，
    // 否则可能拿可写连接放行指向未知连接的动作。
    let id = match raw_object_connection {
        Some(raw) => parse_connection_id(raw)?,
        None => state_connection_id(publication)?,
    };
    connections.iter().find(|config| config.id == id)
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::BTreeMap;

    use fluxdb_core::{ConnectionConfig, ConnectionId, DatabaseKind, Endpoint};
    use fluxdb_storage::FileStorage;

    pub(crate) fn temp_storage(tag: &str) -> FileStorage {
        FileStorage::new(
            std::env::temp_dir().join(format!("fluxdb-ui-pilot-{tag}-{}", uuid::Uuid::new_v4())),
        )
    }

    pub(crate) fn cleanup(storage: &FileStorage) {
        let _ = std::fs::remove_dir_all(storage.root_dir());
    }

    pub(crate) fn connection_config(id: u64, read_only: bool) -> ConnectionConfig {
        let mut options = BTreeMap::new();
        if read_only {
            // 绑定未知访问级别会按只读失败关闭解析，避免测试依赖设置页默认级别。
            options.insert(
                fluxdb_core::ACCESS_LEVEL_OPTION.to_string(),
                "ui-pilot-readonly-test".to_string(),
            );
        }
        ConnectionConfig {
            id: ConnectionId(id),
            name: format!("conn-{id}"),
            kind: DatabaseKind::MySql,
            endpoint: Endpoint::Tcp {
                host: "localhost".into(),
                port: 3306,
                database: Some("test".into()),
            },
            options,
            redis_profile: None,
            mysql_profile: None,
            postgres_profile: None,
            dameng_profile: None,
            mongo_profile: None,
            sqlserver_profile: None,
            oracle_profile: None,
        }
    }

    pub(crate) fn seed_tool_call(
        storage: &FileStorage,
        session_id: &str,
        turn_id: &str,
        call_id: &str,
    ) {
        let now = crate::ai_chat_now();
        let call_row = crate::ai_tool_call_row_id(turn_id, call_id);
        storage
            .with_ai_connection(|conn| {
                fluxdb_storage::ai_platform::sessions::create_session(
                    conn,
                    now,
                    session_id,
                    fluxdb_storage::ai_platform::agents::BUILTIN_AGENT_ID,
                    "ui pilot security test",
                )?;
                fluxdb_storage::ai_platform::sessions::start_turn(
                    conn, now, session_id, turn_id, "{}", "{}",
                )?;
                fluxdb_storage::ai_platform::tool_calls::start_tool_call(
                    conn,
                    now,
                    &call_row,
                    session_id,
                    turn_id,
                    1,
                    0,
                    call_id,
                    "ui.pilot",
                    1,
                    None,
                    "{}",
                    "{}",
                    "outer-plan-hash",
                )
            })
            .expect("seed ai rows");
    }

    pub(crate) fn list_audits(
        storage: &FileStorage,
        turn_id: &str,
        call_id: &str,
    ) -> Vec<fluxdb_storage::ai_platform::audits::ToolAuditView> {
        let call_row = crate::ai_tool_call_row_id(turn_id, call_id);
        storage
            .with_ai_connection(|conn| {
                fluxdb_storage::ai_platform::audits::list_tool_audits(conn, &call_row)
            })
            .expect("list audits")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use fluxdb_core::{Error, ErrorKind, ToolRisk};
    use fluxdb_storage::Storage as _;
    use fluxdb_storage::ai_platform::audits::{AuditDecision, AuditStage};

    use super::super::broker::PageBroker;
    use super::super::channel_executor::ChannelPageExecutor;
    use super::super::loop_runner::PageActionExecutor;
    use super::super::protocol::{
        ActionId, CandidateEffect, CandidateId, ObjectRef, PageAction, PageCandidate, PageId,
        PageKind, PagePublication, PageReceipt, PageRevision, PageSnapshot, ReceiptOutcome,
    };
    use super::test_support::*;
    use super::*;

    const PAGE: &str = "data:orders";
    const SESSION_ID: &str = "session-1";
    const TURN_ID: &str = "turn-1";
    const CALL_ID: &str = "call-1";

    fn candidate(
        id: &str,
        risk: ToolRisk,
        effect: CandidateEffect,
        object: Option<ObjectRef>,
    ) -> PageCandidate {
        PageCandidate {
            id: CandidateId(id.into()),
            op: "update_rows".into(),
            title: "更新行".into(),
            target: None,
            args: serde_json::json!({}),
            args_schema: serde_json::Value::Null,
            effect,
            risk,
            requires_approval: matches!(
                effect,
                CandidateEffect::Mutating | CandidateEffect::ExternalSideEffect
            ),
            object,
        }
    }

    fn publication_for(candidate: PageCandidate, state: serde_json::Value) -> PagePublication {
        let page = PageId::new(PAGE);
        PagePublication {
            page: page.clone(),
            kind: PageKind::DataTable,
            revision: PageRevision(1),
            snapshot: PageSnapshot {
                page,
                kind: PageKind::DataTable,
                title: "orders".into(),
                revision: PageRevision(1),
                busy: false,
                state,
            },
            targets: BTreeMap::new(),
            candidates: vec![candidate],
            truncated: false,
        }
    }

    fn action_for(candidate_id: &str, args: serde_json::Value) -> PageAction {
        PageAction {
            action_id: ActionId(format!("action-{candidate_id}")),
            page: PageId::new(PAGE),
            expected_revision: PageRevision(1),
            candidate_id: CandidateId(candidate_id.into()),
            args,
        }
    }

    struct CompletingSink {
        broker: Arc<PageBroker>,
        outcome: ReceiptOutcome,
        actions: Mutex<Vec<crate::UiAction>>,
    }

    impl crate::UiActionSink for CompletingSink {
        fn submit(&self, action: crate::UiAction) -> Result<(), crate::UiActionError> {
            if let crate::UiAction::PageAction(page_action) = &action {
                self.broker.complete(PageReceipt {
                    action_id: page_action.action_id.clone(),
                    outcome: self.outcome,
                    detail: "desktop".into(),
                    revision_after: None,
                    page_after: None,
                });
            }
            self.actions.lock().expect("lock").push(action);
            Ok(())
        }
    }

    fn executor(
        broker: Arc<PageBroker>,
        sink: Arc<CompletingSink>,
        security: Arc<PageActionSecurity>,
    ) -> ChannelPageExecutor {
        ChannelPageExecutor::new(sink, broker).with_security(
            security,
            PageActionIdentity {
                turn_id: TURN_ID.into(),
                call_id: CALL_ID.into(),
            },
        )
    }

    struct FixedAuditHook {
        outcome: crate::AuditOutcome,
        rule_ids: Vec<String>,
        reason_codes: Vec<String>,
    }

    impl crate::SecurityAuditHook for FixedAuditHook {
        fn audit(&self, _input: &crate::AuditInput) -> fluxdb_core::Result<crate::AuditOutcome> {
            Ok(self.outcome)
        }

        fn audit_facts(
            &self,
            _input: &crate::AuditInput,
        ) -> fluxdb_core::Result<crate::AuditFacts> {
            Ok(crate::AuditFacts {
                outcome: self.outcome,
                rule_ids: self.rule_ids.clone(),
                reason_codes: self.reason_codes.clone(),
                ruleset_version: "test-rules-v1".into(),
                risk: String::new(),
            })
        }
    }

    fn allow_hook() -> Arc<dyn crate::SecurityAuditHook> {
        Arc::new(crate::KernelAuditHook)
    }

    #[test]
    fn audit_deny_writes_denied_receipt_and_audit_row_without_submit() {
        let storage = temp_storage("audit-deny");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "set_filter#1",
                ToolRisk::Read,
                CandidateEffect::LocalUiMutation,
                None,
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(
            PageActionSecurity::with_audit_hook(
                &storage,
                Arc::new(FixedAuditHook {
                    outcome: crate::AuditOutcome::Deny,
                    rule_ids: vec!["rule.deny_page".into()],
                    reason_codes: vec!["denied_by_rule".into()],
                }),
            )
            .expect("security"),
        );
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for("set_filter#1", serde_json::json!({}));
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
        assert!(sink.actions.lock().expect("lock").is_empty());
        let broker_receipt = broker
            .take_receipt(&action.action_id)
            .expect("denied receipt");
        assert_eq!(broker_receipt.outcome, ReceiptOutcome::Denied);

        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        let row = &audits[0];
        assert_eq!(row.decision, AuditDecision::Deny);
        assert_eq!(row.risk, "read");
        assert_eq!(row.stage, AuditStage::PreExecute);
        assert_eq!(row.hook_id, "kernel.security-audit");
        assert_eq!(
            row.tool_call_id.as_deref(),
            Some(crate::ai_tool_call_row_id(TURN_ID, CALL_ID).as_str())
        );
        assert_eq!(row.rule_ids, vec!["rule.deny_page".to_string()]);
        assert_eq!(row.reason_codes, vec!["denied_by_rule".to_string()]);
        assert_eq!(row.ruleset_version, "test-rules-v1");
        assert!(!row.plan_hash.is_empty());
        cleanup(&storage);
    }

    #[test]
    fn audit_unavailable_fails_closed_without_submit() {
        let storage = temp_storage("audit-unavailable");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "set_filter#1",
                ToolRisk::Read,
                CandidateEffect::LocalUiMutation,
                None,
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(
            PageActionSecurity::with_audit_hook(
                &storage,
                Arc::new(crate::UnavailableAuditHook::new("规则不可读".into())),
            )
            .expect("security"),
        );
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for("set_filter#1", serde_json::json!({}));
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
        assert!(sink.actions.lock().expect("lock").is_empty());
        assert_eq!(
            broker
                .take_receipt(&action.action_id)
                .expect("receipt")
                .outcome,
            ReceiptOutcome::Denied
        );
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::Deny);
        assert!(
            audits[0]
                .rule_ids
                .contains(&"kernel.audit_unavailable".to_string())
        );
        assert!(
            audits[0]
                .reason_codes
                .contains(&"audit_unavailable".to_string())
        );
        cleanup(&storage);
    }

    #[test]
    fn from_storage_propagates_audit_rules_read_failure() {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-ui-pilot-rules-file-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&root, b"not a directory").expect("create file root");
        let storage = FileStorage::new(&root);
        assert!(PageActionSecurity::from_storage(&storage).is_err());
        let _ = std::fs::remove_file(&root);
    }

    #[test]
    fn audit_write_failure_fails_closed_without_submit() {
        let storage = temp_storage("audit-write-fail");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        storage
            .with_ai_connection(|conn| {
                conn.execute_batch(
                    "CREATE TRIGGER block_page_action_audit BEFORE INSERT ON ai_tool_audits
                     BEGIN SELECT RAISE(ABORT, 'audit blocked'); END;",
                )
                .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;
                Ok(())
            })
            .expect("block audit writes");
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "set_filter#1",
                ToolRisk::Read,
                CandidateEffect::LocalUiMutation,
                None,
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(
            PageActionSecurity::with_audit_hook(&storage, allow_hook()).expect("security"),
        );
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for("set_filter#1", serde_json::json!({}));
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
        assert!(receipt.detail.contains("审计"));
        assert!(sink.actions.lock().expect("lock").is_empty());
        assert_eq!(
            broker
                .take_receipt(&action.action_id)
                .expect("receipt")
                .outcome,
            ReceiptOutcome::Denied
        );
        assert!(list_audits(&storage, TURN_ID, CALL_ID).is_empty());
        cleanup(&storage);
    }

    #[test]
    fn read_only_connection_write_action_is_denied_without_submit() {
        let storage = temp_storage("readonly-write");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        storage
            .save_connections(&[connection_config(1, true)])
            .expect("save connections");
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "update_rows#1",
                ToolRisk::Write,
                CandidateEffect::Mutating,
                Some(ObjectRef {
                    connection_id: "conn:1".into(),
                    database: Some("test".into()),
                    schema: None,
                    object: "orders".into(),
                }),
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(PageActionSecurity::from_storage(&storage).expect("security"));
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for(
            "update_rows#1",
            serde_json::json!({"value": "secret-value"}),
        );
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
        assert!(sink.actions.lock().expect("lock").is_empty());
        assert_eq!(
            broker
                .take_receipt(&action.action_id)
                .expect("receipt")
                .outcome,
            ReceiptOutcome::Denied
        );
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::Deny);
        assert_eq!(audits[0].risk, "write");
        assert!(!audits[0].plan_hash.is_empty());
        assert!(
            audits[0]
                .rule_ids
                .iter()
                .all(|value| !value.contains("secret-value"))
        );
        assert!(
            audits[0]
                .reason_codes
                .iter()
                .all(|value| !value.contains("secret-value"))
        );
        cleanup(&storage);
    }

    #[test]
    fn write_action_with_missing_connection_is_denied_without_submit() {
        let storage = temp_storage("missing-connection");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "update_rows#1",
                ToolRisk::Write,
                CandidateEffect::Mutating,
                Some(ObjectRef {
                    connection_id: "conn:99".into(),
                    database: Some("test".into()),
                    schema: None,
                    object: "orders".into(),
                }),
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(
            PageActionSecurity::with_audit_hook(&storage, allow_hook()).expect("security"),
        );
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for("update_rows#1", serde_json::json!({}));
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
        assert!(sink.actions.lock().expect("lock").is_empty());
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::Deny);
        assert_eq!(audits[0].risk, "write");
        cleanup(&storage);
    }

    #[test]
    fn read_action_is_submitted_and_writes_allow_audit() {
        let storage = temp_storage("read-allow");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "set_filter#1",
                ToolRisk::Read,
                CandidateEffect::LocalUiMutation,
                None,
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(PageActionSecurity::from_storage(&storage).expect("security"));
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for(
            "set_filter#1",
            serde_json::json!({"field": "status", "value": "paid"}),
        );
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
        assert_eq!(sink.actions.lock().expect("lock").len(), 1);
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::Allow);
        assert_eq!(audits[0].risk, "read");
        assert!(!audits[0].plan_hash.is_empty());
        assert_eq!(audits[0].stage, AuditStage::PreExecute);
        assert!(
            audits[0]
                .rule_ids
                .iter()
                .all(|value| !value.contains("paid"))
        );
        assert!(
            audits[0]
                .reason_codes
                .iter()
                .all(|value| !value.contains("paid"))
        );
        cleanup(&storage);
    }

    #[test]
    fn write_action_on_writable_connection_is_submitted_and_audited_without_args_leak() {
        let storage = temp_storage("write-submit");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        storage
            .save_connections(&[connection_config(1, false)])
            .expect("save connections");
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "update_rows#1",
                ToolRisk::Write,
                CandidateEffect::Mutating,
                Some(ObjectRef {
                    connection_id: "conn:1".into(),
                    database: Some("test".into()),
                    schema: None,
                    object: "orders".into(),
                }),
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(PageActionSecurity::from_storage(&storage).expect("security"));
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for(
            "update_rows#1",
            serde_json::json!({"value": "hunter2-secret"}),
        );
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
        assert_eq!(sink.actions.lock().expect("lock").len(), 1);
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::RequireApproval);
        assert_eq!(audits[0].risk, "write");
        assert!(!audits[0].plan_hash.is_empty());
        assert_eq!(audits[0].stage, AuditStage::PreExecute);
        assert!(
            audits[0]
                .rule_ids
                .iter()
                .all(|value| !value.contains("hunter2-secret"))
        );
        assert!(
            audits[0]
                .reason_codes
                .iter()
                .all(|value| !value.contains("hunter2-secret"))
        );
        cleanup(&storage);
    }

    #[test]
    fn ai_approval_policy_without_write_evidence_requires_manual_approval() {
        let storage = temp_storage("ai-approval");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        storage
            .save_connections(&[connection_config(1, false)])
            .expect("save connections");
        storage
            .with_ai_connection(|conn| {
                let settings = fluxdb_core::ExecutionPolicySettings {
                    tools_default: fluxdb_core::ExecutionPolicy::AiApproval,
                    ..Default::default()
                };
                fluxdb_storage::ai_platform::execution_policy::save(
                    conn,
                    crate::ai_chat_now(),
                    &settings,
                    0,
                )
                .map(|_| ())
            })
            .expect("save execution policy");
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "update_rows#1",
                ToolRisk::Write,
                CandidateEffect::Mutating,
                Some(ObjectRef {
                    connection_id: "conn:1".into(),
                    database: Some("test".into()),
                    schema: None,
                    object: "orders".into(),
                }),
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(
            PageActionSecurity::with_audit_hook(&storage, allow_hook()).expect("security"),
        );
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for("update_rows#1", serde_json::json!({}));
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Ok);
        assert_eq!(sink.actions.lock().expect("lock").len(), 1);
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::RequireApproval);
        cleanup(&storage);
    }

    #[test]
    fn required_approval_without_desktop_gate_is_denied_without_submit() {
        let storage = temp_storage("approval-no-gate");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "set_filter#1",
                ToolRisk::Read,
                CandidateEffect::LocalUiMutation,
                None,
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let security = Arc::new(
            PageActionSecurity::with_audit_hook(
                &storage,
                Arc::new(FixedAuditHook {
                    outcome: crate::AuditOutcome::RequireApproval,
                    rule_ids: vec!["rule.review_page".into()],
                    reason_codes: vec!["manual_review".into()],
                }),
            )
            .expect("security"),
        );
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for("set_filter#1", serde_json::json!({}));
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
        assert!(receipt.detail.contains("审批"));
        assert!(sink.actions.lock().expect("lock").is_empty());
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::Deny);
        cleanup(&storage);
    }

    #[test]
    fn action_args_target_cannot_redirect_connection_revalidation() {
        let storage = temp_storage("args-target-redirect");
        seed_tool_call(&storage, SESSION_ID, TURN_ID, CALL_ID);
        storage
            .save_connections(&[connection_config(1, false), connection_config(2, false)])
            .expect("save connections");
        let security = Arc::new(PageActionSecurity::from_storage(&storage).expect("security"));
        // 快照建立后删除候选指向的连接，只保留参数 target 指向的另一条连接。
        storage
            .save_connections(&[connection_config(2, false)])
            .expect("remove candidate connection");
        let broker = Arc::new(PageBroker::new());
        broker.publish(publication_for(
            candidate(
                "update_rows#1",
                ToolRisk::Write,
                CandidateEffect::Mutating,
                Some(ObjectRef {
                    connection_id: "conn:1".into(),
                    database: Some("test".into()),
                    schema: None,
                    object: "orders".into(),
                }),
            ),
            serde_json::json!({}),
        ));
        let sink = Arc::new(CompletingSink {
            broker: Arc::clone(&broker),
            outcome: ReceiptOutcome::Ok,
            actions: Mutex::new(Vec::new()),
        });
        let mut executor = executor(Arc::clone(&broker), Arc::clone(&sink), security);
        let action = action_for(
            "update_rows#1",
            serde_json::json!({"target": "conn:2/db:test"}),
        );
        let receipt = executor.execute(&action, &fluxdb_core::CancelFlag::new());
        assert_eq!(receipt.outcome, ReceiptOutcome::Denied);
        assert!(sink.actions.lock().expect("lock").is_empty());
        let audits = list_audits(&storage, TURN_ID, CALL_ID);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].decision, AuditDecision::Deny);
        cleanup(&storage);
    }
}
