// 知识库页面能力：文档导航、模式切换与本地检索入口；不读取文档正文。

use crate::{KnowledgeMode, TabKind};
use fluxdb_app::{PageId, PageKind};

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{SemanticNode, SemanticRole};
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct KnowledgeCapability;

const MAX_DOCUMENTS: usize = 100;

fn mode_code(mode: KnowledgeMode) -> &'static str {
    match mode {
        KnowledgeMode::Document => "document",
        KnowledgeMode::Search => "search",
    }
}

impl Capability for KnowledgeCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        if !matches!(surface.tab.kind, TabKind::Knowledge(_)) {
            return None;
        }
        let knowledge = &surface.app.controller.state().knowledge;
        Some(SurfaceScope {
            page: PageId::new(format!("knowledge:{}", surface.tab.id.0)),
            kind: PageKind::Knowledge,
            title: surface.tab.title.clone(),
            busy: knowledge.loading || knowledge.saving || knowledge.searching,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let knowledge = &surface.app.controller.state().knowledge;
        let busy = scope.busy;
        out.state
            .insert("mode".into(), serde_json::json!(mode_code(knowledge.mode)));
        out.state.insert(
            "selected_id".into(),
            serde_json::json!(knowledge.selected_id),
        );
        out.state.insert(
            "title".into(),
            serde_json::json!(knowledge.draft_title.chars().take(200).collect::<String>()),
        );
        out.state.insert(
            "document_count".into(),
            serde_json::json!(knowledge.documents.len()),
        );
        out.state.insert(
            "documents".into(),
            serde_json::json!(
                knowledge
                    .documents
                    .iter()
                    .take(MAX_DOCUMENTS)
                    .map(|document| serde_json::json!({
                        "id": document.id,
                        "title": document.title.chars().take(200).collect::<String>(),
                        "kind": document.kind.as_str(),
                    }))
                    .collect::<Vec<_>>()
            ),
        );
        out.state.insert(
            "folder_count".into(),
            serde_json::json!(knowledge.folders.len()),
        );
        out.state
            .insert("dirty".into(), serde_json::json!(knowledge.dirty));
        out.state
            .insert("loading".into(), serde_json::json!(knowledge.loading));
        out.state
            .insert("saving".into(), serde_json::json!(knowledge.saving));
        out.state
            .insert("searching".into(), serde_json::json!(knowledge.searching));
        out.state.insert(
            "search_query".into(),
            serde_json::json!(knowledge.search_query.chars().take(512).collect::<String>()),
        );
        out.state.insert(
            "search_performed".into(),
            serde_json::json!(knowledge.search_performed),
        );
        out.state.insert(
            "search_result_count".into(),
            serde_json::json!(knowledge.search_results.len()),
        );
        out.state.insert(
            "notebook_cell_count".into(),
            serde_json::json!(knowledge.cells.len()),
        );
        out.state.insert(
            "error".into(),
            serde_json::json!(
                knowledge.error.as_ref().map(|error| error
                    .message
                    .chars()
                    .take(512)
                    .collect::<String>())
            ),
        );

        let mut search_node =
            SemanticNode::new("knowledge-search", SemanticRole::Section, "检索栏");
        search_node.state.enabled = !busy;
        out.nodes.push(search_node);

        let mut list_node =
            SemanticNode::new("knowledge-documents", SemanticRole::Table, "文档列表");
        list_node.state.enabled = !busy;
        out.nodes.push(list_node);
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
