// DuckDB 嵌入式连接器。
//
// 同一数据库文件（或同一 `:memory:` 连接）共享一个进程内 DuckDB 实例；
// 查询标签按 `QuerySessionId` 持有独立连接，跨请求保留事务、临时表与 SET 状态。
// 结果经 Arrow 批次转成统一 `CellValue`，复杂类型使用 Arrow 自带格式化，避免逐类型手工展开。

use std::error::Error as StdError;
use std::ffi::CString;
use std::sync::atomic::AtomicUsize;

use calamine::{Data as SpreadsheetData, Reader as _, open_workbook_auto};
use duckdb::arrow::array::{Array, ArrayRef, AsArray};
use duckdb::arrow::datatypes::{DataType, Float32Type, Float64Type, Int8Type, Int16Type, Int32Type, Int64Type, UInt8Type, UInt16Type, UInt32Type, UInt64Type};
use duckdb::arrow::util::display::{ArrayFormatter, FormatOptions};
use duckdb::core::{DataChunkHandle, Inserter, LogicalTypeHandle, LogicalTypeId};
use duckdb::vtab::{BindInfo, InitInfo, TableFunctionInfo, VTab};
use duckdb::{AccessMode, Config, Connection, InterruptHandle};

/// DuckDB 内存库路径标记。
const DUCKDB_IN_MEMORY: &str = ":memory:";

// duckdb-rs#920：bundled 下 GNU ld（aarch64 Linux）会因归档顺序漏链静态扩展注册符号。
// 在 rlib 之前引用一次，确保链接器拉入 loader；升级到包含 #923 的版本后可删。
#[used]
static STATIC_EXTENSION_LOADER: unsafe extern "C" fn() -> std::ffi::c_int = {
    unsafe extern "C" {
        fn duckdb_register_static_extensions() -> std::ffi::c_int;
    }
    duckdb_register_static_extensions
};

#[derive(Clone, Debug, Default)]
pub struct DuckDbConnector {
    config: Option<ConnectionConfig>,
}

impl DuckDbConnector {
    pub fn with_config(config: ConnectionConfig) -> Self {
        Self {
            config: Some(config),
        }
    }
}

fn duckdb_error(error: duckdb::Error) -> Error {
    Error::new(ErrorKind::Query, error.to_string())
}

fn duckdb_connection_error(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::Connection, message)
}

fn duckdb_config(config: &ConnectionConfig) -> fluxdb_core::Result<Config> {
    let options = Config::default()
        .enable_autoload_extension(false)
        .map_err(duckdb_error)?;
    if config.is_read_only() {
        return options
            .access_mode(AccessMode::ReadOnly)
            .map_err(duckdb_error);
    }
    Ok(options)
}

fn duckdb_open_direct(config: &ConnectionConfig) -> fluxdb_core::Result<Connection> {
    let Endpoint::DuckDbFile { path } = &config.endpoint else {
        return Err(duckdb_connection_error("DuckDB 连接需要数据库文件路径"));
    };
    if path.as_os_str().is_empty() {
        return Err(duckdb_connection_error("DuckDB 文件路径不能为空"));
    }
    let in_memory = path == Path::new(DUCKDB_IN_MEMORY);
    if !in_memory {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            return Err(duckdb_connection_error(format!(
                "DuckDB 文件目录不存在：{}",
                parent.display()
            )));
        }
        // 只读模式必须已有文件；读写模式允许 DuckDB 新建数据库文件。
        if config.is_read_only() && !path.exists() {
            return Err(duckdb_connection_error(format!(
                "DuckDB 文件不存在：{}",
                path.display()
            )));
        }
    }

    let options = duckdb_config(config)?;
    let connection = if in_memory {
        Connection::open_in_memory_with_flags(options).map_err(duckdb_error)?
    } else {
        Connection::open_with_flags(path, options).map_err(duckdb_error)?
    };
    connection
        .register_table_function::<ReadXlsx>("read_xlsx")
        .map_err(duckdb_error)?;
    duckdb_apply_startup(&connection, config)?;
    Ok(connection)
}

fn duckdb_qualified_table(path: &ObjectPath) -> String {
    let quote = |value: &str| fluxdb_core::DuckDbDialect.quote_identifier(value);
    let schema = path.schema.as_deref().unwrap_or("main");
    match path.database.as_deref() {
        // 逻辑主库不写 catalog 名，保持 `main.table` / `schema.table` 在当前库内解析。
        None | Some("main") => {
            format!("{}.{}", quote(schema), quote(&path.name))
        }
        Some(database) => {
            format!("{}.{}.{}", quote(database), quote(schema), quote(&path.name))
        }
    }
}

fn duckdb_current_catalog(connection: &Connection) -> fluxdb_core::Result<String> {
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT current_database()",
        &[],
        0,
        1,
        &|| false,
    )?;
    page.rows
        .first()
        .and_then(|row| row.values.first())
        .map(CellValue::display_label)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "DuckDB 无法读取当前数据库名"))
}

fn duckdb_catalog_for_logical_database(
    connection: &Connection,
    database: &str,
) -> fluxdb_core::Result<String> {
    if database == "main" {
        duckdb_current_catalog(connection)
    } else {
        Ok(database.to_string())
    }
}

fn duckdb_list_databases(
    config: &ConnectionConfig,
    connection: &Connection,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT database_name, current_database()
         FROM duckdb_databases()
         WHERE NOT internal
         ORDER BY database_name",
        &[],
        0,
        0,
        &|| false,
    )?;
    let current = page
        .rows
        .first()
        .and_then(|row| row.values.get(1))
        .map(CellValue::display_label)
        .unwrap_or_else(|| "main".to_string());
    let mut objects = vec![database_object(config.id, "main")];
    for row in page.rows {
        let Some(value) = row.values.first() else {
            continue;
        };
        let name = value.display_label();
        if name.is_empty()
            || name == current
            || name == "main"
            || matches!(name.as_str(), "system" | "temp")
        {
            continue;
        }
        objects.push(database_object(config.id, &name));
    }
    Ok(objects)
}

fn duckdb_list_schemas(
    config: &ConnectionConfig,
    connection: &Connection,
    path: &ObjectPath,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    let database = path
        .database
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            if path.name.is_empty() {
                "main"
            } else {
                &path.name
            }
        })
        .to_string();
    let catalog = duckdb_catalog_for_logical_database(connection, &database)?;
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT schema_name
         FROM duckdb_schemas()
         WHERE database_name = ?
           AND schema_name NOT IN ('information_schema', 'pg_catalog')
         ORDER BY schema_name",
        &[duckdb::types::Value::Text(catalog)],
        0,
        0,
        &|| false,
    )?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| row.values.first().map(CellValue::display_label))
        .filter(|name| !name.is_empty())
        .map(|name| ObjectSummary {
            path: ObjectPath {
                connection_id: config.id,
                database: Some(database.clone()),
                schema: None,
                name,
                kind: ObjectKind::Schema,
            },
            rows: None,
            size_bytes: None,
            modified_at: None,
            comment: None,
            stable: None,
        })
        .collect())
}

fn duckdb_list_relations(
    config: &ConnectionConfig,
    connection: &Connection,
    path: &ObjectPath,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    let database = path
        .database
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("main")
        .to_string();
    let schema = path
        .schema
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| {
            if path.name.is_empty() {
                "main"
            } else {
                &path.name
            }
        })
        .to_string();
    let catalog = duckdb_catalog_for_logical_database(connection, &database)?;
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT table_name AS object_name, 'table' AS object_type
         FROM duckdb_tables()
         WHERE NOT internal
           AND database_name = ?
           AND schema_name = ?
         UNION ALL
         SELECT view_name AS object_name, 'view' AS object_type
         FROM duckdb_views()
         WHERE NOT internal
           AND database_name = ?
           AND schema_name = ?
         ORDER BY object_type, object_name",
        &[
            duckdb::types::Value::Text(catalog.clone()),
            duckdb::types::Value::Text(schema.clone()),
            duckdb::types::Value::Text(catalog),
            duckdb::types::Value::Text(schema.clone()),
        ],
        0,
        0,
        &|| false,
    )?;
    let mut objects = Vec::new();
    for row in page.rows {
        let Some(name) = row.values.first().map(CellValue::display_label) else {
            continue;
        };
        let object_type = row
            .values
            .get(1)
            .map(CellValue::display_label)
            .unwrap_or_default();
        objects.push(ObjectSummary {
            path: ObjectPath {
                connection_id: config.id,
                database: Some(database.clone()),
                schema: Some(schema.clone()),
                name,
                kind: if object_type == "view" {
                    ObjectKind::View
                } else {
                    ObjectKind::Table
                },
            },
            rows: None,
            size_bytes: None,
            modified_at: None,
            comment: None,
            stable: None,
        });
    }
    Ok(objects)
}

