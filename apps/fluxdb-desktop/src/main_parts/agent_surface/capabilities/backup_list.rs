// 备份列表能力：投影有界内存缓存与运行中任务，动作复用备份页既有入口。
// 缓存由打开/激活/刷新/写入等命令路径维护，投影与渲染不触发 sqlite IO。

use crate::TabKind;
use fluxdb_app::{CandidateEffect, PageId, PageKind};
use fluxdb_core::ToolRisk;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct BackupListCapability;

const MAX_VISIBLE_ROWS: usize = 20;
const MAX_VISIBLE_TASKS: usize = 10;
const MAX_VISIBLE_TABLES_PER_ROW: usize = 3;
const MAX_NOTE_CHARS: usize = 60;
const MAX_PATH_CHARS: usize = 120;
const MAX_FILE_NAME_CHARS: usize = 80;
const MAX_TABLE_NAME_CHARS: usize = 40;
const MAX_BACKUP_ID_CHARS: usize = 48;

fn action(
    op: &str,
    title: impl Into<String>,
    args: serde_json::Value,
    effect: CandidateEffect,
    risk: ToolRisk,
    confirm: Option<String>,
) -> ActionDescriptor {
    ActionDescriptor {
        op: op.into(),
        title: title.into(),
        args,
        args_schema: serde_json::Value::Null,
        effect,
        risk,
        object: None,
        confirm,
    }
}

