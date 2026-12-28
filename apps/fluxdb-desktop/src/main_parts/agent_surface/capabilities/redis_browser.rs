// Redis 键浏览能力：投影列表筛选/模式/已扫描状态，动作复用既有列表刷新入口，不读取键值。

use crate::TabKind;
use fluxdb_app::{CandidateEffect, PageId, PageKind};
use fluxdb_core::{ObjectKind, ToolRisk};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct RedisBrowserCapability;

const MAX_SEARCH_CHARS: usize = 512;
const MAX_VISIBLE_COLUMNS: usize = 32;
const MAX_KEY_CHARS: usize = 512;
const REDIS_TYPE_FILTER_ALL: &str = "all";

pub(super) fn redis_browser_editor(tab: &crate::TabState) -> Option<&fluxdb_app::DataEditorState> {
    match &tab.kind {
        TabKind::DataEditor(data)
            if matches!(data.object.kind, ObjectKind::RedisDb | ObjectKind::RedisKey)
                && data.object.connection_id.0 != 0 =>
        {
            Some(data)
        }
        _ => None,
    }
}

impl Capability for RedisBrowserCapability {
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
        let mode = app.redis_key_list_mode(tab_id);
        let search_query = app.redis_search_query(tab_id);
        let search_draft = app.redis_search_draft(tab_id);
        let raw_type_filter = app.redis_type_filter(tab_id);
        let type_filter = if raw_type_filter == REDIS_TYPE_FILTER_ALL {
            "all"
        } else {
            raw_type_filter
        };
        let base_rows = data.page.as_ref().map(|page| page.rows.len());
        let visible_rows = data
            .page
            .as_ref()
            .map(|page| app.data_page_for_display(tab_id, page).rows.len());
        let columns = data
            .page
            .as_ref()
            .map(|page| {
                page.columns
                    .iter()
                    .filter(|column| column.name.chars().count() <= 64)
                    .take(MAX_VISIBLE_COLUMNS)
                    .map(|column| column.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let has_more = data
            .page
            .as_ref()
            .is_some_and(|page| page.has_more || page.incomplete.is_some());
        let selected_leaf = app
            .redis_key_list_selected_leaf(tab_id)
            .map(|key| truncate_chars(&key, 256));
        let object_kind = if data.object.kind == ObjectKind::RedisKey {
            "redis_key"
        } else {
            "redis_db"
        };

        out.state.insert(
            "connection_id".into(),
            serde_json::json!(data.object.connection_id.0),
        );
        out.state.insert(
            "database".into(),
            serde_json::json!(data.object.database.clone().unwrap_or_else(|| "0".into())),
        );
        out.state
            .insert("object_kind".into(), serde_json::json!(object_kind));
        out.state.insert(
            "key".into(),
            serde_json::json!(
                (data.object.kind == ObjectKind::RedisKey)
                    .then(|| truncate_chars(&data.object.name, 256))
            ),
        );
        out.state.insert(
            "mode".into(),
            serde_json::json!(if mode.is_folder() { "folder" } else { "flat" }),
        );
        out.state
            .insert("search_query".into(), serde_json::json!(search_query));
        out.state.insert(
            "search_draft".into(),
            serde_json::json!(truncate_chars(search_draft, MAX_SEARCH_CHARS)),
        );
        out.state
            .insert("type_filter".into(), serde_json::json!(type_filter));
        out.state.insert(
            "loaded".into(),
            serde_json::json!(app.redis_key_list_loaded(tab_id)),
        );
        out.state
            .insert("base_rows".into(), serde_json::json!(base_rows));
        out.state
            .insert("visible_rows".into(), serde_json::json!(visible_rows));
        out.state
            .insert("has_more".into(), serde_json::json!(has_more));
        out.state
            .insert("loading".into(), serde_json::json!(scope.busy));
        out.state
            .insert("selected_leaf".into(), serde_json::json!(selected_leaf));
        out.state
            .insert("columns".into(), serde_json::json!(columns));
        out.state.insert(
            "error".into(),
            serde_json::json!(
                data.error
                    .as_ref()
                    .map(|error| { truncate_chars(&error.message, 512) })
            ),
        );

        let mut filter_node = SemanticNode::new(
            "redis-browser-filter",
            SemanticRole::Section,
            "键搜索与筛选",
        );
        filter_node.state.enabled = !scope.busy;
        out.nodes.push(filter_node);

        let mut list_node =
            SemanticNode::new("redis-browser-list", SemanticRole::Section, "键列表");
        list_node.state.enabled = !scope.busy;
        if !scope.busy {
            if has_more {
                list_node.actions.push(ActionDescriptor {
                    op: "load_more_redis_keys".into(),
                    title: "继续扫描更多键".into(),
                    args: serde_json::json!({}),
                    args_schema: serde_json::Value::Null,
                    effect: CandidateEffect::LocalUiMutation,
                    risk: ToolRisk::Read,
                    object: None,
                    confirm: None,
                });
            }
        }
        out.nodes.push(list_node);

        let mut keys_node =
            SemanticNode::new("redis-browser-keys", SemanticRole::Section, "可见键");
        keys_node.state.enabled = !scope.busy && visible_rows.unwrap_or(0) > 0;
        if !scope.busy && visible_rows.unwrap_or(0) > 0 {
            keys_node.actions.push(ActionDescriptor {
                op: "select_redis_key".into(),
                title: "选中当前可见的键并打开详情".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["key"],
                    "properties": {
                        "key": {"type": "string", "maxLength": MAX_KEY_CHARS}
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(keys_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Redis && matches!(op, "load_more_redis_keys" | "select_redis_key")
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        match action.op.as_str() {
            "load_more_redis_keys" => {
                let has_more = ctx
                    .app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find_map(|tab| match redis_browser_editor(tab) {
                        Some(data) if tab.id == tab_id => data
                            .page
                            .as_ref()
                            .map(|page| page.has_more || page.incomplete.is_some()),
                        _ => None,
                    })
                    .unwrap_or(false);
                if !has_more {
                    return CapabilityResult::rejected("没有更多键可加载");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.redis_key_list_load_more(tab_id, cx);
                CapabilityResult::ok("已继续扫描键列表")
            }
            "select_redis_key" => {
                let Some(key) = action.args["key"].as_str() else {
                    return CapabilityResult::rejected("键名参数无效");
                };
                if key.is_empty() || key.chars().count() > MAX_KEY_CHARS {
                    return CapabilityResult::rejected("键名参数无效");
                }
                let visible = ctx
                    .app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find_map(|tab| match redis_browser_editor(tab) {
                        Some(data) if tab.id == tab_id => data.page.clone(),
                        _ => None,
                    })
                    .is_some_and(|page| {
                        let display = ctx.app.data_page_for_display(tab_id, &page);
                        let Some(key_index) = display
                            .columns
                            .iter()
                            .position(|column| column.name == "键")
                        else {
                            return false;
                        };
                        display.rows.iter().any(|row| {
                            row.values
                                .get(key_index)
                                .is_some_and(|value| value.display_label() == key)
                        })
                    });
                if !visible {
                    return CapabilityResult::rejected("当前可见列表中找不到该键");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.set_redis_key_pending_selection(tab_id, key.to_string());
                app.apply_redis_key_pending_selection(tab_id, cx);
                CapabilityResult::ok("已选中键")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