fn duckdb_list_objects(
    config: &ConnectionConfig,
    path: Option<&ObjectPath>,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    let connection = duckdb_open(config)?;
    match path {
        None => duckdb_list_databases(config, &connection),
        Some(path) if path.kind == ObjectKind::Database => {
            duckdb_list_schemas(config, &connection, path)
        }
        Some(path) if path.kind == ObjectKind::Schema => {
            duckdb_list_relations(config, &connection, path)
        }
        Some(_) => Err(Error::new(
            ErrorKind::Internal,
            "不支持的 DuckDB 对象层级",
        )),
    }
}

fn arrow_type_name(data_type: &DataType) -> String {
    format!("{data_type:?}").to_ascii_lowercase()
}

fn arrow_column(name: &str, data_type: &DataType) -> Column {
    Column {
        name: name.to_string(),
        type_name: Some(arrow_type_name(data_type)),
        nullable: true,
        primary_key: false,
        comment: None,
    }
}

fn arrow_cell_value(
    array: &ArrayRef,
    data_type: &DataType,
    row: usize,
    formatter: &ArrayFormatter<'_>,
) -> CellValue {
    if array.is_null(row) {
        return CellValue::Null;
    }
    match data_type {
        DataType::Boolean => CellValue::Bool(array.as_boolean().value(row)),
        DataType::Int8 => CellValue::I64(i64::from(array.as_primitive::<Int8Type>().value(row))),
        DataType::Int16 => CellValue::I64(i64::from(array.as_primitive::<Int16Type>().value(row))),
        DataType::Int32 => CellValue::I64(i64::from(array.as_primitive::<Int32Type>().value(row))),
        DataType::Int64 => CellValue::I64(array.as_primitive::<Int64Type>().value(row)),
        DataType::UInt8 => CellValue::I64(i64::from(array.as_primitive::<UInt8Type>().value(row))),
        DataType::UInt16 => {
            CellValue::I64(i64::from(array.as_primitive::<UInt16Type>().value(row)))
        }
        DataType::UInt32 => {
            CellValue::I64(i64::from(array.as_primitive::<UInt32Type>().value(row)))
        }
        DataType::UInt64 => {
            let value = array.as_primitive::<UInt64Type>().value(row);
            if let Ok(value) = i64::try_from(value) {
                CellValue::I64(value)
            } else {
                CellValue::Text(formatter.value(row).to_string())
            }
        }
        DataType::Float32 => {
            CellValue::F64(f64::from(array.as_primitive::<Float32Type>().value(row)))
        }
        DataType::Float64 => CellValue::F64(array.as_primitive::<Float64Type>().value(row)),
        DataType::Utf8 => CellValue::Text(array.as_string::<i32>().value(row).to_string()),
        DataType::LargeUtf8 => CellValue::Text(array.as_string::<i64>().value(row).to_string()),
        DataType::Binary => CellValue::Bytes(array.as_binary::<i32>().value(row).to_vec()),
        DataType::LargeBinary => CellValue::Bytes(array.as_binary::<i64>().value(row).to_vec()),
        _ => CellValue::Text(formatter.value(row).to_string()),
    }
}

fn duckdb_query_page_with_params(
    connection: &Connection,
    sql: &str,
    params: &[duckdb::types::Value],
    offset: u64,
    limit: u64,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<DataPage> {
    let mut statement = connection.prepare(sql).map_err(duckdb_error)?;
    let stream = statement
        .stream_arrow(duckdb::params_from_iter(params.iter()))
        .map_err(duckdb_error)?;
    let schema = stream.get_schema();
    let columns: Vec<Column> = schema
        .fields()
        .iter()
        .map(|field| arrow_column(field.name(), field.data_type()))
        .collect();
    let format_options = FormatOptions::default();
    let mut rows = Vec::new();
    let mut seen = 0u64;
    let mut skipped = 0u64;
    let mut has_more = false;
    for batch in stream {
        if should_cancel() {
            break;
        }
        let batch = batch.map_err(duckdb_error)?;
        let arrays = batch.columns();
        let formatters = arrays
            .iter()
            .map(|array| {
                ArrayFormatter::try_new(array.as_ref(), &format_options)
                    .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))
            })
            .collect::<fluxdb_core::Result<Vec<_>>>()?;
        for row in 0..batch.num_rows() {
            if skipped < offset {
                skipped += 1;
                continue;
            }
            if limit > 0 && seen >= limit {
                has_more = true;
                break;
            }
            let mut values = Vec::with_capacity(columns.len());
            for (index, _column) in columns.iter().enumerate() {
                let data_type = schema.field(index).data_type();
                values.push(arrow_cell_value(
                    &arrays[index],
                    data_type,
                    row,
                    &formatters[index],
                ));
            }
            rows.push(Row { values });
            seen += 1;
        }
        if has_more {
            break;
        }
    }
    Ok(DataPage {
        columns,
        rows,
        offset,
        limit,
        has_more,
        incomplete: None,
    })
}

fn duckdb_filter_value(value: &fluxdb_core::FilterValue) -> duckdb::types::Value {
    use fluxdb_core::FilterValue;
    use duckdb::types::Value;
    match value {
        FilterValue::Null => Value::Null,
        FilterValue::Text(value) => Value::Text(value.clone()),
        FilterValue::Integer(value) => Value::BigInt(*value),
        FilterValue::Float(value) => Value::Double(*value),
        FilterValue::Boolean(value) => Value::Boolean(*value),
    }
}

fn push_duckdb_filter_binary(
    sql: &mut String,
    params: &mut Vec<duckdb::types::Value>,
    items: &[fluxdb_core::CompiledFilterNode],
    separator: &str,
) -> bool {
    let mut rendered = false;
    for item in items {
        let mut part_sql = String::new();
        let mut part_params = Vec::new();
        if !push_duckdb_filter_node(&mut part_sql, &mut part_params, item) {
            continue;
        }
        if rendered {
            sql.push_str(separator);
        }
        sql.push_str(&part_sql);
        params.extend(part_params);
        rendered = true;
    }
    rendered
}

fn push_duckdb_filter_node(
    sql: &mut String,
    params: &mut Vec<duckdb::types::Value>,
    tree: &fluxdb_core::CompiledFilterNode,
) -> bool {
    use fluxdb_core::CompiledFilterNode;
    match tree {
        CompiledFilterNode::Condition {
            sql: fragment,
            parameters,
        } => {
            if fragment.trim().is_empty() {
                return false;
            }
            sql.push_str(fragment);
            params.extend(parameters.iter().map(duckdb_filter_value));
            true
        }
        CompiledFilterNode::And(items) => {
            push_duckdb_filter_binary(sql, params, items, " AND ")
        }
        CompiledFilterNode::Or(items) => push_duckdb_filter_binary(sql, params, items, " OR "),
        CompiledFilterNode::Not(inner) => {
            let mut inner_sql = String::new();
            let mut inner_params = Vec::new();
            if !push_duckdb_filter_node(&mut inner_sql, &mut inner_params, inner) {
                return false;
            }
            sql.push_str("NOT (");
            sql.push_str(&inner_sql);
            sql.push(')');
            params.extend(inner_params);
            true
        }
    }
}

/// 追加筛选条件：统一表达式走占位符参数绑定；旧 FilterSpec 走已有安全字面量预览规则。
fn duckdb_append_filters(
    sql: &mut String,
    params: &mut Vec<duckdb::types::Value>,
    columns: &[Column],
    filters: &[FilterSpec],
    expression: Option<&fluxdb_core::FilterExpression>,
) -> fluxdb_core::Result<()> {
    if let Some(expression) = expression {
        if let Some(tree) = crate::filter_dialects::compile_filter_tree(
            DatabaseKind::DuckDb,
            expression,
            columns,
        )
        .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))?
        {
            let mut clause = String::new();
            let mut clause_params = Vec::new();
            if push_duckdb_filter_node(&mut clause, &mut clause_params, &tree) {
                sql.push_str(" WHERE ");
                sql.push_str(&clause);
                params.extend(clause_params);
            }
        }
    } else {
        let quote = |value: &str| fluxdb_core::DuckDbDialect.quote_identifier(value);
        sql.push_str(&data_where_clause_preview(filters, columns, quote));
    }
    Ok(())
}

fn duckdb_relation_columns(
    connection: &Connection,
    relation: &str,
) -> fluxdb_core::Result<Vec<Column>> {
    let probe = format!("SELECT * FROM {relation} LIMIT 0");
    let mut statement = connection.prepare(&probe).map_err(duckdb_error)?;
    let schema = statement.stream_arrow([]).map_err(duckdb_error)?.get_schema();
    Ok(schema
        .fields()
        .iter()
        .map(|field| arrow_column(field.name(), field.data_type()))
        .collect())
}

