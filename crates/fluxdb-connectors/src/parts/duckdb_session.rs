// DuckDB 进程内实例与查询会话注册表。
//
// 同一文件路径共享一个基础实例，各请求通过 `try_clone()` 建立独立连接，避免
// 同进程重复打开同一 DuckDB 文件时互相抢文件锁。`:memory:` 按连接 ID 保留实例，
// 让同一连接上的会话与元数据请求看到同一份内存库；文件实例只在有活跃会话/请求时保活。
// 查询标签的 `QuerySessionId` 复用同一连接，跨请求保留事务、临时表和 SET 状态。

use std::path::PathBuf;
use std::sync::Weak;

const DUCKDB_SESSION_LIMIT: usize = 128;
const DUCKDB_DUCKLAKE_ALIAS: &str = "lake";

/// 连接首次打开时应用到 DuckDB 实例的启动设置；同一文件只有在设置一致时才能复用实例。
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
struct DuckDbStartupSettings {
    init_sql: String,
    ducklake_catalog: String,
    ducklake_data_path: String,
}

fn duckdb_non_blank_option(config: &ConnectionConfig, key: &str) -> String {
    config
        .options
        .get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn duckdb_startup_settings(config: &ConnectionConfig) -> DuckDbStartupSettings {
    DuckDbStartupSettings {
        init_sql: duckdb_non_blank_option(config, fluxdb_core::DUCKDB_INIT_SQL_OPTION),
        ducklake_catalog: duckdb_non_blank_option(
            config,
            fluxdb_core::DUCKDB_DUCKLAKE_CATALOG_OPTION,
        ),
        ducklake_data_path: duckdb_non_blank_option(
            config,
            fluxdb_core::DUCKDB_DUCKLAKE_DATA_PATH_OPTION,
        ),
    }
}

fn duckdb_ducklake_attach_sql(catalog: &str, data_path: &str) -> String {
    let literal = |value: &str| format!("'{}'", value.replace('\'', "''"));
    let alias = fluxdb_core::DuckDbDialect.quote_identifier(DUCKDB_DUCKLAKE_ALIAS);
    let options = if data_path.is_empty() {
        String::new()
    } else {
        format!(
            " (DATA_PATH {}, OVERRIDE_DATA_PATH true)",
            literal(data_path)
        )
    };
    format!(
        "INSTALL ducklake; LOAD ducklake; ATTACH IF NOT EXISTS {} AS {alias}{options};",
        literal(&format!("ducklake:{catalog}"))
    )
}

/// 初始化 SQL 逐条执行；随后按配置附加 DuckLake。仅在共享实例首次打开时运行一次。
fn duckdb_apply_startup(
    connection: &Connection,
    config: &ConnectionConfig,
) -> fluxdb_core::Result<()> {
    let settings = duckdb_startup_settings(config);
    for (index, statement) in fluxdb_core::split_mysql_init_sql(&settings.init_sql)
        .iter()
        .enumerate()
    {
        connection.execute_batch(statement).map_err(|error| {
            duckdb_connection_error(format!(
                "DuckDB 初始化 SQL 第 {} 条执行失败：{error}",
                index + 1
            ))
        })?;
    }
    if !settings.ducklake_catalog.is_empty() {
        connection
            .execute_batch(&duckdb_ducklake_attach_sql(
                &settings.ducklake_catalog,
                &settings.ducklake_data_path,
            ))
            .map_err(|error| {
                duckdb_connection_error(format!("DuckDB DuckLake 附加失败：{error}"))
            })?;
    }
    Ok(())
}

fn duckdb_startup_catalog_schema(
    connection: &Connection,
) -> fluxdb_core::Result<(String, String)> {
    connection
        .query_row("SELECT current_database(), current_schema()", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(duckdb_error)
}

struct SharedDuckDb {
    base: Mutex<Connection>,
    startup_catalog: String,
    startup_schema: String,
}

impl SharedDuckDb {
    fn connect(&self) -> fluxdb_core::Result<Connection> {
        let base = self
            .base
            .lock()
            .map_err(|_| Error::new(ErrorKind::Internal, "DuckDB 数据库实例锁失效"))?;
        let connection = base.try_clone().map_err(duckdb_error)?;
        if !self.startup_catalog.is_empty() && !self.startup_schema.is_empty() {
            // 启动 SQL 可能用 USE 切换到附加库；新连接恢复同一初始 catalog/schema。
            // 目录后续被 DETACH 时恢复失败不应阻塞连接，保持默认作用域即可。
            let use_sql = format!(
                "USE {}.{}",
                fluxdb_core::DuckDbDialect.quote_identifier(&self.startup_catalog),
                fluxdb_core::DuckDbDialect.quote_identifier(&self.startup_schema)
            );
            let _ = connection.execute_batch(&use_sql);
        }
        Ok(connection)
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum DuckDbInstanceKey {
    Memory {
        connection_id: ConnectionId,
        read_only: bool,
        startup: DuckDbStartupSettings,
    },
    File {
        path: PathBuf,
        read_only: bool,
        startup: DuckDbStartupSettings,
    },
}

impl DuckDbInstanceKey {
    fn is_memory(&self) -> bool {
        matches!(self, Self::Memory { .. })
    }
}

enum DuckDbInstanceEntry {
    /// `:memory:` 连接需要跨请求保留同一份内存库，显式关闭连接时移除。
    Anchored(Arc<SharedDuckDb>),
    /// 文件实例由活跃会话或当前请求保活，空闲时自动收敛并释放文件句柄。
    Shared(Weak<SharedDuckDb>),
}

fn duckdb_instances() -> &'static Mutex<HashMap<DuckDbInstanceKey, DuckDbInstanceEntry>> {
    static INSTANCES: OnceLock<Mutex<HashMap<DuckDbInstanceKey, DuckDbInstanceEntry>>> =
        OnceLock::new();
    INSTANCES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn duckdb_normalized_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(mut canonical) = std::fs::canonicalize(parent) {
            canonical.push(name);
            return canonical;
        }
    }
    path.to_path_buf()
}

fn duckdb_instance_key(config: &ConnectionConfig) -> fluxdb_core::Result<DuckDbInstanceKey> {
    let Endpoint::DuckDbFile { path } = &config.endpoint else {
        return Err(duckdb_connection_error("DuckDB 连接需要数据库文件路径"));
    };
    if path.as_os_str().is_empty() {
        return Err(duckdb_connection_error("DuckDB 文件路径不能为空"));
    }
    let read_only = config.is_read_only();
    let startup = duckdb_startup_settings(config);
    if path == Path::new(DUCKDB_IN_MEMORY) {
        return Ok(DuckDbInstanceKey::Memory {
            connection_id: config.id,
            read_only,
            startup,
        });
    }
    Ok(DuckDbInstanceKey::File {
        path: duckdb_normalized_path(path),
        read_only,
        startup,
    })
}

fn duckdb_instance(config: &ConnectionConfig) -> fluxdb_core::Result<Arc<SharedDuckDb>> {
    let key = duckdb_instance_key(config)?;
    let mut instances = duckdb_instances()
        .lock()
        .map_err(|_| Error::new(ErrorKind::Internal, "DuckDB 实例注册表锁失效"))?;
    if let Some(entry) = instances.get(&key) {
        match entry {
            DuckDbInstanceEntry::Anchored(instance) => return Ok(Arc::clone(instance)),
            DuckDbInstanceEntry::Shared(weak) => {
                if let Some(instance) = weak.upgrade() {
                    return Ok(instance);
                }
            }
        }
    }
    let base = duckdb_open_direct(config)?;
    let (startup_catalog, startup_schema) = duckdb_startup_catalog_schema(&base)?;
    let instance = Arc::new(SharedDuckDb {
        base: Mutex::new(base),
        startup_catalog,
        startup_schema,
    });
    let entry = if key.is_memory() {
        DuckDbInstanceEntry::Anchored(Arc::clone(&instance))
    } else {
        DuckDbInstanceEntry::Shared(Arc::downgrade(&instance))
    };
    instances.insert(key, entry);
    Ok(instance)
}

/// 已打开的 DuckDB 请求连接；持有实例句柄直到请求结束，保证并发请求共享同一实例。
struct DuckDbOpened {
    connection: Connection,
    _instance: Arc<SharedDuckDb>,
}

impl std::ops::Deref for DuckDbOpened {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        &self.connection
    }
}

fn duckdb_open(config: &ConnectionConfig) -> fluxdb_core::Result<DuckDbOpened> {
    let instance = duckdb_instance(config)?;
    let connection = instance.connect()?;
    Ok(DuckDbOpened {
        connection,
        _instance: instance,
    })
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DuckDbSessionKey {
    connection_id: ConnectionId,
    session_id: QuerySessionId,
    instance: DuckDbInstanceKey,
}

struct DuckDbSession {
    connection: Arc<Mutex<Connection>>,
    interrupt: Arc<InterruptHandle>,
    _instance: Arc<SharedDuckDb>,
}

/// 一次查询执行持有的连接与中断句柄；`_instance` 保持共享实例存活。
struct DuckDbQueryTarget {
    connection: Arc<Mutex<Connection>>,
    interrupt: Arc<InterruptHandle>,
    _instance: Arc<SharedDuckDb>,
}

fn duckdb_sessions() -> &'static Mutex<HashMap<DuckDbSessionKey, DuckDbSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<DuckDbSessionKey, DuckDbSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn duckdb_session_connection(
    config: &ConnectionConfig,
    session_id: QuerySessionId,
) -> fluxdb_core::Result<DuckDbQueryTarget> {
    let key = DuckDbSessionKey {
        connection_id: config.id,
        session_id,
        instance: duckdb_instance_key(config)?,
    };
    if let Ok(sessions) = duckdb_sessions().lock()
        && let Some(session) = sessions.get(&key)
    {
        return Ok(DuckDbQueryTarget {
            connection: Arc::clone(&session.connection),
            interrupt: Arc::clone(&session.interrupt),
            _instance: Arc::clone(&session._instance),
        });
    }

    let instance = duckdb_instance(config)?;
    let raw = instance.connect()?;
    let interrupt = raw.interrupt_handle();
    let connection = Arc::new(Mutex::new(raw));
    let session = DuckDbSession {
        connection: Arc::clone(&connection),
        interrupt: Arc::clone(&interrupt),
        _instance: Arc::clone(&instance),
    };
    let mut sessions = duckdb_sessions()
        .lock()
        .map_err(|_| Error::new(ErrorKind::Internal, "DuckDB 会话注册表锁失效"))?;
    if let Some(existing) = sessions.get(&key) {
        return Ok(DuckDbQueryTarget {
            connection: Arc::clone(&existing.connection),
            interrupt: Arc::clone(&existing.interrupt),
            _instance: Arc::clone(&existing._instance),
        });
    }
    if sessions.len() >= DUCKDB_SESSION_LIMIT {
        return Err(Error::new(
            ErrorKind::Connection,
            "DuckDB 查询会话已达上限，请关闭不使用的查询标签",
        ));
    }
    sessions.insert(key, session);
    Ok(DuckDbQueryTarget {
        connection,
        interrupt,
        _instance: instance,
    })
}

fn duckdb_query_target(
    config: &ConnectionConfig,
    session_id: Option<QuerySessionId>,
) -> fluxdb_core::Result<DuckDbQueryTarget> {
    if let Some(session_id) = session_id {
        return duckdb_session_connection(config, session_id);
    }
    let DuckDbOpened {
        connection,
        _instance,
    } = duckdb_open(config)?;
    let interrupt = connection.interrupt_handle();
    Ok(DuckDbQueryTarget {
        connection: Arc::new(Mutex::new(connection)),
        interrupt,
        _instance,
    })
}

fn duckdb_query_timeout(config: &ConnectionConfig) -> Option<Duration> {
    duckdb_non_blank_option(config, fluxdb_core::DUCKDB_QUERY_TIMEOUT_SECS_OPTION)
        .parse::<u64>()
        .ok()
        .filter(|seconds| *seconds > 0)
        .map(Duration::from_secs)
}

enum DuckDbWorkerJob {
    QueryPage {
        sql: String,
        offset: u64,
        limit: u64,
    },
    Execute {
        sql: String,
    },
}

enum DuckDbWorkerResult {
    Page(DataPage),
    Affected(usize),
}

enum DuckDbInterruptReason {
    User,
    Timeout(u64),
}

fn duckdb_interrupt_error(reason: Option<DuckDbInterruptReason>) -> Error {
    match reason {
        Some(DuckDbInterruptReason::User) => Error::new(ErrorKind::Cancelled, "已取消：结果待核实"),
        Some(DuckDbInterruptReason::Timeout(seconds)) => {
            Error::new(ErrorKind::Query, format!("查询超时（超过 {seconds} 秒）"))
        }
        None => Error::new(ErrorKind::Internal, "DuckDB 查询已中断"),
    }
}

/// 单次查询批次复用一个工作线程：阻塞的 DuckDB 调用留在工作线程，
/// 调用线程按 50ms 轮询取消/超时并调用 `interrupt()` 中止。
struct DuckDbWorker {
    job_tx: std::sync::mpsc::SyncSender<DuckDbWorkerJob>,
    result_rx: std::sync::mpsc::Receiver<fluxdb_core::Result<DuckDbWorkerResult>>,
    handle: Option<std::thread::JoinHandle<()>>,
    interrupt: Arc<InterruptHandle>,
    _instance: Arc<SharedDuckDb>,
    abandoned: bool,
}

const DUCKDB_INTERRUPT_GRACE: Duration = Duration::from_secs(5);
/// DuckDB 查询开始时会清空中断标记；查询尚未真正开始时单次中断可能被丢弃，需周期重发。
const DUCKDB_INTERRUPT_REPEAT: Duration = Duration::from_millis(200);

fn duckdb_worker(target: DuckDbQueryTarget) -> fluxdb_core::Result<DuckDbWorker> {
    let DuckDbQueryTarget {
        connection,
        interrupt,
        _instance,
    } = target;
    let (job_tx, job_rx) = std::sync::mpsc::sync_channel::<DuckDbWorkerJob>(1);
    let (result_tx, result_rx) =
        std::sync::mpsc::sync_channel::<fluxdb_core::Result<DuckDbWorkerResult>>(1);
    let handle = std::thread::Builder::new()
        .name("fluxdb-duckdb-query".to_string())
        .spawn(move || {
            while let Ok(job) = job_rx.recv() {
                let result = match connection.lock() {
                    Ok(connection) => match job {
                        DuckDbWorkerJob::QueryPage { sql, offset, limit } => {
                            duckdb_query_page_with_params(
                                &connection,
                                &sql,
                                &[],
                                offset,
                                limit,
                                &|| false,
                            )
                            .map(DuckDbWorkerResult::Page)
                        }
                        DuckDbWorkerJob::Execute { sql } => connection
                            .execute(&sql, [])
                            .map_err(duckdb_error)
                            .map(DuckDbWorkerResult::Affected),
                    },
                    Err(_) => Err(Error::new(ErrorKind::Internal, "DuckDB 查询会话锁失效")),
                };
                if result_tx.send(result).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| {
            Error::new(
                ErrorKind::Internal,
                format!("无法启动 DuckDB 查询线程：{error}"),
            )
        })?;
    Ok(DuckDbWorker {
        job_tx,
        result_rx,
        handle: Some(handle),
        interrupt,
        _instance,
        abandoned: false,
    })
}

impl DuckDbWorker {
    fn run(
        &mut self,
        job: DuckDbWorkerJob,
        timeout: Option<Duration>,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<DuckDbWorkerResult> {
        if self.abandoned {
            return Err(Error::new(ErrorKind::Internal, "DuckDB 查询线程已停止"));
        }
        if should_cancel() {
            return Err(Error::new(ErrorKind::Cancelled, "已取消：未执行"));
        }
        self.job_tx.send(job).map_err(|_| {
            self.abandoned = true;
            Error::new(ErrorKind::Internal, "DuckDB 查询线程已退出")
        })?;
        let started = Instant::now();
        let mut interrupted = None;
        let mut interrupt_sent_at: Option<Instant> = None;
        let mut last_interrupt_at = Instant::now();
        loop {
            match self
                .result_rx
                .recv_timeout(Duration::from_millis(50))
            {
                Ok(result) => {
                    return match interrupted {
                        Some(DuckDbInterruptReason::User) => match result {
                            Err(_) => Err(duckdb_interrupt_error(Some(
                                DuckDbInterruptReason::User,
                            ))),
                            Ok(value) => Ok(value),
                        },
                        Some(DuckDbInterruptReason::Timeout(seconds)) => Err(
                            duckdb_interrupt_error(Some(DuckDbInterruptReason::Timeout(seconds))),
                        ),
                        None => result,
                    };
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(sent_at) = interrupt_sent_at {
                        if sent_at.elapsed() >= DUCKDB_INTERRUPT_GRACE {
                            self.abandoned = true;
                            self.handle.take();
                            return Err(duckdb_interrupt_error(interrupted));
                        }
                        if last_interrupt_at.elapsed() >= DUCKDB_INTERRUPT_REPEAT {
                            self.interrupt.interrupt();
                            last_interrupt_at = Instant::now();
                        }
                        continue;
                    }
                    let timed_out = timeout.is_some_and(|limit| started.elapsed() >= limit);
                    let cancelled = should_cancel();
                    if cancelled || timed_out {
                        let reason = if cancelled {
                            DuckDbInterruptReason::User
                        } else {
                            DuckDbInterruptReason::Timeout(
                                timeout.map(|limit| limit.as_secs()).unwrap_or(0),
                            )
                        };
                        interrupted = Some(reason);
                        let now = Instant::now();
                        interrupt_sent_at = Some(now);
                        last_interrupt_at = now;
                        self.interrupt.interrupt();
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.abandoned = true;
                    self.handle.take();
                    return Err(Error::new(ErrorKind::Internal, "DuckDB 查询线程意外退出"));
                }
            }
        }
    }

    fn run_page(
        &mut self,
        sql: String,
        offset: u64,
        limit: u64,
        timeout: Option<Duration>,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<DataPage> {
        match self.run(
            DuckDbWorkerJob::QueryPage { sql, offset, limit },
            timeout,
            should_cancel,
        )? {
            DuckDbWorkerResult::Page(page) => Ok(page),
            DuckDbWorkerResult::Affected(_) => Err(Error::new(
                ErrorKind::Internal,
                "DuckDB 查询线程返回类型不匹配",
            )),
        }
    }

    fn run_execute(
        &mut self,
        sql: String,
        timeout: Option<Duration>,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<usize> {
        match self.run(DuckDbWorkerJob::Execute { sql }, timeout, should_cancel)? {
            DuckDbWorkerResult::Affected(affected_rows) => Ok(affected_rows),
            DuckDbWorkerResult::Page(_) => Err(Error::new(
                ErrorKind::Internal,
                "DuckDB 查询线程返回类型不匹配",
            )),
        }
    }

    fn is_abandoned(&self) -> bool {
        self.abandoned
    }
}

fn duckdb_close_sessions_where(predicate: impl Fn(&DuckDbSessionKey) -> bool) -> usize {
    let Ok(mut sessions) = duckdb_sessions().lock() else {
        return 0;
    };
    let before = sessions.len();
    sessions.retain(|key, _| !predicate(key));
    before - sessions.len()
}

/// 关闭某连接的全部 DuckDB 会话，并释放按该连接保留的 `:memory:` 实例。
pub fn duckdb_close_connection_sessions(connection_id: ConnectionId) -> usize {
    let closed = duckdb_close_sessions_where(|key| key.connection_id == connection_id);
    if let Ok(mut instances) = duckdb_instances().lock() {
        instances.retain(|key, entry| {
            if matches!(
                key,
                DuckDbInstanceKey::Memory { connection_id: id, .. } if *id == connection_id
            ) {
                return false;
            }
            match entry {
                DuckDbInstanceEntry::Anchored(_) => true,
                DuckDbInstanceEntry::Shared(weak) => weak.strong_count() > 0,
            }
        });
    }
    closed
}

/// 关闭单个查询会话（关闭查询标签页时调用）。
pub fn duckdb_close_query_session(
    connection_id: ConnectionId,
    session_id: QuerySessionId,
) -> usize {
    duckdb_close_sessions_where(|key| {
        key.connection_id == connection_id && key.session_id == session_id
    })
}
