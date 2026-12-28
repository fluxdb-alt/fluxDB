// 建表 / 设计表能力：有界投影表结构草稿，编辑动作走既有命令，保存 DDL 需审批。

use crate::TabKind;
use fluxdb_app::{
    AppCommand, AppEvent, CandidateEffect, CreateTableColumn, CreateTableColumnField,
    CreateTableColumnFlag, CreateTableMode, CreateTableOptionField, CreateTableState,
    CreateTableTab, PageId, PageKind,
};
use fluxdb_core::ToolRisk;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct CreateTableCapability;

const MAX_VISIBLE_COLUMNS: usize = 80;
const MAX_VISIBLE_INDEXES: usize = 40;
const MAX_VISIBLE_FOREIGN_KEYS: usize = 40;
const MAX_VISIBLE_CHECKS: usize = 40;
const MAX_VISIBLE_TRIGGERS: usize = 40;
const MAX_LARGE_FIELD_CHARS: usize = 2048;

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

fn local_action(
    op: &str,
    title: impl Into<String>,
    args_schema: serde_json::Value,
) -> ActionDescriptor {
    ActionDescriptor {
        op: op.into(),
        title: title.into(),
        args: serde_json::json!({}),
        args_schema,
        effect: CandidateEffect::LocalUiMutation,
        risk: ToolRisk::Read,
        object: None,
        confirm: None,
    }
}

fn tab_code(tab: CreateTableTab) -> &'static str {
    match tab {
        CreateTableTab::Fields => "fields",
        CreateTableTab::Indexes => "indexes",
        CreateTableTab::ForeignKeys => "foreign_keys",
        CreateTableTab::Checks => "checks",
        CreateTableTab::Triggers => "triggers",
        CreateTableTab::Options => "options",
        CreateTableTab::Partitions => "partitions",
        CreateTableTab::SqlPreview => "sql_preview",
        CreateTableTab::Ddl => "ddl",
    }
}

fn option_field_from_code(code: &str) -> Option<CreateTableOptionField> {
    match code {
        "engine" => Some(CreateTableOptionField::Engine),
        "tablespace" => Some(CreateTableOptionField::Tablespace),
        "charset" => Some(CreateTableOptionField::Charset),
        "collation" => Some(CreateTableOptionField::Collation),
        "row_format" => Some(CreateTableOptionField::RowFormat),
        "avg_row_length" => Some(CreateTableOptionField::AvgRowLength),
        "max_rows" => Some(CreateTableOptionField::MaxRows),
        "min_rows" => Some(CreateTableOptionField::MinRows),
        "key_block_size" => Some(CreateTableOptionField::KeyBlockSize),
        "order_by" => Some(CreateTableOptionField::OrderBy),
        "partition_by" => Some(CreateTableOptionField::PartitionBy),
        "ttl" => Some(CreateTableOptionField::Ttl),
        "settings" => Some(CreateTableOptionField::Settings),
        _ => None,
    }
}

fn column_field_from_code(code: &str) -> Option<CreateTableColumnField> {
    match code {
        "name" => Some(CreateTableColumnField::Name),
        "data_type" => Some(CreateTableColumnField::DataType),
        "custom_type" => Some(CreateTableColumnField::CustomType),
        "length" => Some(CreateTableColumnField::Length),
        "length_unit" => Some(CreateTableColumnField::LengthUnit),
        "scale" => Some(CreateTableColumnField::Scale),
        "default_value" => Some(CreateTableColumnField::DefaultValue),
        "comment" => Some(CreateTableColumnField::Comment),
        "charset" => Some(CreateTableColumnField::Charset),
        "collation" => Some(CreateTableColumnField::Collation),
        "key_length" => Some(CreateTableColumnField::KeyLength),
        _ => None,
    }
}

