//! ClickHouse 真实实例集成测试。
//!
//! 仅在提供 `FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database` 时运行；
//! 默认忽略。测试自建唯一表/数据库并在结束时清理，不动已有对象。

use fluxdb_connectors::{connector_for, database_backup, table_data_import};
use fluxdb_core::{
    CellContentMeta, CellContentStore, CellUpdate, ConnectionConfig, ConnectionId,
    CreateDatabaseRequest, DataChangeSet, DatabaseKind, Endpoint, ErrorKind, LargeValueKind,
    ObjectKind, ObjectPath, ParameterizedQueryRequest, QueryExecutionOptions, QueryMode,
    QueryRequest, Row, RowIdentity, RowUpdate, SqlParameter, StagedContent, StreamedValue,
    TableImportFormat, TableImportMode, TableImportOptions, TableImportRequest,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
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
fn clickhouse_crud_import_and_index() {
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

/// 长查询取消：HTTP 响应读取是阻塞的，必须通过服务端 KILL 让读取尽快返回，
/// 不能等 `sleep` 自然结束或 HTTP 超时。
#[test]
#[ignore = "需要 FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database"]
fn clickhouse_map_column_matches_rows_but_is_not_updatable() {
    let config = smoke_config();
    let database = database_of(&config).expect("database");
    let table = format!("fluxdb_live_map_{}", std::process::id());
    let _cleanup = Cleanup {
        config: config.clone(),
        tables: vec![table.clone()],
        database: None,
        file: None,
    };
    let connector = connector_for(&config).expect("connector");
    run_sql(
        &config,
        &format!(
            "CREATE TABLE `{database}`.`{table}` (\
             id UInt64, attrs Map(String, String), name String\
             ) ENGINE = MergeTree ORDER BY id"
        ),
    );

    // Map 文本由 INSERT 直接解析；旧实现生成的 `CAST(... AS Map(...))` 会报 Code 53。
    connector
        .apply_changes(&DataChangeSet {
            object: path_for(&config, &table),
            inserts: vec![Row {
                values: vec![
                    fluxdb_core::CellValue::I64(1),
                    fluxdb_core::CellValue::Text("{'k':'v'}".into()),
                    fluxdb_core::CellValue::Text("alpha".into()),
                ],
            }],
            updates: Vec::new(),
            deletes: Vec::new(),
            insert_intents: None,
        })
        .expect("insert row with map");

    let page = connector
        .load_data(&path_for(&config, &table), 0, 100, &[], &[])
        .expect("load map row");
    assert_eq!(
        page.rows[0].values[1],
        fluxdb_core::CellValue::Text("{'k':'v'}".into())
    );
    let identity = RowIdentity {
        values: page
            .columns
            .iter()
            .zip(&page.rows[0].values)
            .map(|(column, value)| (column.name.clone(), value.clone()))
            .collect(),
    };

    // 行身份含 Map 列：定位必须用 toString 精确匹配，不能再 CAST。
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
        .expect("update beside map column");

    // 身份取更新后的整行，后续拒绝与删除都基于当前值。
    let page = connector
        .load_data(&path_for(&config, &table), 0, 100, &[], &[])
        .expect("reload after update");
    let identity = RowIdentity {
        values: page
            .columns
            .iter()
            .zip(&page.rows[0].values)
            .map(|(column, value)| (column.name.clone(), value.clone()))
            .collect(),
    };

    // Map 列本身不能从文本赋值，必须在发送前拒绝。
    let error = connector
        .apply_changes(&DataChangeSet {
            object: path_for(&config, &table),
            inserts: Vec::new(),
            updates: vec![RowUpdate {
                identity: identity.clone(),
                cells: vec![CellUpdate::new(
                    "attrs",
                    fluxdb_core::CellValue::Text("{'k':'w'}".into()),
                )],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        })
        .expect_err("map column must not be updatable");
    assert!(
        error.message.contains("不支持从文本更新"),
        "{}",
        error.message
    );

    // 用含 Map 的完整行身份删除，证明定位条件可安全落库。
    connector
        .apply_changes(&DataChangeSet {
            object: path_for(&config, &table),
            inserts: Vec::new(),
            updates: Vec::new(),
            deletes: vec![identity],
            insert_intents: None,
        })
        .expect("delete row with map");
    let page = connector
        .load_data(&path_for(&config, &table), 0, 100, &[], &[])
        .expect("reload after delete");
    assert!(page.rows.is_empty());
}

#[test]
#[ignore = "需要 FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database"]
fn clickhouse_stops_long_query_without_waiting_for_timeout() {
    let config = smoke_config();
    let database = database_of(&config).expect("database");
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let worker_config = config.clone();
    // 用唯一别名把本次查询与其它并行用例区分开；sleep 上限默认 3 秒。
    let marker = format!("fluxdb_cancel_{}", std::process::id());
    let sql = format!("SELECT sleep(3) AS {marker}");
    let started = Instant::now();
    let handle = std::thread::spawn(move || {
        let connector = connector_for(&worker_config).expect("connector");
        connector.execute_with_progress(
            &QueryRequest {
                connection_id: worker_config.id,
                database: Some(database),
                schema: None,
                session_id: None,
                text: sql,
                mode: QueryMode::All,
                options: QueryExecutionOptions::default(),
            },
            &mut |_| {},
            &|| worker_cancel.load(Ordering::Relaxed),
        )
    });

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut running = false;
    while Instant::now() < deadline {
        let count = query_scalar(
            &config,
            &format!("SELECT count() FROM system.processes WHERE query LIKE '%{marker}%'"),
        );
        if count != "0" {
            running = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(running, "未在 system.processes 中看到长查询");
    cancel.store(true, Ordering::SeqCst);

    let error = handle
        .join()
        .expect("query thread")
        .expect_err("long query must be cancelled");
    assert_eq!(error.kind, ErrorKind::Cancelled, "{error:?}");
    // 查询自然结束需要 3 秒；取消应在 KILL 后明显更早返回。
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "取消后仍在等待：{:?}",
        started.elapsed()
    );
}

/// 内存内容存储：让连接器按块读到暂存正文，验证重点在 HTTP 写入与 mutation。
#[derive(Default)]
struct MemoryStore {
    entries: Mutex<HashMap<String, Vec<u8>>>,
}

/// 内容存储是进程级单例：多个用例并行注册会互相覆盖，只注册一次。
fn store() -> Arc<MemoryStore> {
    static STORE: std::sync::OnceLock<Arc<MemoryStore>> = std::sync::OnceLock::new();
    STORE
        .get_or_init(|| {
            let store = Arc::new(MemoryStore::default());
            fluxdb_core::register_cell_content_store(store.clone());
            store
        })
        .clone()
}

impl CellContentStore for MemoryStore {
    fn put(
        &self,
        _owner: &str,
        _kind: LargeValueKind,
        bytes: &[u8],
    ) -> fluxdb_core::Result<String> {
        let mut entries = self.entries.lock().expect("entries");
        let id = format!("content-{}", entries.len());
        entries.insert(id.clone(), bytes.to_vec());
        Ok(id)
    }

    fn stat(&self, content_id: &str) -> Option<CellContentMeta> {
        let entries = self.entries.lock().ok()?;
        let bytes = entries.get(content_id)?;
        Some(CellContentMeta {
            byte_length: bytes.len() as u64,
            kind: LargeValueKind::Text,
        })
    }

    fn read(&self, content_id: &str, offset: u64, len: usize) -> fluxdb_core::Result<Vec<u8>> {
        // 每次最多给 1 MiB，16 MiB 正文会分成多轮喂给 HTTP 请求体。
        const MAX_READ: usize = 1024 * 1024;
        let entries = self.entries.lock().expect("entries");
        let bytes = entries
            .get(content_id)
            .ok_or_else(|| fluxdb_core::Error::new(fluxdb_core::ErrorKind::Query, "内容不存在"))?;
        let start = (offset as usize).min(bytes.len());
        let end = start.saturating_add(len.min(MAX_READ)).min(bytes.len());
        Ok(bytes[start..end].to_vec())
    }

    fn release(&self, content_id: &str) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.remove(content_id);
        }
    }

    fn release_owner(&self, _owner: &str) {}
}

fn execute_in(config: &ConnectionConfig, database: &str, text: &str) {
    let result = connector_for(config)
        .expect("connector")
        .execute(&QueryRequest {
            connection_id: config.id,
            database: Some(database.to_string()),
            schema: None,
            session_id: None,
            text: text.to_string(),
            mode: QueryMode::All,
            options: QueryExecutionOptions::default(),
        })
        .unwrap_or_else(|error| panic!("执行失败 {text}: {}", error.message));
    if let Some(summary) = result.summaries.iter().find(|summary| !summary.success) {
        panic!("执行失败 {text}: {}", summary.message);
    }
}

fn query_scalar_in(config: &ConnectionConfig, database: &str, sql: &str) -> String {
    let result = connector_for(config)
        .expect("connector")
        .execute(&QueryRequest {
            connection_id: config.id,
            database: Some(database.to_string()),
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
        fluxdb_core::CellValue::I64(value) => value.to_string(),
        other => format!("{other:?}"),
    }
}

/// 从内容引用按块读回完整文本；读完立即释放，避免测试自己吃满配额。
fn read_large_text(content_id: &str) -> Vec<u8> {
    let store = store();
    let mut out = Vec::new();
    let mut offset = 0u64;
    loop {
        let chunk = store
            .read(content_id, offset, fluxdb_core::CELL_CHUNK_BYTES)
            .expect("read content");
        if chunk.is_empty() {
            break;
        }
        offset += chunk.len() as u64;
        out.extend_from_slice(&chunk);
    }
    store.release(content_id);
    out
}

#[test]
#[ignore = "需要 FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database"]
fn clickhouse_large_read_streamed_write_and_backup_restore() {
    let config = smoke_config();
    let suffix = std::process::id();
    let database = format!("fluxdb_live_features_{suffix}");
    let target = format!("fluxdb_live_restore_{suffix}");
    let target_one = format!("{target}_one");
    let output = std::env::temp_dir().join(format!("fluxdb_ch_backup_{suffix}.sql"));
    let connector = connector_for(&config).expect("connector");
    connector
        .create_database(&CreateDatabaseRequest {
            connection_id: config.id,
            name: database.clone(),
            charset: String::new(),
            collation: String::new(),
            owner: String::new(),
            template: String::new(),
            path: None,
        })
        .expect("create database");
    let _cleanup = CleanupDatabases {
        config: config.clone(),
        databases: vec![database.clone(), target.clone(), target_one.clone()],
        file: Some(output.clone()),
    };

    execute_in(
        &config,
        &database,
        "CREATE TABLE `blobs` (id UInt64, body String) ENGINE = MergeTree ORDER BY id",
    );
    execute_in(&config, &database, "INSERT INTO `blobs` VALUES (1, 'seed')");

    let path = ObjectPath {
        connection_id: config.id,
        database: Some(database.clone()),
        schema: None,
        name: "blobs".into(),
        kind: ObjectKind::Table,
    };
    let page = connector
        .load_data(&path, 0, 100, &[], &[])
        .expect("load seed row");
    let identity = RowIdentity {
        values: page
            .columns
            .iter()
            .zip(&page.rows[0].values)
            .map(|(column, value)| (column.name.clone(), value.clone()))
            .collect(),
    };

    // 16 MiB + 4096 字节：达到流式写入阈值，正文只经 HTTP 请求体传输。
    let mut payload = "clickhouse-streamed-".repeat(1 << 20);
    payload.push_str(&"尾部".repeat(2_000));
    assert!(payload.len() as u64 > fluxdb_core::BLOB_UPLOAD_STREAM_THRESHOLD_BYTES);
    let content_id = store()
        .put("upload-staging", LargeValueKind::Text, payload.as_bytes())
        .expect("put content");
    connector
        .apply_changes(&DataChangeSet {
            object: path.clone(),
            inserts: Vec::new(),
            updates: vec![RowUpdate {
                identity,
                cells: vec![CellUpdate::streamed(
                    "body",
                    StreamedValue::new(
                        Arc::new(StagedContent::new(&content_id, payload.len() as u64)),
                        LargeValueKind::Text,
                        fluxdb_core::CellValue::Text("String".into()),
                    ),
                )],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        })
        .expect("streamed write");
    assert_eq!(
        query_scalar_in(
            &config,
            &database,
            "SELECT toString(length(body)) FROM `blobs`"
        ),
        payload.len().to_string(),
        "落库长度必须与上传内容一致"
    );
    // 大字段读取：16 MiB 超过外置阈值，页里只留预览与内容引用。
    let page = connector
        .load_data(&path, 0, 100, &[], &[])
        .expect("reload streamed row");
    let large = page.rows[0].values[1]
        .large_value()
        .expect("大字段应外置成内容引用");
    assert_eq!(large.byte_length, Some(payload.len() as u64));
    assert!(large.preview_truncated, "预览不能声称覆盖完整内容");
    assert_eq!(
        read_large_text(&large.content_id),
        payload.as_bytes(),
        "按内容引用读回的正文必须与上传内容一致"
    );

    // 备份/恢复：DDL + SQLInsert 走 HTTP，恢复到新库后逐项核对。
    execute_in(
        &config,
        &database,
        "CREATE TABLE `notes` \
         (id UInt64, name String, note Nullable(String), \
          status String DEFAULT 'new' COMMENT '状态', \
          upper_name String MATERIALIZED upper(name)) \
         ENGINE = MergeTree ORDER BY id",
    );
    execute_in(
        &config,
        &database,
        "INSERT INTO `notes` (`id`, `name`, `note`) VALUES \
         (1, 'it''s', 'line1\\nline2'), (2, '数据', NULL), (3, 'back\\\\slash', '')",
    );
    execute_in(
        &config,
        &database,
        "CREATE VIEW `notes_view` AS SELECT id FROM `notes` WHERE id > 1",
    );
    execute_in(
        &config,
        &database,
        "CREATE TABLE `mv_target` (id UInt64) ENGINE = MergeTree ORDER BY id",
    );
    execute_in(
        &config,
        &database,
        "CREATE MATERIALIZED VIEW `notes_mv` TO `mv_target` AS SELECT id FROM `notes`",
    );
    execute_in(
        &config,
        &database,
        "CREATE MATERIALIZED VIEW `notes_mv_engine` ENGINE = MergeTree ORDER BY id \
         AS SELECT id FROM `notes`",
    );

    // 设计表/结构同步元数据：默认值、注释与 MATERIALIZED 列都要能读到。
    let notes_path = ObjectPath {
        connection_id: config.id,
        database: Some(database.clone()),
        schema: None,
        name: "notes".into(),
        kind: ObjectKind::Table,
    };
    let metadata = connector
        .load_table_design_metadata(&notes_path)
        .expect("design metadata");
    assert_eq!(
        metadata.column_defaults.get("status").map(String::as_str),
        Some("'new'")
    );
    assert!(
        metadata
            .columns
            .iter()
            .any(|column| column.name == "status" && column.comment.as_deref() == Some("状态"))
    );
    assert!(metadata.generated_columns.contains_key("upper_name"));

    let provider = database_backup(DatabaseKind::ClickHouse).expect("provider");
    let execution = provider
        .execution(fluxdb_core::BackupMethod::Logical, false)
        .expect("logical execution");
    let backup = fluxdb_core::BackupRequest {
        config: config.clone(),
        database: database.clone(),
        output: output.clone(),
        execution,
        tool: PathBuf::new(),
        tool_version: None,
        scope: fluxdb_core::BackupScope::Objects(vec![
            fluxdb_core::BackupObjectRef::table("notes"),
            fluxdb_core::BackupObjectRef::table("mv_target"),
            fluxdb_core::BackupObjectRef {
                schema: None,
                kind: fluxdb_core::BackupObjectKind::View,
                name: "notes_view".into(),
            },
            fluxdb_core::BackupObjectRef {
                schema: None,
                kind: fluxdb_core::BackupObjectKind::View,
                name: "notes_mv".into(),
            },
            fluxdb_core::BackupObjectRef {
                schema: None,
                kind: fluxdb_core::BackupObjectKind::View,
                name: "notes_mv_engine".into(),
            },
        ]),
        include_schema: true,
        include_data: true,
        include_routines: false,
        single_transaction: false,
        lock_tables: false,
        include_owner: false,
        include_acl: false,
    };
    let cancel = AtomicBool::new(false);
    let manifest = provider
        .backup(&backup, &cancel, &mut |_| {})
        .expect("backup");
    assert_eq!(manifest.consistent, Some(false), "ClickHouse 无跨请求快照");
    assert_eq!(
        manifest
            .object_stats
            .iter()
            .map(|stat| (stat.name.as_str(), stat.rows))
            .collect::<Vec<_>>(),
        vec![
            ("mv_target", Some(0)),
            ("notes", Some(3)),
            ("notes_mv", None),
            ("notes_mv_engine", None),
            ("notes_view", None),
        ]
    );
    let sql = std::fs::read_to_string(&output).expect("read backup");
    assert!(sql.contains("CREATE TABLE"));
    assert!(sql.contains("CREATE VIEW"));
    assert!(sql.contains("CREATE MATERIALIZED VIEW"));

    let restore = fluxdb_core::RestoreRequest {
        config: config.clone(),
        source: output.clone(),
        target: target.clone(),
        create_target: true,
        tool: PathBuf::new(),
        manifest: Some(manifest),
        table_decisions: Vec::new(),
        options: fluxdb_core::RestoreOptions::default(),
    };
    let plan = provider
        .inspect_restore(&restore, &cancel)
        .expect("inspect restore");
    provider
        .restore(&restore, &plan, &cancel, &mut |_| {})
        .expect("restore");

    assert_eq!(
        query_scalar_in(&config, &target, "SELECT toString(count()) FROM `notes`"),
        "3"
    );
    assert_eq!(
        query_scalar_in(&config, &target, "SELECT name FROM `notes` WHERE id = 1"),
        "it's"
    );
    assert_eq!(
        query_scalar_in(
            &config,
            &target,
            "SELECT toString(count()) FROM `notes_view`"
        ),
        "2"
    );
    // 两种物化视图都必须能恢复：TO 形式依赖目标表，ENGINE 形式自建内部表。
    assert_eq!(
        query_scalar_in(&config, &target, "SELECT toString(count()) FROM `notes_mv`"),
        "0"
    );
    let engine = format!(
        "SELECT engine FROM system.tables \
         WHERE database = '{}' AND name = 'notes_mv_engine'",
        target
    );
    assert_eq!(
        query_scalar_in(&config, &target, &engine),
        "MaterializedView"
    );

    // 逐表恢复：只选 `notes`，视图不应被创建。
    let restore_one = fluxdb_core::RestoreRequest {
        config: config.clone(),
        source: output.clone(),
        target: target_one.clone(),
        create_target: true,
        tool: PathBuf::new(),
        manifest: None,
        table_decisions: vec![fluxdb_core::PerTableDecision {
            table: "notes".into(),
            action: fluxdb_core::RestoreTableAction::Create,
        }],
        options: fluxdb_core::RestoreOptions::default(),
    };
    let plan = provider
        .inspect_restore(&restore_one, &cancel)
        .expect("inspect per-table restore");
    provider
        .restore(&restore_one, &plan, &cancel, &mut |_| {})
        .expect("per-table restore");
    assert_eq!(
        query_scalar_in(
            &config,
            &target_one,
            "SELECT toString(count()) FROM `notes`"
        ),
        "3"
    );
    let object_count = format!(
        "SELECT toString(count()) FROM system.tables \
         WHERE database = '{}' AND name = 'notes_view'",
        target_one
    );
    assert_eq!(
        query_scalar_in(&config, &target_one, &object_count),
        "0",
        "未选中的视图不应被创建"
    );
}

/// 字典与依赖它的表必须按“先字典后表”恢复；对象树要把字典单独分类。
#[test]
#[ignore = "需要 FLUXDB_CLICKHOUSE_SMOKE=host:port:user:password:database"]
fn clickhouse_dictionary_backup_and_restore() {
    let config = smoke_config();
    let suffix = std::process::id();
    let database = format!("fluxdb_live_dict_{suffix}");
    let target = format!("{database}_restore");
    let output = std::env::temp_dir().join(format!("fluxdb_ch_dict_backup_{suffix}.sql"));
    let connector = connector_for(&config).expect("connector");
    connector
        .create_database(&CreateDatabaseRequest {
            connection_id: config.id,
            name: database.clone(),
            charset: String::new(),
            collation: String::new(),
            owner: String::new(),
            template: String::new(),
            path: None,
        })
        .expect("create database");
    let _cleanup = CleanupDatabases {
        config: config.clone(),
        databases: vec![database.clone(), target.clone()],
        file: Some(output.clone()),
    };
    // 无密码本地用户：字典 DDL 不含 password，才能验证“无凭据字典可备份”。
    let dict_user = format!("fluxdb_dict_user_{suffix}");
    execute_in(
        &config,
        "default",
        &format!("CREATE USER IF NOT EXISTS `{dict_user}` IDENTIFIED WITH no_password"),
    );
    execute_in(
        &config,
        "default",
        &format!("GRANT SELECT ON *.* TO `{dict_user}`"),
    );
    let _user_cleanup = CleanupUser {
        config: config.clone(),
        user: dict_user.clone(),
    };

    execute_in(
        &config,
        &database,
        "CREATE TABLE `src` (id UInt64, v String) ENGINE = MergeTree ORDER BY id",
    );
    execute_in(&config, &database, "INSERT INTO `src` VALUES (1, 'one')");
    execute_in(
        &config,
        &database,
        &format!(
            "CREATE DICTIONARY `dict` (id UInt64, v String) PRIMARY KEY id \
             SOURCE(CLICKHOUSE(user '{dict_user}' table 'src')) LAYOUT(HASHED()) LIFETIME(0)"
        ),
    );
    execute_in(
        &config,
        &database,
        "CREATE TABLE `usage` \
         (id UInt64, v String MATERIALIZED dictGetString('dict', 'v', toUInt64(id))) \
         ENGINE = MergeTree ORDER BY id",
    );
    execute_in(&config, &database, "INSERT INTO `usage` (id) VALUES (1)");

    let root = ObjectPath {
        connection_id: config.id,
        database: Some(database.clone()),
        schema: None,
        name: String::new(),
        kind: ObjectKind::Schema,
    };
    let objects = connector.list_objects(Some(&root)).expect("list objects");
    assert_eq!(
        objects
            .iter()
            .find(|object| object.path.name == "dict")
            .map(|object| object.path.kind),
        Some(ObjectKind::Dictionary)
    );

    let provider = database_backup(DatabaseKind::ClickHouse).expect("provider");
    let execution = provider
        .execution(fluxdb_core::BackupMethod::Logical, false)
        .expect("logical execution");
    let backup = fluxdb_core::BackupRequest {
        config: config.clone(),
        database: database.clone(),
        output: output.clone(),
        execution,
        tool: PathBuf::new(),
        tool_version: None,
        scope: fluxdb_core::BackupScope::Objects(vec![
            fluxdb_core::BackupObjectRef::table("usage"),
            fluxdb_core::BackupObjectRef::table("src"),
            fluxdb_core::BackupObjectRef::table("dict"),
        ]),
        include_schema: true,
        include_data: true,
        include_routines: false,
        single_transaction: false,
        lock_tables: false,
        include_owner: false,
        include_acl: false,
    };
    let cancel = AtomicBool::new(false);
    let manifest = provider
        .backup(&backup, &cancel, &mut |_| {})
        .expect("backup");
    assert!(manifest.complete, "本机源字典应能完整备份");
    let sql = std::fs::read_to_string(&output).expect("read backup");
    assert!(sql.contains("CREATE DICTIONARY"), "{sql}");
    assert!(sql.contains("DROP DICTIONARY IF EXISTS"), "{sql}");
    let dictionary_at = sql.find("CREATE DICTIONARY").expect("dictionary ddl");
    let table_at = sql.find("CREATE TABLE").expect("table ddl");
    assert!(
        dictionary_at < table_at,
        "字典必须先于依赖它的表创建：{sql}"
    );

    let restore = fluxdb_core::RestoreRequest {
        config: config.clone(),
        source: output.clone(),
        target: target.clone(),
        create_target: true,
        tool: PathBuf::new(),
        manifest: Some(manifest),
        table_decisions: Vec::new(),
        options: fluxdb_core::RestoreOptions::default(),
    };
    let plan = provider
        .inspect_restore(&restore, &cancel)
        .expect("inspect restore");
    provider
        .restore(&restore, &plan, &cancel, &mut |_| {})
        .expect("restore");
    assert_eq!(
        query_scalar_in(&config, &target, "SELECT toString(count()) FROM `usage`"),
        "1"
    );
    assert_eq!(
        query_scalar_in(
            &config,
            &target,
            "SELECT dictGetString('dict', 'v', toUInt64(1))"
        ),
        "one"
    );
}

struct CleanupUser {
    config: ConnectionConfig,
    user: String,
}

impl Drop for CleanupUser {
    fn drop(&mut self) {
        let _ = execute_in_quiet(
            &self.config,
            "default",
            &format!("DROP USER IF EXISTS `{}`", self.user),
        );
    }
}

fn execute_in_quiet(config: &ConnectionConfig, database: &str, sql: &str) {
    let _ = connector_for(config).and_then(|connector| {
        connector.execute(&QueryRequest {
            connection_id: config.id,
            database: Some(database.to_string()),
            schema: None,
            session_id: None,
            text: sql.to_string(),
            mode: QueryMode::All,
            options: QueryExecutionOptions::default(),
        })
    });
}

struct CleanupDatabases {
    config: ConnectionConfig,
    databases: Vec<String>,
    file: Option<PathBuf>,
}

impl Drop for CleanupDatabases {
    fn drop(&mut self) {
        for database in &self.databases {
            let _ = connector_for(&self.config)
                .and_then(|connector| connector.delete_database(self.config.id, database));
        }
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
    }
}
