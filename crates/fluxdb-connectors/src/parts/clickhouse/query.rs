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
    clickhouse_execute_query_with_progress(config, request, &mut |_| {}, &|| false)
}

pub(crate) fn clickhouse_execute_query_with_progress(
    config: &ConnectionConfig,
    request: &QueryRequest,
    on_summary: &mut dyn FnMut(QueryExecutionSummary),
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<QueryExecutionResult> {
    let client = ClickHouseClient::connect(config)?;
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
        if should_cancel() {
            return Err(Error::new(ErrorKind::Cancelled, "查询已取消"));
        }
        let query_id = clickhouse_query_id(session_id.as_deref(), index);
        match clickhouse_execute_statement(
            &client,
            &statement,
            request,
            session_id.as_deref(),
            &query_id,
            &[],
            &mut summaries,
            on_summary,
        ) {
            Ok(page) => {
                if let Some(page) = page {
                    results.push(page);
                }
            }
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

/// 执行单条语句，发布摘要并返回结果页（命令语句返回 `None`）。
///
/// 失败也先发布失败摘要再返回错误，调用方据 `continue_on_error` 决定是否继续。
fn clickhouse_execute_statement(
    client: &ClickHouseClient,
    statement: &str,
    request: &QueryRequest,
    session_id: Option<&str>,
    query_id: &str,
    parameters: &[(String, String)],
    summaries: &mut Vec<QueryExecutionSummary>,
    on_summary: &mut dyn FnMut(QueryExecutionSummary),
) -> fluxdb_core::Result<Option<DataPage>> {
    let started = Instant::now();
    match client.query_on_with_session_params(
        statement,
        request.options.read_only,
        request.database.as_deref(),
        session_id,
        Some(query_id),
        parameters,
    ) {
        Ok(reply) => {
            let parsed = parse_tsv_page(&reply.body)?;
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
                let owner =
                    fluxdb_core::result_content_owner(request.session_id, request.connection_id);
                for row in &mut parsed.rows {
                    spill_large_cells(&owner, &mut row.values)?;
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
                on_summary(summary.clone());
                summaries.push(summary);
                Ok(Some(page))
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
                on_summary(summary.clone());
                summaries.push(summary);
                Ok(None)
            }
        }
        Err(error) => {
            let summary = QueryExecutionSummary {
                sql: statement.to_string(),
                kind: QueryStatementKind::Command,
                success: false,
                message: error.message.clone(),
                returned_rows: 0,
                affected_rows: 0,
                elapsed_ms: started.elapsed().as_millis() as u64,
            };
            on_summary(summary.clone());
            summaries.push(summary);
            Err(error)
        }
    }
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
