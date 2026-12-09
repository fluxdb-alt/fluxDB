//! HTTP 请求历史：整条 JSON 记录（请求 + 响应）以 AES-256-GCM 密文保存。
//! 请求头/体与响应正文可能含凭据，不落 TOML、日志或快照。

use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::HttpHistoryRecord;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_history (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    version INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL
);";
const VERSION: i64 = 1;
const NONCE_LEN: usize = 12;
/// ponytail: 固定保留最近 100 条；要按磁盘配额保留时再加配置。
const KEEP_LATEST: i64 = 100;

pub(crate) fn ensure_schema(conn: &Connection) -> fluxdb_core::Result<()> {
    conn.execute_batch(CREATE_SQL)
        .map_err(crate::sqlite::sqlite_error)
}

fn open(root: &Path) -> Result<Connection, CredentialError> {
    let conn = crate::sqlite::open(root).map_err(|e| CredentialError::Failure(e.to_string()))?;
    crate::sqlite::create_schema(&conn).map_err(|e| CredentialError::Failure(e.to_string()))?;
    Ok(conn)
}

fn cipher(root: &Path) -> Result<Aes256Gcm, CredentialError> {
    crate::secret_crypto::load_cipher(root).map(|(cipher, _)| cipher)
}

fn db_error(error: rusqlite::Error) -> CredentialError {
    CredentialError::Failure(format!("HTTP 请求历史数据库错误: {error}"))
}

pub(crate) fn load_all(root: &Path) -> Result<Vec<HttpHistoryRecord>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT id, version, nonce, ciphertext FROM http_history ORDER BY created_at DESC")
        .map_err(db_error)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(db_error)?;
    let cipher = cipher(root)?;
    let mut out = Vec::new();
    for row in rows {
        let (id, version, nonce, ciphertext): (String, i64, Vec<u8>, Vec<u8>) =
            row.map_err(db_error)?;
        if version != VERSION || nonce.len() != NONCE_LEN {
            return Err(CredentialError::Failure(
                "HTTP 请求历史密文格式不识别".into(),
            ));
        }
        let aad = crate::secret_crypto::http_history_aad(&id);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CredentialError::Failure("HTTP 请求历史认证失败".into()))?;
        let record: HttpHistoryRecord = serde_json::from_slice(&plaintext)
            .map_err(|_| CredentialError::Failure("HTTP 请求历史记录损坏".into()))?;
        out.push(record);
    }
    Ok(out)
}

pub(crate) fn write(root: &Path, record: &HttpHistoryRecord) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(record)
        .map_err(|_| CredentialError::Failure("HTTP 请求历史序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let aad = crate::secret_crypto::http_history_aad(&record.id);
    let ciphertext = cipher(root)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP 请求历史加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_history (id, created_at, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
             created_at = excluded.created_at,
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![
            record.id,
            record.created_at_ms as i64,
            VERSION,
            nonce.to_vec(),
            ciphertext
        ],
    )
    .map_err(db_error)?;
    conn.execute(
        "DELETE FROM http_history WHERE id NOT IN (
            SELECT id FROM http_history ORDER BY created_at DESC LIMIT ?1
        )",
        params![KEEP_LATEST],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn delete(root: &Path, id: &str) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_history WHERE id = ?1", params![id])
        .map_err(db_error)?;
    Ok(())
}

pub(crate) fn clear(root: &Path) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_history", [])
        .map_err(db_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("fluxdb-http-history-{tag}-{nanos}"))
    }

    fn sample(id: &str) -> HttpHistoryRecord {
        HttpHistoryRecord {
            id: id.into(),
            created_at_ms: 1,
            method: "POST".into(),
            url: "https://example.test/login".into(),
            headers: "Authorization: Bearer history-secret".into(),
            body: "{\"password\":\"history-body-secret\"}".into(),
            environment_id: None,
            collection: String::new(),
            status: 200,
            reason: "OK".into(),
            response_headers: vec![("content-type".into(), "application/json".into())],
            response_body: "{\"token\":\"history-response-secret\"}".into(),
            body_bytes: 34,
            truncated: false,
            elapsed_ms: 12,
            error: String::new(),
        }
    }

    #[test]
    fn saves_loads_and_keeps_history_encrypted() {
        let root = temp_root("crud");
        let record = sample("h-1");
        write(&root, &record).expect("write history");
        let db = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("history-secret"));
        assert!(!db_text.contains("history-body-secret"));
        assert!(!db_text.contains("history-response-secret"));
        let loaded = load_all(&root).expect("load history");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0] == record);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn deletes_and_clears_encrypted_history() {
        let root = temp_root("delete");
        write(&root, &sample("h-1")).expect("write first");
        write(&root, &sample("h-2")).expect("write second");
        delete(&root, "h-1").expect("delete one");
        let loaded = load_all(&root).expect("load after delete");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "h-2");
        clear(&root).expect("clear history");
        assert!(load_all(&root).expect("load after clear").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn aad_binds_ciphertext_to_history_id() {
        let root = temp_root("aad");
        write(&root, &sample("h-a")).expect("write history");
        let conn = open(&root).expect("open db");
        conn.execute("UPDATE http_history SET id = 'h-b' WHERE id = 'h-a'", [])
            .expect("move ciphertext to another id");
        drop(conn);
        assert!(load_all(&root).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