fn current_backup_list(ctx: &ActionContext<'_, '_>) -> Option<(fluxdb_core::ConnectionId, String)> {
    ctx.app
        .controller
        .state()
        .tabs
        .iter()
        .find_map(|tab| match (&tab.kind, tab.id == ctx.tab_id) {
            (TabKind::BackupList(list), true) => Some((list.connection_id, list.database.clone())),
            _ => None,
        })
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

fn cached_row(
    app: &crate::NavicatMain,
    connection_id: fluxdb_core::ConnectionId,
    database: &str,
    row_index: u64,
) -> Option<crate::BackupFileRow> {
    let index = usize::try_from(row_index).ok()?.checked_sub(1)?;
    app.backup_list_cache
        .get(&(connection_id, database.to_string()))?
        .rows
        .get(index)
        .cloned()
}

impl Capability for BackupListCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::BackupList(list) = &surface.tab.kind else {
            return None;
        };
        let busy = surface.app.backup_tasks.iter().any(|task| {
            task.running()
                && task.connection_id == list.connection_id
                && task.database.as_deref() == Some(list.database.as_str())
        });
        Some(SurfaceScope {
            page: PageId::new(format!("backup:{}", surface.tab.id.0)),
            kind: PageKind::Other,
            title: surface.tab.title.clone(),
            busy,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        _scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::BackupList(list) = &surface.tab.kind else {
            return;
        };
        let app = surface.app;
        let read_only = connection_read_only(app, list.connection_id);
        let cache = app
            .backup_list_cache
            .get(&(list.connection_id, list.database.clone()));
        let rows = cache.map(|entry| entry.rows.as_slice()).unwrap_or(&[]);
        let cache_truncated = cache.is_some_and(|entry| entry.truncated);
        let running_tasks: Vec<_> = app
            .backup_tasks
            .iter()
            .filter(|task| {
                task.running()
                    && task.connection_id == list.connection_id
                    && task.database.as_deref() == Some(list.database.as_str())
            })
            .collect();

        out.state.insert(
            "connection_id".into(),
            serde_json::json!(list.connection_id.0),
        );
        out.state.insert(
            "database".into(),
            serde_json::json!(truncate_chars(&list.database, 200)),
        );
        out.state
            .insert("row_count".into(), serde_json::json!(rows.len()));
        out.state
            .insert("cache_truncated".into(), serde_json::json!(cache_truncated));
        out.state.insert(
            "projection_truncated".into(),
            serde_json::json!(rows.len() > MAX_VISIBLE_ROWS),
        );
        out.state.insert(
            "running_task_count".into(),
            serde_json::json!(running_tasks.len()),
        );
        out.state
            .insert("read_only".into(), serde_json::json!(read_only));

        let mut projected_rows = Vec::new();
        for row in rows.iter().take(MAX_VISIBLE_ROWS) {
            let tables = row.meta.as_ref().and_then(|meta| meta.tables.as_ref());
            projected_rows.push(serde_json::json!({
                "file_name": truncate_chars(&row.file_name, MAX_FILE_NAME_CHARS),
                "path": truncate_chars(&row.path.to_string_lossy(), MAX_PATH_CHARS),
                "modified": truncate_chars(&row.modified, 40),
                "size": row.size,
                "backup_id": row.meta.as_ref().map(|meta| truncate_chars(&meta.id, MAX_BACKUP_ID_CHARS)),
                "note": row.meta.as_ref().map(|meta| truncate_chars(&meta.note, MAX_NOTE_CHARS)),
                "tables": tables.map(|tables| serde_json::json!({
                    "whole_database": tables.is_empty(),
                    "count": tables.len(),
                    "names": tables.iter().take(MAX_VISIBLE_TABLES_PER_ROW)
                        .map(|name| truncate_chars(name, MAX_TABLE_NAME_CHARS))
                        .collect::<Vec<_>>(),
                })),
                "include_views": row.meta.as_ref().is_some_and(|meta| meta.include_views),
            }));
        }
        out.state
            .insert("rows".into(), serde_json::json!(projected_rows));

        let mut toolbar = SemanticNode::new("backup-toolbar", SemanticRole::Section, "备份工具栏");
        toolbar.state.enabled = true;
        out.nodes.push(toolbar);

        for (index, row) in rows.iter().take(MAX_VISIBLE_ROWS).enumerate() {
            let row_index = index + 1;
            let file_label = truncate_chars(&row.file_name, MAX_FILE_NAME_CHARS);
            let mut node = SemanticNode::new(
                format!("backup-row:{row_index}"),
                SemanticRole::ListItem,
                file_label.clone(),
            );
            node.section = Some(truncate_chars(&list.database, 128));
            node.value = row
                .meta
                .as_ref()
                .map(|meta| truncate_chars(&meta.note, MAX_NOTE_CHARS))
                .filter(|note| !note.trim().is_empty());
            node.actions.push(action(
                "view_backup_tables",
                format!("查看备份 {file_label} 的表清单"),
                serde_json::json!({ "row": row_index }),
                CandidateEffect::LocalUiMutation,
                ToolRisk::Read,
                None,
            ));
            node.actions.push(action(
                "view_restore_records",
                format!("查看备份 {file_label} 的恢复记录"),
                serde_json::json!({ "row": row_index }),
                CandidateEffect::LocalUiMutation,
                ToolRisk::Read,
                None,
            ));
            node.actions.push(action(
                "edit_backup_note",
                format!("编辑备份 {file_label} 的备注"),
                serde_json::json!({ "row": row_index }),
                CandidateEffect::LocalUiMutation,
                ToolRisk::Read,
                None,
            ));
            if row.meta.is_some() {
                node.actions.push(action(
                    "restore_backup",
                    format!("恢复备份 {file_label}"),
                    serde_json::json!({ "row": row_index }),
                    CandidateEffect::LocalUiMutation,
                    ToolRisk::Read,
                    None,
                ));
            }
            if !read_only {
                node.actions.push(action(
                    "delete_backup",
                    format!("删除备份 {file_label}"),
                    serde_json::json!({ "row": row_index }),
                    CandidateEffect::ExternalSideEffect,
                    ToolRisk::Write,
                    Some(format!("确认删除备份 {file_label}（不可恢复）")),
                ));
            }
            out.nodes.push(node);
        }

        for task in running_tasks.iter().take(MAX_VISIBLE_TASKS) {
            let display_name = task
                .output_path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("task-{}", task.id));
            let display_name = truncate_chars(&display_name, MAX_FILE_NAME_CHARS);
            let mut node = SemanticNode::new(
                format!("backup-task:{}", task.id),
                SemanticRole::ListItem,
                display_name.clone(),
            );
            node.section = Some(truncate_chars(&list.database, 128));
            node.value = Some(truncate_chars(&task.stage, 120));
            node.state.enabled = !read_only;
            if !read_only {
                node.actions.push(action(
                    "cancel_backup_task",
                    format!("取消备份任务 {display_name}"),
                    serde_json::json!({ "task_id": task.id }),
                    CandidateEffect::Mutating,
                    ToolRisk::Write,
                    Some(format!("确认取消备份任务 {display_name}")),
                ));
            }
            out.nodes.push(node);
        }
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Other
            && matches!(
                op,
                "view_backup_tables"
                    | "view_restore_records"
                    | "edit_backup_note"
                    | "restore_backup"
                    | "delete_backup"
                    | "cancel_backup_task"
            )
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let Some((connection_id, database)) = current_backup_list(ctx) else {
            return CapabilityResult::rejected("备份列表不在当前页");
        };
        let read_only = connection_read_only(ctx.app, connection_id);
        match action.op.as_str() {
            "view_backup_tables"
            | "view_restore_records"
            | "edit_backup_note"
            | "restore_backup"
            | "delete_backup" => {
                let Some(row_index) = action.args["row"].as_u64() else {
                    return CapabilityResult::rejected("备份行参数无效");
                };
                let Some(row) = cached_row(ctx.app, connection_id, &database, row_index) else {
                    return CapabilityResult::rejected("目标备份不在当前备份列表中");
                };
                match action.op.as_str() {
                    "view_backup_tables" => {
                        let ActionContext { app, cx, .. } = ctx;
                        app.open_backup_tables_modal(row.file_name, row.meta, cx);
                        CapabilityResult::ok("已打开备份表清单")
                    }
                    "view_restore_records" => {
                        let backup_id = row
                            .meta
                            .as_ref()
                            .map(|meta| meta.id.clone())
                            .unwrap_or_default();
                        let ActionContext { app, cx, .. } = ctx;
                        app.open_restore_records_modal(row.file_name, backup_id, cx);
                        CapabilityResult::ok("已打开恢复记录")
                    }
                    "edit_backup_note" => {
                        let note = row
                            .meta
                            .as_ref()
                            .map(|meta| meta.note.clone())
                            .unwrap_or_default();
                        let ActionContext {
                            app, window, cx, ..
                        } = ctx;
                        app.open_backup_note_modal(row.path, note, window, cx);
                        CapabilityResult::ok("已打开备注编辑对话框")
                    }
                    "restore_backup" => {
                        let Some(meta) = row.meta else {
                            return CapabilityResult::rejected("该备份缺少元数据，无法恢复");
                        };
                        let ActionContext {
                            app, window, cx, ..
                        } = ctx;
                        app.open_restore_dialog(
                            meta.connection_id,
                            Some(row.path),
                            Some(meta),
                            window,
                            cx,
                        );
                        CapabilityResult::ok("已打开恢复备份对话框")
                    }
                    "delete_backup" => {
                        if read_only {
                            return CapabilityResult::rejected("只读连接不允许删除备份");
                        }
                        let ActionContext { app, cx, .. } = ctx;
                        app.open_backup_delete_confirm(row.path, cx);
                        app.confirm_backup_delete(cx);
                        CapabilityResult::ok("已删除备份")
                    }
                    _ => unreachable!(),
                }
            }
            "cancel_backup_task" => {
                if read_only {
                    return CapabilityResult::rejected("只读连接不允许取消备份任务");
                }
                let Some(task_id) = action.args["task_id"].as_u64() else {
                    return CapabilityResult::rejected("备份任务标识无效");
                };
                let exists = ctx.app.backup_tasks.iter().any(|task| {
                    task.id == task_id
                        && task.running()
                        && task.connection_id == connection_id
                        && task.database.as_deref() == Some(database.as_str())
                });
                if !exists {
                    return CapabilityResult::rejected("目标备份任务不在当前列表中");
                }
                let ActionContext { app, cx, .. } = ctx;
                app.cancel_backup_task(task_id, cx);
                CapabilityResult::ok("已请求取消备份任务")
            }
            _ => CapabilityResult::rejected("该动作当前页不支持"),
        }
    }
}