fn duckdb_read_relation(
    config: &ConnectionConfig,
    relation: &str,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    expression: Option<&fluxdb_core::FilterExpression>,
) -> fluxdb_core::Result<DataPage> {
    let connection = duckdb_open(config)?;
    let columns = duckdb_relation_columns(&connection, relation)?;
    let quote = |value: &str| fluxdb_core::DuckDbDialect.quote_identifier(value);
    let mut sql = format!("SELECT * FROM {relation}");
    let mut params = Vec::new();
    duckdb_append_filters(&mut sql, &mut params, &columns, filters, expression)?;
    sql.push_str(&data_order_by_clause(sort, &columns, quote));
    let pagination = Pagination::new(offset, limit);
    sql.push_str(&format!(
        " LIMIT {} OFFSET {}",
        pagination.limit + 1,
        pagination.offset
    ));
    // SQL 已带 OFFSET，这里从 0 开始消费，避免跳过两遍。
    let mut page = duckdb_query_page_with_params(
        &connection,
        &sql,
        &params,
        0,
        pagination.limit + 1,
        &|| false,
    )?;
    if page.rows.len() > pagination.limit as usize {
        page.rows.truncate(pagination.limit as usize);
        page.has_more = true;
    }
    page.offset = pagination.offset;
    page.limit = pagination.limit;
    Ok(page)
}

fn duckdb_load_data(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
) -> fluxdb_core::Result<DataPage> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持数据读取"));
    }
    let table = duckdb_qualified_table(path);
    duckdb_read_relation(config, &table, offset, limit, sort, filters, None)
}

fn duckdb_count_relation(
    config: &ConnectionConfig,
    relation: &str,
    expression: &fluxdb_core::FilterExpression,
) -> fluxdb_core::Result<u64> {
    let connection = duckdb_open(config)?;
    let columns = duckdb_relation_columns(&connection, relation)?;
    let mut sql = format!("SELECT COUNT(*) AS row_count FROM {relation}");
    let mut params = Vec::new();
    duckdb_append_filters(&mut sql, &mut params, &columns, &[], Some(expression))?;
    let mut statement = connection.prepare(&sql).map_err(duckdb_error)?;
    let count: i64 = statement
        .query_row(duckdb::params_from_iter(params.iter()), |row| row.get(0))
        .map_err(duckdb_error)?;
    Ok(count.max(0) as u64)
}

fn duckdb_execute_query_with_progress(
    config: &ConnectionConfig,
    request: &QueryRequest,
    on_summary: &mut dyn FnMut(QueryExecutionSummary),
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<QueryExecutionResult> {
    let statements = query_statements_for_execution(request, config.kind);
    if statements.is_empty() {
        return Err(Error::new(ErrorKind::Query, "查询不能为空"));
    }
    let target = duckdb_query_target(config, request.session_id)?;
    let mut worker = duckdb_worker(target)?;
    let timeout = duckdb_query_timeout(config);
    let result = duckdb_execute_statements(
        &mut worker,
        timeout,
        statements,
        request,
        on_summary,
        should_cancel,
    );
    if worker.is_abandoned()
        && let Some(session_id) = request.session_id
    {
        duckdb_close_query_session(config.id, session_id);
    }
    result
}

fn duckdb_execute_statements(
    worker: &mut DuckDbWorker,
    timeout: Option<std::time::Duration>,
    statements: Vec<String>,
    request: &QueryRequest,
    on_summary: &mut dyn FnMut(QueryExecutionSummary),
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<QueryExecutionResult> {
    let mut execution = QueryExecutionResult {
        summaries: Vec::new(),
        results: Vec::new(),
        rollback_snapshots: Vec::new(),
    };
    let mut stopped = false;
    for statement_text in statements {
        let kind = if statement_returns_rows(&statement_text) {
            QueryStatementKind::ResultSet
        } else {
            QueryStatementKind::Command
        };
        if stopped || should_cancel() {
            push_query_summary(
                &mut execution,
                failed_query_summary(
                    statement_text,
                    kind,
                    "已取消：未执行".to_string(),
                    0,
                ),
                on_summary,
            );
            continue;
        }
        let started = std::time::Instant::now();
        let outcome = if kind == QueryStatementKind::ResultSet {
            let pagination =
                query_execution_pagination(request.options.page_offset, request.options.page_size);
            worker
                .run_page(
                    statement_text.clone(),
                    pagination.offset,
                    pagination.limit,
                    timeout,
                    should_cancel,
                )
                .map(DuckDbWorkerResult::Page)
        } else {
            worker
                .run_execute(statement_text.clone(), timeout, should_cancel)
                .map(DuckDbWorkerResult::Affected)
        };
        match outcome {
            Ok(DuckDbWorkerResult::Page(page)) => {
                let elapsed_ms = elapsed_ms(started);
                push_query_summary(
                    &mut execution,
                    QueryExecutionSummary {
                        sql: statement_text,
                        kind: QueryStatementKind::ResultSet,
                        success: true,
                        message: format!("返回 {} 行结果表", page.rows.len()),
                        returned_rows: page.rows.len() as u64,
                        affected_rows: 0,
                        elapsed_ms,
                    },
                    on_summary,
                );
                execution.results.push(page);
            }
            Ok(DuckDbWorkerResult::Affected(affected_rows)) => {
                push_query_summary(
                    &mut execution,
                    QueryExecutionSummary {
                        sql: statement_text,
                        kind: QueryStatementKind::Command,
                        success: true,
                        message: "OK".to_string(),
                        returned_rows: 0,
                        affected_rows: affected_rows as u64,
                        elapsed_ms: elapsed_ms(started),
                    },
                    on_summary,
                );
            }
            Err(error) => {
                let cancelled = error.kind == ErrorKind::Cancelled;
                let abandoned = worker.is_abandoned();
                push_query_summary(
                    &mut execution,
                    failed_query_summary(
                        statement_text,
                        kind,
                        error.message,
                        elapsed_ms(started),
                    ),
                    on_summary,
                );
                if cancelled {
                    stopped = true;
                    continue;
                }
                if abandoned || !request.options.continue_on_error {
                    break;
                }
            }
        }
    }
    Ok(execution)
}

impl Connector for DuckDbConnector {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::DuckDb
    }

    fn test_connection(&self, config: &ConnectionConfig) -> fluxdb_core::Result<()> {
        if config.kind != DatabaseKind::DuckDb {
            return Err(duckdb_connection_error("连接类型不匹配"));
        }
        let connection = duckdb_open(config)?;
        connection
            .execute_batch("SELECT 1")
            .map_err(duckdb_error)?;
        Ok(())
    }

    fn list_objects(&self, path: Option<&ObjectPath>) -> fluxdb_core::Result<Vec<ObjectSummary>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 对象浏览需要连接配置上下文"));
        };
        if config.kind != DatabaseKind::DuckDb {
            return Err(duckdb_connection_error("连接类型不匹配"));
        }
        duckdb_list_objects(config, path)
    }

    fn load_data(
        &self,
        path: &ObjectPath,
        offset: u64,
        limit: u64,
        sort: &[SortSpec],
        filters: &[FilterSpec],
    ) -> fluxdb_core::Result<DataPage> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 数据读取需要连接配置上下文"));
        };
        duckdb_load_data(config, path, offset, limit, sort, filters)
    }

    fn load_data_expression(
        &self,
        path: &ObjectPath,
        offset: u64,
        limit: u64,
        sort: &[SortSpec],
        expression: &fluxdb_core::FilterExpression,
    ) -> fluxdb_core::Result<DataPage> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 数据读取需要连接配置上下文"));
        };
        if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
            return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持数据读取"));
        }
        let table = duckdb_qualified_table(path);
        duckdb_read_relation(config, &table, offset, limit, sort, &[], Some(expression))
    }

    fn load_local_file_data(
        &self,
        source_sql: &str,
        offset: u64,
        limit: u64,
        sort: &[SortSpec],
        filters: &[FilterSpec],
        expression: Option<&fluxdb_core::FilterExpression>,
    ) -> fluxdb_core::Result<DataPage> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 数据读取需要连接配置上下文"));
        };
        duckdb_load_local_file_data(
            config,
            source_sql,
            offset,
            limit,
            sort,
            filters,
            expression,
        )
    }

    fn count_local_file_data(
        &self,
        source_sql: &str,
        expression: &fluxdb_core::FilterExpression,
    ) -> fluxdb_core::Result<u64> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 行数统计需要连接配置上下文"));
        };
        duckdb_count_local_file_data(config, source_sql, expression)
    }

    fn apply_local_file_changes(
        &self,
        path: &Path,
        source_sql: &str,
        changes: &DataChangeSet,
        expected: &fluxdb_core::LocalFileStamp,
    ) -> fluxdb_core::Result<fluxdb_core::LocalFileStamp> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 本地文件保存需要连接配置上下文"));
        };
        duckdb_apply_local_file_changes(config, path, source_sql, changes, expected)
    }

    fn count_data_expression(
        &self,
        path: &ObjectPath,
        expression: &fluxdb_core::FilterExpression,
    ) -> fluxdb_core::Result<u64> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 行数统计需要连接配置上下文"));
        };
        if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
            return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持统计行数"));
        }
        duckdb_count_relation(config, &duckdb_qualified_table(path), expression)
    }

    fn apply_changes(&self, changes: &DataChangeSet) -> fluxdb_core::Result<AppliedChangeOutcome> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 数据提交需要连接配置上下文"));
        };
        if config.kind != DatabaseKind::DuckDb {
            return Err(duckdb_connection_error("连接类型不匹配"));
        }
        duckdb_apply_changes(config, changes)?;
        Ok(AppliedChangeOutcome::default())
    }

    fn execute(&self, request: &QueryRequest) -> fluxdb_core::Result<QueryExecutionResult> {
        self.execute_with_progress(request, &mut |_| {}, &|| false)
    }

    fn execute_with_progress(
        &self,
        request: &QueryRequest,
        on_summary: &mut dyn FnMut(QueryExecutionSummary),
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<QueryExecutionResult> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 查询执行需要连接配置上下文"));
        };
        if config.kind != DatabaseKind::DuckDb {
            return Err(duckdb_connection_error("连接类型不匹配"));
        }
        duckdb_execute_query_with_progress(config, request, on_summary, should_cancel)
    }

    fn list_completion_tables(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        filter: &str,
        limit: u64,
    ) -> fluxdb_core::Result<Vec<CompletionTable>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        duckdb_completion_tables(config, database, schema, filter, limit, false, &|| false)
    }

    fn list_completion_tables_with_cancel(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        filter: &str,
        limit: u64,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<Vec<CompletionTable>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        duckdb_completion_tables(config, database, schema, filter, limit, false, should_cancel)
    }

    fn list_completion_tables_all_schemas(
        &self,
        database: Option<&str>,
        filter: &str,
        limit: u64,
    ) -> fluxdb_core::Result<Vec<CompletionTable>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        duckdb_completion_tables(config, database, None, filter, limit, true, &|| false)
    }

    fn list_completion_tables_all_schemas_with_cancel(
        &self,
        database: Option<&str>,
        filter: &str,
        limit: u64,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<Vec<CompletionTable>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        duckdb_completion_tables(config, database, None, filter, limit, true, should_cancel)
    }

    fn list_completion_columns(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        table: &str,
    ) -> fluxdb_core::Result<Vec<CompletionColumn>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        let tables = [table.to_string()];
        duckdb_completion_columns(config, database, schema, &tables, &|| false)
    }

    fn list_completion_columns_with_cancel(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        table: &str,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<Vec<CompletionColumn>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        let tables = [table.to_string()];
        duckdb_completion_columns(config, database, schema, &tables, should_cancel)
    }

    fn list_completion_columns_for_tables(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        tables: &[String],
    ) -> fluxdb_core::Result<Vec<CompletionColumn>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        duckdb_completion_columns(config, database, schema, tables, &|| false)
    }

    fn list_completion_columns_for_tables_with_cancel(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        tables: &[String],
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<Vec<CompletionColumn>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 补全需要连接配置上下文"));
        };
        duckdb_completion_columns(config, database, schema, tables, should_cancel)
    }

    fn list_indexes(&self, path: &ObjectPath) -> fluxdb_core::Result<Vec<IndexInfo>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 索引读取需要连接配置上下文"));
        };
        let connection = duckdb_open(config)?;
        let scope = duckdb_path_scope(&connection, path)?;
        duckdb_load_indexes(&connection, &scope, &path.name, &|| false)
    }

    fn list_foreign_keys(&self, path: &ObjectPath) -> fluxdb_core::Result<Vec<ForeignKeyInfo>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 外键读取需要连接配置上下文"));
        };
        let connection = duckdb_open(config)?;
        let scope = duckdb_path_scope(&connection, path)?;
        let tables = [path.name.clone()];
        Ok(duckdb_load_foreign_keys(&connection, &scope, &tables, &|| false)?
            .into_iter()
            .map(|(_, foreign_key)| foreign_key)
            .collect())
    }

    fn list_foreign_keys_with_cancel(
        &self,
        path: &ObjectPath,
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<Vec<ForeignKeyInfo>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 外键读取需要连接配置上下文"));
        };
        let connection = duckdb_open(config)?;
        let scope = duckdb_path_scope(&connection, path)?;
        let tables = [path.name.clone()];
        Ok(
            duckdb_load_foreign_keys(&connection, &scope, &tables, should_cancel)?
                .into_iter()
                .map(|(_, foreign_key)| foreign_key)
                .collect(),
        )
    }

    fn list_foreign_keys_for_tables(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        tables: &[String],
    ) -> fluxdb_core::Result<Vec<(String, ForeignKeyInfo)>> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 外键读取需要连接配置上下文"));
        };
        if tables.is_empty() {
            return Ok(Vec::new());
        }
        let connection = duckdb_open(config)?;
        let scope = duckdb_metadata_scope(&connection, database, schema)?;
        duckdb_load_foreign_keys(&connection, &scope, tables, &|| false)
    }

    fn list_triggers(&self, _path: &ObjectPath) -> fluxdb_core::Result<Vec<TriggerInfo>> {
        // DuckDB 不支持触发器，空列表是真实结果而非未实现。
        Ok(Vec::new())
    }

    fn load_table_design_metadata(
        &self,
        path: &ObjectPath,
    ) -> fluxdb_core::Result<TableDesignMetadata> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB 设计表元数据需要连接配置上下文"));
        };
        duckdb_load_table_design_metadata(config, path)
    }

    fn table_ddl(&self, path: &ObjectPath) -> fluxdb_core::Result<String> {
        let Some(config) = self.config.as_ref() else {
            return Err(duckdb_connection_error("DuckDB DDL 读取需要连接配置上下文"));
        };
        let connection = duckdb_open(config)?;
        let scope = duckdb_path_scope(&connection, path)?;
        duckdb_load_ddl(&connection, &scope, &path.name, &|| false)
    }
}

