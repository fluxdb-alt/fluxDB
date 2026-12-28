// 个人知识库控制器：文档 CRUD、Notebook 单元格与本地检索编排。
//
// UI 只发 AppCommand；SQLite 读写都在控制器侧完成，文档正文不进入日志或事件快照。

use fluxdb_storage::knowledge_store;

fn knowledge_folder_subtree(
    folders: &[fluxdb_core::KnowledgeFolder],
    root: &str,
) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::from([root.to_string()]);
    let mut changed = true;
    while changed {
        changed = false;
        for folder in folders {
            if folder
                .parent_id
                .as_deref()
                .is_some_and(|parent| ids.contains(parent))
                && ids.insert(folder.id.clone())
            {
                changed = true;
            }
        }
    }
    ids
}

/// 把同父级目标顺序展开成需要落库的父级/排序更新；只记录实际变化的节点。
fn knowledge_append_layout_updates(
    folders: &[fluxdb_core::KnowledgeFolder],
    documents: &[fluxdb_core::KnowledgeDocumentSummary],
    parent_id: Option<&str>,
    order: &[KnowledgeTreeEntry],
    moved: (KnowledgeNodeKind, &str),
    folder_updates: &mut Vec<(String, Option<String>, i64)>,
    document_updates: &mut Vec<(String, Option<String>, i64)>,
) {
    for (index, entry) in order.iter().enumerate() {
        let sort_order = index as i64;
        match entry {
            KnowledgeTreeEntry::Folder(folder_id) => {
                let Some(folder) = folders.iter().find(|folder| &folder.id == folder_id) else {
                    continue;
                };
                let is_moved = moved.0 == KnowledgeNodeKind::Folder && moved.1 == folder_id;
                let parent = if is_moved {
                    parent_id.map(str::to_string)
                } else {
                    folder.parent_id.clone()
                };
                if is_moved || folder.parent_id != parent || folder.sort_order != sort_order {
                    folder_updates.push((folder_id.clone(), parent, sort_order));
                }
            }
            KnowledgeTreeEntry::Document(document_id) => {
                let Some(document) = documents
                    .iter()
                    .find(|document| &document.id == document_id)
                else {
                    continue;
                };
                let is_moved = moved.0 == KnowledgeNodeKind::Document && moved.1 == document_id;
                let folder_id = if is_moved {
                    parent_id.map(str::to_string)
                } else {
                    document.folder_id.clone()
                };
                if is_moved || document.folder_id != folder_id || document.sort_order != sort_order {
                    document_updates.push((document_id.clone(), folder_id, sort_order));
                }
            }
        }
    }
}

fn knowledge_is_builtin(id: &str) -> bool {
    id == fluxdb_core::BUILTIN_USER_GUIDE_ID
}

fn knowledge_readonly_error(action: &str) -> fluxdb_core::Error {
    fluxdb_core::Error::new(
        fluxdb_core::ErrorKind::Internal,
        format!("内置使用手册为只读文档，不能{action}"),
    )
}

fn knowledge_io_error(error: impl std::fmt::Display) -> fluxdb_core::Error {
    fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
}

fn knowledge_export_segment(name: &str) -> String {
    let mut segment = name
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '-' | '_' | ' ') {
                ch
            } else {
                '_'
            }
        })
        .collect::<String>();
    segment = segment.trim().trim_matches('.').to_string();
    if segment.is_empty() {
        segment = "untitled".to_string();
    }
    segment
}

fn knowledge_export_filename(title: &str, kind: KnowledgeDocumentKind) -> String {
    let extension = match kind {
        KnowledgeDocumentKind::Markdown => "md",
        KnowledgeDocumentKind::Notebook => "json",
    };
    format!("{}.{extension}", knowledge_export_segment(title))
}

fn knowledge_is_markdown_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "md" | "markdown"
            )
        })
}

/// 导入批次大小：限制正文在内存中的驻留量，每批单独提交。
const KNOWLEDGE_IMPORT_BATCH_SIZE: usize = 40;

struct KnowledgeImportFile {
    path: std::path::PathBuf,
    /// 相对导入根目录的子目录名链，用于按需创建/复用文件夹。
    parents: Vec<String>,
}

/// 递归扫描目录内的 Markdown；跳过隐藏项与符号链接，子目录记录为文件夹名称链。
fn knowledge_collect_import_directory(
    directory: &std::path::Path,
    parents: &[String],
    files: &mut Vec<KnowledgeImportFile>,
    cancel: &std::sync::atomic::AtomicBool,
) -> fluxdb_core::Result<()> {
    use std::sync::atomic::Ordering;
    let mut entries = std::fs::read_dir(directory)
        .map_err(knowledge_io_error)?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(knowledge_io_error)?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let file_type = entry.file_type().map_err(knowledge_io_error)?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name == "__MACOSX" {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            let mut child = parents.to_vec();
            child.push(name);
            knowledge_collect_import_directory(&path, &child, files, cancel)?;
        } else if file_type.is_file() && knowledge_is_markdown_path(&path) {
            files.push(KnowledgeImportFile {
                path,
                parents: parents.to_vec(),
            });
        }
    }
    Ok(())
}

impl AppController {
    fn knowledge_storage(&self) -> fluxdb_core::Result<fluxdb_storage::FileStorage> {
        self.ai_storage()
    }

