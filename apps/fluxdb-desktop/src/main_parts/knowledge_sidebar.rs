// 知识库侧边栏：文件夹树、文档导航与筛选。
//
// 视图只读 AppState.knowledge；选择视图、展开状态与新建文件夹输入存在 KnowledgeUi，
// 新建/移动/收藏等持久化操作一律通过 AppCommand 交给控制器。

/// 知识库侧边栏拖动载荷；只用于落点判定，不渲染拖影。
#[derive(Clone, PartialEq, Eq)]
struct DraggedKnowledgeNode {
    id: String,
    kind: KnowledgeNodeKind,
}

impl Render for DraggedKnowledgeNode {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

fn knowledge_folder_descendants(
    folders: &[fluxdb_core::KnowledgeFolder],
    root: &str,
) -> BTreeSet<String> {
    let mut ids = BTreeSet::from([root.to_string()]);
    let mut changed = true;
    while changed {
        changed = false;
        for folder in folders {
            if let Some(parent_id) = folder.parent_id.as_deref()
                && ids.contains(parent_id)
                && ids.insert(folder.id.clone())
            {
                changed = true;
            }
        }
    }
    ids
}

fn knowledge_folder_depth(folders: &[fluxdb_core::KnowledgeFolder], id: &str) -> usize {
    let mut depth = 0;
    let mut current = id;
    while depth < folders.len() {
        let Some(folder) = folders.iter().find(|folder| folder.id == current) else {
            break;
        };
        let Some(parent_id) = folder.parent_id.as_deref() else {
            break;
        };
        depth += 1;
        current = parent_id;
    }
    depth
}

fn knowledge_folder_path(
    folders: &[fluxdb_core::KnowledgeFolder],
    id: &str,
) -> String {
    let mut names = Vec::new();
    let mut current = Some(id);
    while let Some(folder_id) = current {
        let Some(folder) = folders.iter().find(|folder| folder.id == folder_id) else {
            break;
        };
        names.push(folder.name.clone());
        current = folder.parent_id.as_deref();
    }
    names.reverse();
    names.join(" / ")
}

/// 知识库派生索引：按文档/文件夹 `Arc` 指针缓存，渲染期只做 O(1) 查找与可见行构造。
struct KnowledgeIndex {
    documents: Arc<Vec<fluxdb_core::KnowledgeDocumentSummary>>,
    folders: Arc<Vec<fluxdb_core::KnowledgeFolder>>,
    document_pos: std::collections::HashMap<String, usize>,
    folder_pos: std::collections::HashMap<String, usize>,
    /// 按父级 id 分组的子节点（文件夹与文档共用排序）；根级键为空串。
    children: std::collections::HashMap<String, Vec<KnowledgeTreeEntry>>,
    folder_counts: std::collections::HashMap<String, usize>,
    sag_indices: Vec<usize>,
    favorite_count: usize,
}

impl KnowledgeIndex {
    fn build(
        documents: Arc<Vec<fluxdb_core::KnowledgeDocumentSummary>>,
        folders: Arc<Vec<fluxdb_core::KnowledgeFolder>>,
    ) -> Self {
        let mut document_pos = std::collections::HashMap::with_capacity(documents.len());
        let mut folder_pos = std::collections::HashMap::with_capacity(folders.len());
        let mut children: std::collections::HashMap<
            String,
            Vec<(i64, String, String, KnowledgeTreeEntry)>,
        > = std::collections::HashMap::new();
        let mut direct_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        let mut sag_indices = Vec::new();
        let mut favorite_count = 0;
        for (ix, document) in documents.iter().enumerate() {
            document_pos.insert(document.id.clone(), ix);
            if document.sag_enabled {
                sag_indices.push(ix);
            }
            if document.favorite {
                favorite_count += 1;
            }
            if let Some(folder_id) = document.folder_id.as_deref() {
                *direct_counts.entry(folder_id).or_insert(0) += 1;
            }
            children
                .entry(document.folder_id.clone().unwrap_or_default())
                .or_default()
                .push((
                    document.sort_order,
                    document.title.clone(),
                    document.id.clone(),
                    KnowledgeTreeEntry::Document(document.id.clone()),
                ));
        }
        for (ix, folder) in folders.iter().enumerate() {
            folder_pos.insert(folder.id.clone(), ix);
            children
                .entry(folder.parent_id.clone().unwrap_or_default())
                .or_default()
                .push((
                    folder.sort_order,
                    folder.name.clone(),
                    folder.id.clone(),
                    KnowledgeTreeEntry::Folder(folder.id.clone()),
                ));
        }
        let children = children
            .into_iter()
            .map(|(parent, mut entries)| {
                entries.sort_by(|a, b| {
                    a.0.cmp(&b.0)
                        .then_with(|| a.1.cmp(&b.1))
                        .then_with(|| a.2.cmp(&b.2))
                });
                (
                    parent,
                    entries
                        .into_iter()
                        .map(|(_, _, _, entry)| entry)
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        // 文件夹计数 = 自身及后代文件夹的直接文档数；沿 parent 链向上累加一次即可。
        let mut folder_counts = std::collections::HashMap::with_capacity(folders.len());
        for folder in folders.iter() {
            let mut total = 0;
            let mut current = Some(folder.id.as_str());
            let mut steps = 0;
            while let Some(id) = current {
                if steps > folders.len() {
                    break;
                }
                total += direct_counts.get(id).copied().unwrap_or(0);
                current = folder_pos
                    .get(id)
                    .and_then(|&ix| folders[ix].parent_id.as_deref());
                steps += 1;
            }
            folder_counts.insert(folder.id.clone(), total);
        }
        Self {
            documents,
            folders,
            document_pos,
            folder_pos,
            children,
            folder_counts,
            sag_indices,
            favorite_count,
        }
    }
}

struct KnowledgeIndexCache {
    documents: Arc<Vec<fluxdb_core::KnowledgeDocumentSummary>>,
    folders: Arc<Vec<fluxdb_core::KnowledgeFolder>>,
    index: Rc<KnowledgeIndex>,
}

struct KnowledgeDocumentListCache {
    documents: Arc<Vec<fluxdb_core::KnowledgeDocumentSummary>>,
    folders: Arc<Vec<fluxdb_core::KnowledgeFolder>>,
    view: KnowledgeSidebarView,
    filter: String,
    indices: Rc<Vec<usize>>,
    sizes: Rc<Vec<Size<Pixels>>>,
}

#[derive(Clone, Copy, Debug)]
enum KnowledgeSidebarRow {
    CreateFolder {
        depth: usize,
    },
    Folder {
        folder_index: usize,
        depth: usize,
        collapsed: bool,
        count: usize,
    },
    Document {
        document_index: usize,
        depth: usize,
    },
}

type KnowledgeDocumentListParts = (
    Rc<KnowledgeIndex>,
    Rc<Vec<usize>>,
    Rc<Vec<Size<Pixels>>>,
);

type KnowledgeSidebarRowsParts = (
    Rc<KnowledgeIndex>,
    Rc<Vec<KnowledgeSidebarRow>>,
    Rc<Vec<Size<Pixels>>>,
);

struct KnowledgeSidebarRowsKey {
    documents: Arc<Vec<fluxdb_core::KnowledgeDocumentSummary>>,
    folders: Arc<Vec<fluxdb_core::KnowledgeFolder>>,
    view: KnowledgeSidebarView,
    filter: String,
    collapsed_folders: BTreeSet<String>,
    creating_folder: bool,
    creating_folder_parent: Option<String>,
}

struct KnowledgeSidebarRowsCache {
    key: KnowledgeSidebarRowsKey,
    rows: Rc<Vec<KnowledgeSidebarRow>>,
    item_sizes: Rc<Vec<Size<Pixels>>>,
}

fn knowledge_index_for(
    knowledge: &KnowledgeState,
    cache: &std::cell::RefCell<Option<KnowledgeIndexCache>>,
) -> Rc<KnowledgeIndex> {
    if let Some(cached) = cache.borrow().as_ref()
        && Arc::ptr_eq(&cached.documents, &knowledge.documents)
        && Arc::ptr_eq(&cached.folders, &knowledge.folders)
    {
        return cached.index.clone();
    }
    // 文档/文件夹列表被替换（导入、刷新、增删改）后才重建索引。
    let index = Rc::new(KnowledgeIndex::build(
        knowledge.documents.clone(),
        knowledge.folders.clone(),
    ));
    *cache.borrow_mut() = Some(KnowledgeIndexCache {
        documents: knowledge.documents.clone(),
        folders: knowledge.folders.clone(),
        index: index.clone(),
    });
    index
}

fn knowledge_filtered_document_indices(
    index: &KnowledgeIndex,
    view: &KnowledgeSidebarView,
    filter: &str,
) -> Vec<usize> {
    let folder_ids = match view {
        KnowledgeSidebarView::Folder(folder_id) => Some(knowledge_folder_descendants(
            index.folders.as_slice(),
            folder_id,
        )),
        _ => None,
    };
    let recent_limit = index.documents.len().min(5);
    let mut indices = Vec::new();
    for (ix, document) in index.documents.iter().enumerate() {
        let matches_view = match view {
            KnowledgeSidebarView::All | KnowledgeSidebarView::Search => true,
            KnowledgeSidebarView::Sag => document.sag_enabled,
            KnowledgeSidebarView::BuiltinManual => false,
            KnowledgeSidebarView::Recent => ix < recent_limit,
            KnowledgeSidebarView::Favorites => document.favorite,
            KnowledgeSidebarView::Folder(_) => {
                document.folder_id.as_deref().is_some_and(|id| {
                    folder_ids.as_ref().is_some_and(|ids| ids.contains(id))
                })
            }
        };
        if !matches_view {
            continue;
        }
        if !filter.is_empty() {
            let title_matches = document.title.to_lowercase().contains(filter);
            let folder_matches = document
                .folder_id
                .as_deref()
                .and_then(|id| index.folder_pos.get(id))
                .is_some_and(|&folder_ix| {
                    index.folders[folder_ix]
                        .name
                        .to_lowercase()
                        .contains(filter)
                });
            if !title_matches && !folder_matches {
                continue;
            }
        }
        indices.push(ix);
    }
    indices
}

/// 当前侧边栏视图与搜索框筛选后的文档索引及其列表页行高缓存。
fn knowledge_document_list(
    knowledge: &KnowledgeState,
    knowledge_ui: &KnowledgeUi,
) -> KnowledgeDocumentListParts {
    let index = knowledge_index_for(knowledge, &knowledge_ui.knowledge_index_cache);
    let filter = knowledge_ui.sidebar_filter.trim().to_lowercase();
    {
        let cache = knowledge_ui.knowledge_documents_cache.borrow();
        if let Some(cached) = cache.as_ref()
            && Arc::ptr_eq(&cached.documents, &index.documents)
            && Arc::ptr_eq(&cached.folders, &index.folders)
            && cached.view == knowledge_ui.sidebar_view
            && cached.filter == filter
        {
            return (index, cached.indices.clone(), cached.sizes.clone());
        }
    }
    let indices: Rc<Vec<usize>> = Rc::new(knowledge_filtered_document_indices(
        &index,
        &knowledge_ui.sidebar_view,
        &filter,
    ));
    let sizes: Rc<Vec<Size<Pixels>>> =
        Rc::new(indices.iter().map(|_| size(px(0.), px(38.))).collect());
    *knowledge_ui.knowledge_documents_cache.borrow_mut() = Some(KnowledgeDocumentListCache {
        documents: index.documents.clone(),
        folders: index.folders.clone(),
        view: knowledge_ui.sidebar_view.clone(),
        filter,
        indices: indices.clone(),
        sizes: sizes.clone(),
    });
    (index, indices, sizes)
}

fn push_knowledge_tree_rows(
    index: &KnowledgeIndex,
    collapsed: &BTreeSet<String>,
    creating_folder: bool,
    creating_parent: Option<&str>,
    parent: &str,
    depth: usize,
    rows: &mut Vec<KnowledgeSidebarRow>,
) {
    if depth > 128 {
        return;
    }
    let Some(entries) = index.children.get(parent) else {
        return;
    };
    for entry in entries {
        match entry {
            KnowledgeTreeEntry::Folder(folder_id) => {
                let Some(&folder_index) = index.folder_pos.get(folder_id) else {
                    continue;
                };
                let is_collapsed = collapsed.contains(folder_id);
                let count = index
                    .folder_counts
                    .get(folder_id)
                    .copied()
                    .unwrap_or(0);
                rows.push(KnowledgeSidebarRow::Folder {
                    folder_index,
                    depth,
                    collapsed: is_collapsed,
                    count,
                });
                if is_collapsed {
                    continue;
                }
                if creating_folder && creating_parent == Some(folder_id.as_str()) {
                    rows.push(KnowledgeSidebarRow::CreateFolder { depth: depth + 1 });
                }
                push_knowledge_tree_rows(
                    index,
                    collapsed,
                    creating_folder,
                    creating_parent,
                    folder_id,
                    depth + 1,
                    rows,
                );
            }
            KnowledgeTreeEntry::Document(document_id) => {
                if let Some(&document_index) = index.document_pos.get(document_id) {
                    rows.push(KnowledgeSidebarRow::Document {
                        document_index,
                        depth,
                    });
                }
            }
        }
    }
}

fn knowledge_sidebar_rows(
    knowledge: &KnowledgeState,
    knowledge_ui: &KnowledgeUi,
) -> KnowledgeSidebarRowsParts {
    let index = knowledge_index_for(knowledge, &knowledge_ui.knowledge_index_cache);
    let filter = knowledge_ui.sidebar_filter.trim().to_lowercase();
    {
        let cache = knowledge_ui.knowledge_sidebar_rows_cache.borrow();
        if let Some(cached) = cache.as_ref()
            && Arc::ptr_eq(&cached.key.documents, &index.documents)
            && Arc::ptr_eq(&cached.key.folders, &index.folders)
            && cached.key.view == knowledge_ui.sidebar_view
            && cached.key.filter == filter
            && cached.key.collapsed_folders == knowledge_ui.collapsed_folders
            && cached.key.creating_folder == knowledge_ui.creating_folder
            && cached.key.creating_folder_parent == knowledge_ui.creating_folder_parent
        {
            return (index, cached.rows.clone(), cached.item_sizes.clone());
        }
    }
    let mut rows = Vec::new();
    if !filter.is_empty() {
        for document_index in
            knowledge_filtered_document_indices(&index, &knowledge_ui.sidebar_view, &filter)
        {
            rows.push(KnowledgeSidebarRow::Document {
                document_index,
                depth: 0,
            });
        }
    } else {
        if knowledge_ui.creating_folder && knowledge_ui.creating_folder_parent.is_none() {
            rows.push(KnowledgeSidebarRow::CreateFolder { depth: 0 });
        }
        push_knowledge_tree_rows(
            &index,
            &knowledge_ui.collapsed_folders,
            knowledge_ui.creating_folder,
            knowledge_ui.creating_folder_parent.as_deref(),
            "",
            0,
            &mut rows,
        );
    }
    let rows = Rc::new(rows);
    let item_sizes: Rc<Vec<Size<Pixels>>> = Rc::new(
        rows.iter()
            .map(|row| {
                let height = match row {
                    KnowledgeSidebarRow::CreateFolder { .. } => 30.,
                    KnowledgeSidebarRow::Folder { .. }
                    | KnowledgeSidebarRow::Document { .. } => 28.,
                };
                size(px(0.), px(height))
            })
            .collect(),
    );
    *knowledge_ui.knowledge_sidebar_rows_cache.borrow_mut() =
        Some(KnowledgeSidebarRowsCache {
            key: KnowledgeSidebarRowsKey {
                documents: index.documents.clone(),
                folders: index.folders.clone(),
                view: knowledge_ui.sidebar_view.clone(),
                filter,
                collapsed_folders: knowledge_ui.collapsed_folders.clone(),
                creating_folder: knowledge_ui.creating_folder,
                creating_folder_parent: knowledge_ui.creating_folder_parent.clone(),
            },
            rows: rows.clone(),
            item_sizes: item_sizes.clone(),
        });
    (index, rows, item_sizes)
}

fn knowledge_sidebar_view_label(
    state: &AppState,
    knowledge_ui: &KnowledgeUi,
) -> SharedString {
    match &knowledge_ui.sidebar_view {
        KnowledgeSidebarView::All | KnowledgeSidebarView::Search => {
            tr("app.knowledge.sidebar.all_documents")
        }
        KnowledgeSidebarView::BuiltinManual => tr("app.knowledge.sidebar.manual"),
        KnowledgeSidebarView::Recent => tr("app.knowledge.sidebar.recent"),
        KnowledgeSidebarView::Favorites => tr("app.knowledge.sidebar.favorites"),
        KnowledgeSidebarView::Sag => tr("app.knowledge.sidebar.sag_participated"),
        KnowledgeSidebarView::Folder(folder_id) => {
            let name = knowledge_folder_path(&state.knowledge.folders, folder_id);
            if name.is_empty() {
                tr("app.knowledge.sidebar.all_documents")
            } else {
                SharedString::from(name)
            }
        }
    }
}

fn knowledge_sidebar_triangle(
    id: &'static str,
    icon: AppIcon,
    tooltip: SharedString,
    colors: UiColors,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .aria_label(tooltip.clone())
        .size(px(24.))
        .flex_none()
        .rounded(colors.radius)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(colors.hover))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(app_icon(icon, 13., colors.muted))
}

fn knowledge_sidebar_doc_row(
    document: &fluxdb_core::KnowledgeDocumentSummary,
    indent: f32,
    selected: bool,
    dirty: bool,
    drag_hover: Option<KnowledgeDropPosition>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let id = document.id.clone();
    let debug_id = document.id.clone();
    let delete_id = document.id.clone();
    let delete_debug_id = document.id.clone();
    let sag_id = document.id.clone();
    let sag_debug_id = document.id.clone();
    let sag_enabled = document.sag_enabled;
    let drag_id = document.id.clone();
    let drag_hover_id = document.id.clone();
    let drop_id = document.id.clone();
    let delete_button_id = SharedString::from(format!(
        "knowledge-sidebar-doc-delete-{}",
        document.id
    ));
    let delete_tooltip = tr("app.knowledge.toolbar.delete");
    let sag_button_id = SharedString::from(format!(
        "knowledge-sidebar-doc-sag-{}",
        document.id
    ));
    let sag_tooltip = if sag_enabled {
        tr("app.knowledge.toolbar.remove_sag")
    } else {
        tr("app.knowledge.toolbar.add_sag")
    };
    let group = SharedString::from(format!("knowledge-sidebar-doc-group-{}", document.id));
    let dot_color = if selected && dirty {
        colors.warning
    } else {
        colors.success
    };
    div()
        .id(SharedString::from(format!(
            "knowledge-sidebar-doc-{}",
            document.id
        )))
        .debug_selector(move || format!("knowledge-sidebar-doc-{debug_id}"))
        .w_full()
        .h(px(26.))
        .mx_1()
        .pl(px(indent))
        .pr_2()
        .rounded(colors.radius_lg)
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .group(group.clone())
        .when(selected, |this| this.bg(colors.tree_selected))
        .hover(move |style| style.bg(colors.hover))
        .when_some(drag_hover, |this, position| match position {
            KnowledgeDropPosition::Before | KnowledgeDropPosition::Inside => {
                this.border_t_1().border_color(colors.info)
            }
            KnowledgeDropPosition::After => this.border_b_1().border_color(colors.info),
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.open_knowledge_document(&id, window, cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .flex()
                .justify_center()
                .child(app_icon(
                    knowledge_icon_for_document_kind(document.kind),
                    13.,
                    if selected { colors.text } else { colors.muted },
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(13.))
                .font_weight(if selected {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(colors.text)
                .child(document.title.clone()),
        )
        .when(document.favorite, |this| {
            this.child(app_icon(AppIcon::Star, 12., colors.warning))
        })
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .opacity(0.)
                        .group_hover(group, |style| style.opacity(1.))
                        .child(
                            div()
                                .id(sag_button_id)
                                .debug_selector(move || {
                                    format!("knowledge-sidebar-doc-sag-{sag_debug_id}")
                                })
                                .aria_label(sag_tooltip.clone())
                                .size(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(colors.radius)
                                .cursor_pointer()
                                .hover(move |style| style.bg(colors.border))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(sag_tooltip.clone()).build(window, cx)
                                })
                                .child(app_icon(
                                    AppIcon::Sparkles,
                                    12.,
                                    if sag_enabled { colors.muted } else { colors.info },
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        let enabled = !sag_enabled;
                                        let event = this.dispatch(
                                            AppCommand::SetKnowledgeDocumentSag {
                                                id: sag_id.clone(),
                                                enabled,
                                            },
                                            cx,
                                        );
                                        if matches!(event, AppEvent::Failed(_)) {
                                            this.show_message(
                                                tr("app.knowledge.message.sag_update_failed")
                                                    .as_ref(),
                                                AppMessageKind::Error,
                                                cx,
                                            );
                                        } else {
                                            let message = if enabled {
                                                tr("app.knowledge.message.sag_added")
                                            } else {
                                                tr("app.knowledge.message.sag_removed")
                                            };
                                            this.show_message(
                                                message.as_ref(),
                                                AppMessageKind::Success,
                                                cx,
                                            );
                                        }
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .id(delete_button_id)
                                .debug_selector(move || {
                                    format!("knowledge-sidebar-doc-delete-{delete_debug_id}")
                                })
                                .aria_label(delete_tooltip.clone())
                                .size(px(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(colors.radius)
                                .cursor_pointer()
                                .hover(move |style| style.bg(colors.border))
                                .tooltip(move |window, cx| {
                                    Tooltip::new(delete_tooltip.clone()).build(window, cx)
                                })
                                .child(app_icon(AppIcon::Trash, 12., colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.request_knowledge_delete(delete_id.clone(), cx);
                                        cx.stop_propagation();
                                    }),
                                ),
                        ),
                )
                .child(
                    div()
                        .size(px(7.))
                        .flex_none()
                        .rounded_full()
                        .bg(dot_color),
                ),
        )
        .on_drag(
            DraggedKnowledgeNode {
                id: drag_id,
                kind: KnowledgeNodeKind::Document,
            },
            |drag, _, _, cx| {
                cx.stop_propagation();
                cx.new(|_| drag.clone())
            },
        )
        .drag_over::<DraggedKnowledgeNode>(|style, _, _, _| style)
        .on_drag_move(
            cx.listener(
                move |this, event: &DragMoveEvent<DraggedKnowledgeNode>, _, cx| {
                    if event.drag(cx).id == drag_hover_id {
                        return;
                    }
                    let ratio = (f32::from(event.event.position.y)
                        - f32::from(event.bounds.origin.y))
                        / f32::from(event.bounds.size.height).max(1.);
                    let position = if ratio < 0.5 {
                        KnowledgeDropPosition::Before
                    } else {
                        KnowledgeDropPosition::After
                    };
                    this.knowledge_ui.drag_hover =
                        Some((drag_hover_id.clone(), position));
                    cx.notify();
                },
            ),
        )
        .on_drop(cx.listener(
            move |this, drag: &DraggedKnowledgeNode, _, cx| {
                let position = this
                    .knowledge_ui
                    .drag_hover
                    .as_ref()
                    .filter(|(id, _)| id == &drop_id)
                    .map(|(_, position)| *position)
                    .unwrap_or(KnowledgeDropPosition::After);
                this.knowledge_ui.drag_hover = None;
                this.drop_knowledge_node(drag, Some(drop_id.clone()), position, cx);
                cx.stop_propagation();
            },
        ))
}

fn knowledge_sidebar_inline_name_input(input: &Entity<InputState>, colors: UiColors) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .h(px(24.))
        .px_1()
        .rounded(colors.radius)
        .border_1()
        .border_color(colors.warning)
        .bg(colors.input_bg)
        .flex()
        .items_center()
        .child(Input::new(input).xsmall().appearance(false))
}

fn knowledge_sidebar_inline_name_action(
    label: SharedString,
    selector: String,
    colors: UiColors,
    on_click: impl Fn(&mut NavicatMain, &mut Context<NavicatMain>) + 'static,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .debug_selector(move || selector.clone())
        .flex_none()
        .cursor_pointer()
        .text_size(ui_text_size(10.5))
        .text_color(colors.muted)
        .hover(move |style| style.text_color(colors.text))
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                on_click(this, cx);
                cx.stop_propagation();
            }),
        )
}

fn knowledge_sidebar_folder_create_row(
    knowledge_ui: &KnowledgeUi,
    depth: usize,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .debug_selector(|| "knowledge-sidebar-folder-create-row".into())
        .w_full()
        .h(px(28.))
        .mx_1()
        .pl(px(22.0 + depth as f32 * 16.0))
        .pr_1()
        .flex()
        .items_center()
        .gap_1()
        .child(app_icon(AppIcon::Folder, 13., colors.warning))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h(px(26.))
                .px_2()
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .bg(colors.input_bg)
                .flex()
                .items_center()
                .child(
                    Input::new(&knowledge_ui.folder_name_input)
                        .appearance(false)
                        .focus_bordered(false)
                        .w_full()
                        .h_full()
                        .text_size(ui_text_size(13.)),
                ),
        )
        .child(
            knowledge_sidebar_triangle(
                "knowledge-folder-create-confirm",
                AppIcon::Check,
                tr("app.knowledge.sidebar.new_folder_confirm"),
                colors,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.submit_knowledge_folder(window, cx);
                    cx.stop_propagation();
                }),
            ),
        )
        .child(
            knowledge_sidebar_triangle(
                "knowledge-folder-create-cancel",
                AppIcon::Close,
                tr("app.knowledge.sidebar.new_folder_cancel"),
                colors,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.cancel_knowledge_folder_create(window, cx);
                    cx.stop_propagation();
                }),
            ),
        )
}