/// `read_xlsx` 表函数：内置构建不含 DuckDB Excel 扩展，用 calamine 在 Rust 侧读取。
/// 首行默认作为列名；整列均为数字时返回 DOUBLE，其余（含日期）按工作表文本返回。
pub struct ReadXlsx;

pub struct XlsxSheet {
    numeric: Vec<bool>,
    rows: Vec<Vec<SpreadsheetData>>,
}

pub struct XlsxCursor {
    next: AtomicUsize,
}

impl VTab for ReadXlsx {
    type InitData = XlsxCursor;
    type BindData = XlsxSheet;

    fn bind(bind: &BindInfo) -> Result<Self::BindData, Box<dyn StdError>> {
        let path = bind.get_parameter(0).to_string();
        let header = bind
            .get_named_parameter("header")
            .is_none_or(|header| header.to_string() == "true");
        let mut workbook = open_workbook_auto(&path)?;
        let sheet = match bind.get_named_parameter("sheet") {
            Some(sheet) => sheet.to_string(),
            None => workbook
                .sheet_names()
                .first()
                .cloned()
                .ok_or_else(|| format!("{path} has no sheets"))?,
        };
        let range = workbook.worksheet_range(&sheet)?;
        let mut rows: Vec<Vec<SpreadsheetData>> = range.rows().map(<[SpreadsheetData]>::to_vec).collect();
        let width = rows.iter().map(Vec::len).max().unwrap_or(0);
        let names: Vec<String> = match header && !rows.is_empty() {
            true => rows.remove(0).iter().map(|cell| cell.to_string()).collect(),
            false => Vec::new(),
        };
        let numeric: Vec<bool> = (0..width)
            .map(|col| {
                let mut filled = rows
                    .iter()
                    .filter_map(|row| row.get(col))
                    .filter(|cell| !matches!(cell, SpreadsheetData::Empty))
                    .peekable();
                filled.peek().is_some()
                    && filled.all(|cell| {
                        matches!(cell, SpreadsheetData::Int(_) | SpreadsheetData::Float(_))
                    })
            })
            .collect();
        let mut taken = Vec::with_capacity(width);
        for (col, &numeric) in numeric.iter().enumerate() {
            let name = names
                .get(col)
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| format!("column{}", col + 1));
            let mut unique = name.clone();
            let mut suffix = 2;
            while taken.contains(&unique.to_lowercase()) {
                unique = format!("{name}_{suffix}");
                suffix += 1;
            }
            let kind = match numeric {
                true => LogicalTypeId::Double,
                false => LogicalTypeId::Varchar,
            };
            bind.add_result_column(&unique, LogicalTypeHandle::from(kind));
            taken.push(unique.to_lowercase());
        }
        Ok(XlsxSheet { numeric, rows })
    }

    fn init(_: &InitInfo) -> Result<Self::InitData, Box<dyn StdError>> {
        Ok(XlsxCursor {
            next: AtomicUsize::new(0),
        })
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn StdError>> {
        let sheet = func.get_bind_data();
        let cursor = func.get_init_data();
        let columns = sheet.numeric.len();
        if columns == 0 {
            output.set_len(0);
            return Ok(());
        }
        let capacity = output.flat_vector(0).capacity();
        let start = cursor.next.fetch_add(capacity, std::sync::atomic::Ordering::Relaxed);
        let rows = sheet.rows.get(start..).unwrap_or_default();
        let rows = &rows[..rows.len().min(capacity)];

        for (col, &numeric) in sheet.numeric.iter().enumerate() {
            let mut vector = output.flat_vector(col);
            for (at, row) in rows.iter().enumerate() {
                match (row.get(col), numeric) {
                    (None | Some(SpreadsheetData::Empty), _) => vector.set_null(at),
                    (Some(SpreadsheetData::Int(value)), true) => unsafe {
                        vector.as_mut_slice::<f64>()[at] = *value as f64;
                    },
                    (Some(SpreadsheetData::Float(value)), true) => unsafe {
                        vector.as_mut_slice::<f64>()[at] = *value;
                    },
                    (Some(cell), _) => vector.insert(at, CString::new(xlsx_text(cell))?),
                }
            }
        }
        output.set_len(rows.len());
        Ok(())
    }

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![LogicalTypeHandle::from(LogicalTypeId::Varchar)])
    }

    fn named_parameters() -> Option<Vec<(String, LogicalTypeHandle)>> {
        Some(vec![
            (
                "sheet".to_string(),
                LogicalTypeHandle::from(LogicalTypeId::Varchar),
            ),
            (
                "header".to_string(),
                LogicalTypeHandle::from(LogicalTypeId::Boolean),
            ),
        ])
    }
}

