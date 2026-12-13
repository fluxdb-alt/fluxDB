//! 已保存的 API 请求：整条 JSON 记录以 AES-256-GCM 密文保存。
//! 请求头/体可能含凭据，不落 TOML、日志或快照。

use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::SavedHttpRequest;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_saved_requests (
    id TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL
);";
const VERSION: i64 = 1;
const NONCE_LEN: usize = 12;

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
    CredentialError::Failure(format!("HTTP 已保存请求数据库错误: {error}"))
}

pub(crate) fn load_all(root: &Path) -> Result<Vec<SavedHttpRequest>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT id, version, nonce, ciphertext FROM http_saved_requests ORDER BY id")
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
                "HTTP 已保存请求密文格式不识别".into(),
            ));
        }
        let aad = crate::secret_crypto::http_saved_request_aad(&id);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CredentialError::Failure("HTTP 已保存请求认证失败".into()))?;
        let request: SavedHttpRequest = serde_json::from_slice(&plaintext)
            .map_err(|_| CredentialError::Failure("HTTP 已保存请求记录损坏".into()))?;
        out.push(request);
    }
    Ok(out)
}

pub(crate) fn write(root: &Path, request: &SavedHttpRequest) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(request)
        .map_err(|_| CredentialError::Failure("HTTP 已保存请求序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let aad = crate::secret_crypto::http_saved_request_aad(&request.id);
    let ciphertext = cipher(root)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP 已保存请求加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_saved_requests (id, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![request.id, VERSION, nonce.to_vec(), ciphertext],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn delete(root: &Path, id: &str) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_saved_requests WHERE id = ?1", params![id])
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
        std::env::temp_dir().join(format!("fluxdb-http-saved-{tag}-{millis}"))
    }

    fn sample(id: &str) -> SavedHttpRequest {
        SavedHttpRequest {
            id: id.into(),
            name: "Login".into(),
            kind: String::new(),
            method: "POST".into(),
            url: "https://example.test/login".into(),
            host_override: None,
            headers: "Authorization: Bearer secret-token".into(),
            body: "{\"password\":\"secret\"}".into(),
            body_kind: "raw".into(),
            body_language: "json".into(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: Some("env-a".into()),
            collection: "Auth".into(),
            folder_id: Some("folder-auth".into()),
            sort_order: 3,
            pre_request_scripts: vec![fluxdb_core::HttpScriptSelection {
                script_id: "secret-script-id".into(),
                enabled: true,
            }],
            post_response_scripts: Vec::new(),
            pre_request_source: "pm.request.headers.set('X-Source', 'secret-script-source');"
                .into(),
            post_response_source: String::new(),
            auth_kind: "bearer".into(),
            auth_fields: std::collections::BTreeMap::from([(
                "token".to_string(),
                "secret-auth-token".to_string(),
            )]),
            transport: Default::default(),
        }
    }

    #[test]
    fn saves_loads_and_deletes_encrypted_request() {
        let root = temp_root("crud");
        let request = sample("req-1");
        write(&root, &request).expect("write saved request");
        let db = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("secret-token"));
        assert!(!db_text.contains("Bearer secret-token"));
        assert!(!db_text.contains("secret-script"));
        assert!(!db_text.contains("secret-auth-token"));
        let loaded = load_all(&root).expect("load saved requests");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0] == request);
        delete(&root, "req-1").expect("delete saved request");
        assert!(load_all(&root).expect("load after delete").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn aad_binds_ciphertext_to_request_id() {
        let root = temp_root("aad");
        let request = sample("req-a");
        write(&root, &request).expect("write saved request");
        let conn = open(&root).expect("open db");
        conn.execute(
            "UPDATE http_saved_requests SET id = 'req-b' WHERE id = 'req-a'",
            [],
        )
        .expect("move ciphertext to another id");
        drop(conn);
        assert!(load_all(&root).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
