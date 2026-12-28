// ER 关系图能力：有界投影图数据与视图状态，刷新/深度/缩放/布局复用既有画布入口。

use crate::TabKind;
use fluxdb_app::{PageId, PageKind};
use fluxdb_core::ErLoadStatus;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct ErDiagramCapability;

const MAX_VISIBLE_TABLES: usize = 50;
const MAX_VISIBLE_COLUMNS: usize = 10;
const MAX_VISIBLE_EDGES: usize = 100;

fn status_name(status: ErLoadStatus) -> &'static str {
    match status {
        ErLoadStatus::NotLoaded => "not_loaded",
        ErLoadStatus::Loading => "loading",
        ErLoadStatus::Loaded => "loaded",
        ErLoadStatus::Failed => "failed",
    }
}

impl Capability for ErDiagramCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::ErDiagram(_) = &surface.tab.kind else {
            return None;
        };
        let tab_id = surface.tab.id;
        let busy = surface.app.er_refreshing.contains(&tab_id)
            || surface.app.er_load_tasks.contains_key(&tab_id);
        Some(SurfaceScope {
            page: PageId::new(format!("er-diagram:{}", tab_id.0)),
            kind: PageKind::ErDiagram,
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
        let TabKind::ErDiagram(er) = &surface.tab.kind else {
            return;
        };
        let tab_id = surface.tab.id;
        let graph = surface.app.er_graphs.get(&tab_id);
        let depth = surface.app.er_depths.get(&tab_id).copied().unwrap_or(1);
        let group = surface.app.er_group.get(&tab_id).cloned().flatten();
        let refreshing = surface.app.er_refreshing.contains(&tab_id);
        let zoom = surface
            .app
            .er_canvas
            .borrow()
            .er_viewports
            .get(&tab_id)
            .map(|viewport| viewport.scale);

        out.state.insert(
            "connection_id".into(),
            serde_json::json!(er.connection_id.0),
        );
        out.state.insert(
            "database".into(),
            serde_json::json!(truncate_chars(&er.database, 200)),
        );
        out.state.insert(
            "schema".into(),
            serde_json::json!(er.schema.as_deref().map(|value| truncate_chars(value, 200))),
        );
        out.state.insert(
            "center_table".into(),
            serde_json::json!(
                er.center_table
                    .as_ref()
                    .map(|table| truncate_chars(&table.display(), 300))
            ),
        );
        out.state.insert("depth".into(), serde_json::json!(depth));
        out.state.insert(
            "group".into(),
            serde_json::json!(group.as_deref().map(|value| truncate_chars(value, 200))),
        );
        out.state.insert(
            "relation_status".into(),
            serde_json::json!(
                graph
                    .map(|graph| status_name(graph.relation_status))
                    .unwrap_or("not_loaded")
            ),
        );
        out.state.insert(
            "total_tables".into(),
            serde_json::json!(
                surface
                    .app
                    .er_full_tables
                    .get(&tab_id)
                    .map(|tables| tables.len())
            ),
        );
        out.state.insert(
            "table_count".into(),
            serde_json::json!(graph.map(|graph| graph.tables.len()).unwrap_or(0)),
        );
        out.state.insert(
            "edge_count".into(),
            serde_json::json!(graph.map(|graph| graph.edges.len()).unwrap_or(0)),
        );
        out.state
            .insert("refreshing".into(), serde_json::json!(refreshing));
        out.state.insert("zoom".into(), serde_json::json!(zoom));
        out.state.insert(
            "error".into(),
            serde_json::json!(
                surface
                    .app
                    .er_errors
                    .get(&tab_id)
                    .map(|error| truncate_chars(error, 512))
            ),
        );
        out.state.insert(
            "last_updated".into(),
            serde_json::json!(
                surface
                    .app
                    .er_last_updated
                    .get(&tab_id)
                    .map(|value| truncate_chars(value, 64))
            ),
        );

        let tables = graph
            .map(|graph| {
                graph
                    .tables
                    .iter()
                    .take(MAX_VISIBLE_TABLES)
                    .map(|table| {
                        let columns = table
                            .columns
                            .iter()
                            .take(MAX_VISIBLE_COLUMNS)
                            .map(|column| {
                                serde_json::json!({
                                    "name": truncate_chars(&column.name, 120),
                                    "type": column.type_name.as_deref().map(|value| truncate_chars(value, 120)),
                                    "primary_key": column.primary_key,
                                    "nullable": column.nullable,
                                })
                            })
                            .collect::<Vec<_>>();
                        serde_json::json!({
                            "name": truncate_chars(&table.name, 200),
                            "comment": table.comment.as_deref().map(|value| truncate_chars(value, 200)),
                            "status": status_name(table.status),
                            "column_count": table.columns.len(),
                            "columns": columns,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let edges = graph
            .map(|graph| {
                graph
                    .edges
                    .iter()
                    .take(MAX_VISIBLE_EDGES)
                    .map(|edge| {
                        serde_json::json!({
                            "name": truncate_chars(&edge.name, 120),
                            "from_table": truncate_chars(&edge.from_table, 200),
                            "from_column": truncate_chars(&edge.from_column, 120),
                            "to_table": truncate_chars(&edge.to_table, 200),
                            "to_column": truncate_chars(&edge.to_column, 120),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        out.state.insert("tables".into(), serde_json::json!(tables));
        out.state.insert("edges".into(), serde_json::json!(edges));

        let mut view = SemanticNode::new("er-view", SemanticRole::Section, "ER 视图控制");
        view.value = zoom.map(|value| format!("{:.0}%", value * 100.0));
        out.nodes.push(view);

        for (index, table) in graph
            .map(|graph| graph.tables.iter().take(MAX_VISIBLE_TABLES))
            .into_iter()
            .flatten()
            .enumerate()
        {
            let mut node = SemanticNode::new(
                format!("er-table:{index}"),
                SemanticRole::ListItem,
                format!("表 {}", table.name),
            );
            node.section = Some("ER 表".into());
            node.value = Some(format!(
                "{} 列 · {}",
                table.columns.len(),
                status_name(table.status)
            ));
            out.nodes.push(node);
        }
    }

    fn handles(&self, _op: &str, _page_kind: PageKind) -> bool {
        false
    }

    fn invoke(
        &self,
        _action: &CapabilityAction,
        _ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        CapabilityResult::rejected("该动作当前页不支持")
    }
}
