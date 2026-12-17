fn query_result_editor(
    controller: &AppController,
    request: &QueryRequest,
    page: &DataPage,
) -> Option<DataEditorState> {
    let kind = controller.connection_config(request.connection_id)?.kind;
    let object = editable_query_object(request, kind)?;
    let mut page = page.clone();
    apply_query_result_column_metadata(controller, kind, &object, &mut page)?;
    let limit = page.limit;

    Some(DataEditorState {
        object,
        local_file: None,
        local_file_stamp: None,
        page: Some(page.clone()),
        original_page: Some(page),
        pagination: Pagination {
            offset: 0,
            limit,
            from_end: false,
        },
        load_generation: 0,
        changes: None,
        editing_cell: None,
        cell_detail_panel: CellDetailPanelState::default(),
        table_info: TableInfoState::default(),
        loading: false,
        submitting: false,
        error: None,
    })
}

fn query_result_editors(
    controller: &AppController,
    request: &QueryRequest,
    execution: &QueryExecutionResult,
) -> BTreeMap<usize, DataEditorState> {
    let mut page_index = 0usize;
    let mut editors = BTreeMap::new();
    for summary in &execution.summaries {
        if summary.kind != fluxdb_core::QueryStatementKind::ResultSet || !summary.success {
            continue;
        }
        let Some(page) = execution.results.get(page_index) else {
            break;
        };
        let statement_request = QueryRequest {
            connection_id: request.connection_id,
            database: request.database.clone(),
            session_id: None,
            schema: request.schema.clone(),
            text: summary.sql.clone(),
            mode: request.mode,
            options: request.options,
        };
        if let Some(editor) = query_result_editor(controller, &statement_request, page) {
            editors.insert(page_index, editor);
        }
        page_index += 1;
    }
    editors
}

fn editable_query_object(request: &QueryRequest, kind: DatabaseKind) -> Option<ObjectPath> {
    if !kind.supports_table_data_edit() {
        return None;
    }
    let mut statements = sql_statement_ranges(&request.text)
        .into_iter()
        .scan(0, |start, (end, separator_len)| {
            let statement = request.text[*start..end].trim().to_string();
            *start = end + separator_len;
            Some(statement)
        })
        .filter(|statement| !statement.is_empty())
        .collect::<Vec<_>>();
    if statements.len() != 1 {
        return None;
    }

    let statement = statements.pop()?;
    if !starts_with_sql_keyword(&statement, "select") {
        return None;
    }
    for keyword in [
        "distinct",
        "join",
        "group",
        "having",
        "union",
        "intersect",
        "except",
    ] {
        if has_top_level_sql_keyword(&statement, keyword) {
            return None;
        }
    }

    let from = find_top_level_sql_keyword(&statement, "from")?;
    let from_tail = statement[from + "from".len()..].trim_start();
    let (parts, rest) = parse_sql_object_name(from_tail, kind)?;
    let rest = rest.trim_start();
    if rest.starts_with(',') || rest.starts_with('(') {
        return None;
    }

    // 二段名的含义随方言不同（§8.4/R30）：PG/SQL Server/Oracle 是 schema.table，
    // MySQL/TiDB/SQLite 是 database.table。三段名统一视为 database.schema.table。
    // Oracle 的 schema 就是对象 Owner，两段名 `OWNER.TABLE` 同样按 schema 解析。
    let (database, schema, name) = match (kind, parts.as_slice()) {
        (
            DatabaseKind::Postgres
            | DatabaseKind::Kingbase
            | DatabaseKind::Dameng
            | DatabaseKind::SqlServer
            | DatabaseKind::Oracle,
            [name],
        ) => (request.database.clone(), None, name.clone()),
        (
            DatabaseKind::Postgres
            | DatabaseKind::Kingbase
            | DatabaseKind::Dameng
            | DatabaseKind::SqlServer
            | DatabaseKind::Oracle,
            [schema, name],
        ) => (request.database.clone(), Some(schema.clone()), name.clone()),
        (
            DatabaseKind::Postgres
            | DatabaseKind::Kingbase
            | DatabaseKind::Dameng
            | DatabaseKind::SqlServer
            | DatabaseKind::Oracle,
            [database, schema, name],
        ) => (Some(database.clone()), Some(schema.clone()), name.clone()),
        (_, [name]) => (request.database.clone(), None, name.clone()),
        (_, [database, name]) => (Some(database.clone()), None, name.clone()),
        (_, [database, schema, name]) => {
            (Some(database.clone()), Some(schema.clone()), name.clone())
        }
        _ => return None,
    };

    Some(ObjectPath {
        connection_id: request.connection_id,
        database,
        schema,
        name,
        kind: ObjectKind::Table,
    })
}

