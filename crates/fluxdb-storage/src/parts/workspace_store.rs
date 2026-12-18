//! 工作区恢复快照：单条加密 JSON 记录。
//!
//! 查询 SQL 与 API 草稿可能含敏感内容，与已保存请求一样只以 AES-256-GCM 密文落盘。

use std::path::Path;

use aes_gcm::Nonce;
use aes_gcm::aead::{Aead, Payload};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::WorkspaceSnapshot;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS workspace_snapshot (
    id TEXT PRIMARY KEY,
    version INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ciphertext BLOB NOT NULL
);";
const ROW_ID: &str = "current";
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

fn db_error(error: rusqlite::Error) -> CredentialError {
    CredentialError::Failure(format!("工作区快照数据库错误: {error}"))
}

pub(crate) fn load(root: &Path) -> Result<Option<WorkspaceSnapshot>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT version, nonce, ciphertext FROM workspace_snapshot WHERE id = ?1")
        .map_err(db_error)?;
    let mut rows = stmt.query(params![ROW_ID]).map_err(db_error)?;
    let Some(row) = rows.next().map_err(db_error)? else {
        return Ok(None);
    };
    let (version, nonce, ciphertext): (i64, Vec<u8>, Vec<u8>) = (
        row.get(0).map_err(db_error)?,
        row.get(1).map_err(db_error)?,
        row.get(2).map_err(db_error)?,
    );
    if version != VERSION || nonce.len() != NONCE_LEN {
        return Err(CredentialError::Failure("工作区快照密文格式不识别".into()));
    }
    let cipher = crate::secret_crypto::load_cipher(root).map(|(cipher, _)| cipher)?;
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &ciphertext,
                aad: &crate::secret_crypto::workspace_snapshot_aad(),
            },
        )
        .map_err(|_| CredentialError::Failure("工作区快照认证失败".into()))?;
    let snapshot = serde_json::from_slice(&plaintext)
        .map_err(|_| CredentialError::Failure("工作区快照记录损坏".into()))?;
    Ok(Some(snapshot))
}

pub(crate) fn save(root: &Path, snapshot: &WorkspaceSnapshot) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(snapshot)
        .map_err(|_| CredentialError::Failure("工作区快照序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ciphertext = crate::secret_crypto::load_cipher(root)
        .map(|(cipher, _)| cipher)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &crate::secret_crypto::workspace_snapshot_aad(),
            },
        )
        .map_err(|_| CredentialError::Failure("工作区快照加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO workspace_snapshot (id, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![ROW_ID, VERSION, nonce.to_vec(), ciphertext],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn clear(root: &Path) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute(
        "DELETE FROM workspace_snapshot WHERE id = ?1",
        params![ROW_ID],
    )
    .map_err(db_error)?;
    Ok(())
}
