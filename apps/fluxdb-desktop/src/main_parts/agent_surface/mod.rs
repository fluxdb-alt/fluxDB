// 非侵入语义界面层：共享组件登记语义节点，能力投影业务动作，统一策略脱敏后生成发布物。

mod capabilities;
mod change;
mod components;
mod compose;
mod frame;
mod intent;
mod model;
mod policy;
mod registry;
mod router;

pub(crate) use capabilities::section_key;
pub use components::{
    SurfaceCapture, SurfaceHandlers, begin_component_capture, begin_modal_overlay,
    capture_modal_active, downgrade_off_page, finish_component_capture, register_surface_button,
    register_surface_button_checked, register_surface_dialog, register_surface_list_item,
    register_surface_tabs, surface_button, surface_button_content, surface_button_enabled,
    surface_input, surface_modal, surface_region, surface_select, surface_switch, surface_tab_bar,
    surface_textarea, sync_surface_input_value,
};
// 共享组件标记变体供页面逐步迁移接入，先保留统一导出入口。
#[allow(unused_imports)]
pub use change::{
    AgentChangeRejected, ChangeContext, ChangeSource, current_change_context, reject_agent_change,
    with_change_source,
};
#[allow(unused_imports)]
pub use components::{
    register_surface_button_with_marks, register_surface_dialog_with_marks,
    register_surface_list_item_with_marks, register_surface_tabs_with_marks,
    surface_button_content_with_marks, surface_button_enabled_with_marks,
    surface_button_with_marks, surface_input_with_marks, surface_select_with_marks,
    surface_switch_with_marks, surface_tab_bar_with_marks, surface_textarea_with_marks,
};
pub use compose::ActionBinding;
pub use frame::SurfaceFrame;
pub use intent::{IntentDispatcher, IntentOutcome, LocalUiIntent, UiIntent};
#[allow(unused_imports)]
pub use model::SemanticMarks;
pub use model::{ElementId, SemanticNode};
pub use registry::{ActionContext, CapabilityAction, CapabilityRegistry, SurfaceRead};
pub use router::{RouteFailure, ValidatedAction, page_action_plan_hash, validate_page_action};

#[cfg(test)]
mod tests {
    use super::compose::compose_with_state;
    use super::frame::{SurfaceFrame, SurfaceScope};
    use super::model::{ActionDescriptor, SemanticNode, SemanticRole};
    use fluxdb_app::{
        CandidateEffect, CandidateId, MAX_CANDIDATES, PageId, PageKind, PageRevision,
    };

    fn scope() -> SurfaceScope {
        SurfaceScope {
            page: PageId::new("test-page"),
            kind: PageKind::Other,
            title: "测试页面".into(),
            busy: false,
        }
    }

    fn action(op: &str, effect: CandidateEffect) -> ActionDescriptor {
        ActionDescriptor {
            op: op.into(),
            title: format!("执行 {op}"),
            args: serde_json::json!({ "fixed": true }),
            args_schema: serde_json::json!({ "type": "object" }),
            effect,
            risk: fluxdb_core::ToolRisk::Read,
            object: None,
            confirm: None,
        }
    }

