//! 个人知识库持久化：文档元数据在 SQLite，正文以文件存磁盘，SAG2 v10 本地索引委托。
//!
//! 索引随文档保存事务重建；检索默认在本地 FTS5 完成，也可由应用层注入决策模型评分。

use std::fs;
use std::path::{Component, Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use fluxdb_core::{
    BUILTIN_USER_GUIDE_ID, ConnectionId, KnowledgeDocument, KnowledgeDocumentKind,
    KnowledgeDocumentSummary, KnowledgeFolder, KnowledgeSearchHit, Result,
};

use crate::sqlite::sqlite_error;

pub use fluxdb_sag2::{
    ScoreCandidate as KnowledgeScoreCandidate, ScoreRequest as KnowledgeScoreRequest,
};

/// 知识库正文目录名，位于 SQLite 数据库所在目录下。
const KNOWLEDGE_DIR: &str = "knowledge";
/// kv 中记录内置手册已同步的应用版本；与当前版本一致时启动不再拉取。
const BUILTIN_MANUAL_VERSION_KEY: &str = "knowledge.builtin_manual.version";
const BUILTIN_MANUAL_IMAGES_VERSION_KEY: &str = "knowledge.builtin_manual.images_version";

/// 检索片段高亮词项：与本地索引使用同一套分词与停用词规则。
pub fn search_highlight_terms(query: &str) -> Vec<String> {
    fluxdb_sag2::highlight_terms(query)
}

const CREATE_SQL: &str = "
CREATE TABLE IF NOT EXISTS knowledge_documents (
    id         TEXT PRIMARY KEY,
    title      TEXT NOT NULL,
    kind       TEXT NOT NULL,
    file_path  TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    folder_id  TEXT,
    favorite   INTEGER NOT NULL DEFAULT 0,
    sag_enabled INTEGER NOT NULL DEFAULT 1,
    connection_id INTEGER,
    sort_order INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS knowledge_folders (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    parent_id  TEXT,
    sort_order INTEGER NOT NULL DEFAULT 0
);
";

pub(crate) fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(CREATE_SQL).map_err(sqlite_error)?;
    fluxdb_sag2::ensure_schema(conn).map_err(sqlite_error)
}

/// 数据库所在目录（知识库正文相对路径的根）；内存库没有文件位置，直接报错。
fn storage_root(conn: &Connection) -> Result<PathBuf> {
    let db_file: String = conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |row| row.get(0),
        )
        .map_err(sqlite_error)?;
    if db_file.is_empty() {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "知识库文件存储需要磁盘数据库",
        ));
    }
    Path::new(&db_file)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, "无法解析知识库存储目录")
        })
}

/// 文档 id 只允许安全字符，避免正文文件名越出知识库目录。
fn document_file_relative(id: &str, kind: KnowledgeDocumentKind) -> Result<String> {
    let valid = !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !valid {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "知识库文档 id 含非法字符",
        ));
    }
    let extension = match kind {
        KnowledgeDocumentKind::Markdown => "md",
        KnowledgeDocumentKind::Notebook => "json",
    };
    Ok(format!("{KNOWLEDGE_DIR}/{id}.{extension}"))
}

/// 解析数据库里记录的相对路径，只接受知识库目录下的普通路径。
fn document_file_path(conn: &Connection, relative: &str) -> Result<PathBuf> {
    let path = Path::new(relative);
    let mut components = path.components();
    let valid = !path.is_absolute()
        && matches!(components.next(), Some(Component::Normal(first)) if first == KNOWLEDGE_DIR)
        && components.all(|component| matches!(component, Component::Normal(_)));
    if !valid {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "知识库文档路径无效",
        ));
    }
    Ok(storage_root(conn)?.join(path))
}

fn write_document_file(conn: &Connection, relative: &str, content: &str) -> Result<()> {
    let path = document_file_path(conn, relative)?;
    let parent = path.parent().ok_or_else(|| {
        fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, "无法解析知识库文档路径")
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
    })?;
    // 先写同目录临时文件再原子替换，避免写入中断留下半截正文。
    let temp = parent.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::write(&temp, content)
        .and_then(|()| fs::rename(&temp, &path))
        .map_err(|error| {
            let _ = fs::remove_file(&temp);
            fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
        })
}

fn read_document_file(conn: &Connection, relative: &str) -> Result<String> {
    let path = document_file_path(conn, relative)?;
    fs::read_to_string(&path).map_err(|error| {
        fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            format!("读取知识库文档失败：{error}"),
        )
    })
}

