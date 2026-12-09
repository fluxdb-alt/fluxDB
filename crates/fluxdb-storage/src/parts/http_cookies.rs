//! HTTP Cookie：值可能含凭据，整条 JSON 以 AES-256-GCM 密文保存。
//! 不落 TOML、日志或快照。

use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use rand::RngCore;
use rusqlite::{Connection, params};

use crate::credential::CredentialError;
use fluxdb_core::HttpCookie;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_cookies (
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
    CredentialError::Failure(format!("HTTP Cookie 数据库错误: {error}"))
}

pub(crate) fn load_all(root: &Path) -> Result<Vec<HttpCookie>, CredentialError> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT id, version, nonce, ciphertext FROM http_cookies ORDER BY id")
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
                "HTTP Cookie 密文格式不识别".into(),
            ));
        }
        let aad = crate::secret_crypto::http_cookie_aad(&id);
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CredentialError::Failure("HTTP Cookie 认证失败".into()))?;
        let cookie: HttpCookie = serde_json::from_slice(&plaintext)
            .map_err(|_| CredentialError::Failure("HTTP Cookie 记录损坏".into()))?;
        out.push(cookie);
    }
    Ok(out)
}

pub(crate) fn write(root: &Path, cookie: &HttpCookie) -> Result<(), CredentialError> {
    let plaintext = serde_json::to_vec(cookie)
        .map_err(|_| CredentialError::Failure("HTTP Cookie 序列化失败".into()))?;
    let mut nonce = [0u8; NONCE_LEN];
    rand::thread_rng().fill_bytes(&mut nonce);
    let aad = crate::secret_crypto::http_cookie_aad(&cookie.id);
    let ciphertext = cipher(root)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .map_err(|_| CredentialError::Failure("HTTP Cookie 加密失败".into()))?;
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_cookies (id, version, nonce, ciphertext)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             version = excluded.version,
             nonce = excluded.nonce,
             ciphertext = excluded.ciphertext",
        params![cookie.id, VERSION, nonce.to_vec(), ciphertext],
    )
    .map_err(db_error)?;
    Ok(())
}

pub(crate) fn delete(root: &Path, id: &str) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_cookies WHERE id = ?1", params![id])
        .map_err(db_error)?;
    Ok(())
}

pub(crate) fn clear(root: &Path) -> Result<(), CredentialError> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_cookies", [])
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
        std::env::temp_dir().join(format!("fluxdb-http-cookies-{tag}-{nanos}"))
    }

    fn sample() -> HttpCookie {
        HttpCookie {
            id: "example.test|/|sid".into(),
            domain: "example.test".into(),
            path: "/".into(),
            name: "sid".into(),
            value: "cookie-secret".into(),
            expires_at_ms: 0,
            secure: false,
        }
    }

    #[test]
    fn cookies_are_encrypted_and_crud_works() {
        let root = temp_root("crud");
        let cookie = sample();
        write(&root, &cookie).expect("write cookie");
        let db = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
        let db_text = String::from_utf8_lossy(&db);
        assert!(!db_text.contains("cookie-secret"));
        let loaded = load_all(&root).expect("load cookies");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0] == cookie);
        delete(&root, &cookie.id).expect("delete cookie");
        assert!(load_all(&root).expect("reload").is_empty());
        let _ = std::fs::remove_dir_all(root);
    }
}
