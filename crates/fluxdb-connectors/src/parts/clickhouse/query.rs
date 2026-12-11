// ClickHouse 语句执行：按既有脚本切分规则逐条 POST。
//
// 没有事务，也不做跨语句补偿：与 ClickHouse 服务端语义保持一致，失败语句
// 之前的写入已经生效。CLI 历史里 `;` 分隔由共享 `script_syntax` 处理。

/// 把字符串渲染成 ClickHouse 单引号字面量。
///
/// 反斜杠必须转义，否则 `\n` 等会被服务端当控制字符；单引号同时支持 `''`
/// 写法，这里用服务端文档接受的 `\\` + `''`。
pub(crate) fn clickhouse_sql_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("''"),
            _ => out.push(ch),
        }
    }
    out.push('\'');
    out
}

/// 执行一条读取语句并解析结果页；空响应视为错误（调用方期望有结果）。
pub(crate) fn clickhouse_query_page(
    client: &ClickHouseClient,
    sql: &str,
) -> fluxdb_core::Result<DataPage> {
    let reply = client.query(sql, false)?;
    let page = parse_tsv_page(&reply.body)?.ok_or_else(|| {
        Error::new(
            ErrorKind::Query,
            "ClickHouse 未返回结果集（语句可能不产生行）",
        )
    })?;
    Ok(DataPage {
        columns: page.columns,
        rows: page.rows,
        offset: 0,
        limit: 0,
        has_more: false,
        incomplete: None,
    })
}

pub(crate) fn clickhouse_execute_query(
    config: &ConnectionConfig,
    request: &QueryRequest,
) -> fluxdb_core::Result<QueryExecutionResult> {
    clickhouse_execute_query_inner(config, request, &mut |_| {}, None)
}