fn remove_document_file(conn: &Connection, relative: &str) {
    let Ok(path) = document_file_path(conn, relative) else {
        tracing::warn!(path = relative, "知识库文档路径无效，跳过删除正文文件");
        return;
    };
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "删除知识库正文文件失败");
        }
    }
}

pub fn list_documents(conn: &Connection) -> Result<Vec<KnowledgeDocumentSummary>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, kind, updated_at, folder_id, favorite, sag_enabled, sort_order
               FROM knowledge_documents
              WHERE id != ?1
              ORDER BY updated_at DESC, id ASC",
        )
        .map_err(sqlite_error)?;
    let rows = stmt
        .query_map(params![BUILTIN_USER_GUIDE_ID], |row| {
            let kind: String = row.get(2)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                kind,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)? != 0,
                row.get::<_, i64>(6)? != 0,
                row.get::<_, i64>(7)?,
            ))
        })
        .map_err(sqlite_error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sqlite_error)?;
    Ok(rows
        .into_iter()
        .map(
            |(id, title, kind, updated_at, folder_id, favorite, sag_enabled, sort_order)| {
                KnowledgeDocumentSummary {
                    id,
                    title,
                    kind: KnowledgeDocumentKind::parse(&kind).unwrap_or_default(),
                    updated_at,
                    folder_id,
                    favorite,
                    sag_enabled,
                    sort_order,
                }
            },
        )
        .collect())
}

pub fn list_folders(conn: &Connection) -> Result<Vec<KnowledgeFolder>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, parent_id, sort_order
               FROM knowledge_folders
              ORDER BY sort_order ASC, name ASC, id ASC",
        )
        .map_err(sqlite_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(KnowledgeFolder {
                id: row.get(0)?,
                name: row.get(1)?,
                parent_id: row.get(2)?,
                sort_order: row.get(3)?,
            })
        })
        .map_err(sqlite_error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sqlite_error)?;
    Ok(rows)
}

