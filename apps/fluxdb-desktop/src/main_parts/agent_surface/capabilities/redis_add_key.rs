// Redis 新建键抽屉能力：投影抽屉开关/类型/键名与填写状态，动作复用既有抽屉控制器；
// 值内容只经审批后的写入动作提交，不进入页面投影。

use crate::{RedisAddKeyKind, RedisListDirection, tr};
use fluxdb_app::{CandidateEffect, PageId, PageKind};
use fluxdb_core::ToolRisk;
use gpui_component::IndexPath;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};
use super::redis_browser::redis_browser_editor;

pub struct RedisAddKeyCapability;

const MAX_KEY_CHARS: usize = 512;
const MAX_VALUE_CHARS: usize = 64 * 1024;
const MAX_TTL_CHARS: usize = 20;
const MAX_NAME_CHARS: usize = 512;
const MAX_MEMBERS: usize = 1000;
const MAX_PAIRS: usize = 200;
const MAX_STREAM_ID_CHARS: usize = 128;
const ADD_KEY_KINDS: [&str; 7] = ["string", "hash", "list", "set", "zset", "stream", "json"];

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

fn kind_code(kind: RedisAddKeyKind) -> &'static str {
    match kind {
        RedisAddKeyKind::String => "string",
        RedisAddKeyKind::Json => "json",
        RedisAddKeyKind::List => "list",
        RedisAddKeyKind::Set => "set",
        RedisAddKeyKind::Hash => "hash",
        RedisAddKeyKind::ZSet => "zset",
        RedisAddKeyKind::Stream => "stream",
    }
}

fn kind_from_code(code: &str) -> Option<RedisAddKeyKind> {
    match code {
        "string" => Some(RedisAddKeyKind::String),
        "json" => Some(RedisAddKeyKind::Json),
        "list" => Some(RedisAddKeyKind::List),
        "set" => Some(RedisAddKeyKind::Set),
        "hash" => Some(RedisAddKeyKind::Hash),
        "zset" => Some(RedisAddKeyKind::ZSet),
        "stream" => Some(RedisAddKeyKind::Stream),
        _ => None,
    }
}

/// 类型在 `REDIS_ADD_KEY_TYPES` 下拉中的下标（顺序：String/Hash/List/Set/ZSet/Stream/JSON）。
fn kind_select_index(kind: RedisAddKeyKind) -> usize {
    match kind {
        RedisAddKeyKind::String => 0,
        RedisAddKeyKind::Hash => 1,
        RedisAddKeyKind::List => 2,
        RedisAddKeyKind::Set => 3,
        RedisAddKeyKind::ZSet => 4,
        RedisAddKeyKind::Stream => 5,
        RedisAddKeyKind::Json => 6,
    }
}

fn has_non_empty_input(
    input: &gpui::Entity<gpui_component::input::InputState>,
    cx: &gpui::App,
) -> bool {
    !input.read(cx).value().trim().is_empty()
}

fn has_non_empty_json(app: &crate::NavicatMain, cx: &gpui::App) -> bool {
    app.redis_add_key_json_editor
        .input()
        .is_some_and(|input| !input.read(cx).value().trim().is_empty())
}

/// 抽屉内是否已有用户输入：用于避免 AI 新建动作覆盖手工草稿（只读检查，不取值上传）。
fn add_key_has_content(app: &crate::NavicatMain, cx: &gpui::App) -> bool {
    has_non_empty_input(&app.redis_add_key_name_input, cx)
        || has_non_empty_input(&app.redis_add_key_ttl_input, cx)
        || has_non_empty_input(&app.redis_add_key_string_input, cx)
        || has_non_empty_input(&app.redis_add_key_stream_id_input, cx)
        || has_non_empty_json(app, cx)
        || app.redis_add_key_hash_rows.iter().any(|row| {
            has_non_empty_input(&row.name, cx)
                || has_non_empty_input(&row.value, cx)
                || has_non_empty_input(&row.ttl, cx)
        })
        || app
            .redis_add_key_zset_rows
            .iter()
            .any(|row| has_non_empty_input(&row.name, cx) || has_non_empty_input(&row.value, cx))
        || app
            .redis_add_key_stream_rows
            .iter()
            .any(|row| has_non_empty_input(&row.name, cx) || has_non_empty_input(&row.value, cx))
        || app
            .redis_add_key_set_rows
            .iter()
            .any(|row| has_non_empty_input(&row.value, cx))
        || app
            .redis_add_key_list_rows
            .iter()
            .any(|row| has_non_empty_input(&row.value, cx))
}

