// Redis 选中键详情能力：投影选中键元数据与编辑状态，动作复用既有键详情控制器，不读取键值。

use crate::TabKind;
use fluxdb_app::{AppCommand, CandidateEffect, PageId, PageKind};
use fluxdb_core::{ObjectKind, ToolRisk};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};
use super::redis_browser::redis_browser_editor;

pub struct RedisKeyDetailCapability;

const MAX_KEY_CHARS: usize = 512;
const MAX_VALUE_CHARS: usize = 64 * 1024;

fn selected_redis_key(
    app: &crate::NavicatMain,
    tab_id: fluxdb_app::TabId,
    cx: &gpui::App,
) -> Option<(crate::RedisKeyDetail, usize)> {
    let tab = app
        .controller
        .state()
        .tabs
        .iter()
        .find(|tab| tab.id == tab_id)?;
    let TabKind::DataEditor(data) = &tab.kind else {
        return None;
    };
    if !matches!(data.object.kind, ObjectKind::RedisDb | ObjectKind::RedisKey) {
        return None;
    }
    let page = data.page.as_ref()?;
    let source_row = if app.redis_key_list_mode(tab_id).is_folder() {
        let key = app.redis_key_list_selected_leaf(tab_id)?;
        crate::redis_key_page_row_for_key(page, &key)?
    } else {
        let table = app.data_table_states.get(&tab_id)?.read(cx);
        let delegate = table.delegate();
        delegate
            .selected_row
            .or_else(|| delegate.selected_cell.map(|(row, _)| row))
            .and_then(|row| delegate.source_row_indexes.get(row).copied())?
    };
    let detail = crate::redis_key_detail_for_row(page, source_row)?;
    Some((detail, source_row))
}

fn selected_detail(ctx: &ActionContext<'_, '_>) -> Option<(crate::RedisKeyDetail, usize)> {
    selected_redis_key(ctx.app, ctx.tab_id, ctx.cx)
}

fn connection_read_only(
    app: &crate::NavicatMain,
    connection_id: fluxdb_core::ConnectionId,
) -> bool {
    app.controller
        .state()
        .connections
        .iter()
        .find(|connection| connection.config.id == connection_id)
        .is_some_and(|connection| fluxdb_app::connection_is_read_only(&connection.config))
}

fn selected_action(
    op: &str,
    title: impl Into<String>,
    args_schema: serde_json::Value,
    effect: CandidateEffect,
    risk: ToolRisk,
    confirm: Option<String>,
) -> ActionDescriptor {
    ActionDescriptor {
        op: op.into(),
        title: title.into(),
        args: serde_json::json!({}),
        args_schema,
        effect,
        risk,
        object: None,
        confirm,
    }
}

