// DuckDB 补全与表元数据。
//
// 目录来自 DuckDB 内置的 duckdb_* 表函数；`database_name` 统一映射为对象树的
// 逻辑库名（当前库为 `main`，附加库保留真实名），避免把文件库的内部名泄露给 UI。

use duckdb::types::Value as DuckDbValue;

struct DuckDbMetadataScope {
    logical_database: String,
    catalog: String,
    schema: String,
}

#[derive(Clone)]
struct DuckDbColumnRecord {
    table: String,
    name: String,
    data_type: String,
    nullable: bool,
    primary_key: bool,
    comment: Option<String>,
    default_expr: Option<String>,
    is_generated: bool,
    generated_expr: Option<String>,
}

fn duckdb_metadata_scope(
    connection: &Connection,
    database: Option<&str>,
    schema: Option<&str>,
) -> fluxdb_core::Result<DuckDbMetadataScope> {
    let logical_database = database
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("main")
        .to_string();
    let catalog = duckdb_catalog_for_logical_database(connection, &logical_database)?;
    let schema = schema
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("main")
        .to_string();
    Ok(DuckDbMetadataScope {
        logical_database,
        catalog,
        schema,
    })
}

fn duckdb_path_scope(
    connection: &Connection,
    path: &ObjectPath,
) -> fluxdb_core::Result<DuckDbMetadataScope> {
    duckdb_metadata_scope(connection, path.database.as_deref(), path.schema.as_deref())
}

fn duckdb_text_value(value: Option<&CellValue>) -> Option<String> {
    match value? {
        CellValue::Null => None,
        value => Some(value.display_label()).filter(|value| !value.is_empty()),
    }
}

fn duckdb_row_text(row: &Row, index: usize) -> Option<String> {
    duckdb_text_value(row.values.get(index))
}

fn duckdb_row_bool(row: &Row, index: usize) -> bool {
    match row.values.get(index) {
        Some(CellValue::Bool(value)) => *value,
        Some(value) => value.display_label().eq_ignore_ascii_case("true"),
        None => false,
    }
}

fn duckdb_placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

fn duckdb_table_filter_clause(tables: &[String]) -> String {
    format!(" AND table_name IN ({})", duckdb_placeholders(tables.len()))
}

fn duckdb_table_params(
    scope: &DuckDbMetadataScope,
    tables: &[String],
) -> Vec<DuckDbValue> {
    let mut params = vec![
        DuckDbValue::Text(scope.catalog.clone()),
        DuckDbValue::Text(scope.schema.clone()),
    ];
    params.extend(
        tables
            .iter()
            .map(|table| DuckDbValue::Text(table.clone())),
    );
    params
}

