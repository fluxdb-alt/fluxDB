//! 个人知识库持久化：文档存储与 SAG2 v10 本地索引委托。
//!
//! 索引随文档保存事务重建；检索默认在本地 FTS5 完成，也可由应用层注入决策模型评分。

use rusqlite::{Connection, OptionalExtension, params};

use fluxdb_core::{
    ConnectionId, KnowledgeDocument, KnowledgeDocumentKind, KnowledgeDocumentSummary,
    KnowledgeFolder, KnowledgeSearchHit, Result,
};

use crate::sqlite::sqlite_error;

pub use fluxdb_sag2::{
    ScoreCandidate as KnowledgeScoreCandidate, ScoreRequest as KnowledgeScoreRequest,
};

/// 检索片段高亮词项：与本地索引使用同一套分词与停用词规则。
pub fn search_highlight_terms(query: &str) -> Vec<String> {
    fluxdb_sag2::highlight_terms(query)
}

const CREATE_SQL: &str = "
CREATE TABLE IF NOT EXISTS knowledge_documents (
    id         TEXT PRIMARY KEY,
    title      TEXT NOT NULL,
    kind       TEXT NOT NULL,
    content    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    folder_id  TEXT,
    favorite   INTEGER NOT NULL DEFAULT 0,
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

pub fn list_documents(conn: &Connection) -> Result<Vec<KnowledgeDocumentSummary>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, title, kind, updated_at, folder_id, favorite, sort_order
               FROM knowledge_documents
              ORDER BY updated_at DESC, id ASC",
        )
        .map_err(sqlite_error)?;
    let rows = stmt
        .query_map([], |row| {
            let kind: String = row.get(2)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                kind,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)? != 0,
                row.get::<_, i64>(6)?,
            ))
        })
        .map_err(sqlite_error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sqlite_error)?;
    Ok(rows
        .into_iter()
        .map(
            |(id, title, kind, updated_at, folder_id, favorite, sort_order)| {
                KnowledgeDocumentSummary {
                    id,
                    title,
                    kind: KnowledgeDocumentKind::parse(&kind).unwrap_or_default(),
                    updated_at,
                    folder_id,
                    favorite,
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
    conn.query_row(
        "SELECT id, title, kind, content, updated_at, folder_id, favorite, connection_id
           FROM knowledge_documents
          WHERE id = ?1",
        params![id],
        |row| {
            let kind: String = row.get(2)?;
            Ok(KnowledgeDocument {
                id: row.get(0)?,
                title: row.get(1)?,
                kind: KnowledgeDocumentKind::parse(&kind).unwrap_or_default(),
                content: row.get(3)?,
                updated_at: row.get(4)?,
                folder_id: row.get(5)?,
                favorite: row.get::<_, i64>(6)? != 0,
                connection_id: row
                    .get::<_, Option<i64>>(7)?
                    .map(|id| ConnectionId(id as u64)),
            })
        },
    )
    .optional()
    .map_err(sqlite_error)
}

pub fn save_document(conn: &Connection, document: &KnowledgeDocument) -> Result<()> {
    let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
    tx.execute(
        "INSERT INTO knowledge_documents
             (id, title, kind, content, updated_at, folder_id, favorite, connection_id, sort_order)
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
             content = excluded.content,
             updated_at = excluded.updated_at,
             folder_id = excluded.folder_id,
             favorite = excluded.favorite,
             connection_id = excluded.connection_id",
        params![
            document.id,
            document.title,
            document.kind.as_str(),
            document.content,
            document.updated_at,
            document.folder_id,
            i64::from(document.favorite),
            document.connection_id.map(|id| id.0 as i64)
        ],
    )
    .map_err(sqlite_error)?;
    fluxdb_sag2::index_document(&tx, &document.id, &document.title, &document.index_text())
        .map_err(sqlite_error)?;
    tx.commit().map_err(sqlite_error)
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
    let document_ids = list_documents(&tx)?
        .into_iter()
        .filter(|document| {
            document
                .folder_id
                .as_deref()
                .is_some_and(|id| folder_ids.contains(id))
        })
        .map(|document| document.id)
        .collect::<Vec<_>>();
    for id in &document_ids {
        fluxdb_sag2::delete_document(&tx, id).map_err(sqlite_error)?;
        tx.execute("DELETE FROM knowledge_documents WHERE id = ?1", params![id])
            .map_err(sqlite_error)?;
    }
    for id in &folder_ids {
        tx.execute("DELETE FROM knowledge_folders WHERE id = ?1", params![id])
            .map_err(sqlite_error)?;
    }
    tx.commit().map_err(sqlite_error)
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
    conn.execute(
        "UPDATE knowledge_documents SET connection_id = ?2 WHERE id = ?1",
        params![id, connection_id.map(|id| id.0 as i64)],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

pub fn set_document_favorite(conn: &Connection, id: &str, favorite: bool) -> Result<()> {
    conn.execute(
        "UPDATE knowledge_documents SET favorite = ?2 WHERE id = ?1",
        params![id, i64::from(favorite)],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

pub fn delete_document(conn: &Connection, id: &str) -> Result<()> {
    let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
    fluxdb_sag2::delete_document(&tx, id).map_err(sqlite_error)?;
    tx.execute("DELETE FROM knowledge_documents WHERE id = ?1", params![id])
        .map_err(sqlite_error)?;
    tx.commit().map_err(sqlite_error)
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

    #[test]
    fn save_indexes_and_searches_markdown_and_notebook() {
        let conn = Connection::open_in_memory().expect("open memory sqlite");
        ensure_schema(&conn).expect("schema");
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
    }

    #[test]
    fn folders_and_favorites_round_trip() {
        let conn = Connection::open_in_memory().expect("open memory sqlite");
        ensure_schema(&conn).expect("schema");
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
    }

    #[test]
    fn delete_folder_tree_removes_descendants_documents_and_sag() {
        let conn = Connection::open_in_memory().expect("memory db");
        ensure_schema(&conn).expect("schema");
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
    }
}