impl Capability for RedisKeyDetailCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let data = redis_browser_editor(surface.tab)?;
        Some(SurfaceScope {
            page: PageId::new(format!("redis-browser:{}", surface.tab.id.0)),
            kind: PageKind::Redis,
            title: surface.tab.title.clone(),
            busy: data.loading || data.submitting,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let Some(data) = redis_browser_editor(surface.tab) else {
            return;
        };
        let tab_id = surface.tab.id;
        let app = surface.app;
        let read_only = connection_read_only(app, data.object.connection_id);
        let selected = selected_redis_key(app, tab_id, surface.cx);
        let selected_value_loaded_all = selected.as_ref().is_some_and(|(detail, _)| {
            app.redis_string_values
                .get(&(tab_id, detail.key.clone()))
                .is_some_and(|state| state.loaded_all)
        });
        let selected_value_loading = selected.as_ref().is_some_and(|(detail, _)| {
            app.redis_string_loading
                .as_ref()
                .is_some_and(|loading| loading.0 == tab_id && loading.1 == detail.key)
        });
        let selected_value_editing = selected.as_ref().is_some_and(|(detail, _)| {
            app.redis_string_editing.as_ref() == Some(&(tab_id, detail.key.clone()))
        });
        let selected_applying = app
            ._redis_key_value_apply_tasks
            .contains_key(&crate::redis_key_value_apply_task_id(tab_id));
        out.state.insert(
            "selected_key".into(),
            serde_json::json!(
                selected
                    .as_ref()
                    .map(|(detail, _)| truncate_chars(&detail.key, 256))
            ),
        );
        out.state.insert(
            "selected_kind".into(),
            serde_json::json!(selected.as_ref().map(|(detail, _)| detail.kind.clone())),
        );
        out.state.insert(
            "selected_ttl".into(),
            serde_json::json!(
                selected
                    .as_ref()
                    .map(|(detail, _)| truncate_chars(&detail.ttl, 64))
            ),
        );
        out.state.insert(
            "selected_size".into(),
            serde_json::json!(
                selected
                    .as_ref()
                    .map(|(detail, _)| truncate_chars(&detail.size, 64))
            ),
        );
        out.state.insert(
            "selected_value_editable".into(),
            serde_json::json!(selected.as_ref().is_some_and(|(detail, _)| {
                crate::redis_key_value_editable_for(&detail.kind, &detail.value)
            })),
        );
        out.state.insert(
            "selected_value_loaded_all".into(),
            serde_json::json!(selected_value_loaded_all),
        );
        out.state.insert(
            "selected_value_loading".into(),
            serde_json::json!(selected_value_loading),
        );
        out.state.insert(
            "selected_value_editing".into(),
            serde_json::json!(selected_value_editing),
        );
        out.state.insert(
            "selected_meta_dirty".into(),
            serde_json::json!(
                selected
                    .as_ref()
                    .is_some_and(|(detail, _)| app.redis_key_meta_dirty(tab_id, detail))
            ),
        );
        out.state.insert(
            "selected_applying".into(),
            serde_json::json!(selected_applying),
        );
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));

        let mut selected_node = SemanticNode::new(
            "redis-browser-selected",
            SemanticRole::Section,
            "选中键详情",
        );
        let can_operate = selected.is_some() && !scope.busy && !selected_applying && !read_only;
        selected_node.state.enabled = can_operate;
        if can_operate {
            let (detail, _) = selected.as_ref().expect("selected key");
            let key_label = truncate_chars(&detail.key, 128);
            let editable = crate::redis_key_value_editable_for(&detail.kind, &detail.value);
            let string_kind = detail.kind.eq_ignore_ascii_case("string");
            let has_ttl = !crate::redis_ttl_is_none(&detail.ttl);
            if selected_value_editing && string_kind && editable && selected_value_loaded_all {
                selected_node.actions.push(selected_action(
                    "set_redis_key_value",
                    format!("保存字符串值（最多 {MAX_VALUE_CHARS} 字符）"),
                    serde_json::json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["value"],
                        "properties": {
                            "value": {"type": "string", "maxLength": MAX_VALUE_CHARS}
                        }
                    }),
                    CandidateEffect::ExternalSideEffect,
                    ToolRisk::Write,
                    Some(format!("确认修改 Redis 键 {key_label} 的字符串值")),
                ));
            }
            if !selected_value_editing {
                selected_node.actions.push(selected_action(
                    "rename_redis_key",
                    "重命名选中键",
                    serde_json::json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["new_key"],
                        "properties": {
                            "new_key": {"type": "string", "minLength": 1, "maxLength": MAX_KEY_CHARS}
                        }
                    }),
                    CandidateEffect::ExternalSideEffect,
                    ToolRisk::Write,
                    Some(format!("确认重命名 Redis 键 {key_label}")),
                ));
                selected_node.actions.push(selected_action(
                    "set_redis_key_ttl",
                    "设置选中键过期时间（秒）",
                    serde_json::json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["ttl_seconds"],
                        "properties": {
                            "ttl_seconds": {"type": "integer", "minimum": 1}
                        }
                    }),
                    CandidateEffect::ExternalSideEffect,
                    ToolRisk::Write,
                    Some(format!("确认设置 Redis 键 {key_label} 的过期时间")),
                ));
                if has_ttl {
                    selected_node.actions.push(selected_action(
                        "clear_redis_key_ttl",
                        "清除选中键过期时间",
                        serde_json::Value::Null,
                        CandidateEffect::ExternalSideEffect,
                        ToolRisk::Write,
                        Some(format!("确认清除 Redis 键 {key_label} 的过期时间")),
                    ));
                }
            }
            selected_node.actions.push(selected_action(
                "delete_redis_key",
                "删除选中键（不可恢复）",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["key"],
                    "properties": {
                        "key": {"type": "string", "maxLength": MAX_KEY_CHARS}
                    }
                }),
                CandidateEffect::ExternalSideEffect,
                ToolRisk::Write,
                Some(format!("确认删除 Redis 键 {key_label}（不可恢复）")),
            ));
        }
        out.nodes.push(selected_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Redis
            && matches!(
                op,
                "set_redis_key_value"
                    | "rename_redis_key"
                    | "set_redis_key_ttl"
                    | "clear_redis_key_ttl"
                    | "delete_redis_key"
            )
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let connection_id = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(redis_browser_editor)
            .map(|data| data.object.connection_id);
        if connection_id.is_some_and(|connection_id| connection_read_only(ctx.app, connection_id)) {
            return CapabilityResult::rejected("只读连接不允许修改 Redis 键");
        }
        match action.op.as_str() {
            "set_redis_key_value" => {
                let Some((detail, _)) = selected_detail(ctx) else {
                    return CapabilityResult::rejected("未选中 Redis 键");
                };
                let Some(value) = action.args["value"].as_str() else {
                    return CapabilityResult::rejected("值参数无效");
                };
                if value.chars().count() > MAX_VALUE_CHARS {
                    return CapabilityResult::rejected("值内容过长");
                }
                if !detail.kind.eq_ignore_ascii_case("string")
                    || !crate::redis_key_value_editable_for(&detail.kind, &detail.value)
                {
                    return CapabilityResult::rejected("该键不支持字符串编辑");
                }
                if ctx
                    .app
                    .redis_string_editing
                    .as_ref()
                    .is_none_or(|editing| *editing != (tab_id, detail.key.clone()))
                {
                    return CapabilityResult::rejected("请先进入编辑状态");
                }
                if ctx
                    .app
                    ._redis_key_value_apply_tasks
                    .contains_key(&crate::redis_key_value_apply_task_id(tab_id))
                {
                    return CapabilityResult::rejected("正在保存键修改");
                }
                if let Some(ch) = crate::redis_value_illegal_control_char(value) {
                    return CapabilityResult::rejected(format!(
                        "值包含非法控制字符 U+{:04X}",
                        ch as u32
                    ));
                }
                if ctx
                    .app
                    .redis_string_values
                    .get(&(tab_id, detail.key.clone()))
                    .is_some_and(|state| state.value == value)
                {
                    return CapabilityResult::rejected("键值未变化");
                }
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                let input = app.redis_key_value_input_for_kind(&detail.kind);
                app.redis_key_value_syncing = true;
                input.update(&mut **cx, |input, cx| {
                    input.set_value(value.to_string(), window, cx);
                });
                app.redis_key_value_syncing = false;
                app.request_redis_key_value_apply(tab_id, detail, cx);
                CapabilityResult::ok("已提交键值修改")
            }
            "rename_redis_key" => {
                let Some((detail, _)) = selected_detail(ctx) else {
                    return CapabilityResult::rejected("未选中 Redis 键");
                };
                let Some(new_key) = action.args["new_key"].as_str() else {
                    return CapabilityResult::rejected("新键名参数无效");
                };
                if new_key.is_empty() || new_key.chars().count() > MAX_KEY_CHARS {
                    return CapabilityResult::rejected("新键名参数无效");
                }
                if new_key == detail.key {
                    return CapabilityResult::rejected("键名未变化");
                }
                if let Some(ch) = crate::redis_value_illegal_control_char(new_key) {
                    return CapabilityResult::rejected(format!(
                        "键名包含非法控制字符 U+{:04X}",
                        ch as u32
                    ));
                }
                if ctx
                    .app
                    .redis_string_editing
                    .as_ref()
                    .is_some_and(|editing| *editing == (tab_id, detail.key.clone()))
                {
                    return CapabilityResult::rejected("请先取消值编辑");
                }
                if ctx
                    .app
                    ._redis_key_value_apply_tasks
                    .contains_key(&crate::redis_key_value_apply_task_id(tab_id))
                {
                    return CapabilityResult::rejected("正在保存键修改");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.redis_key_name_drafts
                    .insert((tab_id, detail.key.clone()), new_key.to_string());
                app.request_redis_key_value_apply(tab_id, detail, cx);
                CapabilityResult::ok("已提交键重命名")
            }
            "set_redis_key_ttl" => {
                let Some((detail, _)) = selected_detail(ctx) else {
                    return CapabilityResult::rejected("未选中 Redis 键");
                };
                let Some(ttl_seconds) = action.args["ttl_seconds"].as_u64() else {
                    return CapabilityResult::rejected("过期时间参数无效");
                };
                if ttl_seconds == 0 {
                    return CapabilityResult::rejected("过期时间必须大于 0 秒");
                }
                if ctx
                    .app
                    .redis_string_editing
                    .as_ref()
                    .is_some_and(|editing| *editing == (tab_id, detail.key.clone()))
                {
                    return CapabilityResult::rejected("请先取消值编辑");
                }
                if ctx
                    .app
                    ._redis_key_value_apply_tasks
                    .contains_key(&crate::redis_key_value_apply_task_id(tab_id))
                {
                    return CapabilityResult::rejected("正在保存键修改");
                }
                let ttl_text = ttl_seconds.to_string();
                if crate::redis_ttl_input_value(&detail.ttl) == ttl_text {
                    return CapabilityResult::rejected("过期时间未变化");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.redis_key_ttl_drafts
                    .insert((tab_id, detail.key.clone()), ttl_text);
                app.request_redis_key_value_apply(tab_id, detail, cx);
                CapabilityResult::ok("已提交过期时间修改")
            }
            "clear_redis_key_ttl" => {
                let Some((detail, _)) = selected_detail(ctx) else {
                    return CapabilityResult::rejected("未选中 Redis 键");
                };
                if crate::redis_ttl_is_none(&detail.ttl) {
                    return CapabilityResult::rejected("键没有过期时间");
                }
                if ctx
                    .app
                    .redis_string_editing
                    .as_ref()
                    .is_some_and(|editing| *editing == (tab_id, detail.key.clone()))
                {
                    return CapabilityResult::rejected("请先取消值编辑");
                }
                if ctx
                    .app
                    ._redis_key_value_apply_tasks
                    .contains_key(&crate::redis_key_value_apply_task_id(tab_id))
                {
                    return CapabilityResult::rejected("正在保存键修改");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.redis_key_ttl_drafts
                    .insert((tab_id, detail.key.clone()), String::new());
                app.request_redis_key_value_apply(tab_id, detail, cx);
                CapabilityResult::ok("已提交清除过期时间")
            }
            "delete_redis_key" => {
                let Some((detail, source_row)) = selected_detail(ctx) else {
                    return CapabilityResult::rejected("未选中 Redis 键");
                };
                let Some(key) = action.args["key"].as_str() else {
                    return CapabilityResult::rejected("键名参数无效");
                };
                if key != detail.key {
                    return CapabilityResult::rejected("目标键与当前选中键不一致");
                }
                if ctx
                    .app
                    ._redis_key_value_apply_tasks
                    .contains_key(&crate::redis_key_value_apply_task_id(tab_id))
                {
                    return CapabilityResult::rejected("正在保存键修改");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.dispatch(
                    AppCommand::DeleteDataRow {
                        tab_id,
                        result_index: None,
                        row: source_row,
                    },
                    cx,
                );
                app.refresh_active_data_table(tab_id, cx);
                CapabilityResult::ok("已提交删除键")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
