//! ClickHouse 真实实例集成测试。
//!
//! 仅在提供 `FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database` 时运行；
//! 默认忽略。测试自建唯一表/数据库并在结束时清理，不动已有对象。

use fluxdb_connectors::{connector_for, table_data_import};
use fluxdb_core::{
    CellUpdate, ConnectionConfig, ConnectionId, CreateDatabaseRequest, DataChangeSet, DatabaseKind,
    Endpoint, ObjectKind, ObjectPath, ParameterizedQueryRequest, QueryExecutionOptions, QueryMode,
    QueryRequest, Row, RowIdentity, RowUpdate, SqlParameter, TableImportFormat, TableImportMode,
    TableImportOptions, TableImportRequest,
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

fn smoke_config() -> ConnectionConfig {
    let raw = std::env::var("FLUXDB_CLICKHOUSE_SMOKE")
        .expect("FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database");
    let parts = raw.splitn(5, ':').collect::<Vec<_>>();
    assert_eq!(parts.len(), 5, "FLUXDB_CLICKHOUSE_SMOKE 需要五段");
    let port = parts[1].parse().expect("ClickHouse port");
    let mut options = BTreeMap::new();
    options.insert("username".to_string(), parts[2].to_string());
    options.insert("password".to_string(), parts[3].to_string());
    // 提供 CA 时走 HTTPS 并校验证书；否则按明文 HTTP 连接。
    if let Ok(ca) = std::env::var("FLUXDB_CLICKHOUSE_TLS_CA") {
        options.insert("tls".into(), "true".into());
        options.insert(
            "ssl_mode".into(),
            std::env::var("FLUXDB_CLICKHOUSE_SSL_MODE").unwrap_or_else(|_| "verify-full".into()),
        );
        options.insert("tls_ca_ref".into(), ca);
    }
    // 设置 FLUXDB_CLICKHOUSE_SSH=host:port:user 时经 SSH 隧道拨号；
    // 主机名可以是仅跳板机可达的名称，用于证明没有退回直连。
    if let Ok(ssh) = std::env::var("FLUXDB_CLICKHOUSE_SSH") {
        let parts = ssh.splitn(3, ':').collect::<Vec<_>>();
        assert_eq!(
            parts.len(),
            3,
            "FLUXDB_CLICKHOUSE_SSH 需要 host:port:user 三段"
        );
        options.insert("ssh_enabled".into(), "true".into());
        options.insert("ssh_host".into(), parts[0].into());
        options.insert("ssh_port".into(), parts[1].into());
        options.insert("ssh_username".into(), parts[2].into());
        options.insert(
            "ssh_auth".into(),
            if std::env::var("FLUXDB_CLICKHOUSE_SSH_KEY").is_ok() {
                "private_key".into()
            } else {
                "password".into()
            },
        );
        if let Ok(key) = std::env::var("FLUXDB_CLICKHOUSE_SSH_KEY") {
            options.insert("ssh_private_key_ref".into(), key);
        } else if let Ok(password) = std::env::var("FLUXDB_CLICKHOUSE_SSH_PASSWORD") {
            options.insert("ssh_password".into(), password);
        }
    }
    ConnectionConfig {
        id: ConnectionId(9_971),
        name: "ClickHouse smoke".into(),
        kind: DatabaseKind::ClickHouse,
        endpoint: Endpoint::Tcp {
            host: parts[0].into(),
            port,
            database: Some(parts[4].into()),
        },
        options,
        redis_profile: None,
        mysql_profile: None,
        postgres_profile: None,
        dameng_profile: None,
        sqlserver_profile: None,
        mongo_profile: None,
        oracle_profile: None,
    }
}

fn run_sql(config: &ConnectionConfig, sql: &str) {
    let connector = connector_for(config).expect("connector");
    let result = connector
        .execute(&QueryRequest {
            connection_id: config.id,
            database: database_of(config),
            schema: None,
            session_id: None,
            text: sql.to_string(),
            mode: QueryMode::All,
            options: QueryExecutionOptions::default(),
        })
        .unwrap_or_else(|error| panic!("执行失败 {sql}: {}", error.message));
    if let Some(summary) = result.summaries.iter().find(|summary| !summary.success) {
        panic!("执行失败 {sql}: {}", summary.message);
    }
}

/// 执行查询并读取首行首列文本（仅用于测试断言用的标量查询）。
fn query_scalar(config: &ConnectionConfig, sql: &str) -> String {
    let connector = connector_for(config).expect("connector");
    let result = connector
        .execute(&QueryRequest {
            connection_id: config.id,
            database: database_of(config),
            schema: None,
            session_id: None,
            text: sql.to_string(),
            mode: QueryMode::All,
            options: QueryExecutionOptions::default(),
        })
        .unwrap_or_else(|error| panic!("查询失败 {sql}: {}", error.message));
    let page = result.results.first().expect("scalar result page");
    match &page.rows[0].values[0] {
        fluxdb_core::CellValue::Text(value) => value.clone(),
        other => format!("{other:?}"),
    }
}

fn database_of(config: &ConnectionConfig) -> Option<String> {
    match &config.endpoint {
        Endpoint::Tcp { database, .. } => database.clone(),
        _ => None,
    }
}

fn path_for(config: &ConnectionConfig, table: &str) -> ObjectPath {
    ObjectPath {
        connection_id: config.id,
        database: database_of(config),
        schema: None,
        name: table.to_string(),
        kind: ObjectKind::Table,
    }
}

struct Cleanup {
    config: ConnectionConfig,
    tables: Vec<String>,
    database: Option<String>,
    file: Option<PathBuf>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let db = database_of(&self.config).unwrap_or_default();
        for table in &self.tables {
            let _ = connector_for(&self.config).and_then(|connector| {
                connector.execute(&QueryRequest {
                    connection_id: self.config.id,
                    database: Some(db.clone()),
                    schema: None,
                    session_id: None,
                    text: format!("DROP TABLE IF EXISTS `{db}`.`{table}`"),
                    mode: QueryMode::All,
                    options: QueryExecutionOptions::default(),
                })
            });
        }
        if let Some(database) = &self.database {
            let _ = connector_for(&self.config)
                .and_then(|connector| connector.delete_database(self.config.id, database));
        }
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }
}

