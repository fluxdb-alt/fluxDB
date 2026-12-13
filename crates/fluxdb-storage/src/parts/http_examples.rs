//! HTTP 响应示例：整条 JSON 记录（响应头 + 正文）以 AES-256-GCM 密文保存。
//! Set-Cookie 与正文可能含敏感数据，不落明文表、日志或快照。

use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::SavedHttpExample;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_examples (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    version INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL
);";
const VERSION: i64 = 1;
const NONCE_LEN: usize = 12;
/// ponytail: 全局最多保留最近 200 条示例；要按图库配额管理时再加。
const KEEP_LATEST: i64 = 200;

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
    CredentialError::Failure(format!("HTTP 响应示例数据库错误: {error}"))
}

pub(crate) fn load_all(root: &Path) -> Result<Vec<SavedHttpExample>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare(
            "SELECT id, version, nonce, ciphertext FROM http_examples ORDER BY created_at DESC",
        )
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
                "HTTP 响应示例密文格式不识别".into(),
            ));
        }
        let aad = crate::secret_crypto::http_example_aad(&id);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CredentialError::Failure("HTTP 响应示例认证失败".into()))?;
        let example: SavedHttpExample = serde_json::from_slice(&plaintext)
            .map_err(|_| CredentialError::Failure("HTTP 响应示例记录损坏".into()))?;
        out.push(example);
    }
    Ok(out)
}

pub(crate) fn write(root: &Path, example: &SavedHttpExample) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(example)
        .map_err(|_| CredentialError::Failure("HTTP 响应示例序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let aad = crate::secret_crypto::http_example_aad(&example.id);
    let ciphertext = cipher(root)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP 响应示例加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_examples (id, created_at, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
             created_at = excluded.created_at,
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![
            example.id,
            example.created_at_ms as i64,
            VERSION,
            nonce.to_vec(),
            ciphertext
        ],
    )
    .map_err(db_error)?;
    conn.execute(
        "DELETE FROM http_examples WHERE id IN (
            SELECT id FROM http_examples ORDER BY created_at DESC LIMIT -1 OFFSET ?1
        )",
        params![KEEP_LATEST],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn delete(root: &Path, id: &str) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_examples WHERE id = ?1", params![id])
        .map_err(db_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        std::env::temp_dir().join(format!("fluxdb-http-example-{tag}-{millis}"))
    }

    fn sample(id: &str) -> SavedHttpExample {
        SavedHttpExample {
            id: id.into(),
            request_id: "req-1".into(),
            name: "200 OK".into(),
            created_at_ms: 1,
            case_kind: "debug".into(),
            save_response: true,
            status: 200,
            reason: "OK".into(),
            headers: vec![("Set-Cookie".into(), "session=secret-cookie-value".into())],
            body: "{\"token\":\"secret-body\"}".into(),
            body_bytes: 24,
            truncated: false,
            elapsed_ms: 12,
        }
    }

    #[test]
    fn saves_loads_and_deletes_encrypted_example() {
        let root = temp_root("crud");
        let example = sample("ex-1");
        write(&root, &example).expect("write example");
        let db = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("secret-cookie-value"));
        assert!(!db_text.contains("secret-body"));
        let loaded = load_all(&root).expect("load examples");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0] == example);
        delete(&root, "ex-1").expect("delete example");
        assert!(load_all(&root).expect("load after delete").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn aad_binds_ciphertext_to_example_id() {
        let root = temp_root("aad");
        let example = sample("ex-a");
        write(&root, &example).expect("write example");
        let conn = open(&root).expect("open db");
        conn.execute("UPDATE http_examples SET id = 'ex-b' WHERE id = 'ex-a'", [])
            .expect("move ciphertext to another id");
        drop(conn);
        assert!(load_all(&root).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