fn duckdb_completion_tables(
    config: &ConnectionConfig,
    database: Option<&str>,
    schema: Option<&str>,
    filter: &str,
    limit: u64,
    all_schemas: bool,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<CompletionTable>> {
    let connection = duckdb_open(config)?;
    let scope = duckdb_metadata_scope(&connection, database, schema)?;
    let pattern = completion_fuzzy_like_pattern(filter);
    let mut params = Vec::new();
    let mut table_filters = String::new();
    let mut view_filters = String::new();
    if !all_schemas {
        table_filters.push_str(" AND schema_name = ?");
        view_filters.push_str(" AND schema_name = ?");
    } else {
        table_filters.push_str(" AND schema_name NOT IN ('information_schema', 'pg_catalog')");
        view_filters.push_str(" AND schema_name NOT IN ('information_schema', 'pg_catalog')");
    }
    params.push(DuckDbValue::Text(scope.catalog.clone()));
    if !all_schemas {
        params.push(DuckDbValue::Text(scope.schema.clone()));
    }
    params.push(DuckDbValue::Text(scope.catalog.clone()));
    if !all_schemas {
        params.push(DuckDbValue::Text(scope.schema.clone()));
    }
    params.push(DuckDbValue::Text(pattern));
    params.push(DuckDbValue::BigInt(limit.min(i64::MAX as u64) as i64));
    let sql = format!(
        "SELECT object_name, object_type, schema_name, comment
         FROM (
             SELECT table_name AS object_name, 'table' AS object_type,
                    schema_name, COALESCE(comment, '') AS comment
             FROM duckdb_tables()
             WHERE NOT internal AND database_name = ?{table_filters}
             UNION ALL
             SELECT view_name AS object_name, 'view' AS object_type,
                    schema_name, COALESCE(comment, '') AS comment
             FROM duckdb_views()
             WHERE NOT internal AND database_name = ?{view_filters}
         )
         WHERE lower(object_name) LIKE ? ESCAPE '\\'
         ORDER BY schema_name, object_type, object_name
         LIMIT ?"
    );
    let page = duckdb_query_page_with_params(&connection, &sql, &params, 0, 0, should_cancel)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let name = duckdb_row_text(&row, 0)?;
            let schema_name = duckdb_row_text(&row, 2).unwrap_or_else(|| scope.schema.clone());
            let object_type = duckdb_row_text(&row, 1).unwrap_or_default();
            Some(CompletionTable {
                database: Some(scope.logical_database.clone()),
                schema: Some(schema_name),
                name,
                kind: if object_type == "view" {
                    ObjectKind::View
                } else {
                    ObjectKind::Table
                },
                comment: duckdb_row_text(&row, 3),
            })
        })
        .collect())
}

fn duckdb_columns_for_tables(
    connection: &Connection,
    scope: &DuckDbMetadataScope,
    tables: &[String],
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<DuckDbColumnRecord>> {
    if tables.is_empty() {
        return Ok(Vec::new());
    }
    let filter = duckdb_table_filter_clause(tables);
    let sql = format!(
        "SELECT table_name, column_name, data_type, is_nullable,
                COALESCE(comment, ''), column_default, is_generated,
                generation_expression
         FROM duckdb_columns()
         WHERE database_name = ? AND schema_name = ?{filter}
         ORDER BY table_name, column_index"
    );
    let params = duckdb_table_params(scope, tables);
    let page = duckdb_query_page_with_params(connection, &sql, &params, 0, 0, should_cancel)?;

    let pk_sql = format!(
        "SELECT DISTINCT table_name, unnest(constraint_column_names) AS column_name
         FROM duckdb_constraints()
         WHERE database_name = ? AND schema_name = ?{filter}
           AND constraint_type = 'PRIMARY KEY'"
    );
    let pk_page =
        duckdb_query_page_with_params(connection, &pk_sql, &params, 0, 0, should_cancel)?;
    let mut primary_keys = std::collections::BTreeSet::new();
    for row in pk_page.rows {
        if let (Some(table), Some(column)) = (duckdb_row_text(&row, 0), duckdb_row_text(&row, 1)) {
            primary_keys.insert((table, column));
        }
    }

    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let table = duckdb_row_text(&row, 0)?;
            let name = duckdb_row_text(&row, 1)?;
            let primary_key = primary_keys.contains(&(table.clone(), name.clone()));
            let is_generated = duckdb_row_bool(&row, 6);
            let generated_expr = if is_generated {
                duckdb_row_text(&row, 7)
            } else {
                None
            };
            Some(DuckDbColumnRecord {
                table,
                name,
                data_type: duckdb_row_text(&row, 2).unwrap_or_default(),
                nullable: duckdb_row_bool(&row, 3),
                primary_key,
                comment: duckdb_row_text(&row, 4),
                default_expr: duckdb_row_text(&row, 5),
                is_generated,
                generated_expr,
            })
        })
        .collect())
}