pub(crate) fn clickhouse_execute_query_with_progress(
    config: &ConnectionConfig,
    request: &QueryRequest,
    on_summary: &mut dyn FnMut(QueryExecutionSummary),
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<QueryExecutionResult> {
    clickhouse_execute_query_inner(config, request, on_summary, Some(should_cancel))
}

/// `should_cancel` 为 `None` 时不启动取消监控线程：无人轮询时不必为每条语句付线程开销。
fn clickhouse_execute_query_inner(
    config: &ConnectionConfig,
    request: &QueryRequest,
    on_summary: &mut dyn FnMut(QueryExecutionSummary),
    should_cancel: Option<&dyn Fn() -> bool>,
) -> fluxdb_core::Result<QueryExecutionResult> {
    let mut client = Some(ClickHouseClient::connect(config)?);
    let statements = if request.options.split_statements {
        split_sql_statements(&request.text, DatabaseKind::ClickHouse)
    } else {
        let statement = request.text.trim();
        if statement.is_empty() {
            Vec::new()
        } else {
            vec![statement.to_string()]
        }
    };
    if statements.is_empty() {
        return Err(Error::new(ErrorKind::Query, "查询不能为空"));
    }

    let mut summaries = Vec::with_capacity(statements.len());
    let mut results = Vec::new();
    let session_id = request.session_id.map(|session| session.to_string());
    for (index, statement) in statements.into_iter().enumerate() {
        if should_cancel.is_some_and(|should_cancel| should_cancel()) {
            return Err(Error::new(ErrorKind::Cancelled, "查询已取消"));
        }
        let query_id = clickhouse_query_id(session_id.as_deref(), index);
        let owned = client.take().ok_or_else(|| {
            Error::new(ErrorKind::Internal, "ClickHouse 客户端已被取消的语句占用")
        })?;
        let (returned, summary, outcome) = match should_cancel {
            Some(should_cancel) => clickhouse_run_statement_cancellable(
                config,
                owned,
                &statement,
                request,
                session_id.as_deref(),
                &query_id,
                should_cancel,
            ),
            None => {
                let (summary, outcome) = clickhouse_execute_statement(
                    &owned,
                    &statement,
                    request,
                    session_id.as_deref(),
                    &query_id,
                    &[],
                );
                (Some(owned), summary, outcome)
            }
        };
        client = returned;
        on_summary(summary.clone());
        summaries.push(summary);
        match outcome {
            Ok(page) => {
                if let Some(page) = page {
                    results.push(page);
                }
            }
            // 用户取消优先于 continue_on_error：停止后不再发送剩余语句。
            Err(error) if error.kind == ErrorKind::Cancelled => return Err(error),
            Err(error) => {
                if !request.options.continue_on_error {
                    return Err(error);
                }
            }
        }
    }

    Ok(QueryExecutionResult {
        summaries,
        results,
        rollback_snapshots: Vec::new(),
    })
}

/// 执行单条语句并返回摘要与结果（命令语句的结果为 `None`）。
///
/// 摘要与结果一起返回，让取消监控线程能安全接管执行；发布由调用方在收尾时完成。
fn clickhouse_execute_statement(
    client: &ClickHouseClient,
    statement: &str,
    request: &QueryRequest,
    session_id: Option<&str>,
    query_id: &str,
    parameters: &[(String, String)],
) -> (
    QueryExecutionSummary,
    fluxdb_core::Result<Option<DataPage>>,
) {
    let started = Instant::now();
    let failure = |message: String| QueryExecutionSummary {
        sql: statement.to_string(),
        kind: QueryStatementKind::Command,
        success: false,
        message,
        returned_rows: 0,
        affected_rows: 0,
        elapsed_ms: started.elapsed().as_millis() as u64,
    };
    let reply = match client.query_on_with_session_params(
        statement,
        request.options.read_only,
        request.database.as_deref(),
        session_id,
        Some(query_id),
        parameters,
    ) {
        Ok(reply) => reply,
        Err(error) => return (failure(error.message.clone()), Err(error)),
    };
    let parsed = match parse_tsv_page(&reply.body) {
        Ok(parsed) => parsed,
        Err(error) => return (failure(error.message.clone()), Err(error)),
    };
    if let Some(mut parsed) = parsed {
        let offset = usize::try_from(request.options.page_offset).unwrap_or(usize::MAX);
        // page_size=0 与其它连接器一致表示「不限制」。
        let size = usize::try_from(request.options.page_size).unwrap_or(0);
        let total = parsed.rows.len();
        let start = offset.min(total);
        let end = if size == 0 {
            total
        } else {
            start.saturating_add(size).min(total)
        };
        if start > 0 || end < total {
            parsed.rows = parsed.rows.into_iter().skip(start).take(end - start).collect();
        }
        let returned_rows = parsed.rows.len() as u64;
        let owner = fluxdb_core::result_content_owner(request.session_id, request.connection_id);
        for row in &mut parsed.rows {
            if let Err(error) = spill_large_cells(&owner, &mut row.values) {
                return (failure(error.message.clone()), Err(error));
            }
        }
        let page = DataPage {
            columns: parsed.columns,
            rows: parsed.rows,
            offset: start as u64,
            limit: size as u64,
            has_more: end < total,
            incomplete: None,
        };
        let summary = QueryExecutionSummary {
            sql: statement.to_string(),
            kind: QueryStatementKind::ResultSet,
            success: true,
            message: format!("返回 {returned_rows} 行结果表"),
            returned_rows,
            affected_rows: 0,
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
        (summary, Ok(Some(page)))
    } else {
        let summary = QueryExecutionSummary {
            sql: statement.to_string(),
            kind: QueryStatementKind::Command,
            success: true,
            message: "OK".to_string(),
            returned_rows: 0,
            affected_rows: reply.written_rows,
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
        (summary, Ok(None))
    }
}

/// 把单条语句放到工作线程执行，主线程每 100ms 检查取消。
///
/// ClickHouse 的 HTTP 响应读取是阻塞的，无法在读取过程中轮询取消；用户取消时
/// 另起线程发送 `KILL QUERY` 让服务端终止查询。取消后最多等待 5 秒收尾：
/// 查询若恰好已完成，返回真实结果（不能把已生效的写入谎报为未执行）；否则
/// 返回 `Cancelled`，工作线程随 HTTP 超时自行结束。
fn clickhouse_run_statement_cancellable(
    config: &ConnectionConfig,
    client: ClickHouseClient,
    statement: &str,
    request: &QueryRequest,
    session_id: Option<&str>,
    query_id: &str,
    should_cancel: &dyn Fn() -> bool,
) -> (
    Option<ClickHouseClient>,
    QueryExecutionSummary,
    fluxdb_core::Result<Option<DataPage>>,
) {
    // 工作线程独占客户端，完成后原样送回，后续语句继续复用同一连接/SSH 隧道。
    let worker_statement = statement.to_string();
    let worker_request = request.clone();
    let worker_session = session_id.map(str::to_string);
    let worker_query_id = query_id.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (summary, outcome) = clickhouse_execute_statement(
            &client,
            &worker_statement,
            &worker_request,
            worker_session.as_deref(),
            &worker_query_id,
            &[],
        );
        let _ = tx.send((client, summary, outcome));
    });

    let cancelled_summary = || QueryExecutionSummary {
        sql: statement.to_string(),
        kind: QueryStatementKind::Command,
        success: false,
        message: "查询已取消".to_string(),
        returned_rows: 0,
        affected_rows: 0,
        elapsed_ms: 0,
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((client, summary, outcome)) => {
                // 取消后服务端返回的 KILL 异常也是失败结果；用户已请求停止时统一归为取消。
                if outcome.is_err() && should_cancel() {
                    return (
                        Some(client),
                        cancelled_summary(),
                        Err(Error::new(ErrorKind::Cancelled, "查询已取消")),
                    );
                }
                return (Some(client), summary, outcome);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let error = Error::new(ErrorKind::Internal, "ClickHouse 执行线程异常退出");
                let summary = QueryExecutionSummary {
                    sql: statement.to_string(),
                    kind: QueryStatementKind::Command,
                    success: false,
                    message: error.message.clone(),
                    returned_rows: 0,
                    affected_rows: 0,
                    elapsed_ms: 0,
                };
                return (None, summary, Err(error));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if !should_cancel() {
            continue;
        }
        // KILL 自身可能建连较慢；放到独立线程，避免把取消响应拖到网络超时。
        let kill_config = config.clone();
        let kill_query_id = query_id.to_string();
        std::thread::spawn(move || {
            if let Err(error) = clickhouse_cancel_query(&kill_config, &kill_query_id) {
                tracing::warn!(
                    target: "fluxdb_connectors",
                    message = %error.message,
                    "ClickHouse 取消查询失败"
                );
            }
        });
        return match rx.recv_timeout(Duration::from_secs(5)) {
            // KILL 前查询已经完成：结果完整，按真实结果返回。
            Ok((client, summary, Ok(page))) => (Some(client), summary, Ok(page)),
            // 已被 KILL 的服务端通常返回异常；统一归为取消。
            Ok((client, _, Err(_))) => (
                Some(client),
                cancelled_summary(),
                Err(Error::new(ErrorKind::Cancelled, "查询已取消")),
            ),
            Err(_) => (
                None,
                cancelled_summary(),
                Err(Error::new(ErrorKind::Cancelled, "查询已取消")),
            ),
        };
    }
}

/// 终止指定 query_id 的查询；绕过连接配置的只读标记，只用于取消本进程发起的语句。
fn clickhouse_cancel_query(
    config: &ConnectionConfig,
    query_id: &str,
) -> fluxdb_core::Result<()> {
    let client = ClickHouseClient::connect(config)?;
    let sql = format!(
        "KILL QUERY WHERE query_id = {} SYNC",
        clickhouse_sql_string(query_id)
    );
    client.query(&sql, false)?;
    Ok(())
}

/// 每条语句一个唯一 query_id：出现在 `system.processes`，服务器面板可按它终止查询。
/// 会话 ID 只是可读前缀，唯一性由进程内自增序号保证（HTTP 请求没有服务端连接号）。
fn clickhouse_query_id(session_id: Option<&str>, statement_index: usize) -> String {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(
        "fluxdb-{}-{statement_index}-{sequence}",
        session_id.unwrap_or("query")
    )
}

#[cfg(test)]
mod clickhouse_query_tests {
    use super::*;

    #[test]
    fn quotes_literals_with_backslash_and_single_quote_escaped() {
        assert_eq!(clickhouse_sql_string("a'b\\c"), "'a''b\\\\c'");
    }
}
