// 统一动作校验与回执：桌面端执行前只认当前 publication 里的候选与目标。

use fluxdb_app::{
    ActionId, PageAction, PagePublication, PageReceipt, PageRevision, ReceiptOutcome,
};

use super::compose::ActionBinding;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteFailure {
    Expired,
    MissingPage,
    Stale { latest: PageRevision },
    UnknownCandidate,
    InvalidTarget,
    InvalidArgs(String),
    ApprovalRequired(String),
}

impl RouteFailure {
    pub fn receipt(
        &self,
        action_id: &ActionId,
        revision_after: Option<PageRevision>,
    ) -> PageReceipt {
        let (outcome, detail) = match self {
            Self::Expired => (
                ReceiptOutcome::Cancelled,
                crate::tr("app.ai.chat.ui_pilot.approval.expired_detail").to_string(),
            ),
            Self::MissingPage => (ReceiptOutcome::Stale, "页面快照不存在".to_string()),
            Self::Stale { .. } => (ReceiptOutcome::Stale, "页面版本已变化".to_string()),
            Self::UnknownCandidate => (ReceiptOutcome::Rejected, "候选已失效".to_string()),
            Self::InvalidTarget => (ReceiptOutcome::Rejected, "候选目标不存在".to_string()),
            Self::InvalidArgs(reason) => (ReceiptOutcome::Rejected, reason.clone()),
            Self::ApprovalRequired(reason) => (ReceiptOutcome::Denied, reason.clone()),
        };
        let revision_after = match self {
            Self::Stale { latest } => Some(*latest),
            _ => revision_after,
        };
        PageReceipt {
            action_id: action_id.clone(),
            outcome,
            detail,
            revision_after,
            page_after: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedAction {
    pub action: PageAction,
    pub candidate: fluxdb_app::PageCandidate,
    pub binding: Option<ActionBinding>,
}

/// 页面审批绑定：候选、目标、参数或组件绑定任一变化都会换 hash，旧批准失效。
///
/// 只用于变化检测，不作为安全哈希；复用 app 层 `plan_hash` 的规范化与版本口径。
pub fn page_action_plan_hash(
    publication: &PagePublication,
    action: &PageAction,
    binding: Option<&ActionBinding>,
) -> Option<String> {
    let candidate = publication.candidate(&action.candidate_id)?;
    let target = serde_json::json!({
        "page": &action.page.0,
        "revision": action.expected_revision.0,
        "candidate_id": &candidate.id.0,
        "op": &candidate.op,
        "target": candidate.target.as_ref().map(|target| &target.0),
        "object": candidate.object.as_ref(),
        "effect": candidate.effect,
        "risk": candidate.risk,
        "element": binding.map(|binding| &binding.element.0),
    });
    let arguments = serde_json::to_string(&action.args).ok()?;
    Some(fluxdb_app::plan_hash(
        "ui.page_action",
        1,
        &target.to_string(),
        &arguments,
        None,
    ))
}

/// 校验动作属于当前 publication、revision 一致、目标存在、参数合法且审批允许。
pub fn validate_page_action(
    publication: Option<&PagePublication>,
    action: &PageAction,
    binding: Option<&ActionBinding>,
    expired: bool,
    approved: bool,
) -> Result<ValidatedAction, RouteFailure> {
    if expired {
        return Err(RouteFailure::Expired);
    }
    let publication = publication.ok_or(RouteFailure::MissingPage)?;
    if publication.revision != action.expected_revision {
        return Err(RouteFailure::Stale {
            latest: publication.revision,
        });
    }
    let candidate = publication
        .candidate(&action.candidate_id)
        .ok_or(RouteFailure::UnknownCandidate)?;
    if let Some(target) = candidate.target.as_ref()
        && !publication.targets.contains_key(target)
    {
        return Err(RouteFailure::InvalidTarget);
    }
    validate_args(candidate, action)?;
    if let Some(binding) = binding
        && binding.requires_approval
        && !approved
    {
        let reason = binding
            .approval
            .clone()
            .unwrap_or_else(|| "该动作需要人工确认".to_string());
        return Err(RouteFailure::ApprovalRequired(reason));
    }
    Ok(ValidatedAction {
        action: action.clone(),
        candidate: candidate.clone(),
        binding: binding.cloned(),
    })
}

fn validate_args(
    candidate: &fluxdb_app::PageCandidate,
    action: &PageAction,
) -> Result<(), RouteFailure> {
    let Some(args) = action.args.as_object() else {
        return Err(RouteFailure::InvalidArgs("参数必须是对象".into()));
    };
    let fixed = match &candidate.args {
        serde_json::Value::Null => None,
        serde_json::Value::Object(map) => Some(map),
        _ => return Err(RouteFailure::InvalidArgs("候选固定参数无效".into())),
    };
    if let Some(fixed) = fixed {
        for (key, value) in fixed {
            if args.get(key) != Some(value) {
                return Err(RouteFailure::InvalidArgs("参数不得覆盖候选固定值".into()));
            }
        }
    }
    let schema_empty = candidate.args_schema.is_null()
        || candidate
            .args_schema
            .as_object()
            .is_some_and(|schema| schema.is_empty());
    if schema_empty {
        if args
            .keys()
            .any(|key| fixed.is_none_or(|fixed| !fixed.contains_key(key)))
        {
            return Err(RouteFailure::InvalidArgs("该候选不接受额外参数".into()));
        }
    } else {
        fluxdb_app::validate_schema(&candidate.args_schema, &action.args)
            .map_err(RouteFailure::InvalidArgs)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxdb_app::{
        CandidateEffect, CandidateId, PageCandidate, PageId, PageKind, PageRevision, PageSnapshot,
        PageTarget, PageTargetId,
    };
    use std::collections::BTreeMap;

    fn publication() -> PagePublication {
        let page = PageId::new("data:1");
        let target = PageTargetId("filter".into());
        let mut targets = BTreeMap::new();
        targets.insert(
            target.clone(),
            PageTarget {
                id: target.clone(),
                label: "筛选".into(),
                object: None,
            },
        );
        PagePublication {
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
            targets,
            candidates: vec![PageCandidate {
                id: CandidateId("set_filter/1".into()),
                op: "set_filter".into(),
                title: "设置筛选".into(),
                target: Some(target),
                args: serde_json::json!({"field": "id"}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "field": {"type": "string"},
                        "value": {"type": "string"}
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: fluxdb_core::ToolRisk::Read,
                requires_approval: false,
                object: None,
            }],
            truncated: false,
        }
    }

    fn action(args: serde_json::Value) -> PageAction {
        PageAction {
            action_id: ActionId("a1".into()),
            page: PageId::new("data:1"),
            expected_revision: PageRevision(2),
            candidate_id: CandidateId("set_filter/1".into()),
            args,
        }
    }

    #[test]
    fn rejects_stale_overwrite_candidate_and_bad_args() {
        let publication = publication();
        assert_eq!(
            validate_page_action(
                Some(&publication),
                &action(serde_json::json!({"field":"id","value":"1"})),
                None,
                false,
                false
            )
            .unwrap()
            .action
            .candidate_id,
            CandidateId("set_filter/1".into())
        );
        assert_eq!(
            validate_page_action(
                Some(&publication),
                &action(serde_json::json!({"field":"name","value":"1"})),
                None,
                false,
                false
            ),
            Err(RouteFailure::InvalidArgs("参数不得覆盖候选固定值".into()))
        );
        assert_eq!(
            validate_page_action(
                Some(&publication),
                &action(serde_json::json!({"field":"id","extra":"1"})),
                None,
                false,
                false
            ),
            Err(RouteFailure::InvalidArgs("不允许的额外字段: extra".into()))
        );
        let mut stale = action(serde_json::json!({"field":"id","value":"1"}));
        stale.expected_revision = PageRevision(1);
        assert_eq!(
            validate_page_action(Some(&publication), &stale, None, false, false),
            Err(RouteFailure::Stale {
                latest: PageRevision(2)
            })
        );
        let mut unknown = action(serde_json::json!({"field":"id","value":"1"}));
        unknown.candidate_id = CandidateId("bad".into());
        assert_eq!(
            validate_page_action(Some(&publication), &unknown, None, false, false),
            Err(RouteFailure::UnknownCandidate)
        );
    }

    #[test]
    fn approval_required_fails_closed_without_token() {
        let publication = publication();
        let binding = ActionBinding {
            element: super::super::model::ElementId("save".into()),
            action: super::super::model::ActionDescriptor {
                op: "set_filter".into(),
                title: "保存".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::Mutating,
                risk: fluxdb_core::ToolRisk::Write,
                object: None,
                confirm: None,
            },
            requires_approval: true,
            approval: Some("确认写入".into()),
        };
        let act = action(serde_json::json!({"field":"id","value":"1"}));
        assert_eq!(
            validate_page_action(Some(&publication), &act, Some(&binding), false, false),
            Err(RouteFailure::ApprovalRequired("确认写入".into()))
        );
        assert!(
            validate_page_action(Some(&publication), &act, Some(&binding), false, true).is_ok()
        );
        let receipt = RouteFailure::Expired.receipt(&act.action_id, None);
        assert_eq!(receipt.outcome, ReceiptOutcome::Cancelled);
    }

    #[test]
    fn approval_plan_hash_changes_with_arguments_and_target_binding() {
        let publication = publication();
        let act = action(serde_json::json!({"field":"id","value":"1"}));
        let base = page_action_plan_hash(&publication, &act, None).expect("hash");
        let changed_args = action(serde_json::json!({"field":"id","value":"2"}));
        assert_ne!(
            base,
            page_action_plan_hash(&publication, &changed_args, None).expect("hash")
        );

        let binding = ActionBinding {
            element: super::super::model::ElementId("filter".into()),
            action: super::super::model::ActionDescriptor {
                op: "set_filter".into(),
                title: "设置筛选".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::LocalUiMutation,
                risk: fluxdb_core::ToolRisk::Read,
                object: None,
                confirm: None,
            },
            requires_approval: true,
            approval: Some("确认".into()),
        };
        let with_binding = page_action_plan_hash(&publication, &act, Some(&binding)).expect("hash");
        assert_ne!(base, with_binding);
    }
}