fn duckdb_column_records_to_completion(
    scope: &DuckDbMetadataScope,
    records: Vec<DuckDbColumnRecord>,
) -> Vec<CompletionColumn> {
    records
        .into_iter()
        .map(|record| CompletionColumn {
            database: Some(scope.logical_database.clone()),
            schema: Some(scope.schema.clone()),
            table: record.table,
            name: record.name,
            type_name: (!record.data_type.is_empty()).then_some(record.data_type),
            nullable: record.nullable,
            primary_key: record.primary_key,
            comment: record.comment,
            stable: None,
        })
        .collect()
}

fn duckdb_completion_columns(
    config: &ConnectionConfig,
    database: Option<&str>,
    schema: Option<&str>,
    tables: &[String],
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<CompletionColumn>> {
    if tables.is_empty() {
        return Ok(Vec::new());
    }
    let connection = duckdb_open(config)?;
    let scope = duckdb_metadata_scope(&connection, database, schema)?;
    let records = duckdb_columns_for_tables(&connection, &scope, tables, should_cancel)?;
    Ok(duckdb_column_records_to_completion(&scope, records))
}

fn duckdb_split_index_expressions(raw: &str) -> Vec<String> {
    raw.split('\x1f')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
                value[1..value.len() - 1].replace("\"\"", "\"")
            } else {
                value.to_string()
            }
        })
        .collect()
}

fn duckdb_load_indexes(
    connection: &Connection,
    scope: &DuckDbMetadataScope,
    table: &str,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<IndexInfo>> {
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT index_name, is_unique, is_primary,
                COALESCE(array_to_string(expressions::VARCHAR[], chr(31)), ''),
                COALESCE(comment, '')
         FROM duckdb_indexes()
         WHERE database_name = ? AND schema_name = ? AND table_name = ?
         ORDER BY index_name",
        &[
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
        ],
        0,
        0,
        should_cancel,
    )?;
    let mut indexes: Vec<IndexInfo> = page
        .rows
        .into_iter()
        .filter_map(|row| {
            let name = duckdb_row_text(&row, 0)?;
            Some(IndexInfo {
                name,
                columns: duckdb_split_index_expressions(
                    &duckdb_row_text(&row, 3).unwrap_or_default(),
                ),
                is_unique: duckdb_row_bool(&row, 1),
                is_primary: duckdb_row_bool(&row, 2),
                index_type: None,
                comment: duckdb_row_text(&row, 4),
            })
        })
        .collect();
    // 主键/唯一约束在 DuckDB 中由约束承载，duckdb_indexes 只列显式 CREATE INDEX；
    // 索引页需要把约束建立的唯一索引也列出来。
    let constraint_page = duckdb_query_page_with_params(
        connection,
        "SELECT constraint_name, constraint_type,
                COALESCE(array_to_string(constraint_column_names, chr(31)), '')
         FROM duckdb_constraints()
         WHERE database_name = ? AND schema_name = ? AND table_name = ?
           AND constraint_type IN ('PRIMARY KEY', 'UNIQUE')
         ORDER BY constraint_index",
        &[
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
        ],
        0,
        0,
        should_cancel,
    )?;
    for row in constraint_page.rows {
        let Some(name) = duckdb_row_text(&row, 0) else {
            continue;
        };
        let constraint_type = duckdb_row_text(&row, 1).unwrap_or_default();
        let columns = duckdb_split_index_expressions(
            &duckdb_row_text(&row, 2).unwrap_or_default(),
        );
        let is_primary = constraint_type == "PRIMARY KEY";
        if indexes.iter().any(|index| {
            index.name == name
                || (index.columns == columns
                    && index.is_primary == is_primary
                    && index.is_unique)
        }) {
            continue;
        }
        indexes.push(IndexInfo {
            name,
            columns,
            is_unique: true,
            is_primary,
            index_type: None,
            comment: None,
        });
    }
    indexes.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(indexes)
}

