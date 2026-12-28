// 表概览能力：打开当前表列表中的对象；不读取数据行与连接配置。

use crate::TabKind;
use fluxdb_app::{AppCommand, CandidateEffect, ObjectRef, PageId, PageKind};
use fluxdb_core::{ObjectPath, ToolRisk};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct ObjectListCapability;

impl Capability for ObjectListCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::ObjectList(list) = &surface.tab.kind else {
            return None;
        };
        Some(SurfaceScope {
            page: PageId::new(format!("objects:{}", surface.tab.id.0)),
            kind: PageKind::ObjectList,
            title: surface.tab.title.clone(),
            busy: list.loading,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        _scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::ObjectList(list) = &surface.tab.kind else {
            return;
        };
        let parent = list.parent.as_ref();
        let connection_name = parent
            .and_then(|parent| {
                surface
                    .app
                    .controller
                    .state()
                    .connections
                    .iter()
                    .find(|connection| connection.config.id == parent.connection_id)
                    .map(|connection| connection.config.name.clone())
            })
            .unwrap_or_else(|| "connection".into());
        let connection_ref = parent
            .map(|parent| format!("conn:{}", parent.connection_id.0))
            .unwrap_or_default();
        out.state.insert(
            "connection".into(),
            serde_json::Value::String(connection_name),
        );
        out.state.insert(
            "database".into(),
            serde_json::json!(parent.and_then(|parent| parent.database.clone())),
        );
        out.state.insert(
            "schema".into(),
            serde_json::json!(parent.and_then(|parent| parent.schema.clone())),
        );
        out.state
            .insert("loading".into(), serde_json::json!(list.loading));
        out.state.insert(
            "error".into(),
            serde_json::json!(
                list.error.as_ref().map(|error| error
                    .message
                    .chars()
                    .take(512)
                    .collect::<String>())
            ),
        );
        out.state
            .insert("object_count".into(), serde_json::json!(list.objects.len()));
        out.state.insert(
            "objects".into(),
            serde_json::json!(list
                .objects
                .iter()
                .take(200)
                .map(|object| serde_json::json!({
                    "name": object.path.name,
                    "comment": object.comment.as_deref().map(|comment| comment.chars().take(120).collect::<String>()),
                }))
                .collect::<Vec<_>>()),
        );

        let section =
            parent.and_then(|parent| parent.database.clone().or_else(|| parent.schema.clone()));
        let mut list_node = SemanticNode::new("table-list", SemanticRole::Table, "表列表");
        list_node.section = section.clone();
        out.nodes.push(list_node);

        if list.loading || list.error.is_some() {
            return;
        }
        for (index, object) in list.objects.iter().enumerate() {
            let object_ref = ObjectRef {
                connection_id: connection_ref.clone(),
                database: object.path.database.clone(),
                schema: object.path.schema.clone(),
                object: object.path.name.clone(),
            };
            let title = match object.comment.as_deref().map(str::trim) {
                Some(comment) if !comment.is_empty() => format!(
                    "打开表 {}（{}）",
                    object.path.name,
                    comment.chars().take(60).collect::<String>()
                ),
                _ => format!("打开表 {}", object.path.name),
            };
            let mut node = SemanticNode::new(
                format!("object:{}", index + 1),
                SemanticRole::ListItem,
                object.path.name.clone(),
            );
            node.section = section.clone();
            node.value = object.comment.clone();
            node.actions.push(ActionDescriptor {
                op: "open_table".into(),
                title,
                args: serde_json::json!({ "path": object.path }),
                args_schema: serde_json::Value::Null,
                effect: CandidateEffect::Navigation,
                risk: ToolRisk::Read,
                object: Some(object_ref),
                confirm: None,
            });
            out.nodes.push(node);
        }
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::ObjectList && op == "open_table"
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let Ok(path) = serde_json::from_value::<ObjectPath>(
            action
                .args
                .get("path")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        ) else {
            return CapabilityResult::rejected("表路径无效");
        };
        let listed = ctx
            .app
            .controller
            .state()
            .tabs
            .iter()
            .find_map(|tab| match (&tab.kind, tab.id == ctx.tab_id) {
                (TabKind::ObjectList(list), true) => {
                    Some(list.objects.iter().any(|object| object.path == path))
                }
                _ => None,
            })
            .unwrap_or(false);
        if !listed {
            return CapabilityResult::rejected("目标表不在当前表列表中");
        }
        ctx.dispatch(AppCommand::OpenDataEditor(path));
        CapabilityResult::navigation("已打开表")
    }
}
