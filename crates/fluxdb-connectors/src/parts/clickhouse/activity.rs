// ClickHouse 服务器活动。
//
// ClickHouse 的 HTTP 接口没有持久会话：每条查询就是一个独立请求，`system.processes`
// 里一行对应一条正在执行的查询。这里把 `query_id` 当作会话标识，「终止会话」与
// 「终止查询」都落到 `KILL QUERY`；不存在可断开的连接。
//
// ClickHouse 没有行锁/表锁等待，锁分区固定为空，不用查不存在的系统表。

pub(crate) fn clickhouse_server_activity(
    config: &ConnectionConfig,
) -> fluxdb_core::Result<ServerActivity> {
    let client = ClickHouseClient::connect(config)?;
    let version = clickhouse_first_cell(&client, "SELECT version()")?.unwrap_or_default();
    let current_user = clickhouse_first_cell(&client, "SELECT currentUser()")?.unwrap_or_default();
    let sessions = clickhouse_read_sessions(&client)?;
    let (status, status_error) = match clickhouse_read_status(&client) {
        Ok(status) => (status, None),
        Err(error) => (ServerStatus::default(), Some(error.message)),
    };

    Ok(ServerActivity {
        version,
        current_user,
        sessions,
        locks: Vec::new(),
        locks_error: None,
        status,
        status_error,
    })
}

fn clickhouse_read_sessions(
    client: &ClickHouseClient,
) -> fluxdb_core::Result<Vec<ServerSession>> {
    let sql = "SELECT query_id, user, address, elapsed, query \
               FROM system.processes \
               WHERE query_id <> '' \
               ORDER BY elapsed DESC \
               LIMIT 500";
    let page = clickhouse_query_page(client, sql)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let id = row.values.first().and_then(clickhouse_cell_text)?;
            Some(ServerSession {
                id,
                user: row
                    .values
                    .get(1)
                    .and_then(clickhouse_cell_text)
                    .unwrap_or_default(),
                host: row
                    .values
                    .get(2)
                    .and_then(clickhouse_cell_text)
                    .unwrap_or_default(),
                database: String::new(),
                command: "Query".to_string(),
                elapsed_secs: row
                    .values
                    .get(3)
                    .and_then(clickhouse_cell_u64)
                    .unwrap_or(0),
                wait_event: String::new(),
                sql: row
                    .values
                    .get(4)
                    .and_then(clickhouse_cell_text)
                    .unwrap_or_default(),
                // HTTP 请求之间没有可识别的连接身份，不做「自身会话」保护；
                // 终止目标按 query_id 精确定位，不会误杀当前短连接。
                is_self: false,
            })
        })
        .collect())
}

fn clickhouse_read_status(client: &ClickHouseClient) -> fluxdb_core::Result<ServerStatus> {
    let uptime_secs = clickhouse_first_cell(client, "SELECT uptime()")?
        .and_then(|value| value.parse().ok());
    let sql = "SELECT metric, value FROM system.metrics \
               WHERE metric IN ('Query', 'Merge', 'MemoryTracking', 'TCPConnection', \
                                'HTTPConnection', 'OpenFileForRead', 'OpenFileForWrite', \
                                'BackgroundPoolTask', 'ReplicatedChecks') \
               ORDER BY metric";
    let page = clickhouse_query_page(client, sql)?;
    let metrics = page
        .rows
        .into_iter()
        .filter_map(|row| {
            let key = row.values.first().and_then(clickhouse_cell_text)?;
            let value = row
                .values
                .get(1)
                .and_then(clickhouse_cell_text)
                .unwrap_or_default();
            let warning = matches!(key.as_str(), "ReplicatedChecks" | "BackgroundPoolTask");
            Some(ServerMetric {
                key,
                value,
                warning,
            })
        })
        .collect();
    Ok(ServerStatus {
        uptime_secs,
        metrics,
    })
}

pub(crate) fn clickhouse_kill_query(
    config: &ConnectionConfig,
    session_id: &str,
) -> fluxdb_core::Result<()> {
    if config.is_read_only() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "只读连接不允许终止查询",
        ));
    }
    let query_id = session_id.trim();
    if query_id.is_empty() {
        return Err(Error::new(ErrorKind::Query, "ClickHouse 查询 ID 不能为空"));
    }
    let client = ClickHouseClient::connect(config)?;
    let sql = format!(
        "KILL QUERY WHERE query_id = {} SYNC",
        clickhouse_sql_string(query_id)
    );
    client.query(&sql, false)?;
    Ok(())
}

/// 一键维护：只有 `OPTIMIZE TABLE` 有等价语义，逐张 MergeTree 表触发合并。
///
/// ClickHouse 没有 `ANALYZE`/`VACUUM`/`REINDEX`；视图与外部引擎表执行 OPTIMIZE
/// 会报错，所以只对 MergeTree 家族发起，任一张表失败即中止。
pub(crate) fn clickhouse_server_maintenance(
    config: &ConnectionConfig,
    request: &ServerMaintenanceRequest,
) -> fluxdb_core::Result<String> {
    if config.is_read_only() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "只读连接不允许执行维护",
        ));
    }
    if request.action != ServerMaintenanceAction::Optimize {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "该维护动作不适用于 ClickHouse",
        ));
    }
    let database = request.database.trim();
    if database.is_empty() {
        return Err(Error::new(ErrorKind::Query, "维护需要指定数据库"));
    }
    let client = ClickHouseClient::connect(config)?;
    let sql = format!(
        "SELECT name FROM system.tables \
         WHERE database = {} AND NOT is_temporary AND engine LIKE '%MergeTree' \
         ORDER BY name",
        clickhouse_sql_string(database)
    );
    let page = clickhouse_query_page(&client, &sql)?;
    for name in page
        .rows
        .iter()
        .filter_map(|row| row.values.first().and_then(clickhouse_cell_text))
    {
        let table = fluxdb_core::ClickHouseDialect.quote_identifier(&name);
        client.query_on(&format!("OPTIMIZE TABLE {table}"), false, Some(database))?;
    }
    Ok(String::new())
}

fn clickhouse_first_cell(
    client: &ClickHouseClient,
    sql: &str,
) -> fluxdb_core::Result<Option<String>> {
    let page = clickhouse_query_page(client, sql)?;
    Ok(page
        .rows
        .first()
        .and_then(|row| row.values.first())
        .and_then(clickhouse_cell_text))
}