#[allow(clippy::too_many_arguments)]
fn knowledge_sidebar_folder_row(
    folder: &fluxdb_core::KnowledgeFolder,
    knowledge_ui: &KnowledgeUi,
    depth: usize,
    collapsed: bool,
    selected: bool,
    count: usize,
    drag_hover: Option<KnowledgeDropPosition>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let folder_id = folder.id.clone();
    let indent = 22.0 + depth as f32 * 16.0;
    let toggle_id = folder_id.clone();
    let select_id = folder_id.clone();
    let selector_id = folder_id.clone();
    let menu_id = folder_id.clone();
    let button_menu_id = folder_id.clone();
    let button_menu_selector_id = folder_id.clone();
    let plus_id = folder_id.clone();
    let button_plus_id = folder_id.clone();
    let drag_id = folder_id.clone();
    let drag_hover_id = folder_id.clone();
    let drop_id = folder_id.clone();
    let is_renaming = knowledge_ui.renaming_folder.as_deref() == Some(folder_id.as_str());
    let rename_confirm_id = folder_id.clone();
    let rename_cancel_id = folder_id.clone();
    let group = SharedString::from(format!("knowledge-sidebar-folder-group-{folder_id}"));
    let row = div()
        .id(SharedString::from(format!(
            "knowledge-sidebar-folder-{folder_id}"
        )))
        .debug_selector(move || format!("knowledge-sidebar-folder-{selector_id}"))
        .w_full()
        .h(px(26.))
        .mx_1()
        .pl(px(indent))
        .pr_1()
        .rounded(colors.radius_lg)
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .group(group.clone())
        .when(selected, |this| this.bg(colors.tree_selected))
        .hover(move |style| style.bg(colors.hover))
        .when_some(drag_hover, |this, position| match position {
            KnowledgeDropPosition::Before => this.border_t_1().border_color(colors.info),
            KnowledgeDropPosition::After => this.border_b_1().border_color(colors.info),
            KnowledgeDropPosition::Inside => this
                .bg(colors.tree_selected)
                .border_1()
                .border_color(colors.info),
        })
        .when(!is_renaming, |this| {
            this.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.knowledge_ui.folder_menu = None;
                    this.knowledge_ui.sidebar_view =
                        KnowledgeSidebarView::Folder(select_id.clone());
                    this.knowledge_ui.show_list = true;
                    this.knowledge_ui.collapsed_folders.remove(&select_id);
                    this.dispatch(
                        AppCommand::SetKnowledgeMode {
                            mode: KnowledgeMode::Document,
                        },
                        cx,
                    );
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.knowledge_ui.folder_menu = Some(KnowledgeFolderMenu {
                    position: event.position,
                    folder_id: menu_id.clone(),
                    submenu_open: false,
                });
                cx.stop_propagation();
                cx.notify();
            }),
        );
    let row = row
        .child(
            div()
                .id(SharedString::from(format!(
                    "knowledge-sidebar-folder-toggle-{folder_id}"
                )))
                .w(px(18.))
                .h_full()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(app_icon(
                    if collapsed {
                        AppIcon::ChevronRight
                    } else {
                        AppIcon::ChevronDown
                    },
                    12.,
                    colors.muted,
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if !this.knowledge_ui.collapsed_folders.remove(&toggle_id) {
                            this.knowledge_ui.collapsed_folders.insert(toggle_id.clone());
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ),
        )
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .flex()
                .justify_center()
                .child(app_icon(AppIcon::Folder, 13., colors.warning)),
        );
    let row = if is_renaming {
        row.child(knowledge_sidebar_inline_name_input(
            &knowledge_ui.rename_folder_input,
            colors,
        ))
        .child(knowledge_sidebar_inline_name_action(
            tr("app.knowledge.folder.inline_confirm"),
            format!("knowledge-sidebar-folder-rename-confirm-{rename_confirm_id}"),
            colors,
            |this, cx| this.confirm_knowledge_folder_rename(cx),
            cx,
        ))
        .child(knowledge_sidebar_inline_name_action(
            tr("app.common.cancel"),
            format!("knowledge-sidebar-folder-rename-cancel-{rename_cancel_id}"),
            colors,
            |this, cx| this.cancel_knowledge_folder_rename(cx),
            cx,
        ))
    } else {
        row.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(13.))
                .font_weight(if selected {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(colors.text)
                .child(folder.name.clone()),
        )
        .child(
            div()
                .flex_none()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(count.to_string()),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_0p5()
                .opacity(0.)
                .group_hover(group, |style| style.opacity(1.))
                .child(
                    div()
                        .debug_selector(move || {
                            format!("knowledge-sidebar-folder-new-{button_plus_id}")
                        })
                        .size(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(colors.radius)
                        .hover(move |style| style.bg(colors.border))
                        .child(app_icon(AppIcon::Plus, 12., colors.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.knowledge_ui.folder_menu = None;
                                this.open_knowledge_new_document_modal(
                                    KnowledgeDocumentKind::Markdown,
                                    Some(plus_id.clone()),
                                    window,
                                    cx,
                                );
                                cx.stop_propagation();
                            }),
                        ),
                )
                .child(
                    div()
                        .debug_selector(move || {
                            format!(
                                "knowledge-sidebar-folder-menu-{button_menu_selector_id}"
                            )
                        })
                        .size(px(20.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(colors.radius)
                        .hover(move |style| style.bg(colors.border))
                        .child(app_icon(AppIcon::List, 12., colors.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.knowledge_ui.folder_menu =
                                    Some(KnowledgeFolderMenu {
                                        position: event.position,
                                        folder_id: button_menu_id.clone(),
                                        submenu_open: false,
                                    });
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                ),
        )
    };
    row.on_drag(
        DraggedKnowledgeNode {
            id: drag_id,
            kind: KnowledgeNodeKind::Folder,
        },
        |drag, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| drag.clone())
        },
    )
    .drag_over::<DraggedKnowledgeNode>(|style, _, _, _| style)
    .on_drag_move(
        cx.listener(
            move |this, event: &DragMoveEvent<DraggedKnowledgeNode>, _, cx| {
                if event.drag(cx).id == drag_hover_id {
                    return;
                }
                let ratio = (f32::from(event.event.position.y)
                    - f32::from(event.bounds.origin.y))
                    / f32::from(event.bounds.size.height).max(1.);
                let position = if (0.3..0.7).contains(&ratio) {
                    KnowledgeDropPosition::Inside
                } else if ratio < 0.5 {
                    KnowledgeDropPosition::Before
                } else {
                    KnowledgeDropPosition::After
                };
                this.knowledge_ui.drag_hover = Some((drag_hover_id.clone(), position));
                cx.notify();
            },
        ),
    )
    .on_drop(cx.listener(
        move |this, drag: &DraggedKnowledgeNode, _, cx| {
            let position = this
                .knowledge_ui
                .drag_hover
                .as_ref()
                .filter(|(id, _)| id == &drop_id)
                .map(|(_, position)| *position)
                .unwrap_or(KnowledgeDropPosition::After);
            this.knowledge_ui.drag_hover = None;
            this.drop_knowledge_node(drag, Some(drop_id.clone()), position, cx);
            cx.stop_propagation();
        },
    ))
}

struct KnowledgeSidebarNavItem {
    view: KnowledgeSidebarView,
    id: &'static str,
    icon: AppIcon,
    label: SharedString,
    count: Option<usize>,
}

fn knowledge_sidebar_nav_row(
    item: KnowledgeSidebarNavItem,
    selected: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let id = item.id;
    let view = item.view.clone();
    let search_mode = matches!(view, KnowledgeSidebarView::Search);
    let manual_mode = matches!(view, KnowledgeSidebarView::BuiltinManual);
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .h(px(26.))
        .mx_1()
        .pl(px(22.))
        .pr_2()
        .rounded(colors.radius_lg)
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .when(selected, |this| this.bg(colors.tree_selected))
        .hover(move |style| style.bg(colors.hover))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                if search_mode {
                    this.knowledge_ui.sidebar_view = KnowledgeSidebarView::Search;
                    this.knowledge_ui.show_list = false;
                    this.dispatch(
                        AppCommand::SetKnowledgeMode {
                            mode: KnowledgeMode::Search,
                        },
                        cx,
                    );
                } else if manual_mode {
                    this.open_knowledge_document(
                        fluxdb_core::BUILTIN_USER_GUIDE_ID,
                        window,
                        cx,
                    );
                } else {
                    this.knowledge_ui.sidebar_view = view.clone();
                    this.knowledge_ui.show_list = true;
                    this.dispatch(
                        AppCommand::SetKnowledgeMode {
                            mode: KnowledgeMode::Document,
                        },
                        cx,
                    );
                }
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .flex()
                .justify_center()
                .child(app_icon(
                    item.icon,
                    13.,
                    if selected { colors.text } else { colors.muted },
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(13.))
                .font_weight(if selected {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(colors.text)
                .child(item.label),
        )
        .when_some(item.count, |this, count| {
            this.child(
                div()
                    .flex_none()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(count.to_string()),
            )
        })
}

fn knowledge_sidebar(
    compact: bool,
    connection_browser_width: f32,
    state: &AppState,
    knowledge_ui: &KnowledgeUi,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    let knowledge = &state.knowledge;
    let accent = colors.warning;
    let filter = knowledge_ui.sidebar_filter.trim().to_lowercase();
    let index = knowledge_index_for(knowledge, &knowledge_ui.knowledge_index_cache);
    let recent_count = index.documents.len().min(5);
    let favorite_count = index.favorite_count;
    let doc_count = index.documents.len();
    let sag_count = index.sag_indices.len();

    let mut tree = div()
        .id("knowledge-sidebar-tree")
        .flex_1()
        .min_h(px(0.))
        .overflow_hidden()
        .pt(px(4.))
        .pb(px(8.))
        .flex()
        .flex_col()
        .gap_0p5()
        .drag_over::<DraggedKnowledgeNode>(|style, _, _, _| style)
        .on_drop(cx.listener(|this, drag: &DraggedKnowledgeNode, _, cx| {
            this.knowledge_ui.drag_hover = None;
            this.drop_knowledge_node(drag, None, KnowledgeDropPosition::After, cx);
            cx.stop_propagation();
        }))
        .child(
            div()
                .h(px(30.))
                .mx_1()
                .pl(px(10.))
                .pr_2()
                .rounded(colors.radius_lg)
                .border_l(px(4.))
                .border_color(accent)
                .bg(colors.tree_selected)
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.knowledge_ui.sidebar_view = KnowledgeSidebarView::All;
                        this.knowledge_ui.show_list = true;
                        this.dispatch(
                            AppCommand::SetKnowledgeMode {
                                mode: KnowledgeMode::Document,
                            },
                            cx,
                        );
                        cx.notify();
                    }),
                )
                .child(
                    div()
                        .size(px(20.))
                        .flex_none()
                        .rounded(px(6.))
                        .bg(colors.panel_alt)
                        .border_1()
                        .border_color(colors.border_soft)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(app_icon(AppIcon::BookOpen, 12., colors.text)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(tr("app.knowledge.sidebar.group")),
                )
                .child(
                    div()
                        .size(px(7.))
                        .flex_none()
                        .rounded_full()
                        .bg(gpui::rgb(0x16a34a)),
                ),
        );

    for (view, id, icon, label, count) in [
        (
            KnowledgeSidebarView::BuiltinManual,
            "knowledge-nav-manual",
            AppIcon::BookOpen,
            tr("app.knowledge.sidebar.manual"),
            None,
        ),
        (
            KnowledgeSidebarView::All,
            "knowledge-nav-documents",
            AppIcon::List,
            tr("app.knowledge.sidebar.all_documents"),
            Some(doc_count),
        ),
        (
            KnowledgeSidebarView::Recent,
            "knowledge-nav-recent",
            AppIcon::Clock,
            tr("app.knowledge.sidebar.recent"),
            Some(recent_count),
        ),
        (
            KnowledgeSidebarView::Favorites,
            "knowledge-nav-favorites",
            AppIcon::Star,
            tr("app.knowledge.sidebar.favorites"),
            Some(favorite_count),
        ),
        (
            KnowledgeSidebarView::Sag,
            "knowledge-nav-sag",
            AppIcon::Sparkles,
            tr("app.knowledge.sidebar.sag_participated"),
            Some(sag_count),
        ),
        (
            KnowledgeSidebarView::Search,
            "knowledge-nav-search",
            AppIcon::Wand,
            tr("app.knowledge.sidebar.sag_search"),
            None,
        ),
    ] {
        let search_mode = matches!(view, KnowledgeSidebarView::Search);
        let manual_mode = matches!(view, KnowledgeSidebarView::BuiltinManual);
        let selected = search_mode && knowledge.mode == KnowledgeMode::Search
            || manual_mode
                && knowledge.mode == KnowledgeMode::Document
                && !knowledge_ui.show_list
                && knowledge.selected_id.as_deref()
                    == Some(fluxdb_core::BUILTIN_USER_GUIDE_ID)
            || !search_mode
                && !manual_mode
                && knowledge.mode == KnowledgeMode::Document
                && knowledge_ui.show_list
                && knowledge_ui.sidebar_view == view;
        tree = tree.child(knowledge_sidebar_nav_row(
            KnowledgeSidebarNavItem {
                view,
                id,
                icon,
                label,
                count,
            },
            selected,
            colors,
            cx,
        ));
    }

    tree = tree.child(
        div()
            .h(px(1.))
            .mx_2()
            .my(px(6.))
            .flex_none()
            .bg(colors.border),
    );

    let (_, rows, item_sizes) = knowledge_sidebar_rows(knowledge, knowledge_ui);
    let rows_empty = rows.is_empty();
    let sidebar_scroll = knowledge_ui.knowledge_sidebar_scroll.clone();
    let list_rows = rows.clone();
    let list_index = index.clone();
    let virtual_tree = v_virtual_list(
        cx.entity(),
        "knowledge-sidebar-vlist",
        item_sizes,
        move |this, range, _window, cx| {
            let knowledge = &this.controller.state().knowledge;
            range
                .map(|ix| match &list_rows[ix] {
                    KnowledgeSidebarRow::CreateFolder { depth } => {
                        knowledge_sidebar_folder_create_row(
                            &this.knowledge_ui,
                            *depth,
                            colors,
                            cx,
                        )
                        .into_any_element()
                    }
                    KnowledgeSidebarRow::Document {
                        document_index,
                        depth,
                    } => {
                        let document = &list_index.documents[*document_index];
                        let selected = knowledge.mode == KnowledgeMode::Document
                            && !this.knowledge_ui.show_list
                            && knowledge.selected_id.as_deref() == Some(document.id.as_str());
                        let drag_hover = this
                            .knowledge_ui
                            .drag_hover
                            .as_ref()
                            .filter(|(id, _)| id == &document.id)
                            .map(|(_, position)| *position);
                        knowledge_sidebar_doc_row(
                            document,
                            22.0 + *depth as f32 * 16.0,
                            selected,
                            knowledge.dirty,
                            drag_hover,
                            colors,
                            cx,
                        )
                        .into_any_element()
                    }
                    KnowledgeSidebarRow::Folder {
                        folder_index,
                        depth,
                        collapsed,
                        count,
                    } => {
                        let folder = &list_index.folders[*folder_index];
                        let selected = knowledge.mode == KnowledgeMode::Document
                            && this.knowledge_ui.show_list
                            && this.knowledge_ui.sidebar_view
                                == KnowledgeSidebarView::Folder(folder.id.clone());
                        let drag_hover = this
                            .knowledge_ui
                            .drag_hover
                            .as_ref()
                            .filter(|(id, _)| id == &folder.id)
                            .map(|(_, position)| *position);
                        knowledge_sidebar_folder_row(
                            folder,
                            &this.knowledge_ui,
                            *depth,
                            *collapsed,
                            selected,
                            *count,
                            drag_hover,
                            colors,
                            cx,
                        )
                        .into_any_element()
                    }
                })
                .collect()
        },
    )
    .track_scroll(&sidebar_scroll);

    let empty_text = if rows_empty {
        Some(if filter.is_empty() {
            tr("app.knowledge.sidebar.empty")
        } else {
            tr("app.knowledge.sidebar.no_match")
        })
    } else {
        None
    };
    let viewport = div()
        .debug_selector(|| "knowledge-sidebar-tree-viewport".into())
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .when_some(empty_text, |this, text| {
            this.child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(ui_text_size(12.))
                    .text_color(colors.muted)
                    .child(text),
            )
        })
        .when(!rows_empty, |this| {
            this.child(virtual_tree).vertical_scrollbar(&sidebar_scroll)
        });
    tree = tree.child(viewport);

    let filter_input = knowledge_ui.sidebar_filter_input.clone();
    let filter_has_value = !knowledge_ui.sidebar_filter.is_empty();

    div()
        .debug_selector(|| "knowledge-sidebar".into())
        .relative()
        .w(px(if compact {
            connection_browser_width.min(260.)
        } else {
            connection_browser_width
        }))
        .h_full()
        .flex_none()
        .bg(colors.sidebar_bg)
        .border_r_1()
        .border_color(colors.border)
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(36.))
                .flex_none()
                .px_2()
                .border_b_1()
                .border_color(colors.border)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(tr("app.knowledge.sidebar.title")),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .child(
                            sidebar_title_button(
                                AppIcon::Folder,
                                tr("app.knowledge.sidebar.new_folder"),
                                false,
                                colors,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.begin_knowledge_folder_create(window, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                        )
                        .child(
                            sidebar_title_button(
                                AppIcon::Refresh,
                                tr("app.knowledge.sidebar.refresh"),
                                false,
                                colors,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.dispatch(AppCommand::RefreshKnowledgeDocuments, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            sidebar_title_button(
                                AppIcon::Plus,
                                tr("app.knowledge.sidebar.new_note"),
                                false,
                                colors,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    this.create_knowledge_document(
                                        KnowledgeDocumentKind::Markdown,
                                        window,
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            ),
                        ),
                ),
        )
        .child(
            div()
                .p_2()
                .flex_none()
                .border_b_1()
                .border_color(colors.border)
                .child(
                    div()
                        .h(px(34.))
                        .rounded(colors.radius_lg)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.input_bg)
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_color(colors.muted)
                        .child(app_icon(AppIcon::Search, 16., colors.muted))
                        .child(
                            Input::new(&knowledge_ui.sidebar_filter_input)
                                .appearance(false)
                                .focus_bordered(false)
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .text_size(ui_text_size(13.)),
                        )
                        .when(filter_has_value, |this| {
                            this.child(
                                div()
                                    .id("knowledge-sidebar-filter-clear")
                                    .size(px(20.))
                                    .rounded(colors.radius)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(colors.hover))
                                    .child(app_icon(AppIcon::Close, 13., colors.muted))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            filter_input.update(cx, |input, cx| {
                                                input.set_value("", window, cx);
                                            });
                                            this.knowledge_ui.sidebar_filter.clear();
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    ),
                            )
                        }),
                ),
        )
        .child(tree)
        .child(
            div()
                .flex_none()
                .p_2()
                .border_t_1()
                .border_color(colors.border)
                .bg(colors.sidebar_bg)
                .child(
                    Button::new("knowledge-sidebar-new-note")
                        .small()
                        .w_full()
                        .rounded(colors.radius_lg)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .child(app_icon(AppIcon::Plus, 14., colors.text))
                                .child(tr("app.knowledge.sidebar.new_note")),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.create_knowledge_document(
                                KnowledgeDocumentKind::Markdown,
                                window,
                                cx,
                            );
                        })),
                ),
        )
        .child(connection_browser_resize_handle(
            connection_browser_width,
            colors,
            cx,
        ))
}

impl NavicatMain {
    fn drop_knowledge_node(
        &mut self,
        drag: &DraggedKnowledgeNode,
        target_id: Option<String>,
        position: KnowledgeDropPosition,
        cx: &mut Context<Self>,
    ) {
        let event = self.dispatch(
            AppCommand::MoveKnowledgeNode {
                id: drag.id.clone(),
                kind: drag.kind,
                target_id: target_id.clone(),
                position,
            },
            cx,
        );
        if matches!(event, AppEvent::Failed(_)) {
            self.show_message(
                tr("app.knowledge.message.move_failed").as_ref(),
                AppMessageKind::Error,
                cx,
            );
            return;
        }
        if position == KnowledgeDropPosition::Inside
            && let Some(target_id) = target_id
        {
            self.knowledge_ui.collapsed_folders.remove(&target_id);
        }
        cx.notify();
    }
}
