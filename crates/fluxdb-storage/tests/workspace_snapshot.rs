use fluxdb_core::{
    HttpTransportSettings, ObjectKind, ObjectPathIdentity, WorkspaceSnapshot, WorkspaceTab,
};
use fluxdb_storage::{FileStorage, Storage as _};

fn temp_root(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "fluxdb-workspace-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ))
}

#[test]
fn workspace_snapshot_round_trips_and_keeps_drafts_encrypted() {
    let root = temp_root("snapshot");
    let storage = FileStorage::new(&root);
    let secret = "select 'workspace-secret'";
    let snapshot = WorkspaceSnapshot {
        tabs: vec![
            WorkspaceTab::Query {
                connection_id: 1,
                database: Some("main".into()),
                schema: None,
                text: secret.into(),
                title: "Query 1".into(),
            },
            WorkspaceTab::DataEditor {
                object: ObjectPathIdentity {
                    connection_id: 1,
                    database: Some("main".into()),
                    schema: None,
                    name: "users".into(),
                    kind: ObjectKind::Table,
                },
                title: "users".into(),
            },
            WorkspaceTab::Http {
                title: "API 请求".into(),
                name: None,
                saved_request_id: None,
                method: "POST".into(),
                url: "https://example.com/login".into(),
                host_override: None,
                headers: "Authorization: Bearer workspace-secret".into(),
                body: "{\"password\":\"workspace-secret\"}".into(),
                transport: HttpTransportSettings::default(),
            },
        ],
        active: Some(2),
    };

    storage
        .save_workspace_snapshot(&snapshot)
        .expect("save workspace snapshot");
    let sqlite = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
    assert!(
        !sqlite
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()),
        "workspace drafts must not be stored as plaintext"
    );

    assert_eq!(
        storage
            .load_workspace_snapshot()
            .expect("load workspace snapshot"),
        Some(snapshot)
    );

    storage.clear_workspace_snapshot().expect("clear snapshot");
    assert_eq!(
        storage
            .load_workspace_snapshot()
            .expect("load cleared snapshot"),
        None
    );

    std::fs::remove_dir_all(root).expect("remove test profile");
}
