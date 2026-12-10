use fluxdb_core::{ConnectionConfig, ConnectionId, DatabaseKind, Endpoint};
use fluxdb_storage::{FileStorage, Storage as _};
use std::collections::BTreeMap;

#[test]
fn clickhouse_flat_ssh_secrets_are_encrypted_and_restored() {
    let root = std::env::temp_dir().join(format!(
        "fluxdb-clickhouse-ssh-credentials-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    let storage = FileStorage::new(&root);
    let password = "ch-ssh-password";
    let passphrase = "ch-ssh-passphrase";
    let mut options = BTreeMap::new();
    options.insert("ssh_enabled".into(), "true".into());
    options.insert("ssh_host".into(), "jump.example.com".into());
    options.insert("ssh_port".into(), "22".into());
    options.insert("ssh_username".into(), "ops".into());
    options.insert("ssh_auth".into(), "password".into());
    options.insert("ssh_password".into(), password.into());
    options.insert("ssh_passphrase".into(), passphrase.into());
    let config = ConnectionConfig {
        id: ConnectionId(7_101),
        name: "ClickHouse SSH credentials".into(),
        kind: DatabaseKind::ClickHouse,
        endpoint: Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port: 8123,
            database: Some("default".into()),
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
        .expect("save ClickHouse connection");
    let sqlite = std::fs::read(root.join("fluxdb.sqlite")).expect("read connection database");
    for secret in [password, passphrase] {
        assert!(
            !sqlite
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "plaintext ClickHouse SSH secret must not be written to SQLite"
        );
    }

    let loaded = storage
        .load_connections()
        .expect("load ClickHouse connection");
    let options = &loaded.first().expect("ClickHouse connection").options;
    assert_eq!(
        options.get("ssh_password").map(String::as_str),
        Some(password)
    );
    assert_eq!(
        options.get("ssh_passphrase").map(String::as_str),
        Some(passphrase)
    );

    std::fs::remove_dir_all(root).expect("remove test profile");
}