/// 解析点分对象名，返回各段名称与剩余文本（名称已按方言折叠/解转义）。
fn parse_sql_object_name(input: &str, kind: DatabaseKind) -> Option<(Vec<String>, &str)> {
    let mut rest = input;
    let mut parts = Vec::new();
    loop {
        let (part, next) = parse_sql_identifier(rest, kind)?;
        parts.push(part);
        rest = next.trim_start();
        if !rest.starts_with('.') {
            break;
        }
        rest = rest[1..].trim_start();
    }
    Some((parts, rest))
}

/// 解析单个标识符，按方言识别引号字符并解开内部转义。
///
/// MySQL/TiDB 用反引号，SQL Server 用方括号，其余方言用双引号；未加引号的名字在 PG 下
/// 折叠为小写（未加引号的 `FROM Sales` 指的是 `sales`），带引号则按原样保留大小写。
fn parse_sql_identifier(input: &str, kind: DatabaseKind) -> Option<(String, &str)> {
    let input = input.trim_start();
    if kind == DatabaseKind::SqlServer
        && let Some(rest) = input.strip_prefix('[')
    {
        let mut name = String::new();
        let mut rest = rest;
        loop {
            let end = rest.find(']')?;
            name.push_str(&rest[..end]);
            rest = &rest[end + 1..];
            if let Some(after_escape) = rest.strip_prefix(']') {
                // SQL Server 方括号标识符用 `]]` 表示字面 `]`。
                name.push(']');
                rest = after_escape;
                continue;
            }
            return Some((name, rest));
        }
    }
    let quote = match kind {
        DatabaseKind::MySql
        | DatabaseKind::TiDb
        | DatabaseKind::MariaDb
        | DatabaseKind::ClickHouse => '`',
        _ => '"',
    };
    if let Some(rest) = input.strip_prefix(quote) {
        let mut name = String::new();
        let mut rest = rest;
        loop {
            let end = rest.find(quote)?;
            name.push_str(&rest[..end]);
            rest = &rest[end + quote.len_utf8()..];
            if rest.starts_with(quote) {
                // 连续两个引号是转义后的字面引号。
                name.push(quote);
                rest = &rest[quote.len_utf8()..];
                continue;
            }
            return Some((name, rest));
        }
    }
    let end = input
        .char_indices()
        .find(|(_, ch)| !(ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '$'))
        .map(|(index, _)| index)
        .unwrap_or(input.len());
    if end == 0 {
        return None;
    }
    let raw = &input[..end];
    // 未加引号的标识符：PG/达梦折叠小写，Oracle 折叠大写，其余按原样。
    let name = match kind {
        DatabaseKind::Postgres | DatabaseKind::Kingbase | DatabaseKind::Dameng => {
            raw.to_ascii_lowercase()
        }
        DatabaseKind::Oracle => raw.to_ascii_uppercase(),
        _ => raw.to_string(),
    };
    Some((name, &input[end..]))
}

