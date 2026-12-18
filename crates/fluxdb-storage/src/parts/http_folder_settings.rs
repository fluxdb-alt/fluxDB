//! 文件夹级共享配置：整条 JSON 以 AES-256-GCM 密文保存。
//! 其中可能含鉴权凭据，不落 TOML、日志或快照。

use std::collections::BTreeMap;
use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::HttpFolderSettings;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_folder_settings (
    folder_id TEXT PRIMARY KEY,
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
    CredentialError::Failure(format!("HTTP 文件夹设置数据库错误: {error}"))
}

pub(crate) fn load_all(
    root: &Path,
) -> Result<BTreeMap<String, HttpFolderSettings>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT folder_id, version, nonce, ciphertext FROM http_folder_settings")
        .map_err(db_error)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(db_error)?;
    let cipher = cipher(root)?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (folder_id, version, nonce, ciphertext): (String, i64, Vec<u8>, Vec<u8>) =
            row.map_err(db_error)?;
        if version != VERSION || nonce.len() != NONCE_LEN {
            return Err(CredentialError::Failure(
                "HTTP 文件夹设置密文格式不识别".into(),
            ));
        }
        let aad = crate::secret_crypto::http_folder_settings_aad(&folder_id);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CredentialError::Failure("HTTP 文件夹设置认证失败".into()))?;
        let settings: HttpFolderSettings = serde_json::from_slice(&plaintext)
            .map_err(|_| CredentialError::Failure("HTTP 文件夹设置记录损坏".into()))?;
        out.insert(folder_id, settings);
    }
    Ok(out)
}

pub(crate) fn write(
    root: &Path,
    folder_id: &str,
    settings: &HttpFolderSettings,
) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(settings)
        .map_err(|_| CredentialError::Failure("HTTP 文件夹设置序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let aad = crate::secret_crypto::http_folder_settings_aad(folder_id);
    let ciphertext = cipher(root)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP 文件夹设置加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_folder_settings (folder_id, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(folder_id) DO UPDATE SET
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![folder_id, VERSION, nonce.to_vec(), ciphertext],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn delete(root: &Path, folder_id: &str) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute(
        "DELETE FROM http_folder_settings WHERE folder_id = ?1",
        params![folder_id],
    )
    .map_err(db_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn saves_loads_and_deletes_encrypted_folder_settings() {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let root = std::env::temp_dir().join(format!("fluxdb-http-folder-settings-{millis}"));
        let mut settings = HttpFolderSettings {
            headers: "Authorization: Bearer secret-folder-token".into(),
            ..Default::default()
        };
        settings
            .auth_fields
            .insert("token".into(), "secret-folder-auth".into());
        write(&root, "folder-a", &settings).expect("write");
        let loaded = load_all(&root).expect("load");
        let restored = loaded.get("folder-a").expect("folder settings");
        assert_eq!(restored.headers, settings.headers);
        assert_eq!(restored.auth_fields, settings.auth_fields);
        let db = std::fs::read(root.join("fluxdb.sqlite")).expect("sqlite");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("secret-folder-token"));
        assert!(!db_text.contains("secret-folder-auth"));
        delete(&root, "folder-a").expect("delete");
        assert!(load_all(&root).expect("load after delete").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
}
