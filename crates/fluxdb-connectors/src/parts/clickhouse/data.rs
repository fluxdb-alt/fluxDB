// ClickHouse 数据页、DDL 与补全元数据。
//
// 列类型来自 `system.columns`，与 SELECT 返回的类型行保持独立；筛选值一律按
// 字面量渲染（HTTP 接口没有绑定参数），所有用户输入都经过转义。
//
// ClickHouse 没有传统主键/外键：`is_in_primary_key` 是排序键的一部分，不唯一。
// 因此这里不把它映射成 `Column.primary_key`——数据编辑器会把主键列当作行身份，
// 在 ClickHouse 上会错误地只按排序键定位行；行身份必须使用整行完整值。

pub(crate) fn clickhouse_load_data(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    expression: Option<&fluxdb_core::FilterExpression>,
) -> fluxdb_core::Result<DataPage> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持数据读取"));
    }
    let database = path
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let client = ClickHouseClient::connect(config)?;
    let columns = clickhouse_table_columns(&client, database, &path.name)?;
    if columns.is_empty() {
        return Err(Error::new(
            ErrorKind::Query,
            format!("表 {database}.{} 不存在或没有可读列", path.name),
        ));
    }
    let dialect = fluxdb_core::ClickHouseDialect;
    let select_list = columns
        .iter()
        .map(|column| dialect.quote_identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = format!(
        "SELECT {select_list} FROM {}",
        dialect.qualified_object_name(path)
    );

    let where_clause = if let Some(expression) = expression {
        let dialect = crate::filter_dialects::filter_dialect(DatabaseKind::ClickHouse)
            .ok_or_else(|| Error::new(ErrorKind::Unsupported, "ClickHouse 不支持筛选表达式"))?;
        dialect
            .render_with_columns(expression, &columns)
            .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))?
    } else {
        clickhouse_render_filters(filters, &columns, &dialect)
    };
    if !where_clause.trim().is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(where_clause.trim());
    }

    let order_by = clickhouse_order_by(sort, &columns, &dialect);
    if !order_by.is_empty() {
        sql.push_str(&order_by);
    }
    sql.push_str(&dialect.render_limit_offset(limit.saturating_add(1), offset));

    let mut page = clickhouse_query_page(&client, &sql)?;
    let has_more = page.rows.len() as u64 > limit;
    if has_more {
        page.rows.truncate(limit as usize);
    }
    // 单格超过阈值时把完整内容外置到受控存储，页面只留预览；
    // 与其它连接器一致，避免大字段把整页撑爆或超出响应上限。
    let owner = fluxdb_core::table_content_owner(path);
    for row in &mut page.rows {
        spill_large_cells(&owner, &mut row.values)?;
    }
    page.columns = columns;
    page.offset = offset;
    page.limit = limit;
    page.has_more = has_more;
    page.incomplete = None;
    Ok(page)
}

/// 统计当前筛选条件下的总行数；只走计数查询，不读取数据行。
pub(crate) fn clickhouse_count_data_expression(
    config: &ConnectionConfig,
    path: &ObjectPath,
    expression: &fluxdb_core::FilterExpression,
) -> fluxdb_core::Result<u64> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持统计行数"));
    }
    let database = path
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let client = ClickHouseClient::connect(config)?;
    let columns = clickhouse_table_columns(&client, database, &path.name)?;
    let dialect = crate::filter_dialects::filter_dialect(DatabaseKind::ClickHouse)
        .ok_or_else(|| Error::new(ErrorKind::Unsupported, "ClickHouse 不支持筛选表达式"))?;
    let where_clause = dialect
        .render_with_columns(expression, &columns)
        .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))?;
    let table_name = fluxdb_core::ClickHouseDialect.qualified_object_name(path);
    let sql = if where_clause.trim().is_empty() {
        format!("SELECT count() FROM {table_name}")
    } else {
        format!(
            "SELECT count() FROM {table_name} WHERE {}",
            where_clause.trim()
        )
    };
    let page = clickhouse_query_page(&client, &sql)?;
    page.rows
        .first()
        .and_then(|row| row.values.first())
        .and_then(clickhouse_cell_u64)
        .ok_or_else(|| Error::new(ErrorKind::Query, "ClickHouse 未返回行数"))
}

