// 数据表能力：筛选、排序、分页与表结构面板；只读当前页状态，不读取数据行。

use crate::{
    DataFilterMode, DataFilterOperator, DataFilterRule, DataSortRule, TabKind, TableInfoTab,
};
use fluxdb_app::{AppCommand, CandidateEffect, PageId, PageKind};
use fluxdb_core::{DataPage, ObjectKind, ToolRisk};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole, SemanticState};
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct DataTableCapability;

pub(super) fn pagination_target(
    page: &DataPage,
    from_end: bool,
    forward: bool,
) -> Option<(u64, u64, bool)> {
    let limit = page.limit.max(1);
    let has_more = page.has_more || page.incomplete.is_some();
    let target = match (from_end, forward) {
        (true, true) => (page.offset > 0).then(|| page.offset.saturating_sub(limit)),
        (true, false) => has_more.then(|| page.next_offset()),
        (false, true) => has_more.then(|| page.next_offset()),
        (false, false) => (page.offset > 0).then(|| page.offset.saturating_sub(limit)),
    }?;
    Some((target, limit, from_end))
}

impl Capability for DataTableCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::DataEditor(data) = &surface.tab.kind else {
            return None;
        };
        if matches!(data.object.kind, ObjectKind::RedisDb | ObjectKind::RedisKey)
            || data.object.connection_id.0 == 0
        {
            return None;
        }
        Some(SurfaceScope {
            page: PageId::new(format!("data:{}", surface.tab.id.0)),
            kind: PageKind::DataTable,
            title: data.object.name.clone(),
            busy: data.loading || data.submitting,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        _scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::DataEditor(data) = &surface.tab.kind else {
            return;
        };
        let tab_id = surface.tab.id;
        let app = surface.app;
        let full_filter_text = app
            .data_filter_texts
            .get(&tab_id)
            .cloned()
            .unwrap_or_default();
        let full_filter_rules = app
            .data_filter_rules
            .get(&tab_id)
            .map(|rules| format!("{rules:?}"))
            .unwrap_or_default();
        let full_sort_rules = app
            .data_sort_rules
            .get(&tab_id)
            .map(|rules| format!("{rules:?}"))
            .unwrap_or_default();
        // 快照进入模型上下文：筛选/排序文本有界截断，避免用户粘贴内容无限放大。
        let filter_text: String = full_filter_text.chars().take(2048).collect();
        let loaded_rows = data.page.as_ref().map(|page| page.rows.len());
        let offset = data.page.as_ref().map(|page| page.offset);
        let columns: Vec<String> = data
            .page
            .as_ref()
            .map(|page| {
                page.columns
                    .iter()
                    .filter(|column| column.name.chars().count() <= 128)
                    .take(64)
                    .map(|column| column.name.clone())
                    .collect()
            })
            .unwrap_or_default();

        let has_filter = !full_filter_text.trim().is_empty() || !full_filter_rules.is_empty();
        let has_sort = !full_sort_rules.is_empty()
            || app
                .data_sort_texts
                .get(&tab_id)
                .is_some_and(|text| !text.trim().is_empty());
        let pending_changes = data
            .changes
            .as_ref()
            .is_some_and(|changes| !changes.is_empty());
        let is_local_file = data.local_file.is_some();
        let structure_open = !is_local_file && data.table_info.open;
        let can_filter = !columns.is_empty()
            && !data.loading
            && !data.submitting
            && !structure_open
            && !pending_changes;
        let can_navigate = !data.loading && !data.submitting && !structure_open && !pending_changes;

        out.state
            .insert("local_file".into(), serde_json::json!(is_local_file));
        out.state.insert(
            "object".into(),
            serde_json::json!({
                "connection_id": data.object.connection_id.0,
                "database": data.object.database,
                "schema": data.object.schema,
                "name": data.object.name,
                "kind": data.object.kind,
            }),
        );
        out.state
            .insert("filters".into(), serde_json::json!(filter_text));
        out.state.insert(
            "filter_count".into(),
            serde_json::json!(
                app.data_filter_rules
                    .get(&tab_id)
                    .map_or(0, |rules| rules.len())
            ),
        );
        out.state.insert(
            "sort".into(),
            serde_json::json!(
                app.data_sort_texts
                    .get(&tab_id)
                    .cloned()
                    .unwrap_or_default()
            ),
        );
        out.state
            .insert("loaded_rows".into(), serde_json::json!(loaded_rows));
        out.state.insert("offset".into(), serde_json::json!(offset));
        out.state.insert(
            "page_size".into(),
            serde_json::json!(data.page.as_ref().map(|page| page.limit)),
        );
        out.state.insert(
            "from_end".into(),
            serde_json::json!(data.pagination.from_end),
        );
        out.state.insert(
            "has_more".into(),
            serde_json::json!(
                data.page
                    .as_ref()
                    .map(|page| page.has_more || page.incomplete.is_some())
            ),
        );
        out.state
            .insert("loading".into(), serde_json::json!(data.loading));
        out.state
            .insert("submitting".into(), serde_json::json!(data.submitting));
        out.state.insert(
            "has_pending_changes".into(),
            serde_json::json!(pending_changes),
        );
        out.state.insert(
            "error".into(),
            serde_json::json!(
                data.error.as_ref().map(|error| error
                    .message
                    .chars()
                    .take(512)
                    .collect::<String>())
            ),
        );
        out.state
            .insert("columns".into(), serde_json::json!(columns));

        let mut filter_node = SemanticNode::new("filter-bar", SemanticRole::Section, "筛选栏");
        filter_node.state = SemanticState::enabled();
        if can_filter {
            let available = columns
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            filter_node.actions.push(ActionDescriptor {
                op: "set_filter".into(),
                title: format!("设置筛选（可用列: {available}）"),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["field", "op", "value"],
                    "properties": {
                        "field": {"type": "string", "enum": columns},
                        "op": {"type": "string", "enum": ["eq", "ne", "lt", "le", "gt", "ge", "contains", "starts_with", "ends_with"]},
                        "value": {"type": "string", "maxLength": 1024}
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
            filter_node.actions.push(ActionDescriptor {
                op: "set_sort".into(),
                title: format!("设置排序（可用列: {available}）"),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["field", "direction"],
                    "properties": {
                        "field": {"type": "string", "enum": columns},
                        "direction": {"type": "string", "enum": ["asc", "desc"]}
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
        }
        if has_sort {
            filter_node.actions.push(ActionDescriptor {
                op: "clear_sort".into(),
                title: "清空当前排序".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
        }
        if has_filter {
            filter_node.actions.push(ActionDescriptor {
                op: "clear_filters".into(),
                title: "清空当前筛选".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(filter_node);

        let mut table_node = SemanticNode::new("table", SemanticRole::Table, "数据表格");
        table_node.state.enabled = can_navigate;
        if can_navigate && let Some(page) = data.page.as_ref() {
            for (op, title, forward) in [
                ("prev_page", "上一页", false),
                ("next_page", "下一页", true),
            ] {
                if pagination_target(page, data.pagination.from_end, forward).is_some() {
                    table_node.actions.push(ActionDescriptor {
                        op: op.into(),
                        title: title.into(),
                        args: serde_json::json!({}),
                        args_schema: serde_json::Value::Null,
                        effect: CandidateEffect::Navigation,
                        risk: ToolRisk::Read,
                        object: None,
                        confirm: None,
                    });
                }
            }
        }
        out.nodes.push(table_node);

        if is_local_file {
            return;
        }
        out.state.insert(
            "structure_open".into(),
            serde_json::json!(data.table_info.open),
        );
        out.state.insert(
            "structure_tab".into(),
            serde_json::json!(format!("{:?}", data.table_info.active_tab)),
        );
        let mut structure_node =
            SemanticNode::new("structure", SemanticRole::Section, "表结构面板");
        structure_node.state.enabled = can_navigate;
        if can_navigate {
            for (tab, title) in [
                ("columns", "查看表字段"),
                ("indexes", "查看索引"),
                ("foreign_keys", "查看外键"),
                ("triggers", "查看触发器"),
                ("ddl", "查看建表语句"),
            ] {
                structure_node.actions.push(ActionDescriptor {
                    op: "show_table_info".into(),
                    title: title.into(),
                    args: serde_json::json!({"tab": tab}),
                    args_schema: serde_json::Value::Null,
                    effect: CandidateEffect::LocalUiMutation,
                    risk: ToolRisk::Read,
                    object: None,
                    confirm: None,
                });
            }
        }
        out.nodes.push(structure_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::DataTable
            && matches!(
                op,
                "clear_filters"
                    | "set_filter"
                    | "set_sort"
                    | "clear_sort"
                    | "show_table_info"
                    | "next_page"
                    | "prev_page"
            )
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let columns = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find_map(|tab| match &tab.kind {
                TabKind::DataEditor(data) if tab.id == tab_id => data.page.as_ref().map(|page| {
                    page.columns
                        .iter()
                        .map(|column| column.name.clone())
                        .collect::<Vec<_>>()
                }),
                _ => None,
            })
            .unwrap_or_default();
        match action.op.as_str() {
            "clear_filters" => {
                let ActionContext { app, cx, .. } = ctx;
                app.clear_data_filter_rules(tab_id, cx);
                app.perform_data_filter_and_sort(tab_id, cx);
                CapabilityResult::ok("已清空筛选")
            }
            "set_filter" => {
                let field = action.args["field"].as_str().unwrap_or_default();
                let op = action.args["op"].as_str().unwrap_or_default();
                let value = action.args["value"].as_str().unwrap_or_default();
                let operator = match op {
                    "eq" => Some(DataFilterOperator::Eq),
                    "ne" => Some(DataFilterOperator::Ne),
                    "lt" => Some(DataFilterOperator::Lt),
                    "le" => Some(DataFilterOperator::Le),
                    "gt" => Some(DataFilterOperator::Gt),
                    "ge" => Some(DataFilterOperator::Ge),
                    "contains" => Some(DataFilterOperator::Contains),
                    "starts_with" => Some(DataFilterOperator::StartsWith),
                    "ends_with" => Some(DataFilterOperator::EndsWith),
                    _ => None,
                };
                if !columns.iter().any(|column| column == field)
                    || value.len() > 1024
                    || operator.is_none()
                {
                    return CapabilityResult::rejected("筛选参数无效");
                }
                let rule = DataFilterRule {
                    enabled: true,
                    field: Some(field.to_string()),
                    operator: operator.unwrap_or(DataFilterOperator::Eq),
                    values: vec![value.to_string()],
                    advanced_expression: None,
                    typed_values: None,
                    connector: fluxdb_core::FilterCombinator::And,
                    group_depth: 0,
                    group_end: 0,
                };
                let ActionContext { app, cx, .. } = ctx;
                app.data_filter_rules.insert(tab_id, vec![rule.clone()]);
                app.data_filter_draft_rules.insert(tab_id, vec![rule]);
                app.data_filter_modes
                    .insert(tab_id, DataFilterMode::Builder);
                app.sync_data_filter_builder_to_text(tab_id);
                app.perform_data_filter_and_sort(tab_id, cx);
                CapabilityResult::ok("已设置筛选并开始刷新")
            }
            "set_sort" => {
                let field = action.args["field"].as_str().unwrap_or_default();
                let direction = action.args["direction"].as_str().unwrap_or_default();
                if !columns.iter().any(|column| column == field)
                    || !matches!(direction, "asc" | "desc")
                {
                    return CapabilityResult::rejected("排序参数无效");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.data_sort_draft_rules.insert(
                    tab_id,
                    vec![DataSortRule {
                        enabled: true,
                        field: field.to_string(),
                        ascending: direction == "asc",
                    }],
                );
                app.sync_data_filter_builder_to_text(tab_id);
                app.perform_data_filter_and_sort(tab_id, cx);
                CapabilityResult::ok("已设置排序并开始刷新")
            }
            "clear_sort" => {
                let ActionContext { app, cx, .. } = ctx;
                app.clear_data_sort_rules(tab_id, cx);
                app.perform_data_filter_and_sort(tab_id, cx);
                CapabilityResult::ok("已清空排序")
            }
            "show_table_info" => {
                if ctx.app.controller.state().tabs.iter().any(|tab| {
                    tab.id == tab_id
                        && matches!(&tab.kind,
                            TabKind::DataEditor(data) if data.local_file.is_some())
                }) {
                    return CapabilityResult::rejected("本地文件不支持表结构面板");
                }
                let tab = match action.args["tab"].as_str() {
                    Some("columns") => Some(TableInfoTab::Columns),
                    Some("indexes") => Some(TableInfoTab::Indexes),
                    Some("foreign_keys") => Some(TableInfoTab::ForeignKeys),
                    Some("triggers") => Some(TableInfoTab::Triggers),
                    Some("ddl") => Some(TableInfoTab::Ddl),
                    _ => None,
                };
                let Some(tab) = tab else {
                    return CapabilityResult::rejected("表结构页签无效");
                };
                ctx.dispatch(AppCommand::SelectTableInfoTab { tab_id, tab });
                CapabilityResult::ok("已切换表结构面板")
            }
            "next_page" | "prev_page" => {
                let forward = action.op == "next_page";
                let target =
                    ctx.app
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .find_map(|tab| match &tab.kind {
                            TabKind::DataEditor(data) if tab.id == tab_id => {
                                data.page.as_ref().and_then(|page| {
                                    pagination_target(page, data.pagination.from_end, forward)
                                })
                            }
                            _ => None,
                        });
                let Some((offset, limit, from_end)) = target else {
                    return CapabilityResult::rejected("当前页无法继续翻页");
                };
                let ActionContext { app, cx, .. } = ctx;
                app.request_data_editor_pagination(tab_id, offset, limit, from_end, cx);
                CapabilityResult::ok(if forward {
                    "已翻到下一页"
                } else {
                    "已翻到上一页"
                })
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxdb_core::{DataPage, Row};

    fn page(offset: u64, limit: u64, rows: usize, has_more: bool) -> DataPage {
        DataPage {
            columns: Vec::new(),
            rows: (0..rows).map(|_| Row { values: Vec::new() }).collect(),
            offset,
            limit,
            has_more,
            incomplete: None,
        }
    }

    #[test]
    fn pagination_targets_follow_footer_direction() {
        let middle = page(2, 2, 2, true);
        assert_eq!(
            pagination_target(&middle, false, false),
            Some((0, 2, false))
        );
        assert_eq!(pagination_target(&middle, false, true), Some((4, 2, false)));
        let last = page(4, 2, 2, false);
        assert_eq!(pagination_target(&last, false, true), None);
        let first = page(0, 2, 2, true);
        assert_eq!(pagination_target(&first, false, false), None);
        let from_end = page(2, 2, 2, true);
        assert_eq!(
            pagination_target(&from_end, true, false),
            Some((4, 2, true))
        );
        assert_eq!(pagination_target(&from_end, true, true), Some((0, 2, true)));
    }
}