pub fn save_folder(conn: &Connection, folder: &KnowledgeFolder) -> Result<()> {
    conn.execute(
        "INSERT INTO knowledge_folders (id, name, parent_id, sort_order)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             name = excluded.name,
             parent_id = excluded.parent_id,
             sort_order = excluded.sort_order",
        params![folder.id, folder.name, folder.parent_id, folder.sort_order],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

pub fn load_document(conn: &Connection, id: &str) -> Result<Option<KnowledgeDocument>> {
    let row = conn
        .query_row(
            "SELECT id, title, kind, file_path, updated_at, folder_id, favorite, connection_id
               FROM knowledge_documents
              WHERE id = ?1",
            params![id],
            |row| {
                let kind: String = row.get(2)?;
                Ok((
                    KnowledgeDocument {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        kind: KnowledgeDocumentKind::parse(&kind).unwrap_or_default(),
                        content: String::new(),
                        updated_at: row.get(4)?,
                        folder_id: row.get(5)?,
                        favorite: row.get::<_, i64>(6)? != 0,
                        connection_id: row
                            .get::<_, Option<i64>>(7)?
                            .map(|id| ConnectionId(id as u64)),
                    },
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(sqlite_error)?;
    let Some((mut document, file_path)) = row else {
        return Ok(None);
    };
    document.content = read_document_file(conn, &file_path)?;
    Ok(Some(document))
}

pub fn save_document(conn: &Connection, document: &KnowledgeDocument) -> Result<()> {
    if document.id == BUILTIN_USER_GUIDE_ID {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "内置使用手册为只读文档，不能修改",
        ));
    }
    save_document_inner(conn, document)
}

/// 保存内置使用手册（固定 id、只读），供启动同步使用。
pub fn save_builtin_document(
    conn: &Connection,
    title: &str,
    content: &str,
    updated_at: i64,
) -> Result<()> {
    let document = KnowledgeDocument {
        id: BUILTIN_USER_GUIDE_ID.to_string(),
        title: title.to_string(),
        kind: KnowledgeDocumentKind::Markdown,
        content: content.to_string(),
        updated_at,
        folder_id: None,
        favorite: false,
        connection_id: None,
    };
    save_document_inner(conn, &document)
}

fn upsert_document_row(
    conn: &Connection,
    document: &KnowledgeDocument,
    file_path: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO knowledge_documents
             (id, title, kind, file_path, updated_at, folder_id, favorite, connection_id, sort_order)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
             COALESCE((
                 SELECT MAX(sort_order) FROM (
                     SELECT sort_order FROM knowledge_folders WHERE parent_id IS ?6
                     UNION ALL
                     SELECT sort_order FROM knowledge_documents WHERE folder_id IS ?6
                 )
             ), -1) + 1)
         ON CONFLICT(id) DO UPDATE SET
             title = excluded.title,
             kind = excluded.kind,
             file_path = excluded.file_path,
             updated_at = excluded.updated_at,
             folder_id = excluded.folder_id,
             favorite = excluded.favorite,
             connection_id = excluded.connection_id",
        params![
            document.id,
            document.title,
            document.kind.as_str(),
            file_path,
            document.updated_at,
            document.folder_id,
            i64::from(document.favorite),
            document.connection_id.map(|id| id.0 as i64)
        ],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

fn save_document_index(conn: &Connection, document: &KnowledgeDocument) -> Result<()> {
    let sag_enabled: bool = conn
        .query_row(
            "SELECT sag_enabled FROM knowledge_documents WHERE id = ?1",
            params![document.id],
            |row| Ok(row.get::<_, i64>(0)? != 0),
        )
        .map_err(sqlite_error)?;
    if sag_enabled {
        fluxdb_sag2::index_document(conn, &document.id, &document.title, &document.index_text())
            .map_err(sqlite_error)?;
    } else {
        fluxdb_sag2::delete_document(conn, &document.id).map_err(sqlite_error)?;
    }
    Ok(())
}

fn save_document_inner(conn: &Connection, document: &KnowledgeDocument) -> Result<()> {
    let file_path = document_file_relative(&document.id, document.kind)?;
    let previous_path: Option<String> = conn
        .query_row(
            "SELECT file_path FROM knowledge_documents WHERE id = ?1",
            params![document.id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_error)?;
    // 正文先落文件再写元数据与索引；磁盘写失败时不改动数据库。
    write_document_file(conn, &file_path, &document.content)?;
    let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
    upsert_document_row(&tx, document, &file_path)?;
    save_document_index(&tx, document)?;
    tx.commit().map_err(sqlite_error)?;
    if let Some(previous_path) = previous_path
        && previous_path != file_path
    {
        remove_document_file(conn, &previous_path);
    }
    Ok(())
}

/// 批量导入：按需创建相对文件夹链，正文先落盘，再在单事务内写元数据与 SAG 索引。
///
/// 每篇文档的 `folder_id` 由 `base_folder_id` 与 `parents` 名称链决定并回填；
/// 任一篇失败会回滚本批事务并删除本批新写正文文件，已完成批次不受影响。
/// 导入时新建子文件夹的随机 id（128 位十六进制，避免与现有 id 冲突）。
fn import_folder_id() -> String {
    format!(
        "{:016x}{:016x}",
        rand::random::<u64>(),
        rand::random::<u64>()
    )
}

pub fn save_import_batch(
    conn: &Connection,
    base_folder_id: Option<&str>,
    folders: &mut Vec<KnowledgeFolder>,
    items: &mut [(Vec<String>, KnowledgeDocument)],
) -> Result<usize> {
    if items.is_empty() {
        return Ok(0);
    }
    let base_folder = base_folder_id
        .filter(|id| folders.iter().any(|folder| folder.id == *id))
        .map(str::to_string);
    let mut folder_ids = std::collections::HashMap::new();
    for folder in folders.iter() {
        folder_ids.insert(
            (
                folder.parent_id.clone().unwrap_or_default(),
                folder.name.clone(),
            ),
            folder.id.clone(),
        );
    }
    let mut files: Vec<String> = Vec::with_capacity(items.len());
    let result = (|| -> Result<usize> {
        let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
        let mut imported = 0usize;
        for (parents, document) in items.iter_mut() {
            let mut parent = base_folder.clone();
            for name in parents.iter() {
                let key = (parent.clone().unwrap_or_default(), name.clone());
                if let Some(id) = folder_ids.get(&key) {
                    parent = Some(id.clone());
                    continue;
                }
                let folder = KnowledgeFolder {
                    id: import_folder_id(),
                    name: name.clone(),
                    parent_id: parent.clone(),
                    sort_order: next_sibling_sort_order(&tx, parent.as_deref())?,
                };
                save_folder(&tx, &folder)?;
                folder_ids.insert(key, folder.id.clone());
                parent = Some(folder.id.clone());
                folders.push(folder);
            }
            document.folder_id = parent;
            let file_path = document_file_relative(&document.id, document.kind)?;
            write_document_file(conn, &file_path, &document.content)?;
            files.push(file_path.clone());
            upsert_document_row(&tx, document, &file_path)?;
            save_document_index(&tx, document)?;
            imported += 1;
        }
        tx.commit().map_err(sqlite_error)?;
        Ok(imported)
    })();
    if result.is_err() {
        for file_path in &files {
            remove_document_file(conn, file_path);
        }
    }
    result
}

/// 删除文件夹及其子孙文件夹，同时清理其中文档与 SAG 索引。
pub fn delete_folder_tree(conn: &Connection, folder_id: &str) -> Result<()> {
    let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
    let folders = list_folders(&tx)?;
    let mut folder_ids = std::collections::BTreeSet::from([folder_id.to_string()]);
    let mut changed = true;
    while changed {
        changed = false;
        for folder in &folders {
            if folder
                .parent_id
                .as_deref()
                .is_some_and(|parent| folder_ids.contains(parent))
                && folder_ids.insert(folder.id.clone())
            {
                changed = true;
            }
        }
    }
    let document_files = list_documents(&tx)?
        .into_iter()
        .filter(|document| {
            document
                .folder_id
                .as_deref()
                .is_some_and(|id| folder_ids.contains(id))
        })
        .map(|document| document.id)
        .map(|id| -> Result<(String, Option<String>)> {
            let file_path = tx
                .query_row(
                    "SELECT file_path FROM knowledge_documents WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_error)?;
            Ok((id, file_path))
        })
        .collect::<Result<Vec<_>>>()?;
    for (id, _) in &document_files {
        fluxdb_sag2::delete_document(&tx, id).map_err(sqlite_error)?;
        tx.execute("DELETE FROM knowledge_documents WHERE id = ?1", params![id])
            .map_err(sqlite_error)?;
    }
    for id in &folder_ids {
        tx.execute("DELETE FROM knowledge_folders WHERE id = ?1", params![id])
            .map_err(sqlite_error)?;
    }
    tx.commit().map_err(sqlite_error)?;
    for (_, file_path) in document_files {
        if let Some(file_path) = file_path {
            remove_document_file(conn, &file_path);
        }
    }
    Ok(())
}

/// 同一父级内下一个排序序号；文件夹与文档共用序列。
pub fn next_sibling_sort_order(conn: &Connection, parent_id: Option<&str>) -> Result<i64> {
    conn.query_row(
        "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM (
             SELECT sort_order FROM knowledge_folders WHERE parent_id IS ?1
             UNION ALL
             SELECT sort_order FROM knowledge_documents WHERE folder_id IS ?1
         )",
        params![parent_id],
        |row| row.get(0),
    )
    .map_err(sqlite_error)
}

/// 事务内更新拖拽移动的父级与同父级排序。
pub fn apply_node_layout(
    conn: &Connection,
    folder_updates: &[(String, Option<String>, i64)],
    document_updates: &[(String, Option<String>, i64)],
) -> Result<()> {
    let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
    for (id, parent_id, sort_order) in folder_updates {
        let changed = tx
            .execute(
                "UPDATE knowledge_folders SET parent_id = ?2, sort_order = ?3 WHERE id = ?1",
                params![id, parent_id, sort_order],
            )
            .map_err(sqlite_error)?;
        if changed != 1 {
            return Err(fluxdb_core::Error::new(
                fluxdb_core::ErrorKind::Internal,
                "文件夹不存在或已删除",
            ));
        }
    }
    for (id, folder_id, sort_order) in document_updates {
        let changed = tx
            .execute(
                "UPDATE knowledge_documents SET folder_id = ?2, sort_order = ?3 WHERE id = ?1",
                params![id, folder_id, sort_order],
            )
            .map_err(sqlite_error)?;
        if changed != 1 {
            return Err(fluxdb_core::Error::new(
                fluxdb_core::ErrorKind::Internal,
                "文档不存在或已删除",
            ));
        }
    }
    tx.commit().map_err(sqlite_error)
}

pub fn set_document_folder(conn: &Connection, id: &str, folder_id: Option<&str>) -> Result<()> {
    if id == BUILTIN_USER_GUIDE_ID {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "内置使用手册为只读文档，不能修改",
        ));
    }
    conn.execute(
        "UPDATE knowledge_documents SET folder_id = ?2 WHERE id = ?1",
        params![id, folder_id],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

pub fn set_document_connection(
    conn: &Connection,
    id: &str,
    connection_id: Option<ConnectionId>,
) -> Result<()> {
    if id == BUILTIN_USER_GUIDE_ID {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "内置使用手册为只读文档，不能修改",
        ));
    }
    conn.execute(
        "UPDATE knowledge_documents SET connection_id = ?2 WHERE id = ?1",
        params![id, connection_id.map(|id| id.0 as i64)],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

pub fn set_document_favorite(conn: &Connection, id: &str, favorite: bool) -> Result<()> {
    if id == BUILTIN_USER_GUIDE_ID {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "内置使用手册为只读文档，不能修改",
        ));
    }
    conn.execute(
        "UPDATE knowledge_documents SET favorite = ?2 WHERE id = ?1",
        params![id, i64::from(favorite)],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

/// 查询文档是否参与本地 SAG 检索；文档不存在返回 `None`。
pub fn document_sag_enabled(conn: &Connection, id: &str) -> Result<Option<bool>> {
    conn.query_row(
        "SELECT sag_enabled FROM knowledge_documents WHERE id = ?1",
        params![id],
        |row| Ok(row.get::<_, i64>(0)? != 0),
    )
    .optional()
    .map_err(sqlite_error)
}

/// 切换文档是否参与 SAG 检索；关闭时清理索引，开启时按当前正文重建索引。
///
/// 不改 `updated_at`，也不触碰正文文件。
pub fn set_document_sag_enabled(conn: &Connection, id: &str, enabled: bool) -> Result<()> {
    if id == BUILTIN_USER_GUIDE_ID {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "内置使用手册为只读文档，不能修改",
        ));
    }
    let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
    let changed = tx
        .execute(
            "UPDATE knowledge_documents SET sag_enabled = ?2 WHERE id = ?1",
            params![id, i64::from(enabled)],
        )
        .map_err(sqlite_error)?;
    if changed != 1 {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "文档不存在或已删除",
        ));
    }
    if enabled {
        let document = load_document(&tx, id)?.ok_or_else(|| {
            fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, "文档不存在或已删除")
        })?;
        fluxdb_sag2::index_document(&tx, &document.id, &document.title, &document.index_text())
            .map_err(sqlite_error)?;
    } else {
        fluxdb_sag2::delete_document(&tx, id).map_err(sqlite_error)?;
    }
    tx.commit().map_err(sqlite_error)
}

