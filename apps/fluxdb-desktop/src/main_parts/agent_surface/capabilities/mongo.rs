// MongoDB 集合能力：分节、展示方式、文档详情选择与翻页；不读取文档正文与查询文本。

use crate::{LoadState, MongoDisplayMode, MongoSection, TabKind};
use fluxdb_app::{CandidateEffect, PageId, PageKind};
use fluxdb_core::ToolRisk;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole, SemanticState};
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct MongoCapability;

pub(super) fn section_code(section: MongoSection) -> &'static str {
    match section {
        MongoSection::Documents => "documents",
        MongoSection::Aggregation => "aggregation",
        MongoSection::Indexes => "indexes",
        MongoSection::Info => "info",
    }
}

pub(super) fn display_code(display: MongoDisplayMode) -> &'static str {
    match display {
        MongoDisplayMode::Documents => "documents",
        MongoDisplayMode::Table => "table",
        MongoDisplayMode::Json => "json",
    }
}

fn load_code<T>(state: &LoadState<T>) -> &'static str {
    match state {
        LoadState::NotLoaded => "not_loaded",
        LoadState::Loading => "loading",
        LoadState::Loaded(_) => "loaded",
        LoadState::Failed(_) => "failed",
    }
}

pub(super) fn offset_target(
    section: MongoSection,
    loading: bool,
    offset: u64,
    limit: u64,
    has_more: bool,
    forward: bool,
) -> Option<u64> {
    if section != MongoSection::Documents || loading {
        return None;
    }
    let limit = limit.max(1);
    let available = if forward { has_more } else { offset > 0 };
    available.then(|| {
        if forward {
            offset.saturating_add(limit)
        } else {
            offset.saturating_sub(limit)
        }
    })
}