fn duckdb_load_foreign_keys(
    connection: &Connection,
    scope: &DuckDbMetadataScope,
    tables: &[String],
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<(String, ForeignKeyInfo)>> {
    if tables.is_empty() {
        return Ok(Vec::new());
    }
    let filter = duckdb_table_filter_clause(tables);
    let sql = format!(
        "SELECT table_name, constraint_name,
                constraint_column_names[position] AS column_name,
                referenced_table,
                referenced_column_names[position] AS ref_column
         FROM (
             SELECT *, unnest(range(1, len(constraint_column_names) + 1)) AS position
             FROM duckdb_constraints()
             WHERE database_name = ? AND schema_name = ?{filter}
               AND constraint_type = 'FOREIGN KEY'
         )
         ORDER BY table_name, constraint_index, position"
    );
    let params = duckdb_table_params(scope, tables);
    let page = duckdb_query_page_with_params(connection, &sql, &params, 0, 0, should_cancel)?;
    let mut out: Vec<(String, ForeignKeyInfo)> = Vec::new();
    let mut positions: HashMap<(String, String), usize> = HashMap::new();
    for row in page.rows {
        let Some(source_table) = duckdb_row_text(&row, 0) else {
            continue;
        };
        let Some(name) = duckdb_row_text(&row, 1) else {
            continue;
        };
        let Some(column) = duckdb_row_text(&row, 2) else {
            continue;
        };
        let Some(ref_table) = duckdb_row_text(&row, 3) else {
            continue;
        };
        let Some(ref_column) = duckdb_row_text(&row, 4) else {
            continue;
        };
        let key = (source_table.clone(), name.clone());
        if let Some(index) = positions.get(&key).copied() {
            let foreign_key = &mut out[index].1;
            foreign_key.columns.push(column);
            foreign_key.ref_columns.push(ref_column);
        } else {
            positions.insert(key, out.len());
            out.push((
                source_table,
                ForeignKeyInfo {
                    name,
                    column: column.clone(),
                    ref_schema: Some(scope.schema.clone()),
                    ref_table,
                    ref_column: ref_column.clone(),
                    columns: vec![column],
                    ref_columns: vec![ref_column],
                },
            ));
        }
    }
    Ok(out)
}

fn duckdb_load_checks(
    connection: &Connection,
    scope: &DuckDbMetadataScope,
    table: &str,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<CheckMeta>> {
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT constraint_name, expression, constraint_text
         FROM duckdb_constraints()
         WHERE database_name = ? AND schema_name = ? AND table_name = ?
           AND constraint_type = 'CHECK'
         ORDER BY constraint_index",
        &[
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
        ],
        0,
        0,
        should_cancel,
    )?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let name = duckdb_row_text(&row, 0)?;
            let expression = duckdb_row_text(&row, 1).unwrap_or_default();
            let definition = duckdb_row_text(&row, 2)
                .unwrap_or_else(|| format!("CHECK ({expression})"));
            Some(CheckMeta {
                name,
                expression,
                definition,
            })
        })
        .collect())
}

fn duckdb_statement_with_semicolon(sql: &str) -> String {
    let trimmed = sql.trim().trim_end_matches(';').trim_end();
    format!("{trimmed};")
}

fn duckdb_load_ddl(
    connection: &Connection,
    scope: &DuckDbMetadataScope,
    table: &str,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<String> {
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT sql FROM duckdb_tables()
         WHERE database_name = ? AND schema_name = ? AND table_name = ? AND sql IS NOT NULL
         UNION ALL
         SELECT sql FROM duckdb_views()
         WHERE database_name = ? AND schema_name = ? AND view_name = ? AND sql IS NOT NULL
         UNION ALL
         SELECT sql FROM duckdb_indexes()
         WHERE database_name = ? AND schema_name = ? AND table_name = ? AND sql IS NOT NULL",
        &[
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
        ],
        0,
        0,
        should_cancel,
    )?;
    let mut statements = Vec::new();
    for row in page.rows {
        if let Some(sql) = duckdb_row_text(&row, 0) {
            let statement = duckdb_statement_with_semicolon(&sql);
            if statement != ";" && !statements.contains(&statement) {
                statements.push(statement);
            }
        }
    }
    if statements.is_empty() {
        return Err(Error::new(ErrorKind::Query, "表 DDL 不存在"));
    }
    Ok(statements.join("\n"))
}