pub fn delete_document(conn: &Connection, id: &str) -> Result<()> {
    if id == BUILTIN_USER_GUIDE_ID {
        return Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            "内置使用手册为只读文档，不能删除",
        ));
    }
    let file_path: Option<String> = conn
        .query_row(
            "SELECT file_path FROM knowledge_documents WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(sqlite_error)?;
    let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
    fluxdb_sag2::delete_document(&tx, id).map_err(sqlite_error)?;
    tx.execute("DELETE FROM knowledge_documents WHERE id = ?1", params![id])
        .map_err(sqlite_error)?;
    tx.commit().map_err(sqlite_error)?;
    if let Some(file_path) = file_path {
        remove_document_file(conn, &file_path);
    }
    Ok(())
}

/// 已同步的内置使用手册应用版本；缺失表示尚未从远端拉取成功。
pub fn builtin_manual_version(conn: &Connection) -> Result<Option<String>> {
    crate::sqlite::get_json(conn, BUILTIN_MANUAL_VERSION_KEY)
}

pub fn set_builtin_manual_version(conn: &Connection, version: &str) -> Result<()> {
    crate::sqlite::put_json(conn, BUILTIN_MANUAL_VERSION_KEY, &version)
}

/// 已同步的内置使用手册图片版本；缺失表示当前版本图片尚未全部下载完成。
pub fn builtin_manual_images_version(conn: &Connection) -> Result<Option<String>> {
    crate::sqlite::get_json(conn, BUILTIN_MANUAL_IMAGES_VERSION_KEY)
}

