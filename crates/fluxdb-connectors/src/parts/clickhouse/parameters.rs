// ClickHouse 参数化执行。
//
// ClickHouse HTTP 接口用 `{name:Type}` 占位符 + `param_name=value` 传参，
// 参数值与 SQL 文本分开传输，服务端自行解析，不存在字符串插值。
//
// 与 MySQL 的 `?` 写法保持一致：只接受 `?` 位置参数，按出现顺序映射到
// `{p1:Type}`、`{p2:Type}`。`NULL` 直接渲染为 SQL 常量 `NULL`（不含用户数据），
// 其余值一律走 `param_*`。字符串/注释内的 `?` 不计数。

use fluxdb_core::SqlParameter as ChSqlParameter;

pub(crate) fn clickhouse_execute_parameterized(
    config: &ConnectionConfig,
    request: &QueryRequest,
    parameters: &[ChSqlParameter],
) -> fluxdb_core::Result<QueryExecutionResult> {
    let statement = request.text.trim();
    if statement.is_empty() {
        return Err(Error::new(ErrorKind::Query, "查询不能为空"));
    }
    let statements = split_sql_statements(statement, DatabaseKind::ClickHouse);
    if statements.len() != 1 {
        return Err(Error::new(
            ErrorKind::Query,
            "参数化执行只接受单条语句；不支持多语句脚本",
        ));
    }
    let statement = statements.into_iter().next().unwrap_or_default();
    let (sql, values) = clickhouse_bind_placeholders(&statement, parameters)?;
    let client = ClickHouseClient::connect(config)?;
    let session_id = request.session_id.map(|session| session.to_string());
    let query_id = clickhouse_query_id(session_id.as_deref(), 0);
    let mut summaries = Vec::with_capacity(1);
    let page = clickhouse_execute_statement(
        &client,
        &sql,
        request,
        session_id.as_deref(),
        &query_id,
        &values,
        &mut summaries,
        &mut |_| {},
    )?;
    Ok(QueryExecutionResult {
        summaries,
        results: page.into_iter().collect(),
        rollback_snapshots: Vec::new(),
    })
}

/// 把 `?` 占位符替换为 `{pN:Type}`，并生成对应的 `param_pN` 值。
///
/// 占位符数量必须与参数数量一致；`NULL` 不进入 `param_*`，直接写 `NULL`。
fn clickhouse_bind_placeholders(
    statement: &str,
    parameters: &[ChSqlParameter],
) -> fluxdb_core::Result<(String, Vec<(String, String)>)> {
    let mut sql = String::with_capacity(statement.len() + parameters.len() * 8);
    let mut values = Vec::with_capacity(parameters.len());
    let mut used = 0usize;
    let mut chars = statement.chars().peekable();
    // 词法状态：只有普通代码里的 `?` 才是占位符。
    let mut quote: Option<char> = None;
    let mut line_comment = false;
    let mut block_comment = false;
    while let Some(ch) = chars.next() {
        if line_comment {
            sql.push(ch);
            if ch == '\n' {
                line_comment = false;
            }
            continue;
        }
        if block_comment {
            sql.push(ch);
            if ch == '*' && chars.peek() == Some(&'/') {
                sql.push(chars.next().expect("peeked"));
                block_comment = false;
            }
            continue;
        }
        if let Some(active) = quote {
            sql.push(ch);
            if ch == '\\' {
                // ClickHouse 字符串/标识符支持反斜杠转义，转义后的字符不参与判断。
                if let Some(escaped) = chars.next() {
                    sql.push(escaped);
                }
            } else if ch == active {
                // 两个连续引号表示字面引号，不结束当前引号串。
                if chars.peek() == Some(&active) {
                    sql.push(chars.next().expect("peeked"));
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                sql.push(ch);
            }
            '-' if chars.peek() == Some(&'-') => {
                sql.push(ch);
                sql.push(chars.next().expect("peeked"));
                line_comment = true;
            }
            '#' => {
                line_comment = true;
                sql.push(ch);
            }
            '/' if chars.peek() == Some(&'*') => {
                sql.push(ch);
                sql.push(chars.next().expect("peeked"));
                block_comment = true;
            }
            '?' => {
                let parameter = parameters.get(used).ok_or_else(|| {
                    Error::new(
                        ErrorKind::Query,
                        format!(
                            "SQL 有 {} 个占位符，但只提供了 {} 个参数",
                            used + 1,
                            parameters.len()
                        ),
                    )
                })?;
                used += 1;
                match clickhouse_parameter_expression(parameter, used, &mut values)? {
                    Some(expression) => sql.push_str(&expression),
                    None => sql.push_str("NULL"),
                }
            }
            _ => sql.push(ch),
        }
    }
    if used != parameters.len() {
        return Err(Error::new(
            ErrorKind::Query,
            format!(
                "SQL 有 {used} 个占位符，但提供了 {} 个参数",
                parameters.len()
            ),
        ));
    }
    Ok((sql, values))
}

/// 单个参数的占位符表达式；`NULL` 返回 `None`（由调用方写常量 `NULL`）。
fn clickhouse_parameter_expression(
    parameter: &ChSqlParameter,
    position: usize,
    values: &mut Vec<(String, String)>,
) -> fluxdb_core::Result<Option<String>> {
    let name = format!("p{position}");
    let (type_name, value) = match parameter {
        ChSqlParameter::Null => return Ok(None),
        ChSqlParameter::Bool(value) => ("Bool", if *value { "1" } else { "0" }.to_string()),
        ChSqlParameter::I64(text) => ("Int64", text.clone()),
        ChSqlParameter::U64(text) => ("UInt64", text.clone()),
        ChSqlParameter::Decimal(text) => ("Decimal(38, 18)", text.clone()),
        ChSqlParameter::F64(value) => {
            if !value.is_finite() {
                return Err(Error::new(ErrorKind::Query, "f64 参数必须是有限数值"));
            }
            ("Float64", value.to_string())
        }
        ChSqlParameter::Text(value) => ("String", value.clone()),
        ChSqlParameter::Bytes(_) => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "ClickHouse 参数化执行暂不支持二进制参数",
            ));
        }
    };
    values.push((name.clone(), value));
    Ok(Some(format!("{{{name}:{type_name}}}")))
}

#[cfg(test)]
mod clickhouse_parameter_tests {
    use super::*;

    #[test]
    fn binds_question_marks_outside_strings_and_comments() {
        let parameters = vec![
            ChSqlParameter::I64("7".into()),
            ChSqlParameter::Text("a?b".into()),
        ];
        let (sql, values) = clickhouse_bind_placeholders(
            "SELECT * FROM t WHERE id = ? AND note = '?' AND name = ? -- ?",
            &parameters,
        )
        .expect("bind");
        assert_eq!(
            sql,
            "SELECT * FROM t WHERE id = {p1:Int64} AND note = '?' AND name = {p2:String} -- ?"
        );
        assert_eq!(
            values,
            vec![
                ("p1".to_string(), "7".to_string()),
                ("p2".to_string(), "a?b".to_string())
            ]
        );
    }

    #[test]
    fn null_parameter_is_a_literal_and_does_not_add_a_value() {
        let (sql, values) =
            clickhouse_bind_placeholders("SELECT ?", &[ChSqlParameter::Null]).expect("bind");
        assert_eq!(sql, "SELECT NULL");
        assert!(values.is_empty());
    }

    #[test]
    fn placeholder_count_must_match() {
        let error = clickhouse_bind_placeholders("SELECT ?, ?", &[ChSqlParameter::Null])
            .expect_err("must reject");
        assert!(error.message.contains("占位符"));
    }
}
