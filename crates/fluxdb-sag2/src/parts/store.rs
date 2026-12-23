//! SAG2 知识库索引与本地查询。
//!
//! 文档内容按 Markdown 标题分块并以 SAG-Wiki 分词结果写入 FTS5；
//! 检索复用 SAG2 v10 的标题修复、扩展词、多跳召回与 DPP 多样性重排。

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{Connection, params};

use crate::retrieval;
use crate::sag2_v10::{Corpus, VocabularyBuilder};
use crate::text::{self, quote};
use crate::types::{Candidate, SagHit, ScoreFn};

const CREATE_SQL: &str = "
CREATE TABLE IF NOT EXISTS sag2_documents (
    id         TEXT PRIMARY KEY,
    title      TEXT NOT NULL,
    vocabulary TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sag2_chunks (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    document_id TEXT NOT NULL,
    chunk_index INTEGER NOT NULL,
    heading     TEXT NOT NULL,
    content     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sag2_chunks_document ON sag2_chunks(document_id);
CREATE VIRTUAL TABLE IF NOT EXISTS sag2_fts USING fts5(title, heading, body);
";

pub fn ensure_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(CREATE_SQL)?;
    Ok(())
}

/// 重建文档的分块与 FTS 索引；调用方负责外层事务。
pub fn index_document(conn: &Connection, id: &str, title: &str, content: &str) -> Result<()> {
    let chunks = text::chunk_document(content);
    let mut vocabulary = VocabularyBuilder::new(usize::MAX);
    vocabulary.extend(content)?;
    let mut terms: Vec<String> = vocabulary.finish().into_iter().collect();
    terms.sort();
    let vocabulary_json = serde_json::to_string(&terms)?;

    conn.execute(
        "DELETE FROM sag2_fts WHERE rowid IN (SELECT id FROM sag2_chunks WHERE document_id = ?1)",
        params![id],
    )?;
    conn.execute(
        "DELETE FROM sag2_chunks WHERE document_id = ?1",
        params![id],
    )?;
    conn.execute(
        "INSERT INTO sag2_documents (id, title, vocabulary) VALUES (?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET
             title = excluded.title,
             vocabulary = excluded.vocabulary",
        params![id, title, vocabulary_json],
    )?;

    let indexed_title = text::index_text(title);
    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let indexed_heading = text::index_text(&chunk.heading);
        let indexed_content = text::index_text(&chunk.content);
        conn.execute(
            "INSERT INTO sag2_chunks (document_id, chunk_index, heading, content)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, chunk_index as i64, chunk.heading, chunk.content],
        )?;
        let chunk_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO sag2_fts (rowid, title, heading, body) VALUES (?1, ?2, ?3, ?4)",
            params![chunk_id, indexed_title, indexed_heading, indexed_content],
        )?;
    }
    Ok(())
}

/// 删除文档索引；调用方负责外层事务。
pub fn delete_document(conn: &Connection, id: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM sag2_fts WHERE rowid IN (SELECT id FROM sag2_chunks WHERE document_id = ?1)",
        params![id],
    )?;
    conn.execute(
        "DELETE FROM sag2_chunks WHERE document_id = ?1",
        params![id],
    )?;
    conn.execute("DELETE FROM sag2_documents WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn search(conn: &Connection, query: &str, limit: usize) -> Result<Vec<SagHit>> {
    retrieval::search(conn, query, limit, None)
}

/// 带可选决策模型评分回调的检索；回调返回 `None` 或非法分数时自动回退本地 BM25。
pub fn search_with_scorer(
    conn: &Connection,
    query: &str,
    limit: usize,
    scorer: Option<&mut ScoreFn<'_>>,
) -> Result<Vec<SagHit>> {
    retrieval::search(conn, query, limit, scorer)
}

pub(crate) fn corpus(conn: &Connection) -> Result<Corpus> {
    let mut stmt = conn.prepare(
        "SELECT title, vocabulary
           FROM sag2_documents
          WHERE EXISTS (
                SELECT 1 FROM sag2_chunks c WHERE c.document_id = sag2_documents.id
          )
          ORDER BY id",
    )?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut documents = Vec::with_capacity(rows.len());
    for (title, vocabulary) in rows {
        let terms: Vec<String> = serde_json::from_str(&vocabulary)?;
        documents.push((title, terms.into_iter().collect::<HashSet<_>>()));
    }
    Corpus::from_vocabulary(documents)
}

pub(crate) fn has_candidate_match(
    conn: &Connection,
    expression: &str,
    excluded: &[i64],
) -> Result<bool> {
    if expression.trim().is_empty() {
        return Ok(false);
    }
    let found: bool = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM sag2_fts
             WHERE sag2_fts MATCH ?1
               AND rowid NOT IN (SELECT value FROM json_each(?2))
             LIMIT 1
         )",
        params![expression, serde_json::to_string(excluded)?],
        |row| row.get(0),
    )?;
    Ok(found)
}

pub(crate) fn chunk_count(conn: &Connection) -> Result<usize> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM sag2_chunks", [], |row| row.get(0))?;
    Ok(count as usize)
}

pub(crate) fn frequencies(conn: &Connection, terms: &[String]) -> Result<HashMap<String, usize>> {
    let mut stmt = conn.prepare("SELECT COUNT(*) FROM sag2_fts WHERE sag2_fts MATCH ?1")?;
    let mut result = HashMap::with_capacity(terms.len());
    for term in terms {
        let expression = format!("body : {}", quote(term));
        let count: i64 = stmt.query_row([expression], |row| row.get(0))?;
        result.insert(term.clone(), count as usize);
    }
    Ok(result)
}

