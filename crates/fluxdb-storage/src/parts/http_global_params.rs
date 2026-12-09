//! HTTP 全局参数：整组 JSON 以 AES-256-GCM 密文保存。
//! 值可能含凭据，不落 TOML、日志或快照。

use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::HttpGlobalParam;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_global_params (
    id TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL
);";
const RECORD_ID: &str = "global";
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
    CredentialError::Failure(format!("HTTP 全局参数数据库错误: {error}"))
}

pub(crate) fn load(root: &Path) -> Result<Vec<HttpGlobalParam>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT version, nonce, ciphertext FROM http_global_params WHERE id = ?1")
        .map_err(db_error)?;
    let mut rows = stmt.query(params![RECORD_ID]).map_err(db_error)?;
    let Some(row) = rows.next().map_err(db_error)? else {
        return Ok(Vec::new());
    };
    let (version, nonce, ciphertext): (i64, Vec<u8>, Vec<u8>) = (
        row.get(0).map_err(db_error)?,
        row.get(1).map_err(db_error)?,
        row.get(2).map_err(db_error)?,
    );
    if version != VERSION || nonce.len() != NONCE_LEN {
        return Err(CredentialError::Failure(
            "HTTP 全局参数密文格式不识别".into(),
        ));
    }
    let aad = crate::secret_crypto::http_global_params_aad();
    let plaintext = cipher(root)?
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP 全局参数认证失败".into()))?;
    serde_json::from_slice(&plaintext)
        .map_err(|_| CredentialError::Failure("HTTP 全局参数记录损坏".into()))
}

pub(crate) fn write(root: &Path, params: &[HttpGlobalParam]) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(params)
        .map_err(|_| CredentialError::Failure("HTTP 全局参数序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let aad = crate::secret_crypto::http_global_params_aad();
    let ciphertext = cipher(root)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP 全局参数加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_global_params (id, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![RECORD_ID, VERSION, nonce.to_vec(), ciphertext],
    )
    .map_err(db_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxdb_core::HttpGlobalParamKind;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn params_are_encrypted_and_round_trip() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("fluxdb-http-global-params-{nanos}"));
        let params = vec![HttpGlobalParam {
            kind: HttpGlobalParamKind::Header,
            name: "Authorization".into(),
            value: "Bearer global-secret".into(),
            enabled: true,
            description: "token".into(),
        }];
        write(&root, &params).expect("write params");
        let db = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
        assert!(!String::from_utf8_lossy(&db).contains("global-secret"));
        let loaded = load(&root).expect("load params");
        assert!(loaded == params);
        let _ = std::fs::remove_dir_all(root);
    }
}
