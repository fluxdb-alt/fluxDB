// 个人知识库应用状态：文档草稿、Notebook 单元格与本地检索结果。
//
// 这里只保存业务状态；文档正文与索引由存储层持久化，SQL 单元格由后台执行后回写。


#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KnowledgeMode {
    #[default]
    Document,
    Search,
}

/// 知识库侧边栏可拖拽节点类型。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KnowledgeNodeKind {
    Folder,
    Document,
}

/// 拖拽落点：目标前 / 拖入文件夹 / 目标后。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KnowledgeDropPosition {
    Before,
    Inside,
    After,
}

/// 同一父级下的侧边栏条目：文件夹与文档共用排序序列。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KnowledgeTreeEntry {
    Folder(String),
    Document(String),
}

impl KnowledgeTreeEntry {
    pub fn id(&self) -> &str {
        match self {
            Self::Folder(id) | Self::Document(id) => id,
        }
    }

    pub fn kind(&self) -> KnowledgeNodeKind {
        match self {
            Self::Folder(_) => KnowledgeNodeKind::Folder,
            Self::Document(_) => KnowledgeNodeKind::Document,
        }
    }
}

/// 按 sort_order 汇总某父级下的文件夹与文档；同序号按显示名称兜底。
pub fn knowledge_tree_entries(
    folders: &[fluxdb_core::KnowledgeFolder],
    documents: &[fluxdb_core::KnowledgeDocumentSummary],
    parent_id: Option<&str>,
) -> Vec<KnowledgeTreeEntry> {
    let mut entries: Vec<(i64, String, String, KnowledgeTreeEntry)> = Vec::new();
    for folder in folders
        .iter()
        .filter(|folder| folder.parent_id.as_deref() == parent_id)
    {
        entries.push((
            folder.sort_order,
            folder.name.clone(),
            folder.id.clone(),
            KnowledgeTreeEntry::Folder(folder.id.clone()),
        ));
    }
    for document in documents
        .iter()
        .filter(|document| document.folder_id.as_deref() == parent_id)
    {
        entries.push((
            document.sort_order,
            document.title.clone(),
            document.id.clone(),
            KnowledgeTreeEntry::Document(document.id.clone()),
        ));
    }
    entries.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    entries.into_iter().map(|(_, _, _, entry)| entry).collect()
}