impl Capability for MongoCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let TabKind::MongoCollection(mongo) = &surface.tab.kind else {
            return None;
        };
        let busy = mongo.loading
            || (mongo.section == MongoSection::Info && matches!(mongo.info, LoadState::Loading))
            || (mongo.section == MongoSection::Indexes
                && matches!(mongo.indexes, LoadState::Loading))
            || (mongo.section == MongoSection::Aggregation
                && matches!(mongo.aggregation, LoadState::Loading));
        Some(SurfaceScope {
            page: PageId::new(format!("mongo:{}", surface.tab.id.0)),
            kind: PageKind::Mongo,
            title: surface.tab.title.clone(),
            busy,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let TabKind::MongoCollection(mongo) = &surface.tab.kind else {
            return;
        };
        let busy = scope.busy;
        let page_documents = mongo.page.as_ref().map_or(0, |page| page.documents.len());
        out.state.insert(
            "object".into(),
            serde_json::json!({
                "connection_id": mongo.object.connection_id.0,
                "database": mongo.object.database,
                "schema": mongo.object.schema,
                "name": mongo.object.name,
                "kind": mongo.object.kind,
            }),
        );
        out.state
            .insert("read_only".into(), serde_json::json!(mongo.read_only));
        out.state.insert(
            "section".into(),
            serde_json::json!(section_code(mongo.section)),
        );
        out.state.insert(
            "display".into(),
            serde_json::json!(display_code(mongo.display)),
        );
        out.state
            .insert("loading".into(), serde_json::json!(mongo.loading));
        out.state.insert("busy".into(), serde_json::json!(busy));
        out.state.insert(
            "error".into(),
            serde_json::json!(
                mongo.error.as_ref().map(|error| error
                    .message
                    .chars()
                    .take(512)
                    .collect::<String>())
            ),
        );
        out.state
            .insert("offset".into(), serde_json::json!(mongo.pagination.offset));
        out.state.insert(
            "page_size".into(),
            serde_json::json!(mongo.pagination.limit),
        );
        out.state.insert(
            "returned".into(),
            serde_json::json!(mongo.page.as_ref().map(|page| page.returned)),
        );
        out.state.insert(
            "total".into(),
            serde_json::json!(mongo.page.as_ref().and_then(|page| page.total)),
        );
        out.state.insert(
            "has_more".into(),
            serde_json::json!(mongo.page.as_ref().is_some_and(|page| page.has_more)),
        );
        out.state
            .insert("document_count".into(), serde_json::json!(page_documents));
        out.state.insert(
            "selected_document".into(),
            serde_json::json!(mongo.selected_document),
        );
        out.state
            .insert("info".into(), serde_json::json!(load_code(&mongo.info)));
        out.state.insert(
            "indexes".into(),
            serde_json::json!(load_code(&mongo.indexes)),
        );
        out.state.insert(
            "aggregation".into(),
            serde_json::json!(load_code(&mongo.aggregation)),
        );
        out.state.insert(
            "pipeline_present".into(),
            serde_json::json!(!mongo.aggregation_pipeline.trim().is_empty()),
        );

        let mut documents_node = SemanticNode::new("documents", SemanticRole::Section, "文档区域");
        documents_node.state.enabled =
            !busy && mongo.section == MongoSection::Documents && page_documents > 0;
        if !busy && mongo.section == MongoSection::Documents && page_documents > 0 {
            documents_node.actions.push(ActionDescriptor {
                op: "select_document".into(),
                title: format!("查看文档详情（可选下标 0..{}）", page_documents - 1),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["index"],
                    "properties": {
                        "index": {"type": "integer", "minimum": 0, "maximum": page_documents - 1}
                    }
                }),
                effect: CandidateEffect::LocalUiMutation,
                risk: ToolRisk::Read,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(documents_node);

        let mut pager_node = SemanticNode::new("pager", SemanticRole::Pager, "分页栏");
        pager_node.state = SemanticState::enabled();
        if !busy
            && mongo.section == MongoSection::Documents
            && let Some(page) = mongo.page.as_ref()
        {
            for (op, title, forward) in [
                ("prev_page", "上一页", false),
                ("next_page", "下一页", true),
            ] {
                if offset_target(
                    mongo.section,
                    mongo.loading,
                    mongo.pagination.offset,
                    mongo.pagination.limit,
                    page.has_more,
                    forward,
                )
                .is_some()
                {
                    pager_node.actions.push(ActionDescriptor {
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
        out.nodes.push(pager_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        page_kind == PageKind::Mongo && matches!(op, "select_document" | "next_page" | "prev_page")
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        match action.op.as_str() {
            "select_document" => {
                let index = action.args["index"]
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok());
                let valid = index.is_some_and(|index| {
                    ctx.app
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .find_map(|tab| match &tab.kind {
                            TabKind::MongoCollection(state) if tab.id == tab_id => Some(
                                state.section == MongoSection::Documents
                                    && state
                                        .page
                                        .as_ref()
                                        .is_some_and(|page| index < page.documents.len()),
                            ),
                            _ => None,
                        })
                        .unwrap_or(false)
                });
                let Some(index) = index.filter(|_| valid) else {
                    return CapabilityResult::rejected("文档下标无效");
                };
                let ActionContext { app, cx, .. } = ctx;
                app.select_mongo_document(tab_id, Some(index), cx);
                CapabilityResult::ok("已打开文档详情")
            }
            "next_page" | "prev_page" => {
                let forward = action.op == "next_page";
                let offset =
                    ctx.app
                        .controller
                        .state()
                        .tabs
                        .iter()
                        .find_map(|tab| match &tab.kind {
                            TabKind::MongoCollection(state) if tab.id == tab_id => offset_target(
                                state.section,
                                state.loading,
                                state.pagination.offset,
                                state.pagination.limit,
                                state.page.as_ref().is_some_and(|page| page.has_more),
                                forward,
                            ),
                            _ => None,
                        });
                let Some(offset) = offset else {
                    return CapabilityResult::rejected("当前页无法继续翻页");
                };
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                app.set_mongo_offset(tab_id, offset, window, cx);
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

    #[test]
    fn pagination_and_codes_follow_page_state() {
        assert_eq!(
            offset_target(MongoSection::Documents, false, 0, 50, true, true),
            Some(50)
        );
        assert_eq!(
            offset_target(MongoSection::Documents, false, 50, 50, false, false),
            Some(0)
        );
        assert_eq!(
            offset_target(MongoSection::Documents, false, 0, 50, true, false),
            None
        );
        assert_eq!(
            offset_target(MongoSection::Documents, false, 0, 50, false, true),
            None
        );
        // 加载中或其他分节不翻页，避免与正在进行的查询/懒加载互相覆盖。
        assert_eq!(
            offset_target(MongoSection::Documents, true, 50, 50, true, true),
            None
        );
        assert_eq!(
            offset_target(MongoSection::Indexes, false, 50, 50, true, true),
            None
        );
    }
}