struct AddKeyPair {
    name: String,
    value: String,
    ttl: String,
}

struct AddKeyPlan {
    key: String,
    kind: RedisAddKeyKind,
    ttl: String,
    value: String,
    members: Vec<String>,
    pairs: Vec<AddKeyPair>,
    list_direction: RedisListDirection,
    stream_entry_id: String,
}

fn parse_ttl(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(String::new());
    }
    if value.chars().count() > MAX_TTL_CHARS
        || !value.chars().all(|ch| ch.is_ascii_digit())
        || value
            .parse::<u64>()
            .ok()
            .filter(|seconds| *seconds > 0)
            .is_none()
    {
        return Err("TTL 必须是大于 0 的秒数".into());
    }
    Ok(value.to_string())
}

fn parse_pairs(args: &serde_json::Value, kind: RedisAddKeyKind) -> Result<Vec<AddKeyPair>, String> {
    let items = args["pairs"]
        .as_array()
        .ok_or_else(|| "缺少字段列表".to_string())?;
    if items.is_empty() || items.len() > MAX_PAIRS {
        return Err("字段列表数量无效".into());
    }
    let mut pairs = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            return Err("字段项格式无效".into());
        };
        let name = object
            .get("name")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .unwrap_or_default();
        if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
            return Err("字段名无效".into());
        }
        if name.chars().any(char::is_control) {
            return Err("字段名包含非法控制字符".into());
        }
        let value = object
            .get("value")
            .and_then(|value| value.as_str())
            .ok_or_else(|| "字段值无效".to_string())?;
        if value.chars().count() > MAX_VALUE_CHARS {
            return Err("字段值过长".into());
        }
        let ttl = match object.get("ttl") {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(serde_json::Value::String(ttl)) if kind == RedisAddKeyKind::Hash => {
                parse_ttl(ttl)?
            }
            Some(serde_json::Value::String(_)) => {
                return Err("仅 Hash 支持字段级 TTL".into());
            }
            Some(_) => return Err("字段 TTL 参数无效".into()),
        };
        if kind == RedisAddKeyKind::ZSet
            && value
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|score| score.is_finite())
                .is_none()
        {
            return Err("ZSet score 必须是数字".into());
        }
        pairs.push(AddKeyPair {
            name: name.to_string(),
            value: if kind == RedisAddKeyKind::ZSet {
                value.trim().to_string()
            } else {
                value.to_string()
            },
            ttl,
        });
    }
    Ok(pairs)
}

