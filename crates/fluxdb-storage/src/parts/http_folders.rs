//! API 请求侧边栏文件夹：名称与顺序明文存 SQLite（不是凭据），
//! 请求内容仍由 `http_saved_requests` 整条加密保存。

use std::path::Path;

use rusqlite::{Connection, params};

use fluxdb_core::HttpFolder;

const CREATE_SQL: &str = "CREATE TABLE IF NOT EXISTS http_folders (
    id TEXT PRIMARY KEY,
    parent_id TEXT,
    name TEXT NOT NULL,
    sort_order INTEGER NOT NULL
);";

pub(crate) fn ensure_schema(conn: &Connection) -> fluxdb_core::Result<()> {
    conn.execute_batch(CREATE_SQL)
        .map_err(crate::sqlite::sqlite_error)
}

fn open(root: &Path) -> fluxdb_core::Result<Connection> {
    let conn = crate::sqlite::open(root)
        .map_err(|e| fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, e.to_string()))?;
    crate::sqlite::create_schema(&conn)?;
    Ok(conn)
}

pub(crate) fn load_all(root: &Path) -> fluxdb_core::Result<Vec<HttpFolder>> {
    let conn = open(root)?;
    let mut stmt = conn
        .prepare("SELECT id, parent_id, name, sort_order FROM http_folders ORDER BY sort_order, name, id")
        .map_err(crate::sqlite::sqlite_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(HttpFolder {
                id: row.get(0)?,
                parent_id: row.get(1)?,
                name: row.get(2)?,
                sort_order: row.get(3)?,
            })
        })
        .map_err(crate::sqlite::sqlite_error)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(crate::sqlite::sqlite_error)?);
    }
    Ok(out)
}

pub(crate) fn write(root: &Path, folder: &HttpFolder) -> fluxdb_core::Result<()> {
    let conn = open(root)?;
    conn.execute(
        "INSERT INTO http_folders (id, parent_id, name, sort_order)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
             parent_id = excluded.parent_id,
             name = excluded.name,
             sort_order = excluded.sort_order",
        params![folder.id, folder.parent_id, folder.name, folder.sort_order],
    )
    .map_err(crate::sqlite::sqlite_error)?;
    Ok(())
}

pub(crate) fn delete(root: &Path, id: &str) -> fluxdb_core::Result<()> {
    let conn = open(root)?;
    conn.execute("DELETE FROM http_folders WHERE id = ?1", params![id])
        .map_err(crate::sqlite::sqlite_error)?;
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
        std::env::temp_dir().join(format!("fluxdb-http-folders-{tag}-{millis}"))
    }

    #[test]
    fn saves_loads_and_deletes_folder_tree() {
        let root = temp_root("crud");
        let parent = HttpFolder {
            id: "f-a".into(),
            parent_id: None,
            name: "团队共享".into(),
            sort_order: 1,
        };
        let child = HttpFolder {
            id: "f-b".into(),
            parent_id: Some("f-a".into()),
            name: "Auth".into(),
            sort_order: 0,
        };
        write(&root, &parent).expect("write parent");
        write(&root, &child).expect("write child");
        let loaded = load_all(&root).expect("load folders");
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().any(|f| f == &parent));
        assert!(loaded.iter().any(|f| f == &child));
        delete(&root, "f-a").expect("delete parent");
        let loaded = load_all(&root).expect("load after delete");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "f-b");
        let _ = std::fs::remove_dir_all(root);
    }
}