pub(crate) fn candidate_query(
    conn: &Connection,
    expression: &str,
    required: Option<&str>,
    excluded: &[i64],
    limit: usize,
) -> Result<Vec<Candidate>> {
    if limit == 0 || expression.trim().is_empty() {
        return Ok(Vec::new());
    }
    let expression = match required {
        Some(required) => format!("({expression}) AND ({required})"),
        None => expression.to_owned(),
    };
    let mut stmt = conn.prepare(
        "WITH top_hits AS MATERIALIZED (
            SELECT rowid, bm25(sag2_fts, 2.0, 2.0, 1.0) AS rank
              FROM sag2_fts
             WHERE sag2_fts MATCH ?1
               AND rowid NOT IN (SELECT value FROM json_each(?2))
             ORDER BY rank, rowid
             LIMIT ?3
         )
         SELECT c.id, c.document_id, d.title, c.chunk_index, c.heading, c.content, h.rank
           FROM top_hits h
           JOIN sag2_chunks c ON c.id = h.rowid
           JOIN sag2_documents d ON d.id = c.document_id
          ORDER BY h.rank, c.id",
    )?;
    let rows = stmt.query_map(
        params![expression, serde_json::to_string(excluded)?, limit as i64],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, f64>(6)?,
            ))
        },
    )?;
    let mut candidates = Vec::new();
    for row in rows {
        let (id, document_id, title, chunk_index, heading, content, bm25) = row?;
        candidates.push(Candidate {
            id,
            document_id,
            title,
            heading,
            chunk_index: chunk_index.max(0) as usize,
            content,
            score: (-bm25).max(0.0),
            order: candidates.len(),
        });
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ScoreRequest;

    fn open() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory sqlite");
        ensure_schema(&conn).expect("schema");
        conn
    }

    #[test]
    fn indexes_markdown_and_searches_chinese_terms() {
        let conn = open();
        index_document(
            &conn,
            "doc-1",
            "连接排障",
            "# 连接池\n连接超时先检查网络和防火墙。\n# 索引\n联合索引遵循最左前缀。",
        )
        .expect("index");
        let hits = search(&conn, "防火墙", 10).expect("search");
        assert!(!hits.is_empty());
        assert_eq!(hits[0].document_id, "doc-1");
        assert_eq!(hits[0].heading, "连接池");
        assert!(hits[0].content.contains("防火墙"));
    }

    #[test]
    fn repairs_folded_title_alias() {
        let conn = open();
        index_document(&conn, "doc-1", "Café", "notes about coffee").expect("index");
        let hits = search(&conn, "cafe", 10).expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].document_id, "doc-1");
    }

    #[test]
    fn expands_one_hop_to_related_chunk() {
        let conn = open();
        index_document(&conn, "doc-1", "Alpha", "alpha beta").expect("index doc1");
        index_document(&conn, "doc-2", "Beta", "beta gamma").expect("index doc2");
        let hits = search(&conn, "alpha", 10).expect("search");
        assert!(hits.iter().any(|hit| hit.document_id == "doc-1"));
        assert!(hits.iter().any(|hit| hit.document_id == "doc-2"));
    }

    #[test]
    fn delete_removes_document_from_index() {
        let conn = open();
        index_document(
            &conn,
            "doc-1",
            "订单",
            "SELECT count(*) FROM orders WHERE paid",
        )
        .expect("index");
        assert!(!search(&conn, "orders paid", 10).expect("search").is_empty());
        delete_document(&conn, "doc-1").expect("delete");
        assert!(search(&conn, "orders paid", 10).expect("search").is_empty());
    }

    #[test]
    fn indexes_code_identifiers_with_camel_case_parts() {
        let conn = open();
        index_document(
            &conn,
            "doc-1",
            "API",
            "AuthorizationGrantStatus is checked in HTTPServer.",
        )
        .expect("index");
        assert!(!search(&conn, "grant", 10).expect("grant").is_empty());
        assert!(!search(&conn, "server", 10).expect("server").is_empty());
    }

    #[test]
    fn scorer_scores_reorder_hits_and_invalid_scores_fall_back_local() {
        let conn = open();
        index_document(&conn, "doc-1", "Alpha", "alpha shared").expect("index doc1");
        index_document(&conn, "doc-2", "Beta", "alpha shared").expect("index doc2");
        let mut scorer = |request: &ScoreRequest| {
            let scores = request
                .candidates
                .iter()
                .map(|candidate| {
                    let score = if candidate.title == "Beta" { 1.0 } else { 0.1 };
                    (candidate.id, score)
                })
                .collect();
            Some(scores)
        };
        let hits = search_with_scorer(&conn, "alpha", 10, Some(&mut scorer)).expect("search");
        assert_eq!(hits[0].document_id, "doc-2");

        let mut invalid = |_: &ScoreRequest| Some(vec![(1, 2.0)]);
        let fallback =
            search_with_scorer(&conn, "alpha", 10, Some(&mut invalid)).expect("fallback");
        assert!(!fallback.is_empty());
        assert!(fallback.iter().all(|hit| hit.score >= 0.0));
    }
}