fn duckdb_load_table_comment(
    connection: &Connection,
    scope: &DuckDbMetadataScope,
    table: &str,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Option<String>> {
    let page = duckdb_query_page_with_params(
        connection,
        "SELECT COALESCE(comment, '') FROM duckdb_tables()
         WHERE database_name = ? AND schema_name = ? AND table_name = ?
         UNION ALL
         SELECT COALESCE(comment, '') FROM duckdb_views()
         WHERE database_name = ? AND schema_name = ? AND view_name = ?",
        &[
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
            DuckDbValue::Text(scope.catalog.clone()),
            DuckDbValue::Text(scope.schema.clone()),
            DuckDbValue::Text(table.to_string()),
        ],
        0,
        0,
        should_cancel,
    )?;
    Ok(page
        .rows
        .into_iter()
        .find_map(|row| duckdb_row_text(&row, 0)))
}

fn duckdb_load_table_design_metadata(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<TableDesignMetadata> {
    let connection = duckdb_open(config)?;
    let scope = duckdb_path_scope(&connection, path)?;
    let tables = [path.name.clone()];
    let records = duckdb_columns_for_tables(&connection, &scope, &tables, &|| false)?;
    let columns = duckdb_column_records_to_completion(&scope, records.clone());
    let column_defaults = records
        .iter()
        .filter(|record| !record.is_generated)
        .filter_map(|record| {
            record
                .default_expr
                .clone()
                .map(|default| (record.name.clone(), default))
        })
        .collect();
    let generated_columns = records
        .iter()
        .filter(|record| record.is_generated)
        .filter_map(|record| {
            record.generated_expr.clone().map(|expression| {
                (
                    record.name.clone(),
                    fluxdb_core::GeneratedColumn {
                        expression,
                        // DuckDB 只有一种生成列模式，不区分 VIRTUAL/STORED。
                        stored: None,
                    },
                )
            })
        })
        .collect();
    let indexes = duckdb_load_indexes(&connection, &scope, &path.name, &|| false)?;
    let column_names: std::collections::BTreeSet<String> =
        records.iter().map(|record| record.name.clone()).collect();
    let index_attributes = indexes
        .iter()
        .map(|index| {
            (
                index.name.clone(),
                fluxdb_core::IndexAttributes {
                    index_type: index.index_type.clone(),
                    predicate: None,
                    has_expression: index
                        .columns
                        .iter()
                        .any(|column| !column_names.contains(column)),
                },
            )
        })
        .collect();
    let foreign_keys: Vec<ForeignKeyInfo> =
        duckdb_load_foreign_keys(&connection, &scope, &tables, &|| false)?
            .into_iter()
            .map(|(_, foreign_key)| foreign_key)
            .collect();
    let foreign_key_actions = foreign_keys
        .iter()
        .map(|foreign_key| {
            (
                foreign_key.name.clone(),
                fluxdb_core::ForeignKeyActions {
                    on_delete: None,
                    on_update: None,
                },
            )
        })
        .collect();
    let checks = duckdb_load_checks(&connection, &scope, &path.name, &|| false)?;
    let ddl = duckdb_load_ddl(&connection, &scope, &path.name, &|| false)?;
    let table_comment = duckdb_load_table_comment(&connection, &scope, &path.name, &|| false)?;
    Ok(TableDesignMetadata {
        columns,
        indexes,
        foreign_keys,
        triggers: Vec::new(),
        column_defaults,
        // DuckDB 自增由序列或应用侧生成，目录没有独立的 identity 标记。
        auto_increment_columns: Default::default(),
        generated_columns,
        index_attributes,
        foreign_key_actions,
        checks,
        checks_loaded: true,
        table_comment,
        ddl,
        details_loaded: true,
    })
}
