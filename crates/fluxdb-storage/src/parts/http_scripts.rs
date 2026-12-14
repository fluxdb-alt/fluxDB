//! HTTP 脚本库：每段可复用 JS 模块以 AES-256-GCM 密文保存。
//! 脚本可能内嵌密钥，不落 TOML、日志或快照。

use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::SavedHttpScript;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_scripts (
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
    CredentialError::Failure(format!("HTTP 脚本库数据库错误: {error}"))
}

pub(crate) fn load_all(root: &Path) -> Result<Vec<SavedHttpScript>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT id, version, nonce, ciphertext FROM http_scripts ORDER BY id")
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
            return Err(CredentialError::Failure("HTTP 脚本密文格式不识别".into()));
        }
        let aad = crate::secret_crypto::http_script_aad(&id);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CredentialError::Failure("HTTP 脚本认证失败".into()))?;
        let script: SavedHttpScript = serde_json::from_slice(&plaintext)
            .map_err(|_| CredentialError::Failure("HTTP 脚本记录损坏".into()))?;
        out.push(script);
    }
    Ok(out)
}

pub(crate) fn write(root: &Path, script: &SavedHttpScript) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(script)
        .map_err(|_| CredentialError::Failure("HTTP 脚本序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let aad = crate::secret_crypto::http_script_aad(&script.id);
    let ciphertext = cipher(root)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP 脚本加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_scripts (id, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![script.id, VERSION, nonce.to_vec(), ciphertext],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn delete(root: &Path, id: &str) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_scripts WHERE id = ?1", params![id])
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
        std::env::temp_dir().join(format!("fluxdb-http-script-{tag}-{millis}"))
    }

    fn sample(id: &str) -> SavedHttpScript {
        SavedHttpScript {
            id: id.into(),
            name: "aes".into(),
            source: "module.exports = { key: 'secret-script-key' }".into(),
            kind: fluxdb_core::HttpScriptKind::Request,
        }
    }

    #[test]
    fn legacy_record_without_kind_loads_as_request() {
        let script: SavedHttpScript =
            serde_json::from_str(r#"{"id":"old","name":"old","source":"module.exports = {};"}"#)
                .expect("deserialize legacy script");
        assert_eq!(script.kind, fluxdb_core::HttpScriptKind::Request);
    }

    #[test]
    fn saves_and_loads_import_script_kind() {
        let root = temp_root("kind");
        let mut script = sample("script-import");
        script.kind = fluxdb_core::HttpScriptKind::Import;
        write(&root, &script).expect("write import script");
        let loaded = load_all(&root).expect("load scripts");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].kind, fluxdb_core::HttpScriptKind::Import);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saves_loads_and_deletes_encrypted_script() {
        let root = temp_root("crud");
        let script = sample("script-1");
        write(&root, &script).expect("write script");
        let db = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("secret-script-key"));
        let loaded = load_all(&root).expect("load scripts");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0] == script);
        delete(&root, "script-1").expect("delete script");
        assert!(load_all(&root).expect("load after delete").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn aad_binds_ciphertext_to_script_id() {
        let root = temp_root("aad");
        write(&root, &sample("script-a")).expect("write script");
        let conn = open(&root).expect("open db");
        conn.execute(
            "UPDATE http_scripts SET id = 'script-b' WHERE id = 'script-a'",
            [],
        )
        .expect("move ciphertext to another id");
        drop(conn);
        assert!(load_all(&root).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