    #[test]
    fn hidden_and_secret_nodes_stay_out_of_publication() {
        let mut hidden = SemanticNode::new("hidden", SemanticRole::Tab, "隐藏按钮");
        hidden.marks.hidden = true;
        hidden
            .actions
            .push(action("click", CandidateEffect::LocalUiMutation));

        let mut secret = SemanticNode::new("password", SemanticRole::Input, "密码");
        secret.marks.secret = true;
        secret.value = Some("hunter2".into());
        let mut set = action("set_value", CandidateEffect::LocalUiMutation);
        set.args = serde_json::json!({ "current": "hunter2" });
        secret.actions.push(set);

        let mut button = SemanticNode::new("save", SemanticRole::Tab, "保存");
        button
            .actions
            .push(action("click", CandidateEffect::Mutating));

        let mut frame = SurfaceFrame::new(scope());
        frame.record(hidden);
        frame.record(secret);
        frame.record(button);
        let composed = frame.compose_with_state(serde_json::Map::new(), PageRevision(3));
        let serialized = serde_json::to_string(&composed.publication).unwrap();
        assert!(!serialized.contains("hunter2"));
        assert!(!serialized.contains("隐藏按钮"));
        assert!(
            !composed
                .publication
                .targets
                .contains_key(&fluxdb_app::PageTargetId("hidden".into()))
        );

        let secret_candidate = composed
            .publication
            .candidate(&CandidateId("password/set_value".into()))
            .unwrap();
        assert_eq!(secret_candidate.args, serde_json::json!({}));
        assert_eq!(
            secret_candidate.target,
            Some(fluxdb_app::PageTargetId("password".into()))
        );
        let secret_state = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["ref"] == "password")
            .unwrap();
        assert!(secret_state["value"].is_null());
        assert_eq!(secret_state["secret"], true);
        assert_eq!(
            composed.publication.snapshot.state["nodes"]
                .as_array()
                .unwrap()
                .len(),
            2,
            "hidden node must not enter state"
        );
    }

    #[test]
    fn disabled_readonly_and_duplicate_ids_follow_contract() {
        let mut disabled = SemanticNode::new("disabled", SemanticRole::Tab, "禁用");
        disabled.state.enabled = false;
        disabled
            .actions
            .push(action("click", CandidateEffect::LocalUiMutation));

        let mut readonly = SemanticNode::new("readonly", SemanticRole::Input, "只读");
        readonly.state.readonly = true;
        readonly
            .actions
            .push(action("set_value", CandidateEffect::LocalUiMutation));

        let mut frame = SurfaceFrame::new(scope());
        frame.record(disabled);
        frame.record(readonly);
        frame.record(SemanticNode::new("same", SemanticRole::Tab, "旧"));
        frame.record(SemanticNode::new("same", SemanticRole::Tab, "新"));
        let composed = frame.compose_with_state(serde_json::Map::new(), PageRevision(1));
        assert_eq!(composed.publication.candidates.len(), 5);
        assert!(
            composed
                .publication
                .candidate(&CandidateId("query".into()))
                .is_some()
        );
        assert_eq!(
            composed.publication.snapshot.state["nodes"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let same = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["ref"] == "same")
            .unwrap();
        assert_eq!(same["label"], "新");
    }

    #[test]
    fn mutating_actions_require_approval_and_candidates_are_bounded() {
        let mut write = SemanticNode::new("save", SemanticRole::Tab, "保存");
        write.marks.confirm = Some("确认保存".into());
        write
            .actions
            .push(action("click", CandidateEffect::Mutating));
        let mut frame = SurfaceFrame::new(scope());
        frame.record(write);
        let composed = frame.compose_with_state(serde_json::Map::new(), PageRevision(2));
        let binding = &composed.bindings[&CandidateId("save/click".into())];
        assert!(binding.requires_approval);
        assert!(
            composed
                .publication
                .candidate(&CandidateId("save/click".into()))
                .expect("candidate")
                .requires_approval
        );
        assert_eq!(binding.approval.as_deref(), Some("确认保存"));
        assert_eq!(binding.action.effect, CandidateEffect::Mutating);

        let mut nodes = Vec::new();
        for index in 0..300 {
            let mut node = SemanticNode::new(format!("item-{index}"), SemanticRole::Tab, "项");
            node.actions
                .push(action("open", CandidateEffect::Navigation));
            node.actions
                .push(action("select", CandidateEffect::LocalUiMutation));
            nodes.push(node);
        }
        let composed =
            compose_with_state(&scope(), &nodes, serde_json::Map::new(), PageRevision(4));
        assert!(composed.publication.truncated);
        assert_eq!(composed.publication.candidates.len(), MAX_CANDIDATES);
        assert_eq!(
            composed.publication.candidates.last().unwrap().id,
            CandidateId("done".into())
        );
        for candidate in &composed.publication.candidates {
            if let Some(target) = &candidate.target {
                assert!(composed.publication.targets.contains_key(target));
            }
        }
    }
}