    /// 取消当前知识库深度检索，并递增 generation 使在途结果失效。
    fn cancel_knowledge_search(&mut self) -> u64 {
        if let Ok(mut slot) = self.knowledge_search_cancel.lock()
            && let Some((_, flag)) = slot.take()
        {
            flag.request();
        }
        let generation = self.state.knowledge.search_generation.wrapping_add(1);
        self.state.knowledge.search_generation = generation;
        self.state.knowledge.searching = false;
        generation
    }

    fn run_local_knowledge_search(&mut self) -> fluxdb_core::Result<()> {
        let storage = self.knowledge_storage()?;
        let hits = with_ai_storage(&storage, |conn| {
            knowledge_store::search_documents(conn, &self.state.knowledge.search_query, 50)
        })?;
        self.state.knowledge.search_results = hits;
        self.state.knowledge.search_performed =
            !self.state.knowledge.search_query.trim().is_empty();
        self.state.knowledge.error = None;
        Ok(())
    }

    fn reload_knowledge_documents(&mut self) -> fluxdb_core::Result<()> {
        let storage = self.knowledge_storage()?;
        let (documents, folders) = with_ai_storage(&storage, |conn| {
            let documents = knowledge_store::list_documents(conn)?;
            let folders = knowledge_store::list_folders(conn)?;
            Ok((documents, folders))
        })?;
        self.state.knowledge.documents = Arc::new(documents);
        self.state.knowledge.folders = Arc::new(folders);
        Ok(())
    }

    /// 拖拽移动/排序文件夹或文档；同一父级内按目标落点重排并事务落库。
    fn move_knowledge_node(
        &mut self,
        id: &str,
        kind: KnowledgeNodeKind,
        target_id: Option<&str>,
        position: KnowledgeDropPosition,
    ) -> fluxdb_core::Result<()> {
        if kind == KnowledgeNodeKind::Document && knowledge_is_builtin(id) {
            return Err(knowledge_readonly_error("移动"));
        }
        let (folder_updates, document_updates) = {
            let knowledge = &self.state.knowledge;
            let old_parent = match kind {
                KnowledgeNodeKind::Folder => knowledge
                    .folders
                    .iter()
                    .find(|folder| folder.id == id)
                    .map(|folder| folder.parent_id.clone())
                    .ok_or_else(|| {
                        fluxdb_core::Error::new(
                            fluxdb_core::ErrorKind::Internal,
                            "文件夹不存在或已删除",
                        )
                    })?,
                KnowledgeNodeKind::Document => knowledge
                    .documents
                    .iter()
                    .find(|document| document.id == id)
                    .map(|document| document.folder_id.clone())
                    .ok_or_else(|| {
                        fluxdb_core::Error::new(
                            fluxdb_core::ErrorKind::Internal,
                            "文档不存在或已删除",
                        )
                    })?,
            };
            let (new_parent, anchor) = match target_id {
                None => (None, None),
                Some(target_id) if target_id == id => return Ok(()),
                Some(target_id) => {
                    let target_folder = knowledge
                        .folders
                        .iter()
                        .find(|folder| folder.id == target_id);
                    if let Some(folder) = target_folder {
                        if position == KnowledgeDropPosition::Inside {
                            (Some(target_id.to_string()), None)
                        } else {
                            (
                                folder.parent_id.clone(),
                                Some((target_id.to_string(), position)),
                            )
                        }
                    } else if let Some(document) = knowledge
                        .documents
                        .iter()
                        .find(|document| document.id == target_id)
                    {
                        if position == KnowledgeDropPosition::Inside {
                            return Err(fluxdb_core::Error::new(
                                fluxdb_core::ErrorKind::Internal,
                                "只能拖入文件夹",
                            ));
                        }
                        (
                            document.folder_id.clone(),
                            Some((target_id.to_string(), position)),
                        )
                    } else {
                        return Err(fluxdb_core::Error::new(
                            fluxdb_core::ErrorKind::Internal,
                            "目标不存在或已删除",
                        ));
                    }
                }
            };
            if kind == KnowledgeNodeKind::Folder
                && new_parent
                    .as_deref()
                    .is_some_and(|parent| knowledge_folder_subtree(&knowledge.folders, id).contains(parent))
            {
                return Err(fluxdb_core::Error::new(
                    fluxdb_core::ErrorKind::Internal,
                    "不能移动到自身或子文件夹",
                ));
            }
            let moved_entry = match kind {
                KnowledgeNodeKind::Folder => KnowledgeTreeEntry::Folder(id.to_string()),
                KnowledgeNodeKind::Document => KnowledgeTreeEntry::Document(id.to_string()),
            };
            let mut order = knowledge_tree_entries(
                &knowledge.folders,
                &knowledge.documents,
                new_parent.as_deref(),
            );
            order.retain(|entry| !(entry.kind() == kind && entry.id() == id));
            let insert_at = match &anchor {
                Some((target_id, KnowledgeDropPosition::Before)) => order
                    .iter()
                    .position(|entry| entry.id() == target_id)
                    .unwrap_or(order.len()),
                Some((target_id, KnowledgeDropPosition::After)) => order
                    .iter()
                    .position(|entry| entry.id() == target_id)
                    .map(|position| position + 1)
                    .unwrap_or(order.len()),
                _ => order.len(),
            };
            order.insert(insert_at, moved_entry);
            let mut folder_updates = Vec::new();
            let mut document_updates = Vec::new();
            knowledge_append_layout_updates(
                &knowledge.folders,
                &knowledge.documents,
                new_parent.as_deref(),
                &order,
                (kind, id),
                &mut folder_updates,
                &mut document_updates,
            );
            if old_parent != new_parent {
                let mut old_order = knowledge_tree_entries(
                    &knowledge.folders,
                    &knowledge.documents,
                    old_parent.as_deref(),
                );
                old_order.retain(|entry| !(entry.kind() == kind && entry.id() == id));
                knowledge_append_layout_updates(
                    &knowledge.folders,
                    &knowledge.documents,
                    old_parent.as_deref(),
                    &old_order,
                    (kind, id),
                    &mut folder_updates,
                    &mut document_updates,
                );
            }
            (folder_updates, document_updates)
        };
        let result = self.knowledge_storage().and_then(|storage| {
            with_ai_storage(&storage, |conn| {
                knowledge_store::apply_node_layout(conn, &folder_updates, &document_updates)
            })
        });
        result?;
        self.reload_knowledge_documents()?;
        if kind == KnowledgeNodeKind::Document {
            let folder_id = self
                .state
                .knowledge
                .documents
                .iter()
                .find(|document| document.id == id)
                .and_then(|document| document.folder_id.clone());
            if let Some(document) = self.state.knowledge.document.as_mut()
                && document.id == id
            {
                document.folder_id = folder_id;
            }
        }
        Ok(())
    }

