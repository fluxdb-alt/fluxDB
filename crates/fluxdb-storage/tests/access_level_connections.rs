use fluxdb_core::{
    ACCESS_LEVEL_OPTION, ACCESS_LEVEL_READ_ONLY_OPTION, ACCESS_LEVEL_WRITE_ACCESS_OPTION,
    AccessWriteAccess, ConnectionConfig, ConnectionId, DEFAULT_PROD_ACCESS_LEVEL_ID, DatabaseKind,
    Endpoint,
};
use fluxdb_storage::{FileStorage, Storage as _};
use std::collections::BTreeMap;

#[test]
fn access_level_binding_persists_without_runtime_state() {
    let root = std::env::temp_dir().join(format!(
        "fluxdb-access-level-connections-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    let storage = FileStorage::new(&root);
    let mut options = BTreeMap::new();
    options.insert(
        ACCESS_LEVEL_OPTION.to_string(),
        DEFAULT_PROD_ACCESS_LEVEL_ID.to_string(),
    );
    options.insert(
        ACCESS_LEVEL_WRITE_ACCESS_OPTION.to_string(),
        "read_only".into(),
    );
    options.insert("access_level_unlock_until".to_string(), "9999999999".into());
    let config = ConnectionConfig {
        id: ConnectionId(9_001),
        name: "prod".into(),
        kind: DatabaseKind::MySql,
        endpoint: Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 3306,
            database: Some("app".into()),
        },
        options,
        redis_profile: None,
        mysql_profile: None,
        postgres_profile: None,
        dameng_profile: None,
        sqlserver_profile: None,
        mongo_profile: None,
        oracle_profile: None,
    };

    storage
        .save_connections(&[config])
        .expect("save connection");
    let sqlite = std::fs::read(root.join("fluxdb.sqlite")).expect("read sqlite");
    for forbidden in [
        ACCESS_LEVEL_READ_ONLY_OPTION,
        ACCESS_LEVEL_WRITE_ACCESS_OPTION,
        "access_level_unlock_until",
    ] {
        assert!(
            !sqlite
                .windows(forbidden.len())
                .any(|window| window == forbidden.as_bytes()),
            "运行时标记 {forbidden} 不应落盘"
        );
    }

    let loaded = storage.load_connections().expect("load connection");
    let loaded = loaded.first().expect("connection");
    assert_eq!(loaded.access_level_id(), Some(DEFAULT_PROD_ACCESS_LEVEL_ID));
    assert!(loaded.is_read_only(), "加载后按生产级别解析为只读");
    assert_eq!(loaded.write_access(), AccessWriteAccess::ReadOnly);
    assert!(
        !loaded.options.contains_key("access_level_unlock_until"),
        "历史定时解锁运行时标记不跨重启保留"
    );

    std::fs::remove_dir_all(root).expect("remove test profile");
}