/// 同父级末尾的下一个排序序号；文件夹与文档共用序列。
pub fn knowledge_next_sibling_order(
    folders: &[fluxdb_core::KnowledgeFolder],
    documents: &[fluxdb_core::KnowledgeDocumentSummary],
    parent_id: Option<&str>,
) -> i64 {
    folders
        .iter()
        .filter(|folder| folder.parent_id.as_deref() == parent_id)
        .map(|folder| folder.sort_order)
        .chain(
            documents
                .iter()
                .filter(|document| document.folder_id.as_deref() == parent_id)
                .map(|document| document.sort_order),
        )
        .max()
        .map(|order| order + 1)
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeCellState {
    pub id: String,
    pub kind: KnowledgeCellKind,
    pub source: String,
    pub running: bool,
    pub result: Option<QueryExecutionResult>,
    pub error: Option<UserFacingError>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeState {
    /// `Arc` 使渲染期状态快照克隆只增加引用计数，避免每帧复制整份文档/文件夹列表。
    pub documents: Arc<Vec<KnowledgeDocumentSummary>>,
    pub folders: Arc<Vec<fluxdb_core::KnowledgeFolder>>,
    pub selected_id: Option<String>,
    pub document: Option<KnowledgeDocument>,
    pub draft_title: String,
    /// 用 `Arc<str>` 使得渲染期快照克隆只增加引用计数，避免每帧复制整篇正文。
    pub draft_content: Arc<str>,
    pub cells: Vec<KnowledgeCellState>,
    pub notebook_connection_id: Option<ConnectionId>,
    pub mode: KnowledgeMode,
    pub search_query: String,
    pub search_results: Vec<KnowledgeSearchHit>,
    pub search_performed: bool,
    /// 检索 generation：用于丢弃已过期查询的后台结果。
    pub search_generation: u64,
    /// 决策模型深度检索进行中。
    pub searching: bool,
    pub loading: bool,
    pub saving: bool,
    pub dirty: bool,
    /// 新建但尚未落库的文档草稿；首次保存时才写入文档与 SAG 索引。
    pub is_new: bool,
    /// 新草稿是否已在新建弹框中明确选择过保存路径（包括根级）。
    pub draft_folder_explicit: bool,
    pub error: Option<UserFacingError>,
}

impl Default for KnowledgeState {
    fn default() -> Self {
        Self {
            documents: Arc::new(Vec::new()),
            folders: Arc::new(Vec::new()),
            selected_id: None,
            document: None,
            draft_title: String::new(),
            draft_content: Arc::from(""),
            cells: Vec::new(),
            notebook_connection_id: None,
            mode: KnowledgeMode::Document,
            search_query: String::new(),
            search_results: Vec::new(),
            search_performed: false,
            search_generation: 0,
            searching: false,
            loading: false,
            saving: false,
            dirty: false,
            is_new: false,
            draft_folder_explicit: false,
            error: None,
        }
    }
}

impl KnowledgeState {
    /// 把已加载文档展开为 Markdown 草稿，并从正文解析 Notebook 的 SQL 代码块。
    ///
    /// 正文只保留在 `draft_content`；`document` 仅作元数据快照，避免状态里存两份全文
    /// 以及渲染期快照克隆整篇正文。
    pub fn apply_document(&mut self, mut document: KnowledgeDocument) {
        let kind = document.kind;
        self.draft_title = document.title.clone();
        self.draft_content = match kind {
            KnowledgeDocumentKind::Markdown => document.content.clone(),
            KnowledgeDocumentKind::Notebook => document.notebook_markdown(),
        }
        .into();
        document.content.clear();
        self.selected_id = Some(document.id.clone());
        self.notebook_connection_id = if document.kind == KnowledgeDocumentKind::Notebook {
            document.connection_id
        } else {
            None
        };
        self.document = Some(document);
        self.cells.clear();
        if kind == KnowledgeDocumentKind::Notebook {
            self.sync_notebook_cells();
        }
        self.dirty = false;
        self.is_new = false;
        self.draft_folder_explicit = false;
        self.error = None;
    }

    /// 从 Notebook 的 Markdown 正文重建 SQL 块状态；源码未变的块保留已有运行结果。
    pub fn sync_notebook_cells(&mut self) {
        if self.document_kind() != KnowledgeDocumentKind::Notebook {
            self.cells.clear();
            return;
        }
        let sql_blocks = parse_knowledge_content_blocks(&self.draft_content)
            .into_iter()
            .filter_map(|block| match block {
                KnowledgeContentBlock::Sql(source) => Some(source),
                KnowledgeContentBlock::Markdown(_) => None,
            })
            .collect::<Vec<_>>();
        let mut previous = std::mem::take(&mut self.cells);
        let mut next = Vec::with_capacity(sql_blocks.len());
        for source in sql_blocks {
            if let Some(index) = previous
                .iter()
                .position(|cell| cell.kind == KnowledgeCellKind::Sql && cell.source == source)
            {
                next.push(previous.remove(index));
            } else {
                next.push(KnowledgeCellState {
                    id: new_knowledge_cell_id(),
                    kind: KnowledgeCellKind::Sql,
                    source,
                    running: false,
                    result: None,
                    error: None,
                });
            }
        }
        self.cells = next;
    }

    /// 清空当前文档草稿（丢弃未保存的新文档或删除当前文档后使用）。
    pub fn clear_document(&mut self) {
        self.selected_id = None;
        self.document = None;
        self.draft_title.clear();
        self.draft_content = Arc::from("");
        self.cells.clear();
        self.notebook_connection_id = None;
        self.dirty = false;
        self.is_new = false;
        self.draft_folder_explicit = false;
        self.error = None;
    }

    pub fn document_kind(&self) -> KnowledgeDocumentKind {
        self.document
            .as_ref()
            .map(|document| document.kind)
            .unwrap_or_default()
    }

    /// 参与本地 SAG 检索的文档；「已参与 SAG」与检索范围共用此口径。
    pub fn sag_participating_documents(
        &self,
    ) -> impl Iterator<Item = &fluxdb_core::KnowledgeDocumentSummary> {
        self.documents
            .iter()
            .filter(|document| document.sag_enabled)
    }

    /// 从当前草稿构造待保存文档；Markdown 与 Notebook 正文均保存 Markdown 文本。
    pub fn build_document(
        &self,
        id: String,
        updated_at: i64,
        folder_id: Option<String>,
    ) -> fluxdb_core::Result<KnowledgeDocument> {
        let kind = self.document_kind();
        let title = self.draft_title.trim();
        let title = if title.is_empty() { "未命名文档" } else { title };
        let content = self.draft_content.to_string();
        let favorite = self
            .document
            .as_ref()
            .is_some_and(|document| document.favorite);
        let connection_id = if kind == KnowledgeDocumentKind::Notebook {
            self.notebook_connection_id
        } else {
            None
        };
        Ok(KnowledgeDocument {
            id,
            title: title.to_string(),
            kind,
            content,
            updated_at,
            folder_id,
            favorite,
            connection_id,
        })
    }
}

/// 新建 Notebook SQL 块状态的唯一 ID。
pub fn new_knowledge_cell_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod knowledge_notebook_state_tests {
    use super::*;

    fn notebook_state(content: &str) -> KnowledgeState {
        let mut state = KnowledgeState::default();
        state.apply_document(KnowledgeDocument {
            id: "doc".into(),
            title: "nb".into(),
            kind: KnowledgeDocumentKind::Notebook,
            content: content.into(),
            updated_at: 0,
            folder_id: None,
            favorite: false,
            connection_id: None,
        });
        state
    }

    #[test]
    fn notebook_cells_follow_markdown_sql_blocks_and_keep_results_for_unchanged_source() {
        let legacy = KnowledgeDocument::encode_notebook_cells(&[
            fluxdb_core::KnowledgeCell {
                id: "legacy".into(),
                kind: KnowledgeCellKind::Sql,
                source: "SELECT 1".into(),
            },
        ])
        .expect("encode");
        let mut state = notebook_state(&legacy);
        assert_eq!(state.draft_content.as_ref(), "```sql\nSELECT 1\n```");
        assert_eq!(state.cells.len(), 1);
        let first_id = state.cells[0].id.clone();

        state.draft_content = "note\n\n```sql\nSELECT 1\n```\n\n```sql\nSELECT 2\n```".into();
        state.sync_notebook_cells();
        assert_eq!(state.cells.len(), 2);
        assert_eq!(state.cells[0].id, first_id);

        state.draft_content = "note\n\n```sql\nSELECT 3\n```".into();
        state.sync_notebook_cells();
        assert_eq!(state.cells.len(), 1);
        assert_ne!(state.cells[0].id, first_id);
    }

    #[test]
    fn apply_document_keeps_body_only_in_draft_content() {
        let state = notebook_state("```sql\nSELECT 1\n```");
        let document = state.document.as_ref().expect("document metadata");
        assert!(document.content.is_empty());
        assert_eq!(state.draft_content.as_ref(), "```sql\nSELECT 1\n```");
        assert_eq!(
            state
                .build_document("doc".into(), 0, None)
                .expect("build document")
                .content,
            "```sql\nSELECT 1\n```"
        );
    }
}