fn column_flag_from_code(code: &str) -> Option<CreateTableColumnFlag> {
    match code {
        "nullable" => Some(CreateTableColumnFlag::Nullable),
        "primary_key" => Some(CreateTableColumnFlag::PrimaryKey),
        "auto_increment" => Some(CreateTableColumnFlag::AutoIncrement),
        "auto_update_time" => Some(CreateTableColumnFlag::AutoUpdateTime),
        "unsigned" => Some(CreateTableColumnFlag::Unsigned),
        "zerofill" => Some(CreateTableColumnFlag::Zerofill),
        "binary" => Some(CreateTableColumnFlag::Binary),
        _ => None,
    }
}

fn arg_u64(args: &serde_json::Value, key: &str) -> Option<u64> {
    args.get(key)?.as_u64()
}

fn string_arg<'a>(args: &'a serde_json::Value, key: &str, max_chars: usize) -> Option<&'a str> {
    let value = args.get(key)?.as_str()?;
    (value.chars().count() <= max_chars).then_some(value)
}

fn find_column(create: &CreateTableState, column_id: u64) -> Option<&CreateTableColumn> {
    create.columns.iter().find(|column| column.id == column_id)
}

impl Capability for CreateTableCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::CreateTable(create) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("create-table:{}", surface.tab.id.0)),
            kind: PageKind::Other,
            title: surface.tab.title.clone(),
            busy: create.applying || create.details_loading,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        _scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::CreateTable(create) = &surface.tab.kind else {
            return;
        };
        let tab_id = surface.tab.id;
        let read_only = connection_read_only(surface.app, create.connection_id);
        let busy = create.applying || create.details_loading;
        let validation_error = create.validation_error();
        let mode = match &create.mode {
            CreateTableMode::Create => serde_json::json!({
                "kind": "create",
                "object": null,
            }),
            CreateTableMode::Design { object, .. } => serde_json::json!({
                "kind": "design",
                "object": {
                    "database": object.database,
                    "schema": object.schema,
                    "name": truncate_chars(&object.name, 200),
                },
            }),
        };
        let columns = create
            .columns
            .iter()
            .take(MAX_VISIBLE_COLUMNS)
            .map(|column| {
                serde_json::json!({
                    "id": column.id,
                    "name": truncate_chars(&column.name, 200),
                    "data_type": truncate_chars(&column.data_type, 120),
                    "length": truncate_chars(&column.length, 80),
                    "scale": truncate_chars(&column.scale, 80),
                    "nullable": column.nullable,
                    "primary_key": column.primary_key,
                    "auto_increment": column.auto_increment,
                    "default_value": truncate_chars(&column.default_value, 200),
                    "comment": truncate_chars(&column.comment, 200),
                })
            })
            .collect::<Vec<_>>();
        let indexes = create
            .indexes
            .iter()
            .take(MAX_VISIBLE_INDEXES)
            .map(|index| {
                serde_json::json!({
                    "id": index.id,
                    "name": truncate_chars(&index.name, 200),
                    "index_type": truncate_chars(&index.index_type, 80),
                    "index_method": truncate_chars(&index.index_method, 80),
                    "columns": index.columns.iter().take(16)
                        .map(|column| truncate_chars(&column.name, 120))
                        .collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>();
        let foreign_keys = create
            .foreign_keys
            .iter()
            .take(MAX_VISIBLE_FOREIGN_KEYS)
            .map(|foreign_key| {
                serde_json::json!({
                    "id": foreign_key.id,
                    "name": truncate_chars(&foreign_key.name, 200),
                    "referenced_database": truncate_chars(&foreign_key.referenced_database, 200),
                    "referenced_table": truncate_chars(&foreign_key.referenced_table, 200),
                    "columns": foreign_key.columns.iter().take(16)
                        .map(|column| truncate_chars(column, 120))
                        .collect::<Vec<_>>(),
                    "referenced_columns": foreign_key.referenced_columns.iter().take(16)
                        .map(|column| truncate_chars(column, 120))
                        .collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>();
        let checks = create
            .checks
            .iter()
            .take(MAX_VISIBLE_CHECKS)
            .map(|check| {
                serde_json::json!({
                    "id": check.id,
                    "name": truncate_chars(&check.name, 200),
                    "expression": truncate_chars(&check.expression, 300),
                })
            })
            .collect::<Vec<_>>();
        let triggers = create
            .triggers
            .iter()
            .take(MAX_VISIBLE_TRIGGERS)
            .map(|trigger| {
                serde_json::json!({
                    "id": trigger.id,
                    "name": truncate_chars(&trigger.name, 200),
                    "timing": truncate_chars(&trigger.timing, 80),
                    "event": truncate_chars(&trigger.event, 80),
                })
            })
            .collect::<Vec<_>>();

        out.state.insert(
            "connection_id".into(),
            serde_json::json!(create.connection_id.0),
        );
        out.state
            .insert("database".into(), serde_json::json!(create.database));
        out.state
            .insert("schema".into(), serde_json::json!(create.schema));
        out.state.insert(
            "database_kind".into(),
            serde_json::json!(format!("{:?}", create.database_kind)),
        );
        out.state.insert("mode".into(), mode);
        out.state.insert(
            "table_name".into(),
            serde_json::json!(truncate_chars(&create.table_name, 200)),
        );
        out.state.insert(
            "comment".into(),
            serde_json::json!(truncate_chars(&create.comment, 300)),
        );
        out.state.insert(
            "active_tab".into(),
            serde_json::json!(tab_code(create.active_tab)),
        );
        out.state
            .insert("applying".into(), serde_json::json!(create.applying));
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));
        out.state.insert(
            "details_loading".into(),
            serde_json::json!(create.details_loading),
        );
        out.state.insert(
            "valid".into(),
            serde_json::json!(validation_error.is_none()),
        );
        out.state.insert(
            "validation_error".into(),
            serde_json::json!(validation_error.map(|message| truncate_chars(message, 300))),
        );
        out.state.insert(
            "error".into(),
            serde_json::json!(
                create
                    .apply_error
                    .as_ref()
                    .map(|error| truncate_chars(&error.message, 512))
            ),
        );
        out.state.insert(
            "selected_column_id".into(),
            serde_json::json!(create.selected_column_id),
        );
        out.state.insert(
            "options".into(),
            serde_json::json!({
                "engine": truncate_chars(&create.engine, 80),
                "tablespace": truncate_chars(&create.tablespace, 80),
                "charset": truncate_chars(&create.charset, 80),
                "collation": truncate_chars(&create.collation, 80),
                "row_format": truncate_chars(&create.row_format, 80),
                "order_by": truncate_chars(&create.order_by, 200),
                "partition_enabled": create.partition_enabled,
                "partition_method": truncate_chars(&create.partition_method, 80),
                "partition_expression": truncate_chars(&create.partition_expression, 200),
                "ttl": truncate_chars(&create.ttl, 200),
            }),
        );
        out.state.insert(
            "column_count".into(),
            serde_json::json!(create.columns.len()),
        );
        out.state.insert(
            "index_count".into(),
            serde_json::json!(create.indexes.len()),
        );
        out.state.insert(
            "foreign_key_count".into(),
            serde_json::json!(create.foreign_keys.len()),
        );
        out.state
            .insert("check_count".into(), serde_json::json!(create.checks.len()));
        out.state.insert(
            "trigger_count".into(),
            serde_json::json!(create.triggers.len()),
        );
        out.state
            .insert("columns".into(), serde_json::json!(columns));
        out.state
            .insert("indexes".into(), serde_json::json!(indexes));
        out.state
            .insert("foreign_keys".into(), serde_json::json!(foreign_keys));
        out.state.insert("checks".into(), serde_json::json!(checks));
        out.state
            .insert("triggers".into(), serde_json::json!(triggers));

        let mut fields =
            SemanticNode::new("create-table-fields", SemanticRole::Section, "建表字段");
        fields.state.enabled = !busy;
        out.nodes.push(fields);

        let mut column_node = SemanticNode::new(
            "create-table-columns",
            SemanticRole::Section,
            "建表字段列表",
        );
        column_node.state.enabled = !busy;
        if !busy && !create.columns.is_empty() {
            let column_args = serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["column_id"],
                "properties": {
                    "column_id": { "type": "integer", "minimum": 1 }
                }
            });
            column_node.actions.push(local_action(
                "select_create_table_column",
                "选中字段",
                column_args.clone(),
            ));
            column_node.actions.push(local_action(
                "set_create_table_column_field",
                "修改字段属性",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["column_id", "field", "value"],
                    "properties": {
                        "column_id": { "type": "integer", "minimum": 1 },
                        "field": {
                            "type": "string",
                            "enum": [
                                "name", "data_type", "custom_type", "length", "length_unit",
                                "scale", "default_value", "comment", "charset", "collation",
                                "key_length"
                            ]
                        },
                        "value": { "type": "string", "maxLength": MAX_LARGE_FIELD_CHARS }
                    }
                }),
            ));
            column_node.actions.push(local_action(
                "toggle_create_table_column_flag",
                "切换字段标志",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["column_id", "flag"],
                    "properties": {
                        "column_id": { "type": "integer", "minimum": 1 },
                        "flag": {
                            "type": "string",
                            "enum": [
                                "nullable", "primary_key", "auto_increment",
                                "auto_update_time", "unsigned", "zerofill", "binary"
                            ]
                        }
                    }
                }),
            ));
            column_node.actions.push(local_action(
                "remove_create_table_column",
                "删除字段",
                column_args,
            ));
        }
        out.nodes.push(column_node);

        let mut options =
            SemanticNode::new("create-table-options", SemanticRole::Section, "建表选项");
        options.state.enabled = !busy;
        if !busy {
            options.actions.push(local_action(
                "set_create_table_option_field",
                "设置建表选项",
                serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["field", "value"],
                    "properties": {
                        "field": {
                            "type": "string",
                            "enum": [
                                "engine", "tablespace", "charset", "collation", "row_format",
                                "avg_row_length", "max_rows", "min_rows", "key_block_size",
                                "order_by", "partition_by", "ttl", "settings"
                            ]
                        },
                        "value": { "type": "string", "maxLength": MAX_LARGE_FIELD_CHARS }
                    }
                }),
            ));
        }
        out.nodes.push(options);

        let mut save_node = SemanticNode::new("create-table-save", SemanticRole::Button, "保存表");
        let can_save = !busy
            && validation_error.is_none()
            && !surface.app._create_table_apply_tasks.contains_key(&tab_id)
            && !read_only;
        save_node.state.enabled = can_save;
        if can_save {
            save_node.actions.push(ActionDescriptor {
                op: "save_create_table".into(),
                title: if create.is_design() {
                    "保存表设计变更".into()
                } else {
                    "创建表".into()
                },
                args: serde_json::json!({}),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::ExternalSideEffect,
                risk: ToolRisk::Write,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(save_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Other
            && matches!(
                op,
                "select_create_table_column"
                    | "remove_create_table_column"
                    | "set_create_table_column_field"
                    | "toggle_create_table_column_flag"
                    | "set_create_table_option_field"
                    | "save_create_table"
            )
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some(create) = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::CreateTable(create) => Some(create.clone()),
                _ => None,
            })
        else {
            return CapabilityResult::rejected("建表标签页不在当前页");
        };
        let read_only = connection_read_only(ctx.app, create.connection_id);
        if action.op != "save_create_table" && (create.applying || create.details_loading) {
            return CapabilityResult::rejected("建表标签页正在保存或加载详情");
        }
        match action.op.as_str() {
            "select_create_table_column" => {
                let Some(column_id) = arg_u64(&action.args, "column_id") else {
                    return CapabilityResult::rejected("字段标识无效");
                };
                if find_column(&create, column_id).is_none() {
                    return CapabilityResult::rejected("目标字段不存在");
                }
                let event = ctx.dispatch(AppCommand::SelectCreateTableColumn { tab_id, column_id });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法选中字段");
                }
                CapabilityResult::ok("已选中字段")
            }
            "remove_create_table_column" => {
                let Some(column_id) = arg_u64(&action.args, "column_id") else {
                    return CapabilityResult::rejected("字段标识无效");
                };
                if find_column(&create, column_id).is_none() {
                    return CapabilityResult::rejected("目标字段不存在");
                }
                let event = ctx.dispatch(AppCommand::RemoveCreateTableColumn { tab_id, column_id });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法删除字段");
                }
                CapabilityResult::ok("已删除字段")
            }
            "set_create_table_column_field" => {
                let Some(column_id) = arg_u64(&action.args, "column_id") else {
                    return CapabilityResult::rejected("字段标识无效");
                };
                if find_column(&create, column_id).is_none() {
                    return CapabilityResult::rejected("目标字段不存在");
                }
                let Some(field) = action
                    .args
                    .get("field")
                    .and_then(|value| value.as_str())
                    .and_then(column_field_from_code)
                else {
                    return CapabilityResult::rejected("字段属性参数无效");
                };
                let Some(value) = string_arg(&action.args, "value", MAX_LARGE_FIELD_CHARS) else {
                    return CapabilityResult::rejected("字段属性值无效");
                };
                let event = ctx.dispatch(AppCommand::SetCreateTableColumnField {
                    tab_id,
                    column_id,
                    field,
                    value: value.to_string(),
                });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法修改字段属性");
                }
                CapabilityResult::ok("已修改字段属性")
            }
            "toggle_create_table_column_flag" => {
                let Some(column_id) = arg_u64(&action.args, "column_id") else {
                    return CapabilityResult::rejected("字段标识无效");
                };
                if find_column(&create, column_id).is_none() {
                    return CapabilityResult::rejected("目标字段不存在");
                }
                let Some(flag) = action
                    .args
                    .get("flag")
                    .and_then(|value| value.as_str())
                    .and_then(column_flag_from_code)
                else {
                    return CapabilityResult::rejected("字段标志参数无效");
                };
                let event = ctx.dispatch(AppCommand::ToggleCreateTableColumnFlag {
                    tab_id,
                    column_id,
                    flag,
                });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法切换字段标志");
                }
                CapabilityResult::ok("已切换字段标志")
            }
            "set_create_table_option_field" => {
                let Some(field) = action
                    .args
                    .get("field")
                    .and_then(|value| value.as_str())
                    .and_then(option_field_from_code)
                else {
                    return CapabilityResult::rejected("建表选项参数无效");
                };
                let Some(value) = string_arg(&action.args, "value", MAX_LARGE_FIELD_CHARS) else {
                    return CapabilityResult::rejected("建表选项值无效");
                };
                let event = ctx.dispatch(AppCommand::SetCreateTableOptionField {
                    tab_id,
                    field,
                    value: value.to_string(),
                });
                if matches!(event, AppEvent::Failed(_)) {
                    return CapabilityResult::rejected("无法修改建表选项");
                }
                CapabilityResult::ok("已修改建表选项")
            }
            "save_create_table" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许创建或修改表");
                }
                if create.applying || create.details_loading {
                    return CapabilityResult::rejected("建表标签页正在保存或加载详情");
                }
                if ctx.app._create_table_apply_tasks.contains_key(&tab_id) {
                    return CapabilityResult::rejected("建表任务正在执行");
                }
                if let Some(message) = create.validation_error() {
                    return CapabilityResult::rejected(message);
                }
                let ActionContext { app, cx, .. } = ctx;
                app.start_create_table_apply(tab_id, cx);
                CapabilityResult::ok(if create.is_design() {
                    "已提交保存表设计任务"
                } else {
                    "已提交创建表任务"
                })
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