#[test]
#[ignore = "需要 FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database"]
fn clickhouse_crud_import_index_and_server_panel() {
    let config = smoke_config();
    let database = database_of(&config).expect("database");
    let suffix = std::process::id();
    let table = format!("fluxdb_live_{suffix}");
    let import_table = format!("fluxdb_live_import_{suffix}");
    let import_file = std::env::temp_dir().join(format!("fluxdb_ch_import_{suffix}.csv"));
    let created_database = format!("fluxdb_live_db_{suffix}");
    let mut cleanup = Cleanup {
        config: config.clone(),
        tables: vec![table.clone(), import_table.clone()],
        database: Some(created_database.clone()),
        file: Some(import_file.clone()),
    };

    let connector = connector_for(&config).expect("connector");
    connector.test_connection(&config).expect("test connection");

    // 参数化执行：值经 `param_*` 传输，引号与问号原样作为数据。
    let parameterized = connector
        .execute_parameterized(&ParameterizedQueryRequest {
            request: QueryRequest {
                connection_id: config.id,
                database: Some(database.clone()),
                schema: None,
                session_id: None,
                text: "SELECT ? + 1 AS n, ? AS v".to_string(),
                mode: QueryMode::All,
                options: QueryExecutionOptions::default(),
            },
            parameters: vec![
                SqlParameter::I64("41".into()),
                SqlParameter::Text("O'Reilly ?".into()),
            ],
        })
        .expect("parameterized query");
    let page = parameterized.results.first().expect("parameterized page");
    assert_eq!(page.rows[0].values[0], fluxdb_core::CellValue::I64(42));
    assert_eq!(
        page.rows[0].values[1],
        fluxdb_core::CellValue::Text("O'Reilly ?".into())
    );

    // 设置 FLUXDB_CLICKHOUSE_LIGHTWEIGHT=1 时要求服务端已开启 enable_lightweight_update，
    // 表再打开两个隐藏列；更新后断言没有产生 mutation，证明走的是轻量 UPDATE。
    let lightweight = std::env::var("FLUXDB_CLICKHOUSE_LIGHTWEIGHT").is_ok();
    let lightweight_settings = if lightweight {
        " SETTINGS enable_block_number_column = 1, enable_block_offset_column = 1"
    } else {
        ""
    };
    run_sql(
        &config,
        &format!(
            "CREATE TABLE `{database}`.`{table}` (\
             id UInt64, name String, amount Nullable(Decimal(10, 2)), tags Array(String)\
             ) ENGINE = MergeTree ORDER BY id{lightweight_settings}"
        ),
    );

    // 新增：普通值按列类型 CAST，数组用文本形态交给 ClickHouse 解析。
    connector
        .apply_changes(&DataChangeSet {
            object: path_for(&config, &table),
            inserts: vec![Row {
                values: vec![
                    fluxdb_core::CellValue::I64(1),
                    fluxdb_core::CellValue::Text("alpha".into()),
                    fluxdb_core::CellValue::Text("12.50".into()),
                    fluxdb_core::CellValue::Text("['a','b']".into()),
                ],
            }],
            updates: Vec::new(),
            deletes: Vec::new(),
            insert_intents: None,
        })
        .expect("insert row");

    let page = connector
        .load_data(&path_for(&config, &table), 0, 100, &[], &[])
        .expect("load data");
    assert_eq!(page.rows.len(), 1);
    assert!(
        page.columns.iter().all(|column| !column.primary_key),
        "ClickHouse 排序键不能标记为行身份主键"
    );
    let identity = RowIdentity {
        values: page
            .columns
            .iter()
            .zip(&page.rows[0].values)
            .map(|(column, value)| (column.name.clone(), value.clone()))
            .collect(),
    };

    // 更新：全值身份必须命中唯一一行。
    connector
        .apply_changes(&DataChangeSet {
            object: path_for(&config, &table),
            inserts: Vec::new(),
            updates: vec![RowUpdate {
                identity: identity.clone(),
                cells: vec![CellUpdate::new(
                    "name",
                    fluxdb_core::CellValue::Text("beta".into()),
                )],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        })
        .expect("update row");
    if lightweight {
        let mutations = query_scalar(
            &config,
            &format!(
                "SELECT toString(count()) FROM system.mutations \
                 WHERE database = '{database}' AND table = '{table}'"
            ),
        );
        assert_eq!(mutations, "0", "轻量更新不应产生 mutation");
    }

    // 更新后重新取行身份：身份必须来自当前整行值，而不是修改前的旧值。
    let page = connector
        .load_data(&path_for(&config, &table), 0, 100, &[], &[])
        .expect("reload after update");
    assert_eq!(page.rows.len(), 1);
    assert_eq!(
        page.rows[0].values[1],
        fluxdb_core::CellValue::Text("beta".into())
    );
    let identity = RowIdentity {
        values: page
            .columns
            .iter()
            .zip(&page.rows[0].values)
            .map(|(column, value)| (column.name.clone(), value.clone()))
            .collect(),
    };

    // 删除唯一行。
    connector
        .apply_changes(&DataChangeSet {
            object: path_for(&config, &table),
            inserts: Vec::new(),
            updates: Vec::new(),
            deletes: vec![identity.clone()],
            insert_intents: None,
        })
        .expect("delete row");
    let page = connector
        .load_data(&path_for(&config, &table), 0, 100, &[], &[])
        .expect("reload after delete");
    assert_eq!(page.rows.len(), 0);

    // 重复行必须让全值定位失败，不能悄悄改两行。
    run_sql(
        &config,
        &format!(
            "INSERT INTO `{database}`.`{table}` VALUES \
             (1, 'beta', 12.50, ['a','b']), (1, 'beta', 12.50, ['a','b'])"
        ),
    );
    let duplicate_error = connector
        .apply_changes(&DataChangeSet {
            object: path_for(&config, &table),
            inserts: Vec::new(),
            updates: vec![RowUpdate {
                identity,
                cells: vec![CellUpdate::new(
                    "name",
                    fluxdb_core::CellValue::Text("gamma".into()),
                )],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        })
        .expect_err("duplicate identity must be rejected");
    assert!(
        duplicate_error.message.contains("命中 2 行"),
        "{}",
        duplicate_error.message
    );

    // 索引/补全元数据。
    let indexes = connector
        .list_indexes(&path_for(&config, &table))
        .expect("indexes");
    assert!(indexes.iter().any(|index| index.is_primary));
    let routines = connector
        .list_completion_routines(None, None, "count", 100)
        .expect("functions");
    assert!(!routines.is_empty());

    // 导入：CSV → 字面量 INSERT，无绑定参数。
    run_sql(
        &config,
        &format!(
            "CREATE TABLE `{database}`.`{import_table}` (\
             id UInt64, name String, amount Nullable(Float64)\
             ) ENGINE = MergeTree ORDER BY id"
        ),
    );
    std::fs::write(&import_file, "id,name,amount\n2,gamma,3.25\n3,delta,\n")
        .expect("write import file");
    table_data_import(DatabaseKind::ClickHouse)
        .expect("import executor")
        .import(
            &TableImportRequest {
                config: config.clone(),
                object: path_for(&config, &import_table),
                source: import_file.clone(),
                format: TableImportFormat::Csv,
                options: TableImportOptions::new(),
                column_mapping: Vec::new(),
            },
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .expect("import rows");
    let page = connector
        .load_data(&path_for(&config, &import_table), 0, 100, &[], &[])
        .expect("load imported");
    assert_eq!(page.rows.len(), 2);

    // 清空后导入：ClickHouse 的 TRUNCATE 语句路径。
    table_data_import(DatabaseKind::ClickHouse)
        .expect("import executor")
        .import(
            &TableImportRequest {
                config: config.clone(),
                object: path_for(&config, &import_table),
                source: import_file.clone(),
                format: TableImportFormat::Csv,
                options: TableImportOptions {
                    mode: TableImportMode::Truncate,
                    ..TableImportOptions::new()
                },
                column_mapping: Vec::new(),
            },
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .expect("truncate and import rows");
    let page = connector
        .load_data(&path_for(&config, &import_table), 0, 100, &[], &[])
        .expect("load truncated import");
    assert_eq!(page.rows.len(), 2);

    // 服务器面板：版本/会话读取与 KILL QUERY。
    let activity = connector
        .server_activity(config.id)
        .expect("server activity");
    assert!(!activity.version.is_empty());

    let slow = Arc::new(AtomicBool::new(false));
    let slow_config = config.clone();
    let slow_done = slow.clone();
    let handle = std::thread::spawn(move || {
        let connector = connector_for(&slow_config).expect("slow connector");
        let _ = connector.execute(&QueryRequest {
            connection_id: slow_config.id,
            database: database_of(&slow_config),
            schema: None,
            session_id: None,
            text: "SELECT sleep(3)".to_string(),
            mode: QueryMode::All,
            options: QueryExecutionOptions::default(),
        });
        slow_done.store(true, Ordering::SeqCst);
    });

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut killed = false;
    while Instant::now() < deadline && !slow.load(Ordering::SeqCst) {
        let activity = connector
            .server_activity(config.id)
            .expect("server activity while running");
        if let Some(session) = activity
            .sessions
            .iter()
            .find(|session| session.sql.contains("sleep(3)"))
        {
            connector
                .cancel_server_query(config.id, &session.id)
                .expect("kill query");
            killed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    handle.join().expect("slow query thread");
    assert!(killed, "未在 system.processes 中找到慢查询");

    // 新建/删除数据库。
    connector
        .create_database(&CreateDatabaseRequest {
            connection_id: config.id,
            name: created_database.clone(),
            charset: String::new(),
            collation: String::new(),
            owner: String::new(),
            template: String::new(),
            path: None,
        })
        .expect("create database");
    connector
        .delete_database(config.id, &created_database)
        .expect("delete database");
    cleanup.database = None;
}