pub(crate) fn clickhouse_preview_data_export(
    config: &ConnectionConfig,
    path: &ObjectPath,
    fields: &[String],
    sort: &[SortSpec],
    filters: &[FilterSpec],
) -> fluxdb_core::Result<DataExportPreview> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持导出预览"));
    }
    let database = path
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let client = ClickHouseClient::connect(config)?;
    let columns = clickhouse_table_columns(&client, database, &path.name)?;
    if columns.is_empty() {
        return Err(Error::new(
            ErrorKind::Query,
            format!("表 {database}.{} 不存在或没有可读列", path.name),
        ));
    }

    let (sql, count_sql) = clickhouse_export_preview_parts(path, fields, &columns, sort, filters)?;
    let page = clickhouse_query_page(&client, &count_sql)?;
    let row_count = page
        .rows
        .first()
        .and_then(|row| row.values.first())
        .and_then(clickhouse_cell_u64)
        .ok_or_else(|| Error::new(ErrorKind::Query, "ClickHouse 未返回导出行数"))?;

    Ok(DataExportPreview { sql, row_count })
}

/// 生成导出预览 SQL 与计数 SQL；字段必须精确命中真实列。
fn clickhouse_export_preview_parts(
    path: &ObjectPath,
    fields: &[String],
    columns: &[Column],
    sort: &[SortSpec],
    filters: &[FilterSpec],
) -> fluxdb_core::Result<(String, String)> {
    let dialect = fluxdb_core::ClickHouseDialect;
    let mut selected = Vec::new();
    for field in fields {
        let column = columns
            .iter()
            .find(|column| column.name == *field)
            .ok_or_else(|| Error::new(ErrorKind::Query, format!("未知字段：{field}")))?;
        if selected.contains(&column.name) {
            return Err(Error::new(ErrorKind::Query, format!("字段重复：{field}")));
        }
        selected.push(column.name.clone());
    }
    let select_list = if selected.is_empty() {
        "*".to_string()
    } else {
        selected
            .iter()
            .map(|name| dialect.quote_identifier(name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let table_name = dialect.qualified_object_name(path);
    let where_clause = clickhouse_render_filters(filters, columns, &dialect);
    let order_by = clickhouse_order_by(sort, columns, &dialect);

    let mut sql = format!("SELECT {select_list}\nFROM {table_name}");
    if !where_clause.trim().is_empty() {
        sql.push_str("\nWHERE ");
        sql.push_str(where_clause.trim());
    }
    sql.push_str(&order_by);

    let count_sql = if where_clause.trim().is_empty() {
        format!("SELECT count() FROM {table_name}")
    } else {
        format!("SELECT count() FROM {table_name} WHERE {}", where_clause.trim())
    };
    Ok((sql, count_sql))
}

pub(crate) fn clickhouse_table_columns(
    client: &ClickHouseClient,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<Vec<Column>> {
    let sql = format!(
        "SELECT name, type \
         FROM system.columns \
         WHERE database = {} AND table = {} \
         ORDER BY position",
        clickhouse_sql_string(database),
        clickhouse_sql_string(table)
    );
    let page = clickhouse_query_page(client, &sql)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let name = row.values.first().and_then(clickhouse_cell_text)?;
            let type_name = row.values.get(1).and_then(clickhouse_cell_text);
            Some(Column {
                name,
                nullable: type_name
                    .as_deref()
                    .is_some_and(clickhouse_type_is_nullable),
                type_name,
                // 排序键不唯一，不能当行身份；见文件头注释。
                primary_key: false,
                comment: None,
            })
        })
        .collect())
}

/// 设计表/结构同步元数据：在默认实现基础上补齐列默认值、注释与生成列信息。
///
/// `system.columns.default_kind` 区分 DEFAULT 与 MATERIALIZED/ALIAS/EPHEMERAL；
/// 后三者的值由服务端计算，结构同步不能按普通列改写。
pub(crate) fn clickhouse_table_design_metadata(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<TableDesignMetadata> {
    let database = path
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let client = ClickHouseClient::connect(config)?;
    let sql = format!(
        "SELECT name, type, default_kind, default_expression, comment \
         FROM system.columns \
         WHERE database = {} AND table = {} \
         ORDER BY position",
        clickhouse_sql_string(database),
        clickhouse_sql_string(&path.name)
    );
    let page = clickhouse_query_page(&client, &sql)?;
    let mut columns = Vec::with_capacity(page.rows.len());
    let mut column_defaults = BTreeMap::new();
    let mut generated_columns = BTreeMap::new();
    for row in page.rows {
        let Some(name) = row.values.first().and_then(clickhouse_cell_text) else {
            continue;
        };
        let type_name = row.values.get(1).and_then(clickhouse_cell_text);
        let default_kind = row
            .values
            .get(2)
            .and_then(clickhouse_cell_text)
            .unwrap_or_default();
        let default_expression = row
            .values
            .get(3)
            .and_then(clickhouse_cell_text)
            .filter(|expression| !expression.is_empty());
        let comment = row
            .values
            .get(4)
            .and_then(clickhouse_cell_text)
            .filter(|comment| !comment.is_empty());
        match default_kind.as_str() {
            "DEFAULT" => {
                if let Some(expression) = default_expression.clone() {
                    column_defaults.insert(name.clone(), expression);
                }
            }
            "MATERIALIZED" | "ALIAS" | "EPHEMERAL" => {
                if let Some(expression) = default_expression {
                    generated_columns.insert(
                        name.clone(),
                        GeneratedColumn {
                            expression,
                            stored: Some(default_kind != "ALIAS"),
                        },
                    );
                }
            }
            _ => {}
        }
        columns.push(CompletionColumn {
            database: Some(database.to_string()),
            schema: None,
            table: path.name.clone(),
            name,
            nullable: type_name
                .as_deref()
                .is_some_and(clickhouse_type_is_nullable),
            type_name,
            primary_key: false,
            comment,
            stable: None,
        });
    }
    Ok(TableDesignMetadata {
        columns,
        indexes: clickhouse_list_indexes(config, path)?,
        foreign_keys: Vec::new(),
        triggers: Vec::new(),
        column_defaults,
        auto_increment_columns: Default::default(),
        generated_columns,
        index_attributes: Default::default(),
        foreign_key_actions: Default::default(),
        checks: Vec::new(),
        checks_loaded: false,
        table_comment: None,
        ddl: clickhouse_table_ddl(config, path)?,
        details_loaded: true,
    })
}

pub(crate) fn clickhouse_table_ddl(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<String> {
    let database = path
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let client = ClickHouseClient::connect(config)?;
    let sql = format!(
        "SELECT create_table_query FROM system.tables \
         WHERE database = {} AND name = {}",
        clickhouse_sql_string(database),
        clickhouse_sql_string(&path.name)
    );
    let page = clickhouse_query_page(&client, &sql)?;
    page.rows
        .first()
        .and_then(|row| row.values.first())
        .and_then(clickhouse_cell_text)
        .filter(|ddl| !ddl.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "ClickHouse 未返回建表语句"))
}

/// 按行身份读取单个单元格的完整文本。
///
/// 数据页只保留预览（大字段被外置为 `LargeValue`），详情查看/编辑需要完整值。
/// 与其它连接器一样只读一列、一行，响应仍受传输层的单次响应上限约束。
pub(crate) fn clickhouse_load_cell_text(
    config: &ConnectionConfig,
    path: &ObjectPath,
    identity: &RowIdentity,
    column: &str,
) -> fluxdb_core::Result<String> {
    let (client, database, table, quoted, where_clause) =
        clickhouse_cell_lookup(config, path, identity, column)?;
    let sql = format!("SELECT {quoted} FROM {table} WHERE {where_clause} LIMIT 1");
    let page = clickhouse_query_page(&client, &sql)?;
    match page
        .rows
        .first()
        .and_then(|row| row.values.first())
    {
        Some(CellValue::Null) | None => Err(Error::new(ErrorKind::Query, "文本单元格为 NULL")),
        Some(value) => clickhouse_cell_text(value)
            .ok_or_else(|| Error::new(ErrorKind::Query, "文本单元格为空")),
    }
    .map_err(|error| {
        // 保留原始错误类型；这里只补充库名，便于定位是哪个连接/表。
        Error::new(
            error.kind,
            format!("读取 {database}.{} 失败：{}", path.name, error.message),
        )
    })
}

/// 按行身份读取单个二进制单元格。
///
/// ClickHouse 的 `String` 本身可存任意字节；用 `hex()` 取回十六进制再本地解码，
/// 避免 TSV 转义把非 UTF-8 字节改成别的字符。
pub(crate) fn clickhouse_load_cell_binary(
    config: &ConnectionConfig,
    path: &ObjectPath,
    identity: &RowIdentity,
    column: &str,
) -> fluxdb_core::Result<Vec<u8>> {
    let (client, _, table, quoted, where_clause) =
        clickhouse_cell_lookup(config, path, identity, column)?;
    let sql = format!("SELECT hex({quoted}) FROM {table} WHERE {where_clause} LIMIT 1");
    let page = clickhouse_query_page(&client, &sql)?;
    let Some(CellValue::Text(hex)) = page.rows.first().and_then(|row| row.values.first()) else {
        return Err(Error::new(ErrorKind::Query, "二进制单元格为 NULL"));
    };
    decode_hex(hex)
}

fn clickhouse_cell_lookup(
    config: &ConnectionConfig,
    path: &ObjectPath,
    identity: &RowIdentity,
    column: &str,
) -> fluxdb_core::Result<(
    ClickHouseClient,
    String,
    String,
    String,
    String,
)> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "仅表和视图支持单元格读取",
        ));
    }
    let database = path
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let client = ClickHouseClient::connect(config)?;
    let columns = clickhouse_write_columns(&client, database, &path.name)?;
    let column = clickhouse_write_column(&columns, column)?;
    let quoted = fluxdb_core::ClickHouseDialect.quote_identifier(&column.column.name);
    let table = fluxdb_core::ClickHouseDialect.qualified_object_name(path);
    let where_clause = clickhouse_identity_where(identity, &columns)?;
    Ok((
        client,
        database.to_string(),
        table,
        quoted,
        where_clause,
    ))
}

