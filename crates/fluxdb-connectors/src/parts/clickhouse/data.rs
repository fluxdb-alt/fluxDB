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
    page.columns = columns;
    page.offset = offset;
    page.limit = limit;
    page.has_more = has_more;
    page.incomplete = None;
    Ok(page)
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
    let mut conditions = vec!["NOT is_temporary".to_string()];
    if let Some(database) = database.filter(|database| !database.is_empty()) {
        conditions.push(format!("database = {}", clickhouse_sql_string(database)));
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
}