pub fn set_builtin_manual_images_version(conn: &Connection, version: &str) -> Result<()> {
    crate::sqlite::put_json(conn, BUILTIN_MANUAL_IMAGES_VERSION_KEY, &version)
}

pub fn search_documents(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<KnowledgeSearchHit>> {
    let query = query.trim();
    if query.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let hits = fluxdb_sag2::search(conn, query, limit).map_err(sqlite_error)?;
    Ok(map_search_hits(hits, query))
}

/// 带决策模型评分回调的检索；回调返回 `None` 或非法分数时回退本地 BM25。
pub fn search_documents_with_scorer<F>(
    conn: &Connection,
    query: &str,
    limit: usize,
    mut scorer: F,
) -> Result<Vec<KnowledgeSearchHit>>
where
    F: FnMut(&fluxdb_sag2::ScoreRequest) -> Option<Vec<(i64, f64)>>,
{
    let query = query.trim();
    if query.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let callback: &mut dyn FnMut(&fluxdb_sag2::ScoreRequest) -> Option<Vec<(i64, f64)>> =
        &mut scorer;
    let hits = fluxdb_sag2::search_with_scorer(conn, query, limit, Some(callback))
        .map_err(sqlite_error)?;
    Ok(map_search_hits(hits, query))
}

fn map_search_hits(hits: Vec<fluxdb_sag2::SagHit>, query: &str) -> Vec<KnowledgeSearchHit> {
    let query_lower = query.to_lowercase();
    let terms = fluxdb_sag2::highlight_terms(query);
    hits.into_iter()
        .map(|hit| KnowledgeSearchHit {
            document_id: hit.document_id,
            document_title: hit.document_title,
            chunk_index: hit.chunk_index,
            heading: hit.heading,
            snippet: snippet_around(&hit.content, &query_lower, &terms, 180),
            score: hit.score,
        })
        .collect()
}

fn snippet_around(content: &str, query_lower: &str, terms: &[String], max_chars: usize) -> String {
    let chars: Vec<char> = content.chars().collect();
    if chars.len() <= max_chars {
        return content.trim().to_string();
    }
    // 优先定位到高亮词项命中点；自然语言长查询未必整句出现在片段中。
    let byte_pos = fluxdb_core::knowledge_highlight_ranges(content, terms)
        .first()
        .map(|&(start, _)| start)
        .or_else(|| content.to_lowercase().find(query_lower))
        .unwrap_or(0);
    let char_pos = content[..byte_pos].chars().count();
    let start = char_pos.saturating_sub(max_chars / 3);
    let end = (start + max_chars).min(chars.len());
    let mut snippet: String = chars[start..end].iter().collect();
    if start > 0 {
        snippet.insert(0, '…');
    }
    if end < chars.len() {
        snippet.push('…');
    }
    snippet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_conn(tag: &str) -> (Connection, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-knowledge-store-{tag}-{}",
            rand::random::<u64>()
        ));
        let conn = crate::sqlite::open(&root).expect("open disk sqlite");
        ensure_schema(&conn).expect("schema");
        (conn, root)
    }

    #[test]
    fn save_indexes_and_searches_markdown_and_notebook() {
        let (conn, root) = test_conn("save");
        let markdown_path = root.join("knowledge").join("doc-1.md");
        let markdown = KnowledgeDocument {
            id: "doc-1".into(),
            title: "连接排障".into(),
            kind: KnowledgeDocumentKind::Markdown,
            content: "# 连接池\n连接超时先检查网络和防火墙。\n# 索引\n联合索引遵循最左前缀。"
                .into(),
            updated_at: 1,
            folder_id: None,
            favorite: false,
            connection_id: None,
        };
        save_document(&conn, &markdown).expect("save markdown");
        assert_eq!(
            fs::read_to_string(&markdown_path).expect("markdown file"),
            markdown.content
        );
        let loaded = load_document(&conn, "doc-1")
            .expect("load markdown")
            .expect("exists");
        assert_eq!(loaded.content, markdown.content);
        let hits = search_documents(&conn, "防火墙", 10).expect("search");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].document_id, "doc-1");
        assert_eq!(hits[0].heading, "连接池");
        assert!(hits[0].snippet.contains("防火墙"));

        let cells = vec![
            fluxdb_core::KnowledgeCell {
                id: "c1".into(),
                kind: fluxdb_core::KnowledgeCellKind::Markdown,
                source: "订单统计".into(),
            },
            fluxdb_core::KnowledgeCell {
                id: "c2".into(),
                kind: fluxdb_core::KnowledgeCellKind::Sql,
                source: "SELECT count(*) FROM orders WHERE status = 'paid'".into(),
            },
        ];
        let notebook = KnowledgeDocument {
            id: "doc-2".into(),
            title: "订单 Notebook".into(),
            kind: KnowledgeDocumentKind::Notebook,
            content: KnowledgeDocument::encode_notebook_cells(&cells).expect("encode"),
            updated_at: 2,
            folder_id: None,
            favorite: false,
            connection_id: Some(ConnectionId(7)),
        };
        save_document(&conn, &notebook).expect("save notebook");
        let hits = search_documents(&conn, "orders paid", 10).expect("search notebook");
        assert!(hits.iter().any(|hit| hit.document_id == "doc-2"));
        assert!(!hits.iter().any(|hit| hit.document_id == "doc-1"));

        delete_document(&conn, "doc-2").expect("delete");
        let hits = search_documents(&conn, "orders paid", 10).expect("search after delete");
        assert!(hits.is_empty());
        let sag_documents: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sag2_documents WHERE id = 'doc-2'",
                [],
                |row| row.get(0),
            )
            .expect("count sag documents");
        let sag_chunks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sag2_chunks WHERE document_id = 'doc-2'",
                [],
                |row| row.get(0),
            )
            .expect("count sag chunks");
        assert_eq!(sag_documents, 0);
        assert_eq!(sag_chunks, 0);
        assert!(!root.join("knowledge").join("doc-2.json").exists());
        drop(conn);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn folders_and_favorites_round_trip() {
        let (conn, root) = test_conn("folders");
        save_folder(
            &conn,
            &KnowledgeFolder {
                id: "folder-1".into(),
                name: "工作".into(),
                parent_id: None,
                sort_order: 0,
            },
        )
        .expect("save folder");
        let document = KnowledgeDocument {
            id: "doc-1".into(),
            title: "排障".into(),
            kind: KnowledgeDocumentKind::Markdown,
            content: "正文".into(),
            updated_at: 1,
            folder_id: Some("folder-1".into()),
            favorite: true,
            connection_id: Some(ConnectionId(9)),
        };
        save_document(&conn, &document).expect("save document");

        let folders = list_folders(&conn).expect("list folders");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].name, "工作");
        let summaries = list_documents(&conn).expect("list documents");
        assert_eq!(summaries[0].folder_id.as_deref(), Some("folder-1"));
        assert!(summaries[0].favorite);

        set_document_favorite(&conn, "doc-1", false).expect("favorite");
        set_document_folder(&conn, "doc-1", None).expect("move");
        let loaded = load_document(&conn, "doc-1")
            .expect("load")
            .expect("exists");
        assert!(!loaded.favorite);
        assert_eq!(loaded.folder_id, None);
        assert_eq!(loaded.connection_id, Some(ConnectionId(9)));

        set_document_connection(&conn, "doc-1", Some(ConnectionId(12))).expect("connection");
        let loaded = load_document(&conn, "doc-1")
            .expect("load")
            .expect("exists");
        assert_eq!(loaded.connection_id, Some(ConnectionId(12)));
        drop(conn);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn delete_folder_tree_removes_descendants_documents_and_sag() {
        let (conn, root) = test_conn("delete-tree");
        let parent = KnowledgeFolder {
            id: "folder-parent".into(),
            name: "parent".into(),
            parent_id: None,
            sort_order: 0,
        };
        let child = KnowledgeFolder {
            id: "folder-child".into(),
            name: "child".into(),
            parent_id: Some(parent.id.clone()),
            sort_order: 1,
        };
        save_folder(&conn, &parent).expect("parent");
        save_folder(&conn, &child).expect("child");
        let document = KnowledgeDocument {
            id: "doc-in-child".into(),
            title: "child doc".into(),
            kind: KnowledgeDocumentKind::Markdown,
            content: "hello child".into(),
            updated_at: 1,
            folder_id: Some(child.id.clone()),
            favorite: false,
            connection_id: None,
        };
        save_document(&conn, &document).expect("document");
        delete_folder_tree(&conn, &parent.id).expect("delete tree");
        assert!(list_folders(&conn).expect("folders").is_empty());
        assert!(list_documents(&conn).expect("documents").is_empty());
        let sag_documents: i64 = conn
            .query_row("SELECT COUNT(*) FROM sag2_documents", [], |row| row.get(0))
            .expect("sag docs");
        let sag_chunks: i64 = conn
            .query_row("SELECT COUNT(*) FROM sag2_chunks", [], |row| row.get(0))
            .expect("sag chunks");
        assert_eq!(sag_documents, 0);
        assert_eq!(sag_chunks, 0);
        assert!(!root.join("knowledge").join("doc-in-child.md").exists());
        drop(conn);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sag_participation_toggle_persists_across_save_and_rebuilds_index() {
        let (conn, root) = test_conn("sag-toggle");
        let mut document = KnowledgeDocument {
            id: "doc-sag".into(),
            title: "SAG 开关".into(),
            kind: KnowledgeDocumentKind::Markdown,
            content: "alpha beta gamma".into(),
            updated_at: 1,
            folder_id: None,
            favorite: false,
            connection_id: None,
        };
        save_document(&conn, &document).expect("save document");
        assert!(document_sag_enabled(&conn, "doc-sag").expect("flag") == Some(true));
        assert!(
            !search_documents(&conn, "alpha", 10)
                .expect("search")
                .is_empty()
        );

        set_document_sag_enabled(&conn, "doc-sag", false).expect("exclude");
        assert_eq!(
            document_sag_enabled(&conn, "doc-sag").expect("flag"),
            Some(false)
        );
        assert!(
            search_documents(&conn, "alpha", 10)
                .expect("search")
                .is_empty()
        );
        assert_eq!(
            list_documents(&conn).expect("summaries")[0].sag_enabled,
            false
        );
        assert!(
            load_document(&conn, "doc-sag")
                .expect("load")
                .expect("document kept")
                .content
                .contains("alpha")
        );
        let sag_documents: i64 = conn
            .query_row("SELECT COUNT(*) FROM sag2_documents", [], |row| row.get(0))
            .expect("sag docs");
        assert_eq!(sag_documents, 0);

        // 再次保存保留退出状态，不会自动重新入索引。
        document.content = "alpha beta delta".into();
        document.updated_at = 2;
        save_document(&conn, &document).expect("save excluded");
        assert_eq!(
            document_sag_enabled(&conn, "doc-sag").expect("flag"),
            Some(false)
        );
        assert!(
            search_documents(&conn, "delta", 10)
                .expect("search")
                .is_empty()
        );

        set_document_sag_enabled(&conn, "doc-sag", true).expect("include");
        assert_eq!(
            document_sag_enabled(&conn, "doc-sag").expect("flag"),
            Some(true)
        );
        let hits = search_documents(&conn, "delta", 10).expect("search");
        assert_eq!(hits[0].document_id, "doc-sag");
        assert_eq!(hits[0].document_title, "SAG 开关");
        drop(conn);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn import_batch_creates_folders_and_rolls_back_on_failure() {
        let (conn, root) = test_conn("import-batch");
        let document = |id: &str, content: &str| KnowledgeDocument {
            id: id.into(),
            title: id.into(),
            kind: KnowledgeDocumentKind::Markdown,
            content: content.into(),
            updated_at: 1,
            folder_id: None,
            favorite: false,
            connection_id: None,
        };
        let mut folders = Vec::new();
        let mut items = vec![
            (
                vec!["parent".to_string(), "child".to_string()],
                document("ok-1", "alpha"),
            ),
            (vec!["parent".to_string()], document("bad id", "beta")),
        ];
        assert!(
            save_import_batch(&conn, None, &mut folders, &mut items).is_err(),
            "非法文档 id 必须让整批失败"
        );
        assert!(list_folders(&conn).expect("folders").is_empty());
        assert!(list_documents(&conn).expect("documents").is_empty());
        assert!(
            !root.join(KNOWLEDGE_DIR).join("ok-1.md").exists(),
            "回滚后不得残留本批正文文件"
        );

        let mut folders = Vec::new();
        let mut items = vec![
            (
                vec!["parent".to_string(), "child".to_string()],
                document("doc-1", "alpha"),
            ),
            (
                vec!["parent".to_string(), "child".to_string()],
                document("doc-2", "beta"),
            ),
        ];
        assert_eq!(
            save_import_batch(&conn, None, &mut folders, &mut items).expect("batch"),
            2
        );
        let stored_folders = list_folders(&conn).expect("folders");
        assert_eq!(stored_folders.len(), 2, "同名目录链只创建一次");
        assert_eq!(list_documents(&conn).expect("documents").len(), 2);
        assert!(
            search_documents(&conn, "alpha", 10)
                .expect("search")
                .iter()
                .any(|hit| hit.document_id == "doc-1")
        );
        drop(conn);
        let _ = fs::remove_dir_all(root);
    }
}