fn decode_hex(value: &str) -> fluxdb_core::Result<Vec<u8>> {
    if !value.len().is_multiple_of(2) {
        return Err(Error::new(ErrorKind::Query, "ClickHouse 返回的十六进制长度非法"));
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().chunks_exact(2) {
        let text = std::str::from_utf8(pair)
            .map_err(|_| Error::new(ErrorKind::Query, "ClickHouse 返回的十六进制非法"))?;
        bytes.push(
            u8::from_str_radix(text, 16)
                .map_err(|_| Error::new(ErrorKind::Query, "ClickHouse 返回的十六进制非法"))?,
        );
    }
    Ok(bytes)
}

fn clickhouse_order_by(
    sort: &[SortSpec],
    columns: &[Column],
    dialect: &fluxdb_core::ClickHouseDialect,
) -> String {
    let parts = sort
        .iter()
        .filter_map(|spec| {
            let column = columns.iter().find(|column| column.name == spec.field)?;
            let direction = match spec.direction {
                SortDirection::Asc => "ASC",
                SortDirection::Desc => "DESC",
            };
            Some(format!(
                "{} {direction}",
                dialect.quote_identifier(&column.name)
            ))
        })
        .collect::<Vec<_>>();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", parts.join(", "))
    }
}

fn clickhouse_render_filters(
    filters: &[FilterSpec],
    columns: &[Column],
    dialect: &fluxdb_core::ClickHouseDialect,
) -> String {
    filters
        .iter()
        .filter(|filter| filter.enabled)
        .filter_map(|filter| {
            let column = columns.iter().find(|column| column.name == filter.field)?;
            let column = dialect.quote_identifier(&column.name);
            clickhouse_filter_condition(filter, &column)
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn clickhouse_filter_condition(filter: &FilterSpec, column: &str) -> Option<String> {
    let value = |index: usize| filter.values.get(index).map(clickhouse_literal);
    match filter.op {
        FilterOp::Eq => Some(format!("{column} = {}", value(0)?)),
        FilterOp::NotEq => Some(format!("{column} != {}", value(0)?)),
        FilterOp::GreaterThan => Some(format!("{column} > {}", value(0)?)),
        FilterOp::GreaterThanOrEqual => Some(format!("{column} >= {}", value(0)?)),
        FilterOp::LessThan => Some(format!("{column} < {}", value(0)?)),
        FilterOp::LessThanOrEqual => Some(format!("{column} <= {}", value(0)?)),
        FilterOp::Between => Some(format!(
            "{column} BETWEEN {} AND {}",
            value(0)?,
            value(1)?
        )),
        FilterOp::NotBetween => Some(format!(
            "{column} NOT BETWEEN {} AND {}",
            value(0)?,
            value(1)?
        )),
        FilterOp::InList => Some(format!("{column} IN ({})", clickhouse_values(&filter.values))),
        FilterOp::NotInList => Some(format!(
            "{column} NOT IN ({})",
            clickhouse_values(&filter.values)
        )),
        FilterOp::Contains => Some(format!(
            "toString({column}) LIKE {}",
            clickhouse_like(filter.values.first()?, LikePosition::Any)
        )),
        FilterOp::NotContains => Some(format!(
            "toString({column}) NOT LIKE {}",
            clickhouse_like(filter.values.first()?, LikePosition::Any)
        )),
        FilterOp::StartsWith => Some(format!(
            "toString({column}) LIKE {}",
            clickhouse_like(filter.values.first()?, LikePosition::Start)
        )),
        FilterOp::NotStartsWith => Some(format!(
            "toString({column}) NOT LIKE {}",
            clickhouse_like(filter.values.first()?, LikePosition::Start)
        )),
        FilterOp::EndsWith => Some(format!(
            "toString({column}) LIKE {}",
            clickhouse_like(filter.values.first()?, LikePosition::End)
        )),
        FilterOp::NotEndsWith => Some(format!(
            "toString({column}) NOT LIKE {}",
            clickhouse_like(filter.values.first()?, LikePosition::End)
        )),
        FilterOp::IsNull => Some(format!("{column} IS NULL")),
        FilterOp::IsNotNull => Some(format!("{column} IS NOT NULL")),
        FilterOp::IsEmpty => Some(format!("empty({column})")),
        FilterOp::IsNotEmpty => Some(format!("notEmpty({column})")),
        FilterOp::Exists | FilterOp::NotExists => None,
    }
}

enum LikePosition {
    Any,
    Start,
    End,
}

/// LIKE 模式只转义用户输入里的 `%` / `_` / `\`，再按位置补通配符。
fn clickhouse_like(value: &CellValue, position: LikePosition) -> String {
    let label;
    let raw = match value {
        CellValue::Text(text) => text.as_str(),
        CellValue::Null => "",
        other => {
            label = other.display_label();
            label.as_str()
        }
    };
    let escaped = raw
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
        .replace('\'', "''");
    let pattern = match position {
        LikePosition::Any => format!("%{escaped}%"),
        LikePosition::Start => format!("{escaped}%"),
        LikePosition::End => format!("%{escaped}"),
    };
    clickhouse_sql_string(&pattern)
}

fn clickhouse_values(values: &[CellValue]) -> String {
    values
        .iter()
        .map(clickhouse_literal)
        .collect::<Vec<_>>()
        .join(", ")
}

fn clickhouse_literal(value: &CellValue) -> String {
    match value {
        CellValue::Null => "NULL".to_string(),
        CellValue::Bool(value) => {
            if *value {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        CellValue::I64(value) => value.to_string(),
        CellValue::F64(value) if value.is_finite() => value.to_string(),
        CellValue::F64(value) => clickhouse_sql_string(&value.to_string()),
        CellValue::Text(value) => clickhouse_sql_string(value),
        value => clickhouse_sql_string(&value.display_label()),
    }
}

fn clickhouse_cell_text(value: &CellValue) -> Option<String> {
    match value {
        CellValue::Null => None,
        CellValue::Text(value) => Some(value.clone()),
        value => Some(value.display_label()),
    }
}

fn clickhouse_cell_u64(value: &CellValue) -> Option<u64> {
    match value {
        CellValue::I64(value) => u64::try_from(*value).ok(),
        // `system.processes.elapsed` 等指标是 Float64；只接受有限非负值。
        CellValue::F64(value) if value.is_finite() && *value >= 0.0 => Some(*value as u64),
        CellValue::Text(value) => value.parse().ok(),
        _ => None,
    }
}

fn clickhouse_type_is_nullable(data_type: &str) -> bool {
    let mut current = data_type.trim();
    loop {
        if current.starts_with("Nullable(") {
            return true;
        }
        if let Some(inner) = current
            .strip_prefix("LowCardinality(")
            .and_then(|inner| inner.strip_suffix(')'))
        {
            current = inner;
            continue;
        }
        return false;
    }
}

// —— 索引元数据 ——
//
// ClickHouse 没有 B-Tree 索引；这里展示排序键、主键、分区键与跳数索引，
// 统一映射为 `IndexInfo`，让表结构页能解释「数据为什么这么排」。
pub(crate) fn clickhouse_list_indexes(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<Vec<IndexInfo>> {
    let database = path
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let client = ClickHouseClient::connect(config)?;
    let sql = format!(
        "SELECT name, is_in_primary_key, is_in_sorting_key, is_in_partition_key \
         FROM system.columns \
         WHERE database = {} AND table = {} \
         ORDER BY position",
        clickhouse_sql_string(database),
        clickhouse_sql_string(&path.name)
    );
    let page = clickhouse_query_page(&client, &sql)?;
    let mut primary = Vec::new();
    let mut sorting = Vec::new();
    let mut partition = Vec::new();
    for row in &page.rows {
        let Some(name) = row.values.first().and_then(clickhouse_cell_text) else {
            continue;
        };
        let flag = |index: usize| {
            row.values
                .get(index)
                .and_then(clickhouse_cell_u64)
                .is_some_and(|value| value != 0)
        };
        if flag(1) {
            primary.push(name.clone());
        }
        if flag(2) {
            sorting.push(name.clone());
        }
        if flag(3) {
            partition.push(name);
        }
    }

    let mut indexes = Vec::new();
    if !primary.is_empty() {
        indexes.push(IndexInfo {
            name: "PRIMARY KEY".to_string(),
            columns: primary,
            is_unique: false,
            is_primary: true,
            index_type: Some("Primary key".to_string()),
            comment: None,
        });
    }
    if !sorting.is_empty() {
        indexes.push(IndexInfo {
            name: "ORDER BY".to_string(),
            columns: sorting,
            is_unique: false,
            is_primary: false,
            index_type: Some("Sorting key".to_string()),
            comment: None,
        });
    }
    if !partition.is_empty() {
        indexes.push(IndexInfo {
            name: "PARTITION BY".to_string(),
            columns: partition,
            is_unique: false,
            is_primary: false,
            index_type: Some("Partition key".to_string()),
            comment: None,
        });
    }

    let sql = format!(
        "SELECT name, type, expr, granularity FROM system.data_skipping_indices \
         WHERE database = {} AND table = {} ORDER BY name",
        clickhouse_sql_string(database),
        clickhouse_sql_string(&path.name)
    );
    let page = clickhouse_query_page(&client, &sql)?;
    for row in page.rows {
        let Some(name) = row.values.first().and_then(clickhouse_cell_text) else {
            continue;
        };
        let index_type = row.values.get(1).and_then(clickhouse_cell_text);
        let expr = row
            .values
            .get(2)
            .and_then(clickhouse_cell_text)
            .unwrap_or_default();
        let granularity = row
            .values
            .get(3)
            .and_then(clickhouse_cell_u64)
            .map(|value| value.to_string())
            .unwrap_or_default();
        indexes.push(IndexInfo {
            name,
            columns: Vec::new(),
            is_unique: false,
            is_primary: false,
            index_type,
            comment: Some(format!("expr: {expr}, granularity: {granularity}")),
        });
    }
    Ok(indexes)
}

// —— 补全元数据 ——

pub(crate) fn clickhouse_completion_tables(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    filter: &str,
    limit: u64,
) -> fluxdb_core::Result<Vec<CompletionTable>> {
    let client = ClickHouseClient::connect(config)?;
    // 物化视图的内部表与对象树一致地隐藏，避免补全里出现 `.inner_id.*`。
    let mut conditions = vec![
        "NOT is_temporary".to_string(),
        "NOT startsWith(name, '.inner')".to_string(),
    ];
    if let Some(database) = database.filter(|database| !database.is_empty()) {
        conditions.push(format!("database = {}", clickhouse_sql_string(database)));
    } else {
        // 没有当前库时，裸表名候选不混入系统元数据；显式输入 `system.` 仍会带
        // database 限定走上面的分支。
        conditions.push("lower(database) NOT IN ('system', 'information_schema')".to_string());
    }
    if !filter.trim().is_empty() {
        conditions.push(format!(
            "name ILIKE {}",
            clickhouse_sql_string(&format!("%{}%", filter.trim()))
        ));
    }
    let sql = format!(
        "SELECT database, name, engine FROM system.tables WHERE {} ORDER BY database, name LIMIT {}",
        conditions.join(" AND "),
        limit.max(1)
    );
    let page = clickhouse_query_page(&client, &sql)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let database = row.values.first().and_then(clickhouse_cell_text);
            let name = row.values.get(1).and_then(clickhouse_cell_text)?;
            let engine = row.values.get(2).and_then(clickhouse_cell_text).unwrap_or_default();
            let kind = if matches!(
                engine.as_str(),
                "View" | "LiveView" | "WindowView" | "MaterializedView"
            ) {
                ObjectKind::View
            } else {
                ObjectKind::Table
            };
            Some(CompletionTable {
                database,
                schema: None,
                name,
                kind,
                comment: None,
            })
        })
        .collect())
}

pub(crate) fn clickhouse_completion_columns(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    table: &str,
) -> fluxdb_core::Result<Vec<CompletionColumn>> {
    let client = ClickHouseClient::connect(config)?;
    let mut conditions = vec![format!("table = {}", clickhouse_sql_string(table))];
    if let Some(database) = database.filter(|database| !database.is_empty()) {
        conditions.push(format!("database = {}", clickhouse_sql_string(database)));
    }
    let sql = format!(
        "SELECT database, table, name, type FROM system.columns \
         WHERE {} ORDER BY database, table, position",
        conditions.join(" AND ")
    );
    let page = clickhouse_query_page(&client, &sql)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let database = row.values.first().and_then(clickhouse_cell_text);
            let table = row.values.get(1).and_then(clickhouse_cell_text)?;
            let name = row.values.get(2).and_then(clickhouse_cell_text)?;
            let type_name = row.values.get(3).and_then(clickhouse_cell_text);
            Some(CompletionColumn {
                database,
                schema: None,
                table,
                name,
                nullable: type_name
                    .as_deref()
                    .is_some_and(clickhouse_type_is_nullable),
                type_name,
                // 与数据页一致：排序键不作为行身份。
                primary_key: false,
                comment: None,
                stable: None,
            })
        })
        .collect())
}