fn parse_add_key_args(args: &serde_json::Value) -> Result<AddKeyPlan, String> {
    let key = args["key"]
        .as_str()
        .map(str::trim)
        .ok_or_else(|| "键名参数无效".to_string())?;
    if key.is_empty() || key.chars().count() > MAX_KEY_CHARS {
        return Err("键名参数无效".into());
    }
    if key.chars().any(char::is_control) {
        return Err("键名包含非法控制字符".into());
    }
    let kind = args["kind"]
        .as_str()
        .and_then(kind_from_code)
        .ok_or_else(|| "键类型参数无效".to_string())?;
    let ttl = match args.get("ttl") {
        None | Some(serde_json::Value::Null) => String::new(),
        Some(serde_json::Value::String(ttl)) => parse_ttl(ttl)?,
        Some(_) => return Err("TTL 参数无效".into()),
    };
    let value_arg = match args.get("value") {
        None | Some(serde_json::Value::Null) => "",
        Some(serde_json::Value::String(value)) => value.as_str(),
        Some(_) => return Err("值参数无效".into()),
    };
    if value_arg.chars().count() > MAX_VALUE_CHARS {
        return Err("值内容过长".into());
    }
    let mut plan = AddKeyPlan {
        key: key.to_string(),
        kind,
        ttl,
        value: String::new(),
        members: Vec::new(),
        pairs: Vec::new(),
        list_direction: RedisListDirection::Tail,
        stream_entry_id: String::new(),
    };
    match kind {
        RedisAddKeyKind::String => {
            plan.value = value_arg.to_string();
        }
        RedisAddKeyKind::Json => {
            let value = value_arg.trim();
            if value.is_empty() || serde_json::from_str::<serde_json::Value>(value).is_err() {
                return Err("JSON 值无效".into());
            }
            plan.value = value.to_string();
        }
        RedisAddKeyKind::Hash | RedisAddKeyKind::ZSet | RedisAddKeyKind::Stream => {
            plan.pairs = parse_pairs(args, kind)?;
            if kind == RedisAddKeyKind::Stream {
                let entry_id = match args.get("stream_entry_id") {
                    None | Some(serde_json::Value::Null) => "",
                    Some(serde_json::Value::String(entry_id)) => entry_id.trim(),
                    Some(_) => return Err("Stream entry id 参数无效".into()),
                };
                if entry_id.chars().count() > MAX_STREAM_ID_CHARS {
                    return Err("Stream entry id 过长".into());
                }
                if !entry_id.is_empty()
                    && entry_id != "*"
                    && !crate::is_valid_stream_entry_id(entry_id)
                {
                    return Err("Stream entry id 无效".into());
                }
                plan.stream_entry_id = entry_id.to_string();
            }
        }
        RedisAddKeyKind::List | RedisAddKeyKind::Set => {
            let items = args["members"]
                .as_array()
                .ok_or_else(|| "缺少成员列表".to_string())?;
            if items.is_empty() || items.len() > MAX_MEMBERS {
                return Err("成员列表数量无效".into());
            }
            let mut members = Vec::with_capacity(items.len());
            for item in items {
                let member = item
                    .as_str()
                    .map(str::trim)
                    .ok_or_else(|| "成员参数无效".to_string())?;
                if member.is_empty() || member.chars().count() > MAX_VALUE_CHARS {
                    return Err("成员参数无效".into());
                }
                // 列表/集合由换行拼接回抽屉行；成员内出现换行会拆成多个元素。
                if member.contains(['\n', '\r']) {
                    return Err("成员不能包含换行符".into());
                }
                members.push(member.to_string());
            }
            if kind == RedisAddKeyKind::List {
                plan.list_direction = match args.get("list_direction") {
                    None | Some(serde_json::Value::Null) => RedisListDirection::Tail,
                    Some(serde_json::Value::String(direction)) if direction == "head" => {
                        RedisListDirection::Head
                    }
                    Some(serde_json::Value::String(direction)) if direction == "tail" => {
                        RedisListDirection::Tail
                    }
                    Some(_) => return Err("List 插入方向参数无效".into()),
                };
            }
            plan.members = members;
        }
    }
    Ok(plan)
}