fn xlsx_text(cell: &SpreadsheetData) -> String {
    match cell {
        SpreadsheetData::DateTime(value) => match value.as_datetime() {
            Some(moment) if moment.time().to_string() == "00:00:00" => moment.date().to_string(),
            Some(moment) => moment.to_string(),
            None => value.to_string(),
        },
        other => other.to_string().replace('\0', ""),
    }
}

#[cfg(test)]
mod duckdb_connector_tests {
    use super::*;
    use std::path::PathBuf;

    fn memory_config() -> ConnectionConfig {
        ConnectionConfig {
            id: ConnectionId(1),
            name: "duckdb test".into(),
            kind: DatabaseKind::DuckDb,
            endpoint: Endpoint::DuckDbFile {
                path: PathBuf::from(":memory:"),
            },
            options: BTreeMap::new(),
            redis_profile: None,
            mysql_profile: None,
            postgres_profile: None,
            dameng_profile: None,
            mongo_profile: None,
            sqlserver_profile: None,
            oracle_profile: None,
        }
    }

    #[test]
    fn reads_local_csv_with_pagination() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-csv-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("people.csv");
        std::fs::write(&path, "name,age\nalice,30\nbob,41\n").unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let connection = duckdb_open(&memory_config()).unwrap();
        let sql = format!("SELECT * FROM read_csv_auto('{sql_path}') ORDER BY age");
        let first =
            duckdb_query_page_with_params(&connection, &sql, &[], 0, 1, &|| false).unwrap();
        assert_eq!(
            first.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["name", "age"]
        );
        assert_eq!(first.rows.len(), 1);
        assert!(first.has_more);
        assert_eq!(first.rows[0].values[0].display_label(), "alice");
        let second =
            duckdb_query_page_with_params(&connection, &sql, &[], 1, 1, &|| false).unwrap();
        assert_eq!(second.rows.len(), 1);
        assert!(!second.has_more);
        assert_eq!(second.rows[0].values[0].display_label(), "bob");
        assert_eq!(second.offset, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_local_xlsx_through_vtab() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-xlsx-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.xlsx");
        let mut workbook = rust_xlsxwriter::Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write_string(0, 0, "name").unwrap();
        sheet.write_string(0, 1, "amount").unwrap();
        sheet.write_string(1, 0, "alice").unwrap();
        sheet.write_number(1, 1, 12.5).unwrap();
        sheet.write_string(2, 0, "bob").unwrap();
        sheet.write_number(2, 1, 7.0).unwrap();
        workbook.save(&path).unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let connection = duckdb_open(&memory_config()).unwrap();
        let sql = format!("SELECT * FROM read_xlsx('{sql_path}') ORDER BY amount");
        let page =
            duckdb_query_page_with_params(&connection, &sql, &[], 0, 0, &|| false).unwrap();
        assert_eq!(
            page.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["name", "amount"]
        );
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0].values[0].display_label(), "bob");
        assert_eq!(page.rows[0].values[1].display_label(), "7");
        assert_eq!(page.rows[1].values[0].display_label(), "alice");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_local_file_relation_with_sort_filter_and_count() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-relation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("people.csv");
        std::fs::write(&path, "name,age\nalice,30\nbob,41\ncarol,28\no'hara,22\n").unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let source = format!("SELECT * FROM read_csv('{sql_path}');");
        let connector = DuckDbConnector::with_config(memory_config());
        let sort = [SortSpec {
            field: "age".into(),
            direction: SortDirection::Desc,
        }];
        let page = connector
            .load_local_file_data(&source, 0, 2, &sort, &[], None)
            .unwrap();
        assert_eq!(
            page.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["name", "age"]
        );
        assert_eq!(page.rows.len(), 2);
        assert!(page.has_more);
        assert_eq!(page.rows[0].values[0].display_label(), "bob");
        assert_eq!(page.rows[1].values[0].display_label(), "alice");

        let age_filter = fluxdb_core::FilterExpression::Condition(fluxdb_core::FilterCondition {
            field: "age".into(),
            op: fluxdb_core::FilterOperator::Gt,
            values: vec![fluxdb_core::FilterValue::Integer(30)],
        });
        let filtered = connector
            .load_local_file_data(&source, 0, 10, &sort, &[], Some(&age_filter))
            .unwrap();
        assert_eq!(filtered.rows.len(), 1);
        assert_eq!(filtered.rows[0].values[0].display_label(), "bob");
        assert_eq!(
            connector
                .count_local_file_data(&source, &age_filter)
                .unwrap(),
            1
        );

        let quoted_filter =
            fluxdb_core::FilterExpression::Condition(fluxdb_core::FilterCondition {
                field: "name".into(),
                op: fluxdb_core::FilterOperator::Eq,
                values: vec![fluxdb_core::FilterValue::Text("o'hara".into())],
            });
        let quoted = connector
            .load_local_file_data(&source, 0, 10, &[], &[], Some(&quoted_filter))
            .unwrap();
        assert_eq!(quoted.rows.len(), 1);
        assert_eq!(quoted.rows[0].values[0].display_label(), "o'hara");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_local_file_changes_rewrites_csv_and_preserves_untouched_rows() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-apply-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("people.csv");
        std::fs::write(
            &path,
            "name,note\r\nalice,\"hello, world\"\r\nbob,keep\r\ncarol,bye\r\n",
        )
        .unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let source = format!("SELECT * FROM read_csv('{sql_path}');");
        let connector = DuckDbConnector::with_config(memory_config());
        let page = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        let alice = local_row_identity(&page.columns, &page.rows[0]);
        let bob = local_row_identity(&page.columns, &page.rows[1]);
        let expected = local_file_stamp(&path).unwrap();
        let changes = DataChangeSet {
            object: ObjectPath {
                connection_id: ConnectionId(1),
                database: Some("main".into()),
                schema: None,
                name: path.to_string_lossy().into_owned(),
                kind: ObjectKind::Table,
            },
            inserts: vec![Row {
                values: vec![
                    CellValue::Text("dave".into()),
                    CellValue::Text("inserted".into()),
                ],
            }],
            updates: vec![RowUpdate {
                identity: alice,
                cells: vec![fluxdb_core::CellUpdate::new(
                    "note",
                    CellValue::Text("new, value".into()),
                )],
            }],
            deletes: vec![bob],
            insert_intents: None,
        };
        let new_stamp = connector
            .apply_local_file_changes(&path, &source, &changes, &expected)
            .unwrap();
        assert_ne!(new_stamp, expected);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            saved,
            "name,note\r\nalice,\"new, value\"\r\ncarol,bye\r\ndave,inserted\r\n"
        );
        let reloaded = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        assert_eq!(reloaded.rows.len(), 3);
        assert_eq!(reloaded.rows[0].values[0].display_label(), "alice");
        assert_eq!(reloaded.rows[0].values[1].display_label(), "new, value");
        assert_eq!(reloaded.rows[1].values[0].display_label(), "carol");
        assert_eq!(reloaded.rows[2].values[0].display_label(), "dave");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_local_file_changes_rejects_external_modification() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-conflict-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("people.csv");
        std::fs::write(&path, "name,age\nalice,30\nbob,41\n").unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let source = format!("SELECT * FROM read_csv('{sql_path}');");
        let connector = DuckDbConnector::with_config(memory_config());
        let page = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        let expected = local_file_stamp(&path).unwrap();
        let alice = local_row_identity(&page.columns, &page.rows[0]);
        let changes = DataChangeSet {
            object: ObjectPath {
                connection_id: ConnectionId(1),
                database: Some("main".into()),
                schema: None,
                name: path.to_string_lossy().into_owned(),
                kind: ObjectKind::Table,
            },
            inserts: Vec::new(),
            updates: vec![RowUpdate {
                identity: alice,
                cells: vec![fluxdb_core::CellUpdate::new("age", CellValue::I64(31))],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        };
        std::fs::write(&path, "name,age\nalice,30\nbob,41\ncarol,28\n").unwrap();
        let error = connector
            .apply_local_file_changes(&path, &source, &changes, &expected)
            .unwrap_err();
        assert!(error.message.contains("其他程序修改"), "{}", error.message);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "name,age\nalice,30\nbob,41\ncarol,28\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_local_file_changes_preserves_tsv_delimiter() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-tsv-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("people.tsv");
        std::fs::write(&path, "name\tage\nalice\t30\nbob\t41\n").unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let source = format!("SELECT * FROM read_csv('{sql_path}');");
        let connector = DuckDbConnector::with_config(memory_config());
        let page = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        assert_eq!(page.rows.len(), 2);
        let alice = local_row_identity(&page.columns, &page.rows[0]);
        let expected = local_file_stamp(&path).unwrap();
        let changes = DataChangeSet {
            object: ObjectPath {
                connection_id: ConnectionId(1),
                database: Some("main".into()),
                schema: None,
                name: path.to_string_lossy().into_owned(),
                kind: ObjectKind::Table,
            },
            inserts: Vec::new(),
            updates: vec![RowUpdate {
                identity: alice,
                cells: vec![fluxdb_core::CellUpdate::new("age", CellValue::I64(31))],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        };
        connector
            .apply_local_file_changes(&path, &source, &changes, &expected)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "name\tage\nalice\t31\nbob\t41\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_local_file_changes_rewrites_jsonl_and_preserves_untouched_rows() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-jsonl-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("people.jsonl");
        std::fs::write(
            &path,
            "{\"name\": \"alice\", \"age\": 30}\n{\"name\": \"bob\", \"age\": 41}\n{\"name\": \"carol\", \"age\": 28}\n",
        )
        .unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let source = format!("SELECT * FROM read_json('{sql_path}');");
        let connector = DuckDbConnector::with_config(memory_config());
        let page = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        assert_eq!(page.rows.len(), 3);
        let alice = local_row_identity(&page.columns, &page.rows[0]);
        let bob = local_row_identity(&page.columns, &page.rows[1]);
        let expected = local_file_stamp(&path).unwrap();
        let changes = DataChangeSet {
            object: ObjectPath {
                connection_id: ConnectionId(1),
                database: Some("main".into()),
                schema: None,
                name: path.to_string_lossy().into_owned(),
                kind: ObjectKind::Table,
            },
            inserts: vec![Row {
                values: vec![CellValue::Text("dave".into()), CellValue::I64(22)],
            }],
            updates: vec![RowUpdate {
                identity: alice,
                cells: vec![fluxdb_core::CellUpdate::new("age", CellValue::I64(31))],
            }],
            deletes: vec![bob],
            insert_intents: None,
        };
        connector
            .apply_local_file_changes(&path, &source, &changes, &expected)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"name\":\"alice\",\"age\":31}\n{\"name\": \"carol\", \"age\": 28}\n{\"name\":\"dave\",\"age\":22}\n"
        );
        let reloaded = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        assert_eq!(reloaded.rows.len(), 3);
        assert_eq!(reloaded.rows[0].values[0].display_label(), "alice");
        assert_eq!(reloaded.rows[0].values[1].display_label(), "31");
        assert_eq!(reloaded.rows[1].values[0].display_label(), "carol");
        assert_eq!(reloaded.rows[2].values[0].display_label(), "dave");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_local_file_changes_rewrites_json_array_and_preserves_nested_values() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-json-array-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("people.json");
        std::fs::write(
            &path,
            "[\n  {\"name\": \"alice\", \"age\": 30, \"meta\": {\"role\": \"admin\"}},\n  {\"name\": \"bob\", \"age\": 41}\n]\n",
        )
        .unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let source = format!("SELECT * FROM read_json('{sql_path}');");
        let connector = DuckDbConnector::with_config(memory_config());
        let page = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        assert_eq!(
            page.columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["name", "age", "meta"]
        );
        let alice = local_row_identity(&page.columns, &page.rows[0]);
        let bob = local_row_identity(&page.columns, &page.rows[1]);
        let expected = local_file_stamp(&path).unwrap();
        let changes = DataChangeSet {
            object: ObjectPath {
                connection_id: ConnectionId(1),
                database: Some("main".into()),
                schema: None,
                name: path.to_string_lossy().into_owned(),
                kind: ObjectKind::Table,
            },
            inserts: vec![Row {
                values: vec![
                    CellValue::Text("carol".into()),
                    CellValue::I64(28),
                    CellValue::Null,
                ],
            }],
            updates: vec![RowUpdate {
                identity: alice,
                cells: vec![fluxdb_core::CellUpdate::new("age", CellValue::I64(31))],
            }],
            deletes: vec![bob],
            insert_intents: None,
        };
        connector
            .apply_local_file_changes(&path, &source, &changes, &expected)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[\n  {\"name\":\"alice\",\"age\":31,\"meta\":{\"role\":\"admin\"}},\n  {\"name\":\"carol\",\"age\":28,\"meta\":null}\n]\n"
        );
        let reloaded = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        assert_eq!(reloaded.rows.len(), 2);
        assert_eq!(reloaded.rows[0].values[0].display_label(), "alice");
        assert_eq!(reloaded.rows[0].values[1].display_label(), "31");
        assert_eq!(reloaded.rows[1].values[0].display_label(), "carol");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_local_file_changes_updates_single_json_object() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-json-object-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("person.json");
        std::fs::write(&path, "{\"name\": \"alice\", \"age\": 30}\n").unwrap();
        let sql_path = path.to_string_lossy().replace('\'', "''");
        let source = format!("SELECT * FROM read_json('{sql_path}');");
        let connector = DuckDbConnector::with_config(memory_config());
        let page = connector
            .load_local_file_data(&source, 0, 10, &[], &[], None)
            .unwrap();
        assert_eq!(page.rows.len(), 1);
        let alice = local_row_identity(&page.columns, &page.rows[0]);
        let expected = local_file_stamp(&path).unwrap();
        let changes = DataChangeSet {
            object: ObjectPath {
                connection_id: ConnectionId(1),
                database: Some("main".into()),
                schema: None,
                name: path.to_string_lossy().into_owned(),
                kind: ObjectKind::Table,
            },
            inserts: Vec::new(),
            updates: vec![RowUpdate {
                identity: alice,
                cells: vec![fluxdb_core::CellUpdate::new("age", CellValue::I64(31))],
            }],
            deletes: Vec::new(),
            insert_intents: None,
        };
        connector
            .apply_local_file_changes(&path, &source, &changes, &expected)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"name\":\"alice\",\"age\":31}\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn executes_query_with_limit_appended_by_core() {
        let config = memory_config();
        let connector = DuckDbConnector::with_config(config.clone());
        let event = connector
            .execute(&QueryRequest {
                connection_id: config.id,
                database: Some("main".into()),
                schema: None,
                text: "SELECT 42 AS answer;".into(),
                mode: QueryMode::All,
                options: QueryExecutionOptions::default(),
                session_id: None,
            })
            .unwrap();
        assert_eq!(event.results.len(), 1);
        assert_eq!(event.results[0].rows.len(), 1);
        assert_eq!(event.results[0].rows[0].values[0].display_label(), "42");
    }

    #[test]
    fn lists_tables_from_persistent_file() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-file-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("local.duckdb");
        let mut config = memory_config();
        config.endpoint = Endpoint::DuckDbFile { path };
        let connection = duckdb_open(&config).unwrap();
        connection
            .execute_batch("CREATE TABLE items (id INTEGER, name VARCHAR)")
            .unwrap();
        drop(connection);
        let objects = duckdb_list_objects(&config, Some(&ObjectPath {
            connection_id: config.id,
            database: Some("main".into()),
            schema: None,
            name: "main".into(),
            kind: ObjectKind::Schema,
        }))
        .unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].path.name, "items");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn query_request(
        config: &ConnectionConfig,
        text: &str,
        session_id: Option<QuerySessionId>,
    ) -> QueryRequest {
        QueryRequest {
            connection_id: config.id,
            database: Some("main".into()),
            schema: None,
            text: text.into(),
            mode: QueryMode::All,
            options: QueryExecutionOptions::default(),
            session_id,
        }
    }

    fn scalar_label(result: &QueryExecutionResult) -> String {
        assert_eq!(result.results.len(), 1, "expected one result set");
        assert_eq!(result.results[0].rows.len(), 1, "expected one row");
        result.results[0].rows[0].values[0].display_label()
    }

    #[test]
    fn query_sessions_keep_transactions_temp_tables_and_set_state() {
        let mut config = memory_config();
        config.id = ConnectionId(910_001);
        let connector = DuckDbConnector::with_config(config.clone());
        connector
            .execute(&query_request(&config, "CREATE TABLE tx_items (id INTEGER);", None))
            .unwrap();

        let session = QuerySessionId(7);
        let other_session = QuerySessionId(8);
        connector
            .execute(&query_request(
                &config,
                "BEGIN; INSERT INTO tx_items VALUES (5); CREATE TEMP TABLE only_here AS SELECT 9 AS value; SET default_null_order = 'NULLS_FIRST';",
                Some(session),
            ))
            .unwrap();
        let same = connector
            .execute(&query_request(
                &config,
                "SELECT id FROM tx_items;",
                Some(session),
            ))
            .unwrap();
        assert_eq!(scalar_label(&same), "5");
        let temp = connector
            .execute(&query_request(
                &config,
                "SELECT value FROM only_here;",
                Some(session),
            ))
            .unwrap();
        assert_eq!(scalar_label(&temp), "9");
        let setting = connector
            .execute(&query_request(
                &config,
                "SELECT current_setting('default_null_order');",
                Some(session),
            ))
            .unwrap();
        assert_eq!(scalar_label(&setting), "NULLS_FIRST");

        let isolated_count = connector
            .execute(&query_request(
                &config,
                "SELECT COUNT(*) FROM tx_items;",
                Some(other_session),
            ))
            .unwrap();
        assert_eq!(scalar_label(&isolated_count), "0");
        let isolated_temp = connector
            .execute(&query_request(
                &config,
                "SELECT COUNT(*) FROM duckdb_tables() WHERE table_name = 'only_here';",
                Some(other_session),
            ))
            .unwrap();
        assert_eq!(scalar_label(&isolated_temp), "0");

        connector
            .execute(&query_request(&config, "ROLLBACK;", Some(session)))
            .unwrap();
        assert_eq!(
            duckdb_close_query_session(config.id, session),
            1
        );
        let after_close = connector
            .execute(&query_request(
                &config,
                "SELECT COUNT(*) FROM duckdb_tables() WHERE table_name = 'only_here';",
                Some(session),
            ))
            .unwrap();
        assert_eq!(scalar_label(&after_close), "0");
        assert_eq!(duckdb_close_connection_sessions(config.id), 2);
    }

    #[test]
    fn memory_connection_persists_between_sessionless_requests() {
        let mut config = memory_config();
        config.id = ConnectionId(910_002);
        let connector = DuckDbConnector::with_config(config.clone());
        connector
            .execute(&query_request(
                &config,
                "CREATE TABLE keep_me AS SELECT 11 AS value;",
                None,
            ))
            .unwrap();
        let result = connector
            .execute(&query_request(&config, "SELECT value FROM keep_me;", None))
            .unwrap();
        assert_eq!(scalar_label(&result), "11");
        duckdb_close_connection_sessions(config.id);
    }

    #[test]
    fn file_connections_share_instance_across_query_sessions() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-shared-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shared.duckdb");
        let mut first = memory_config();
        first.id = ConnectionId(910_003);
        first.endpoint = Endpoint::DuckDbFile { path: path.clone() };
        let mut second = memory_config();
        second.id = ConnectionId(910_004);
        second.endpoint = Endpoint::DuckDbFile { path };

        let first_connector = DuckDbConnector::with_config(first.clone());
        let second_connector = DuckDbConnector::with_config(second.clone());
        first_connector
            .execute(&query_request(
                &first,
                "CREATE TABLE shared_items (id INTEGER); INSERT INTO shared_items VALUES (21);",
                Some(QuerySessionId(1)),
            ))
            .unwrap();
        let second_result = second_connector
            .execute(&query_request(
                &second,
                "SELECT id FROM shared_items;",
                Some(QuerySessionId(2)),
            ))
            .unwrap();
        assert_eq!(scalar_label(&second_result), "21");
        let objects = duckdb_list_objects(
            &second,
            Some(&ObjectPath {
                connection_id: second.id,
                database: Some("main".into()),
                schema: None,
                name: "main".into(),
                kind: ObjectKind::Schema,
            }),
        )
        .unwrap();
        assert!(objects.iter().any(|object| object.path.name == "shared_items"));

        duckdb_close_connection_sessions(first.id);
        duckdb_close_connection_sessions(second.id);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn applies_table_changes_in_one_transaction() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-edit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("edit.duckdb");
        let mut config = memory_config();
        config.id = ConnectionId(910_005);
        config.endpoint = Endpoint::DuckDbFile { path };
        let connection = duckdb_open(&config).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE items (id INTEGER PRIMARY KEY, name VARCHAR);                  INSERT INTO items VALUES (1, 'alice'), (3, 'carol');",
            )
            .unwrap();
        drop(connection);
        let object = ObjectPath {
            connection_id: config.id,
            database: Some("main".into()),
            schema: None,
            name: "items".into(),
            kind: ObjectKind::Table,
        };
        let identity = |id: i64| RowIdentity {
            values: std::collections::BTreeMap::from([(
                "id".to_string(),
                CellValue::I64(id),
            )]),
        };
        let changes = DataChangeSet {
            object: object.clone(),
            inserts: vec![Row {
                values: vec![CellValue::I64(2), CellValue::Text("bob".into())],
            }],
            updates: vec![RowUpdate {
                identity: identity(1),
                cells: vec![fluxdb_core::CellUpdate::new(
                    "name",
                    CellValue::Text("alice2".into()),
                )],
            }],
            deletes: vec![identity(3)],
            insert_intents: None,
        };
        let connector = DuckDbConnector::with_config(config.clone());
        connector.apply_changes(&changes).unwrap();
        let page = connector.load_data(&object, 0, 10, &[], &[]).unwrap();
        let rows: Vec<Vec<String>> = page
            .rows
            .iter()
            .map(|row| row.values.iter().map(CellValue::display_label).collect())
            .collect();
        assert_eq!(
            rows,
            vec![
                vec!["1".to_string(), "alice2".to_string()],
                vec!["2".to_string(), "bob".to_string()],
            ]
        );

        duckdb_close_connection_sessions(config.id);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lists_schemas_and_attached_databases() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-schema-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.duckdb");
        let other_path = dir.join("other.duckdb");
        let mut config = memory_config();
        config.id = ConnectionId(910_006);
        config.endpoint = Endpoint::DuckDbFile { path };
        let other_sql = other_path.to_string_lossy().replace('\'', "''");
        let connection = duckdb_open(&config).unwrap();
        connection
            .execute_batch(&format!(
                "CREATE SCHEMA app;
                 CREATE TABLE app.items (id INTEGER);
                 CREATE TABLE app.events (id INTEGER);
                 CREATE TABLE main_items (id INTEGER);
                 ATTACH '{other_sql}' AS analytics;
                 CREATE TABLE analytics.warehouse_items (id INTEGER);"
            ))
            .unwrap();

        let databases = duckdb_list_objects(&config, None).unwrap();
        assert!(databases.iter().any(|object| object.path.name == "main"));
        assert!(databases.iter().any(|object| object.path.name == "analytics"));

        let schemas = duckdb_list_objects(
            &config,
            Some(&ObjectPath {
                connection_id: config.id,
                database: Some("main".into()),
                schema: None,
                name: "main".into(),
                kind: ObjectKind::Database,
            }),
        )
        .unwrap();
        assert!(schemas.iter().any(|object| object.path.name == "app"));
        assert!(schemas.iter().any(|object| object.path.name == "main"));

        let relations = duckdb_list_objects(
            &config,
            Some(&ObjectPath {
                connection_id: config.id,
                database: Some("main".into()),
                schema: None,
                name: "app".into(),
                kind: ObjectKind::Schema,
            }),
        )
        .unwrap();
        assert!(relations.iter().any(|object| object.path.name == "items"));
        assert!(relations.iter().any(|object| object.path.name == "events"));
        assert_eq!(relations[0].path.schema.as_deref(), Some("app"));

        let attached_relations = duckdb_list_objects(
            &config,
            Some(&ObjectPath {
                connection_id: config.id,
                database: Some("analytics".into()),
                schema: None,
                name: "main".into(),
                kind: ObjectKind::Schema,
            }),
        )
        .unwrap();
        assert!(attached_relations
            .iter()
            .any(|object| object.path.name == "warehouse_items"));
        assert_eq!(
            attached_relations[0].path.database.as_deref(),
            Some("analytics")
        );

        drop(connection);
        duckdb_close_connection_sessions(config.id);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn exposes_completion_constraints_and_table_metadata() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-duckdb-meta-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("meta.duckdb");
        let mut config = memory_config();
        config.id = ConnectionId(910_007);
        config.endpoint = Endpoint::DuckDbFile { path };
        let connection = duckdb_open(&config).unwrap();
        connection
            .execute_batch(
                "CREATE SCHEMA app;
                 CREATE TABLE app.customers (id INTEGER PRIMARY KEY, name VARCHAR NOT NULL);
                 CREATE TABLE app.orders (
                     id INTEGER PRIMARY KEY,
                     customer_id INTEGER NOT NULL REFERENCES app.customers(id),
                     note VARCHAR DEFAULT 'n/a',
                     amount DOUBLE CHECK (amount >= 0),
                     doubled DOUBLE GENERATED ALWAYS AS (amount * 2)
                 );
                 CREATE INDEX idx_orders_customer ON app.orders(customer_id);
                 CREATE TABLE app.customer_pairs (a INTEGER, b INTEGER, PRIMARY KEY (a, b));
                 CREATE TABLE app.line_items (
                     id INTEGER PRIMARY KEY,
                     a INTEGER,
                     b INTEGER,
                     FOREIGN KEY (a, b) REFERENCES app.customer_pairs(a, b)
                 );
                 CREATE TABLE main_items (id INTEGER);",
            )
            .unwrap();
        drop(connection);

        let connector = DuckDbConnector::with_config(config.clone());
        let tables = connector
            .list_completion_tables(Some("main"), Some("app"), "orders", 10)
            .unwrap();
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0].name, "orders");
        assert_eq!(tables[0].schema.as_deref(), Some("app"));
        assert_eq!(tables[0].database.as_deref(), Some("main"));
        assert_eq!(tables[0].kind, ObjectKind::Table);

        let all_tables = connector
            .list_completion_tables_all_schemas(Some("main"), "", 50)
            .unwrap();
        assert!(all_tables
            .iter()
            .any(|table| table.name == "orders" && table.schema.as_deref() == Some("app")));
        assert!(all_tables
            .iter()
            .any(|table| table.name == "main_items" && table.schema.as_deref() == Some("main")));

        let columns = connector
            .list_completion_columns(Some("main"), Some("app"), "orders")
            .unwrap();
        let names: Vec<&str> = columns.iter().map(|column| column.name.as_str()).collect();
        assert_eq!(names, vec!["id", "customer_id", "note", "amount", "doubled"]);
        let id_column = columns.iter().find(|column| column.name == "id").unwrap();
        assert!(id_column.primary_key);
        assert!(!id_column.nullable);

        let batch_columns = connector
            .list_completion_columns_for_tables(
                Some("main"),
                Some("app"),
                &["customers".to_string(), "orders".to_string()],
            )
            .unwrap();
        assert!(batch_columns.iter().any(|column| column.table == "customers"));
        assert!(batch_columns
            .iter()
            .any(|column| column.table == "orders" && column.name == "doubled"));

        let orders_path = ObjectPath {
            connection_id: config.id,
            database: Some("main".into()),
            schema: Some("app".into()),
            name: "orders".into(),
            kind: ObjectKind::Table,
        };
        let indexes = connector.list_indexes(&orders_path).unwrap();
        let explicit = indexes
            .iter()
            .find(|index| index.name == "idx_orders_customer")
            .expect("explicit index");
        assert_eq!(explicit.columns, vec!["customer_id"]);
        assert!(!explicit.is_unique);
        assert!(indexes
            .iter()
            .any(|index| index.is_primary && index.columns == vec!["id"]));

        let foreign_keys = connector.list_foreign_keys(&orders_path).unwrap();
        assert_eq!(foreign_keys.len(), 1);
        assert_eq!(foreign_keys[0].ref_table, "customers");
        assert_eq!(foreign_keys[0].ref_schema.as_deref(), Some("app"));
        assert_eq!(foreign_keys[0].columns, vec!["customer_id"]);
        assert_eq!(foreign_keys[0].ref_columns, vec!["id"]);

        let batch_keys = connector
            .list_foreign_keys_for_tables(
                Some("main"),
                Some("app"),
                &["orders".to_string(), "line_items".to_string()],
            )
            .unwrap();
        assert_eq!(batch_keys.len(), 2);
        let line_key = batch_keys
            .iter()
            .find(|(table, _)| table == "line_items")
            .map(|(_, foreign_key)| foreign_key)
            .unwrap();
        assert_eq!(line_key.columns, vec!["a", "b"]);
        assert_eq!(line_key.ref_columns, vec!["a", "b"]);
        assert_eq!(line_key.ref_table, "customer_pairs");

        let ddl = connector.table_ddl(&orders_path).unwrap();
        assert!(ddl.contains("CREATE TABLE"), "{ddl}");
        assert!(ddl.contains("idx_orders_customer"), "{ddl}");

        let metadata = connector
            .load_table_design_metadata(&orders_path)
            .unwrap();
        assert!(metadata.checks_loaded);
        assert_eq!(metadata.columns.len(), 5);
        assert_eq!(
            metadata.column_defaults.get("note").map(String::as_str),
            Some("'n/a'")
        );
        assert!(metadata.generated_columns.contains_key("doubled"));
        assert_eq!(metadata.checks.len(), 1);
        assert_eq!(metadata.foreign_keys.len(), 1);
        assert!(metadata.triggers.is_empty());

        duckdb_close_connection_sessions(config.id);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn applies_startup_sql_and_restores_catalog_on_new_session() {
        let mut config = memory_config();
        config.id = ConnectionId(910_008);
        config.options.insert(
            fluxdb_core::DUCKDB_INIT_SQL_OPTION.into(),
            "LOAD json; CREATE TABLE startup_items (id INTEGER); \
             ATTACH ':memory:' AS startup_extra; USE startup_extra;"
                .into(),
        );
        let connector = DuckDbConnector::with_config(config.clone());
        connector
            .execute(&query_request(
                &config,
                "CREATE TABLE in_extra AS SELECT 7 AS value;",
                Some(QuerySessionId(1)),
            ))
            .unwrap();
        let result = connector
            .execute(&query_request(
                &config,
                "SELECT current_database(), current_schema(), (SELECT value FROM in_extra);",
                Some(QuerySessionId(2)),
            ))
            .unwrap();
        let values: Vec<String> = result.results[0].rows[0]
            .values
            .iter()
            .map(CellValue::display_label)
            .collect();
        assert_eq!(values, vec!["startup_extra", "main", "7"]);

        // 当前 catalog 作为逻辑主库 `main` 暴露；启动 SQL 选中它后不再重复列出。
        let databases = duckdb_list_objects(&config, None).unwrap();
        assert!(databases.iter().any(|object| object.path.name == "main"));

        let lake_sql = duckdb_ducklake_attach_sql("meta.ducklake", "s3://bucket/lake/");
        assert!(lake_sql.contains("INSTALL ducklake; LOAD ducklake;"), "{lake_sql}");
        assert!(lake_sql.contains("ATTACH IF NOT EXISTS 'ducklake:meta.ducklake' AS \"lake\""), "{lake_sql}");
        assert!(lake_sql.contains("DATA_PATH 's3://bucket/lake/'"), "{lake_sql}");

        duckdb_close_connection_sessions(config.id);
    }

    #[test]
    fn interrupts_running_query_and_keeps_session_usable() {
        let mut config = memory_config();
        config.id = ConnectionId(910_009);
        let connector = DuckDbConnector::with_config(config.clone());
        let started = Instant::now();
        let should_cancel = || started.elapsed() >= Duration::from_millis(100);
        let result = connector
            .execute_with_progress(
                &query_request(
                    &config,
                    "SELECT sum(sin(i::DOUBLE)) FROM range(100000000000) t(i);",
                    Some(QuerySessionId(3)),
                ),
                &mut |_| {},
                &should_cancel,
            )
            .unwrap();
        assert_eq!(result.summaries.len(), 1);
        assert!(!result.summaries[0].success);
        assert!(
            result.summaries[0].message.contains("已取消"),
            "{}",
            result.summaries[0].message
        );
        let follow_up = connector
            .execute(&query_request(&config, "SELECT 42;", Some(QuerySessionId(3))))
            .unwrap();
        assert_eq!(scalar_label(&follow_up), "42");
        duckdb_close_connection_sessions(config.id);
    }

    #[test]
    fn query_timeout_interrupts_running_statement() {
        let mut config = memory_config();
        config.id = ConnectionId(910_010);
        config.options.insert(
            fluxdb_core::DUCKDB_QUERY_TIMEOUT_SECS_OPTION.into(),
            "1".into(),
        );
        let connector = DuckDbConnector::with_config(config.clone());
        let result = connector
            .execute(&query_request(
                &config,
                "SELECT sum(sin(i::DOUBLE)) FROM range(100000000000) t(i);",
                None,
            ))
            .unwrap();
        assert_eq!(result.summaries.len(), 1);
        assert!(!result.summaries[0].success);
        assert!(
            result.summaries[0].message.contains("查询超时"),
            "{}",
            result.summaries[0].message
        );
        duckdb_close_connection_sessions(config.id);
    }
}