pub(crate) fn clickhouse_completion_routines(
    config: &ConnectionConfig,
    filter: &str,
    limit: u64,
) -> fluxdb_core::Result<Vec<CompletionRoutine>> {
    let client = ClickHouseClient::connect(config)?;
    let mut conditions = Vec::new();
    if !filter.trim().is_empty() {
        conditions.push(format!(
            "name ILIKE {}",
            clickhouse_sql_string(&format!("%{}%", filter.trim()))
        ));
    }
    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    };
    let sql = format!(
        "SELECT name FROM system.functions{where_clause} ORDER BY name LIMIT {}",
        limit.max(1)
    );
    let page = clickhouse_query_page(&client, &sql)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| row.values.first().and_then(clickhouse_cell_text))
        .map(|name| CompletionRoutine {
            schema: None,
            name,
            kind: CompletionRoutineKind::Function,
            signature: None,
        })
        .collect())
}

#[cfg(test)]
mod clickhouse_data_tests {
    use super::*;

    #[test]
    fn decodes_clickhouse_hex_cell() {
        assert_eq!(decode_hex("00FF7A").expect("hex"), vec![0, 255, 122]);
        assert!(decode_hex("0").is_err());
        assert!(decode_hex("GG").is_err());
    }

    #[test]
    fn literal_escapes_backslash_and_quote() {
        assert_eq!(clickhouse_literal(&CellValue::Text("a'b\\c".into())), "'a''b\\\\c'");
    }