fn apply_query_result_column_metadata(
    controller: &AppController,
    kind: DatabaseKind,
    object: &ObjectPath,
    page: &mut DataPage,
) -> Option<()> {
    // 系统库是只读元数据，查询结果不允许走数据编辑。
    if object
        .database
        .as_deref()
        .is_some_and(|database| kind.is_system_database_name(database))
    {
        return None;
    }
    let mut columns = loaded_completion_columns_in_schema(
        controller.state(),
        object.connection_id,
        object.database.as_deref(),
        object.schema.as_deref(),
        &object.name,
    );
    if columns.is_empty() {
        let config = controller.connection_config(object.connection_id)?;
        columns = list_completion_columns_for_connection(
            config,
            object.database.as_deref(),
            object.schema.as_deref(),
            &object.name,
        )
        .ok()?;
    }
    if columns.is_empty() {
        return None;
    }

    let table_columns = columns
        .iter()
        .map(|meta| fluxdb_core::Column {
            name: meta.name.clone(),
            type_name: meta.type_name.clone(),
            nullable: meta.nullable,
            primary_key: meta.primary_key,
            comment: meta.comment.clone(),
        })
        .collect::<Vec<_>>();
    let matched = match_query_result_columns(kind, &page.columns, &table_columns)?;
    for (column, meta) in page.columns.iter_mut().zip(matched) {
        column.type_name = meta.type_name;
        column.nullable = meta.nullable;
        column.primary_key = meta.primary_key;
        column.comment = meta.comment;
    }
    Some(())
}

/// 结果列 → 真实表列的匹配与可编辑性判定。
///
/// ClickHouse 列名大小写敏感，且没有主键：结果列必须是真实列且不能重名，
/// 否则整行定位会覆盖同名列或把表达式当成表列。其他方言仍按主键规则。
fn match_query_result_columns(
    kind: DatabaseKind,
    result_columns: &[fluxdb_core::Column],
    columns: &[fluxdb_core::Column],
) -> Option<Vec<fluxdb_core::Column>> {
    let clickhouse = kind == DatabaseKind::ClickHouse;
    if result_columns.is_empty() {
        return None;
    }
    let mut matched = Vec::with_capacity(result_columns.len());
    let mut seen = std::collections::BTreeSet::new();
    for column in result_columns {
        let meta = columns.iter().find(|meta| {
            if clickhouse {
                meta.name == column.name
            } else {
                meta.name.eq_ignore_ascii_case(&column.name)
            }
        })?;
        if clickhouse && !seen.insert(meta.name.clone()) {
            return None;
        }
        matched.push(meta.clone());
    }

    if !clickhouse {
        if !columns.iter().any(|column| column.primary_key) {
            return None;
        }
        let result_has_all_primary_keys =
            columns
                .iter()
                .filter(|column| column.primary_key)
                .all(|primary| {
                    result_columns
                        .iter()
                        .any(|column| column.name.eq_ignore_ascii_case(&primary.name))
                });
        if !result_has_all_primary_keys {
            return None;
        }
    }
    Some(matched)
}

#[cfg(test)]
mod query_result_edit_tests {
    use super::*;

    fn column(name: &str, primary_key: bool) -> fluxdb_core::Column {
        fluxdb_core::Column {
            name: name.to_string(),
            type_name: Some("String".to_string()),
            nullable: false,
            primary_key,
            comment: None,
        }
    }

    #[test]
    fn clickhouse_accepts_subset_without_primary_key() {
        let table = vec![column("id", false), column("name", false)];
        let result = vec![column("name", false)];
        assert!(match_query_result_columns(DatabaseKind::ClickHouse, &result, &table).is_some());
    }

    #[test]
    fn clickhouse_rejects_unknown_case_mismatch_and_duplicates() {
        let table = vec![column("id", false), column("name", false)];
        for result in [
            vec![column("unknown", false)],
            vec![column("ID", false)],
            vec![column("id", false), column("id", false)],
        ] {
            assert!(
                match_query_result_columns(DatabaseKind::ClickHouse, &result, &table).is_none(),
                "{result:?}"
            );
        }
    }

    #[test]
    fn other_dialects_still_require_primary_keys() {
        let table = vec![column("id", true), column("name", false)];
        let result = vec![column("id", true), column("name", false)];
        assert!(match_query_result_columns(DatabaseKind::MySql, &result, &table).is_some());
        assert!(
            match_query_result_columns(DatabaseKind::MySql, &result[1..], &table).is_none(),
            "结果缺少主键列时必须禁用编辑"
        );
    }
}