    fn select_knowledge_document_inner(&mut self, id: &str) -> fluxdb_core::Result<()> {
        let storage = self.knowledge_storage()?;
        let document = with_ai_storage(&storage, |conn| knowledge_store::load_document(conn, id))?
            .ok_or_else(|| {
                fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, "文档不存在或已删除")
            })?;
        self.state.knowledge.apply_document(document);
        Ok(())
    }

    fn save_current_knowledge_document(
        &mut self,
        folder_id: Option<String>,
    ) -> fluxdb_core::Result<()> {
        let Some(document) = self.state.knowledge.document.clone() else {
            return Ok(());
        };
        if knowledge_is_builtin(&document.id) {
            return Err(knowledge_readonly_error("修改"));
        }
        let folder_id = match folder_id {
            Some(folder_id)
                if self
                    .state
                    .knowledge
                    .folders
                    .iter()
                    .any(|folder| folder.id == folder_id) =>
            {
                Some(folder_id)
            }
            Some(_) => {
                return Err(fluxdb_core::Error::new(
                    fluxdb_core::ErrorKind::Internal,
                    "目标文件夹不存在",
                ));
            }
            None => document.folder_id.clone().filter(|folder_id| {
                self.state
                    .knowledge
                    .folders
                    .iter()
                    .any(|folder| &folder.id == folder_id)
            }),
        };
        let updated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(document.updated_at);
        let mut draft = self
            .state
            .knowledge
            .build_document(document.id.clone(), updated_at, folder_id)?;
        let storage = self.knowledge_storage()?;
        with_ai_storage(&storage, |conn| knowledge_store::save_document(conn, &draft))?;
        // 状态里的 document 只保留元数据，正文以 draft_content 为准。
        draft.content.clear();
        self.state.knowledge.document = Some(draft);
        self.state.knowledge.is_new = false;
        self.state.knowledge.draft_folder_explicit = false;
        self.state.knowledge.dirty = false;
        self.reload_knowledge_documents()?;
        Ok(())
    }

    fn import_knowledge_documents(
        &mut self,
        folder_id: Option<String>,
        paths: Vec<String>,
    ) -> fluxdb_core::Result<usize> {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let summary = self.run_knowledge_import(folder_id, paths, &cancel, &mut |_| {})?;
        self.reload_knowledge_documents()?;
        Ok(summary.imported)
    }

    /// 后台批量导入入口：不读写 AppState，进度与取消跨线程传递；结束由 UI 刷新列表。
    pub fn dispatch_knowledge_import_task(
        &self,
        folder_id: Option<String>,
        paths: Vec<String>,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(fluxdb_core::KnowledgeImportProgress),
    ) -> AppEvent {
        match self.run_knowledge_import(folder_id, paths, cancel, progress) {
            Ok(summary) => AppEvent::KnowledgeImported(summary),
            Err(error) => AppEvent::Failed(error.into()),
        }
    }

    /// 扫描路径后按批导入：批间检查取消，批内单事务提交；单篇读取失败记录并继续。
    fn run_knowledge_import(
        &self,
        folder_id: Option<String>,
        paths: Vec<String>,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(fluxdb_core::KnowledgeImportProgress),
    ) -> fluxdb_core::Result<fluxdb_core::KnowledgeImportSummary> {
        use std::sync::atomic::Ordering;
        let stage = fluxdb_core::KnowledgeImportStage::Importing;
        progress(fluxdb_core::KnowledgeImportProgress {
            stage: fluxdb_core::KnowledgeImportStage::Scanning,
            ..Default::default()
        });
        let mut files = Vec::new();
        for raw_path in paths {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let path = std::path::Path::new(&raw_path);
            if path.is_dir() {
                knowledge_collect_import_directory(path, &[], &mut files, cancel)?;
            } else if knowledge_is_markdown_path(path) {
                files.push(KnowledgeImportFile {
                    path: path.to_path_buf(),
                    parents: Vec::new(),
                });
            }
        }
        let total = files.len();
        if cancel.load(Ordering::Relaxed) {
            progress(fluxdb_core::KnowledgeImportProgress {
                stage,
                total,
                ..Default::default()
            });
            return Ok(fluxdb_core::KnowledgeImportSummary {
                imported: 0,
                failed: 0,
                canceled: true,
            });
        }
        let storage = self.knowledge_storage()?;
        let updated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as i64)
            .unwrap_or(0);
        let mut processed = 0usize;
        let mut imported = 0usize;
        let mut failed = 0usize;
        let mut canceled = false;
        progress(fluxdb_core::KnowledgeImportProgress {
            stage,
            total,
            ..Default::default()
        });
        with_ai_storage(&storage, |conn| {
            let mut folders = knowledge_store::list_folders(conn)?;
            let mut index = 0usize;
            while index < files.len() {
                if cancel.load(Ordering::Relaxed) {
                    canceled = true;
                    break;
                }
                let end = (index + KNOWLEDGE_IMPORT_BATCH_SIZE).min(files.len());
                let mut batch: Vec<(Vec<String>, KnowledgeDocument)> = Vec::with_capacity(end - index);
                while index < end {
                    if cancel.load(Ordering::Relaxed) {
                        canceled = true;
                        break;
                    }
                    let file = &files[index];
                    index += 1;
                    processed += 1;
                    match std::fs::read_to_string(&file.path) {
                        Ok(content) => {
                            let file_name = file
                                .path
                                .file_name()
                                .and_then(|name| name.to_str())
                                .unwrap_or("untitled.md");
                            let title = std::path::Path::new(file_name)
                                .file_stem()
                                .and_then(|stem| stem.to_str())
                                .map(str::trim)
                                .filter(|title| !title.is_empty())
                                .unwrap_or("未命名文档")
                                .to_string();
                            batch.push((
                                file.parents.clone(),
                                KnowledgeDocument {
                                    id: uuid::Uuid::new_v4().to_string(),
                                    title,
                                    kind: KnowledgeDocumentKind::Markdown,
                                    content,
                                    updated_at,
                                    folder_id: None,
                                    favorite: false,
                                    connection_id: None,
                                },
                            ));
                        }
                        Err(error) => {
                            failed += 1;
                            tracing::warn!(
                                path = %file.path.display(),
                                %error,
                                "知识库导入：跳过无法读取的文件"
                            );
                        }
                    }
                }
                // 取消发生在读取阶段时不落库本批，避免留下半成品。
                if canceled {
                    batch.clear();
                }
                if !batch.is_empty() {
                    imported += knowledge_store::save_import_batch(
                        conn,
                        folder_id.as_deref(),
                        &mut folders,
                        &mut batch,
                    )?;
                }
                progress(fluxdb_core::KnowledgeImportProgress {
                    stage,
                    processed,
                    total,
                    failed,
                });
                if canceled {
                    break;
                }
            }
            Ok(())
        })?;
        progress(fluxdb_core::KnowledgeImportProgress {
            stage,
            processed,
            total,
            failed,
        });
        Ok(fluxdb_core::KnowledgeImportSummary {
            imported,
            failed,
            canceled,
        })
    }

    fn export_knowledge_folder(&mut self, folder_id: &str, path: &str) -> fluxdb_core::Result<()> {
        let storage = self.knowledge_storage()?;
        let (folders, documents) = with_ai_storage(&storage, |conn| {
            let folders = knowledge_store::list_folders(conn)?;
            let mut documents = Vec::new();
            for summary in knowledge_store::list_documents(conn)? {
                if let Some(document) = knowledge_store::load_document(conn, &summary.id)? {
                    documents.push(document);
                }
            }
            Ok((folders, documents))
        })?;
        if !folders.iter().any(|folder| folder.id == folder_id) {
            return Err(fluxdb_core::Error::new(
                fluxdb_core::ErrorKind::Internal,
                "文件夹不存在或已删除",
            ));
        }
        let subtree = knowledge_folder_subtree(&folders, folder_id);
        let file = std::fs::File::create(path).map_err(knowledge_io_error)?;
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut used = std::collections::BTreeSet::new();
        for document in documents.iter().filter(|document| {
            document
                .folder_id
                .as_deref()
                .is_some_and(|id| subtree.contains(id))
        }) {
            let mut names = Vec::new();
            let mut current = document.folder_id.as_deref();
            while let Some(id) = current {
                let Some(folder) = folders.iter().find(|folder| folder.id == id) else {
                    break;
                };
                names.push(knowledge_export_segment(&folder.name));
                if id == folder_id {
                    break;
                }
                current = folder.parent_id.as_deref();
            }
            names.reverse();
            let directory = names.join("/");
            let base_name = knowledge_export_filename(&document.title, document.kind);
            let mut file_name = base_name.clone();
            let mut index = 2;
            while !used.insert(format!("{directory}/{file_name}")) {
                let extension = match document.kind {
                    KnowledgeDocumentKind::Markdown => "md",
                    KnowledgeDocumentKind::Notebook => "json",
                };
                let stem = base_name
                    .strip_suffix(&format!(".{extension}"))
                    .unwrap_or(&base_name);
                file_name = format!("{stem}-{index}.{extension}");
                index += 1;
            }
            writer
                .start_file(format!("{directory}/{file_name}"), options)
                .map_err(knowledge_io_error)?;
            writer
                .write_all(document.content.as_bytes())
                .map_err(knowledge_io_error)?;
        }
        writer.finish().map_err(knowledge_io_error)?;
        Ok(())
    }

    fn activate_knowledge_tab(&mut self) {
        if let Some(tab) = self
            .state
            .tabs
            .iter()
            .find(|tab| matches!(tab.kind, TabKind::Knowledge(_)))
        {
            self.state.active_tab = Some(tab.id);
        } else {
            let tab_id = self.next_tab_id();
            self.push_tab(TabState {
                id: tab_id,
                title: "知识库".to_string(),
                kind: TabKind::Knowledge(KnowledgeTabState),
                dirty: false,
            });
        }
    }

    fn open_knowledge_tab(&mut self) -> AppEvent {
        // 未保存的新草稿仍保留在内存中，重新进入知识库时不自动落盘或切换文档。
        if self.state.knowledge.is_new && self.state.knowledge.document.is_some() {
            self.activate_knowledge_tab();
            return AppEvent::KnowledgeChanged;
        }
        if self.state.knowledge.dirty
            && let Err(error) = self.save_current_knowledge_document(None)
        {
            return self.fail(error);
        }
        self.activate_knowledge_tab();
        match self.reload_knowledge_documents() {
            Ok(()) => {
                let selected = self
                    .state
                    .knowledge
                    .selected_id
                    .clone()
                    .filter(|id| {
                        knowledge_is_builtin(id)
                            || self
                                .state
                                .knowledge
                                .documents
                                .iter()
                                .any(|document| &document.id == id)
                    })
                    .or_else(|| {
                        self.state
                            .knowledge
                            .documents
                            .first()
                            .map(|document| document.id.clone())
                    });
                let result = match selected {
                    Some(id) => self.select_knowledge_document_inner(&id),
                    None => {
                        self.state.knowledge.selected_id = None;
                        self.state.knowledge.document = None;
                        Ok(())
                    }
                };
                match result {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            Err(error) => self.fail(error),
        }
    }

    fn dispatch_knowledge_command(&mut self, command: AppCommand) -> AppEvent {
        match command {
            AppCommand::OpenKnowledge => self.open_knowledge_tab(),
            AppCommand::RefreshKnowledgeDocuments => match self.reload_knowledge_documents() {
                Ok(()) => AppEvent::KnowledgeChanged,
                Err(error) => self.fail(error),
            },
            AppCommand::CreateKnowledgeDocument {
                kind,
                folder_id,
                title,
            } => {
                // 新建会切换当前草稿，先落盘未保存内容。
                if self.state.knowledge.dirty
                    && let Err(error) = self.save_current_knowledge_document(None)
                {
                    return self.fail(error);
                }
                let id = uuid::Uuid::new_v4().to_string();
                let updated_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_millis() as i64)
                    .unwrap_or(0);
                let content = match kind {
                    KnowledgeDocumentKind::Markdown => String::new(),
                    KnowledgeDocumentKind::Notebook => DEFAULT_NOTEBOOK_MARKDOWN.to_string(),
                };
                let title = title
                    .map(|title| title.trim().to_string())
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| match kind {
                        KnowledgeDocumentKind::Markdown => "未命名文档".to_string(),
                        KnowledgeDocumentKind::Notebook => "未命名 Notebook".to_string(),
                    });
                let folder_id = folder_id.filter(|folder_id| {
                    self.state
                        .knowledge
                        .folders
                        .iter()
                        .any(|folder| &folder.id == folder_id)
                });
                let document = KnowledgeDocument {
                    id,
                    title,
                    kind,
                    content,
                    updated_at,
                    folder_id,
                    favorite: false,
                    connection_id: None,
                };
                // 新文档只存在内存草稿中，首次保存时才写入文档与 SAG 索引。
                self.state.knowledge.mode = KnowledgeMode::Document;
                self.state.knowledge.apply_document(document);
                self.state.knowledge.dirty = true;
                self.state.knowledge.is_new = true;
                self.state.knowledge.draft_folder_explicit = true;
                AppEvent::KnowledgeChanged
            }
            AppCommand::CreateKnowledgeFolder { parent_id, name } => {
                let parent_id = parent_id.filter(|parent_id| {
                    self.state
                        .knowledge
                        .folders
                        .iter()
                        .any(|folder| &folder.id == parent_id)
                });
                let name = name.trim();
                let name = if name.is_empty() { "新建文件夹" } else { name };
                let sort_order = knowledge_next_sibling_order(
                    &self.state.knowledge.folders,
                    &self.state.knowledge.documents,
                    parent_id.as_deref(),
                );
                let folder = fluxdb_core::KnowledgeFolder {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: name.to_string(),
                    parent_id,
                    sort_order,
                };
                let result = self.knowledge_storage().and_then(|storage| {
                    with_ai_storage(&storage, |conn| {
                        knowledge_store::save_folder(conn, &folder)
                    })
                });
                if let Err(error) = result {
                    return self.fail(error);
                }
                match self.reload_knowledge_documents() {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::RenameKnowledgeFolder { id, name } => {
                let name = name.trim();
                if name.is_empty() {
                    return self.fail(fluxdb_core::Error::new(
                        fluxdb_core::ErrorKind::Internal,
                        "文件夹名称不能为空",
                    ));
                }
                let Some(mut folder) = self
                    .state
                    .knowledge
                    .folders
                    .iter()
                    .find(|folder| folder.id == id)
                    .cloned()
                else {
                    return self.fail(fluxdb_core::Error::new(
                        fluxdb_core::ErrorKind::Internal,
                        "文件夹不存在或已删除",
                    ));
                };
                folder.name = name.to_string();
                let result = self.knowledge_storage().and_then(|storage| {
                    with_ai_storage(&storage, |conn| {
                        knowledge_store::save_folder(conn, &folder)
                    })
                });
                if let Err(error) = result {
                    return self.fail(error);
                }
                match self.reload_knowledge_documents() {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::MoveKnowledgeFolder { id, parent_id } => {
                if let Some(parent_id) = parent_id.as_deref() {
                    if parent_id == id
                        || knowledge_folder_subtree(&self.state.knowledge.folders, &id)
                            .contains(parent_id)
                    {
                        return self.fail(fluxdb_core::Error::new(
                            fluxdb_core::ErrorKind::Internal,
                            "不能移动到自身或子文件夹",
                        ));
                    }
                    if !self
                        .state
                        .knowledge
                        .folders
                        .iter()
                        .any(|folder| folder.id == parent_id)
                    {
                        return self.fail(fluxdb_core::Error::new(
                            fluxdb_core::ErrorKind::Internal,
                            "目标文件夹不存在",
                        ));
                    }
                }
                match self.move_knowledge_node(
                    &id,
                    KnowledgeNodeKind::Folder,
                    parent_id.as_deref(),
                    KnowledgeDropPosition::Inside,
                ) {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::DeleteKnowledgeFolder { id } => {
                if !self
                    .state
                    .knowledge
                    .folders
                    .iter()
                    .any(|folder| folder.id == id)
                {
                    return self.fail(fluxdb_core::Error::new(
                        fluxdb_core::ErrorKind::Internal,
                        "文件夹不存在或已删除",
                    ));
                }
                let subtree = knowledge_folder_subtree(&self.state.knowledge.folders, &id);
                let current_deleted = self
                    .state
                    .knowledge
                    .document
                    .as_ref()
                    .and_then(|document| document.folder_id.as_deref())
                    .is_some_and(|folder_id| subtree.contains(folder_id));
                let result = self.knowledge_storage().and_then(|storage| {
                    with_ai_storage(&storage, |conn| {
                        knowledge_store::delete_folder_tree(conn, &id)
                    })
                });
                if let Err(error) = result {
                    return self.fail(error);
                }
                if current_deleted {
                    self.state.knowledge.clear_document();
                }
                match self.reload_knowledge_documents() {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::ImportKnowledgeDocuments { folder_id, paths } => {
                match self.import_knowledge_documents(folder_id, paths) {
                    Ok(_) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::ExportKnowledgeFolder { folder_id, path } => {
                match self.export_knowledge_folder(&folder_id, &path) {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::MoveKnowledgeDocument { id, folder_id } => {
                let folder_id = folder_id.filter(|folder_id| {
                    self.state
                        .knowledge
                        .folders
                        .iter()
                        .any(|folder| &folder.id == folder_id)
                });
                match self.move_knowledge_node(
                    &id,
                    KnowledgeNodeKind::Document,
                    folder_id.as_deref(),
                    KnowledgeDropPosition::Inside,
                ) {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::MoveKnowledgeNode {
                id,
                kind,
                target_id,
                position,
            } => match self.move_knowledge_node(
                &id,
                kind,
                target_id.as_deref(),
                position,
            ) {
                Ok(()) => AppEvent::KnowledgeChanged,
                Err(error) => self.fail(error),
            },
            AppCommand::ToggleKnowledgeFavorite { id } => {
                if knowledge_is_builtin(&id) {
                    return self.fail(knowledge_readonly_error("收藏"));
                }
                let current = self
                    .state
                    .knowledge
                    .documents
                    .iter()
                    .find(|document| document.id == id)
                    .map(|document| document.favorite)
                    .unwrap_or(false);
                let favorite = !current;
                let result = self.knowledge_storage().and_then(|storage| {
                    with_ai_storage(&storage, |conn| {
                        knowledge_store::set_document_favorite(conn, &id, favorite)
                    })
                });
                if let Err(error) = result {
                    return self.fail(error);
                }
                if let Some(document) = self.state.knowledge.document.as_mut()
                    && document.id == id
                {
                    document.favorite = favorite;
                }
                match self.reload_knowledge_documents() {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::SetKnowledgeDocumentSag { id, enabled } => {
                if knowledge_is_builtin(&id) {
                    return self.fail(knowledge_readonly_error("修改 SAG 参与状态"));
                }
                if !self
                    .state
                    .knowledge
                    .documents
                    .iter()
                    .any(|document| document.id == id)
                {
                    return self.fail(fluxdb_core::Error::new(
                        fluxdb_core::ErrorKind::Internal,
                        "文档不存在或已删除",
                    ));
                }
                let result = self.knowledge_storage().and_then(|storage| {
                    with_ai_storage(&storage, |conn| {
                        knowledge_store::set_document_sag_enabled(conn, &id, enabled)
                    })
                });
                if let Err(error) = result {
                    return self.fail(error);
                }
                match self.reload_knowledge_documents() {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::SelectKnowledgeDocument { id } => {
                // 切换前先落盘当前草稿，避免未保存内容静默丢失。
                if self.state.knowledge.dirty
                    && let Err(error) = self.save_current_knowledge_document(None)
                {
                    return self.fail(error);
                }
                match self.select_knowledge_document_inner(&id) {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::SetKnowledgeTitle { title } => {
                if self
                    .state
                    .knowledge
                    .selected_id
                    .as_deref()
                    .is_some_and(knowledge_is_builtin)
                {
                    return AppEvent::KnowledgeChanged;
                }
                self.state.knowledge.draft_title = title;
                self.state.knowledge.dirty = true;
                AppEvent::KnowledgeChanged
            }
            AppCommand::SetKnowledgeContent { content } => {
                if self
                    .state
                    .knowledge
                    .selected_id
                    .as_deref()
                    .is_some_and(knowledge_is_builtin)
                {
                    return AppEvent::KnowledgeChanged;
                }
                self.state.knowledge.draft_content = content;
                if self.state.knowledge.document_kind() == KnowledgeDocumentKind::Notebook {
                    self.state.knowledge.sync_notebook_cells();
                }
                self.state.knowledge.dirty = true;
                AppEvent::KnowledgeChanged
            }
            AppCommand::SetKnowledgeMode { mode } => {
                self.state.knowledge.mode = mode;
                AppEvent::KnowledgeChanged
            }
            AppCommand::SetKnowledgeSearchQuery { query } => {
                self.cancel_knowledge_search();
                self.state.knowledge.search_query = query;
                match self.run_local_knowledge_search() {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::BeginKnowledgeSearch => {
                let generation = self.cancel_knowledge_search();
                let query = self.state.knowledge.search_query.trim().to_string();
                if query.is_empty() {
                    self.state.knowledge.search_results.clear();
                    self.state.knowledge.search_performed = false;
                    self.state.knowledge.error = None;
                    return AppEvent::KnowledgeChanged;
                }
                let status = self
                    .knowledge_storage()
                    .and_then(|storage| {
                        storage.with_ai_connection(|conn| jev_status(conn, ai_chat_now()))
                    });
                match status {
                    Ok(status) if status.is_usable() && status.model_profile_id.is_some() => {
                        if let Ok(mut slot) = self.knowledge_search_cancel.lock() {
                            *slot = Some((generation, fluxdb_core::CancelFlag::new()));
                        }
                        self.state.knowledge.searching = true;
                        self.state.knowledge.error = None;
                        AppEvent::KnowledgeChanged
                    }
                    // 无可用决策模型时立即走本地 BM25，不等待后台。
                    _ => match self.run_local_knowledge_search() {
                        Ok(()) => AppEvent::KnowledgeChanged,
                        Err(error) => self.fail(error),
                    },
                }
            }
            AppCommand::RunKnowledgeSearch { query, generation } => {
                let Some(cancel) = self
                    .knowledge_search_cancel
                    .lock()
                    .ok()
                    .and_then(|slot| {
                        slot.as_ref()
                            .filter(|(slot_generation, _)| *slot_generation == generation)
                            .map(|(_, flag)| flag.clone())
                    })
                else {
                    return AppEvent::KnowledgeSearchFinished {
                        generation,
                        result: Err(UserFacingError::from(fluxdb_core::Error::new(
                            fluxdb_core::ErrorKind::Cancelled,
                            "知识库检索已取消",
                        ))),
                    };
                };
                let result = (|| -> fluxdb_core::Result<Vec<KnowledgeSearchHit>> {
                    let storage = self.knowledge_storage()?;
                    search_knowledge_documents_with_decision(&storage, &query, 50, &cancel)
                })();
                AppEvent::KnowledgeSearchFinished {
                    generation,
                    result: result.map_err(UserFacingError::from),
                }
            }
            AppCommand::FinishKnowledgeSearch { generation, result } => {
                if generation != self.state.knowledge.search_generation {
                    return AppEvent::KnowledgeChanged;
                }
                if let Ok(mut slot) = self.knowledge_search_cancel.lock()
                    && slot
                        .as_ref()
                        .is_some_and(|(slot_generation, _)| *slot_generation == generation)
                {
                    *slot = None;
                }
                self.state.knowledge.searching = false;
                match result {
                    Ok(hits) => {
                        self.state.knowledge.search_results = hits;
                        self.state.knowledge.search_performed =
                            !self.state.knowledge.search_query.trim().is_empty();
                        self.state.knowledge.error = None;
                    }
                    Err(error) => {
                        self.state.knowledge.error = Some(error);
                    }
                }
                AppEvent::KnowledgeChanged
            }
            AppCommand::SaveKnowledgeDocument { folder_id } => {
                match self.save_current_knowledge_document(folder_id) {
                    Ok(()) => AppEvent::KnowledgeChanged,
                    Err(error) => self.fail(error),
                }
            }
            AppCommand::DiscardKnowledgeDraft => {
                self.state.knowledge.clear_document();
                AppEvent::KnowledgeChanged
            }
            AppCommand::DeleteKnowledgeDocument { id } => {
                if knowledge_is_builtin(&id) {
                    return self.fail(knowledge_readonly_error("删除"));
                }
                if self.state.knowledge.is_new
                    && self.state.knowledge.selected_id.as_deref() == Some(id.as_str())
                {
                    self.state.knowledge.clear_document();
                    return AppEvent::KnowledgeChanged;
                }
                let result = self.knowledge_storage().and_then(|storage| {
                    with_ai_storage(&storage, |conn| {
                        knowledge_store::delete_document(conn, &id)
                    })
                });
                if let Err(error) = result {
                    return self.fail(error);
                }
                if self.state.knowledge.selected_id.as_deref() == Some(id.as_str()) {
                    self.state.knowledge.clear_document();
                }
                if let Err(error) = self.reload_knowledge_documents() {
                    return self.fail(error);
                }
                if self.state.knowledge.document.is_none()
                    && let Some(next) = self
                        .state
                        .knowledge
                        .documents
                        .first()
                        .map(|document| document.id.clone())
                    && let Err(error) = self.select_knowledge_document_inner(&next)
                {
                    return self.fail(error);
                }
                AppEvent::KnowledgeChanged
            }
            AppCommand::SetKnowledgeNotebookConnection { connection_id } => {
                if self
                    .state
                    .knowledge
                    .selected_id
                    .as_deref()
                    .is_some_and(knowledge_is_builtin)
                {
                    return self.fail(knowledge_readonly_error("修改"));
                }
                if !self.state.knowledge.is_new
                    && let Some(document) = &self.state.knowledge.document
                {
                    let document_id = document.id.clone();
                    let result = self.knowledge_storage().and_then(|storage| {
                        with_ai_storage(&storage, |conn| {
                            knowledge_store::set_document_connection(
                                conn,
                                &document_id,
                                connection_id,
                            )
                        })
                    });
                    if let Err(error) = result {
                        return self.fail(error);
                    }
                }
                self.state.knowledge.notebook_connection_id = connection_id;
                if let Some(document) = self.state.knowledge.document.as_mut() {
                    document.connection_id = connection_id;
                }
                // 连接变化后旧结果不再可信；同时更换块 ID 丢弃仍在执行的旧连接任务回写。
                for cell in &mut self.state.knowledge.cells {
                    cell.id = new_knowledge_cell_id();
                    cell.running = false;
                    cell.result = None;
                    cell.error = None;
                }
                AppEvent::KnowledgeChanged
            }
            AppCommand::BeginKnowledgeCellRun { index } => {
                let Some(cell) = self.state.knowledge.cells.get_mut(index) else {
                    return AppEvent::KnowledgeChanged;
                };
                if cell.kind != KnowledgeCellKind::Sql {
                    return AppEvent::KnowledgeChanged;
                }
                if cell.source.trim().is_empty() {
                    cell.error = Some(UserFacingError {
                        title: "SQL 单元格为空".into(),
                        message: "请先填写要执行的 SQL".into(),
                        detail: None,
                        retryable: false,
                    });
                    return AppEvent::KnowledgeChanged;
                }
                if self.state.knowledge.notebook_connection_id.is_none() {
                    cell.error = Some(UserFacingError {
                        title: "未选择连接".into(),
                        message: "请先为 Notebook 选择执行连接".into(),
                        detail: None,
                        retryable: false,
                    });
                    return AppEvent::KnowledgeChanged;
                }
                cell.running = true;
                cell.result = None;
                cell.error = None;
                AppEvent::KnowledgeChanged
            }
            AppCommand::RunKnowledgeCell { cell_id } => {
                let Some(cell) = self
                    .state
                    .knowledge
                    .cells
                    .iter()
                    .find(|cell| cell.id == cell_id)
                    .cloned()
                else {
                    return AppEvent::KnowledgeChanged;
                };
                let Some(connection_id) = self.state.knowledge.notebook_connection_id else {
                    return self.fail(fluxdb_core::Error::new(
                        fluxdb_core::ErrorKind::Connection,
                        "未选择执行连接",
                    ));
                };
                let request = fluxdb_core::QueryRequest {
                    connection_id,
                    database: None,
                    schema: None,
                    text: cell.source,
                    mode: fluxdb_core::QueryMode::All,
                    options: fluxdb_core::QueryExecutionOptions::default(),
                    session_id: None,
                };
                match self.execute_query_with_cancel(&request, &|| false) {
                    Ok(result) => AppEvent::KnowledgeCellFinished {
                        cell_id,
                        result: Ok(result),
                    },
                    Err(error) => AppEvent::KnowledgeCellFinished {
                        cell_id,
                        result: Err(UserFacingError::from(error)),
                    },
                }
            }
            AppCommand::FinishKnowledgeCell { cell_id, result } => {
                if let Some(cell) = self
                    .state
                    .knowledge
                    .cells
                    .iter_mut()
                    .find(|cell| cell.id == cell_id)
                {
                    cell.running = false;
                    match result {
                        Ok(execution) => {
                            cell.result = Some(execution);
                            cell.error = None;
                        }
                        Err(error) => {
                            cell.result = None;
                            cell.error = Some(error);
                        }
                    }
                }
                AppEvent::KnowledgeChanged
            }
            _ => unreachable!("仅知识库命令进入此分发器"),
        }
    }
}