    #[test]
    fn like_pattern_escapes_wildcards() {
        assert_eq!(
            clickhouse_like(&CellValue::Text("50%_off".into()), LikePosition::Any),
            "'%50\\\\%\\\\_off%'"
        );
    }

    fn export_path() -> ObjectPath {
        ObjectPath {
            connection_id: ConnectionId(1),
            database: Some("analytics".to_string()),
            schema: None,
            name: "events".to_string(),
            kind: ObjectKind::Table,
        }
    }

    fn export_columns() -> Vec<Column> {
        vec![
            Column {
                name: "id".to_string(),
                type_name: Some("UInt64".to_string()),
                nullable: false,
                primary_key: false,
                comment: None,
            },
            Column {
                name: "name".to_string(),
                type_name: Some("String".to_string()),
                nullable: true,
                primary_key: false,
                comment: None,
            },
        ]
    }

    #[test]
    fn export_preview_selects_fields_and_counts_with_filters() {
        let filters = vec![FilterSpec {
            field: "id".to_string(),
            op: FilterOp::Eq,
            values: vec![CellValue::I64(7)],
            enabled: true,
        }];
        let sort = vec![SortSpec {
            field: "name".to_string(),
            direction: SortDirection::Desc,
        }];
        let (sql, count_sql) = clickhouse_export_preview_parts(
            &export_path(),
            &["id".to_string(), "name".to_string()],
            &export_columns(),
            &sort,
            &filters,
        )
        .expect("preview parts");
        assert_eq!(
            sql,
            "SELECT `id`, `name`\nFROM `analytics`.`events`\nWHERE `id` = 7 ORDER BY `name` DESC"
        );
        assert_eq!(
            count_sql,
            "SELECT count() FROM `analytics`.`events` WHERE `id` = 7"
        );
    }

    #[test]
    fn export_preview_rejects_unknown_and_duplicate_fields() {
        for fields in [
            vec!["missing".to_string()],
            vec!["id".to_string(), "id".to_string()],
        ] {
            assert!(
                clickhouse_export_preview_parts(
                    &export_path(),
                    &fields,
                    &export_columns(),
                    &[],
                    &[],
                )
                .is_err(),
                "{fields:?}"
            );
        }
    }
}