fn action_descriptor(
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

fn fill_add_key_form(
    app: &mut crate::NavicatMain,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<'_, crate::NavicatMain>,
    plan: &AddKeyPlan,
) {
    app.redis_add_key_type_select.update(cx, |select, cx| {
        select.set_selected_index(
            Some(IndexPath::new(kind_select_index(plan.kind))),
            window,
            cx,
        );
    });
    app.reset_redis_add_key_active_form(window, cx);
    for (input, value) in [
        (&app.redis_add_key_name_input, plan.key.as_str()),
        (&app.redis_add_key_ttl_input, plan.ttl.as_str()),
    ] {
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    }
    match plan.kind {
        RedisAddKeyKind::String => {
            app.redis_add_key_string_input.update(cx, |input, cx| {
                input.set_value(plan.value.as_str(), window, cx);
            });
        }
        RedisAddKeyKind::Json => {
            app.redis_add_key_json_editor
                .set_edit_text(plan.value.clone(), window, cx);
        }
        RedisAddKeyKind::Hash => {
            let mut rows = Vec::with_capacity(plan.pairs.len());
            for pair in &plan.pairs {
                let row = crate::new_add_key_hash_row(window, cx);
                row.name.update(cx, |input, cx| {
                    input.set_value(pair.name.as_str(), window, cx)
                });
                row.value.update(cx, |input, cx| {
                    input.set_value(pair.value.as_str(), window, cx)
                });
                if !pair.ttl.is_empty() {
                    row.ttl.update(cx, |input, cx| {
                        input.set_value(pair.ttl.as_str(), window, cx)
                    });
                }
                rows.push(row);
            }
            app.redis_add_key_hash_rows = rows;
        }
        RedisAddKeyKind::ZSet => {
            let mut rows = Vec::with_capacity(plan.pairs.len());
            for pair in &plan.pairs {
                let row = crate::new_add_key_pair_row(
                    tr("app.redis.form.member"),
                    tr("app.redis.form.score"),
                    window,
                    cx,
                );
                row.name.update(cx, |input, cx| {
                    input.set_value(pair.name.as_str(), window, cx)
                });
                row.value.update(cx, |input, cx| {
                    input.set_value(pair.value.as_str(), window, cx)
                });
                rows.push(row);
            }
            app.redis_add_key_zset_rows = rows;
        }
        RedisAddKeyKind::Stream => {
            app.redis_add_key_stream_id_input.update(cx, |input, cx| {
                input.set_value(plan.stream_entry_id.as_str(), window, cx);
            });
            let mut rows = Vec::with_capacity(plan.pairs.len());
            for pair in &plan.pairs {
                let row = crate::new_add_key_pair_row(
                    tr("app.redis.form.field"),
                    tr("app.redis.form.value"),
                    window,
                    cx,
                );
                row.name.update(cx, |input, cx| {
                    input.set_value(pair.name.as_str(), window, cx)
                });
                row.value.update(cx, |input, cx| {
                    input.set_value(pair.value.as_str(), window, cx)
                });
                rows.push(row);
            }
            app.redis_add_key_stream_rows = rows;
        }
        RedisAddKeyKind::Set => {
            let mut rows = Vec::with_capacity(plan.members.len());
            for member in &plan.members {
                let row = crate::new_add_key_single_row(tr("app.redis.form.member"), window, cx);
                row.value
                    .update(cx, |input, cx| input.set_value(member.as_str(), window, cx));
                rows.push(row);
            }
            app.redis_add_key_set_rows = rows;
        }
        RedisAddKeyKind::List => {
            app.redis_add_key_list_direction = plan.list_direction;
            let mut rows = Vec::with_capacity(plan.members.len());
            for member in &plan.members {
                let row = crate::new_add_key_single_row(tr("app.redis.form.element"), window, cx);
                row.value
                    .update(cx, |input, cx| input.set_value(member.as_str(), window, cx));
                rows.push(row);
            }
            app.redis_add_key_list_rows = rows;
        }
    }
}

impl Capability for RedisAddKeyCapability {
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
        _scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let Some(data) = redis_browser_editor(surface.tab) else {
            return;
        };
        let tab_id = surface.tab.id;
        let app = surface.app;
        let read_only = connection_read_only(app, data.object.connection_id);
        let open = app
            .redis_add_key_drawer
            .as_ref()
            .is_some_and(|drawer| drawer.tab_id == tab_id);
        let applying = app.redis_add_key_applying;
        let kind = kind_code(app.redis_add_key_kind(surface.cx));
        let name = open
            .then(|| truncate_chars(&app.redis_add_key_name_input.read(surface.cx).value(), 256));
        let ttl = open.then(|| {
            truncate_chars(
                &app.redis_add_key_ttl_input.read(surface.cx).value(),
                MAX_TTL_CHARS,
            )
        });
        let has_content = open && add_key_has_content(app, surface.cx);

        out.state
            .insert("add_key_open".into(), serde_json::json!(open));
        out.state
            .insert("add_key_applying".into(), serde_json::json!(applying));
        out.state
            .insert("add_key_kind".into(), serde_json::json!(kind));
        out.state
            .insert("add_key_name".into(), serde_json::json!(name));
        out.state
            .insert("add_key_ttl".into(), serde_json::json!(ttl));
        out.state
            .insert("add_key_has_content".into(), serde_json::json!(has_content));
        out.state
            .insert("add_key_kinds".into(), serde_json::json!(ADD_KEY_KINDS));
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));

        let mut node = SemanticNode::new("redis-add-key", SemanticRole::Section, "新建键");
        node.state.enabled = !applying && !read_only;
        if !applying && !read_only && (!open || !has_content) {
            node.actions.push(action_descriptor(
                "create_redis_key",
                "新建 Redis 键（写入当前 Redis 连接）",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["key", "kind"],
                    "properties": {
                        "key": {"type": "string", "minLength": 1, "maxLength": MAX_KEY_CHARS},
                        "kind": {"type": "string", "enum": ADD_KEY_KINDS},
                        "ttl": {"type": "string", "maxLength": MAX_TTL_CHARS},
                        "value": {"type": "string", "maxLength": MAX_VALUE_CHARS},
                        "members": {
                            "type": "array",
                            "maxItems": MAX_MEMBERS,
                            "items": {"type": "string", "maxLength": MAX_VALUE_CHARS}
                        },
                        "pairs": {
                            "type": "array",
                            "maxItems": MAX_PAIRS,
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["name", "value"],
                                "properties": {
                                    "name": {"type": "string", "minLength": 1, "maxLength": MAX_NAME_CHARS},
                                    "value": {"type": "string", "maxLength": MAX_VALUE_CHARS},
                                    "ttl": {"type": "string", "maxLength": MAX_TTL_CHARS}
                                }
                            }
                        },
                        "list_direction": {"type": "string", "enum": ["head", "tail"]},
                        "stream_entry_id": {"type": "string", "maxLength": MAX_STREAM_ID_CHARS}
                    }
                }),
                CandidateEffect::ExternalSideEffect,
                ToolRisk::Write,
                Some("确认新建 Redis 键".into()),
            ));
        }
        out.nodes.push(node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Redis && op == "create_redis_key"
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        match action.op.as_str() {
            "create_redis_key" => {
                let connection_id = ctx
                    .app
                    .controller
                    .state()
                    .tabs
                    .iter()
                    .find(|tab| tab.id == tab_id)
                    .and_then(redis_browser_editor)
                    .map(|data| data.object.connection_id);
                if connection_id
                    .is_some_and(|connection_id| connection_read_only(ctx.app, connection_id))
                {
                    return CapabilityResult::rejected("只读连接不允许新建 Redis 键");
                }
                let plan = match parse_add_key_args(&action.args) {
                    Ok(plan) => plan,
                    Err(error) => return CapabilityResult::rejected(error),
                };
                if ctx.app.redis_add_key_applying {
                    return CapabilityResult::rejected("正在新建 Redis 键");
                }
                if ctx
                    .app
                    ._data_load_tasks
                    .contains_key(&crate::redis_add_key_mutation_task_id(tab_id))
                {
                    return CapabilityResult::rejected("正在新建 Redis 键");
                }
                if let Some(drawer) = &ctx.app.redis_add_key_drawer {
                    if drawer.tab_id != tab_id {
                        return CapabilityResult::rejected("其他标签页正在编辑新建键表单");
                    }
                    if add_key_has_content(ctx.app, ctx.cx) {
                        return CapabilityResult::rejected("新建键表单已有内容");
                    }
                } else {
                    let ActionContext {
                        app, window, cx, ..
                    } = ctx;
                    app.open_redis_add_key_drawer(tab_id, window, cx);
                }
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                fill_add_key_form(app, window, cx, &plan);
                app.apply_redis_add_key(tab_id, window, cx);
                if app.redis_add_key_applying {
                    CapabilityResult::ok("已提交新建 Redis 键")
                } else {
                    CapabilityResult::rejected("新建 Redis 键参数校验未通过")
                }
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
