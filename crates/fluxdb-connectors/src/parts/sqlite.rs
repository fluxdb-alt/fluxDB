fn sqlite_connection_options(config: &ConnectionConfig) -> fluxdb_core::Result<SqliteConnectOptions> {
    let Endpoint::SqliteFile { path, read_only } = &config.endpoint else {
        return Err(Error::new(
            ErrorKind::Connection,
            "SQLite 连接需要数据库文件路径",
        ));
    };

    if path.as_os_str().is_empty() {
        return Err(Error::new(ErrorKind::Connection, "SQLite 文件路径不能为空"));
    }

    if path == Path::new(":memory:") {
        return Ok(SqliteConnectOptions::new().in_memory(true));
    }

    if *read_only && !path.exists() {
        return Err(Error::new(
            ErrorKind::Connection,
            "SQLite 只读连接要求文件已存在",
        ));
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        return Err(Error::new(
            ErrorKind::Connection,
            format!("SQLite 文件目录不存在：{}", parent.display()),
        ));
    }

    Ok(SqliteConnectOptions::new()
        .filename(path)
        .read_only(*read_only)
        .create_if_missing(!*read_only))
}

async fn sqlite_connect(config: &ConnectionConfig) -> fluxdb_core::Result<sqlx::SqliteConnection> {
    let options = sqlite_connection_options(config)?;
    let mut connection = options.connect().await.map_err(sqlite_error)?;
    for (database, path) in sqlite_attached_databases(config) {
        if !path.exists() {
            return Err(Error::new(
                ErrorKind::Connection,
                format!("SQLite 附加数据库不存在：{}", path.display()),
            ));
        }
        sqlx::query(&format!(
            "ATTACH DATABASE ? AS {}",
            fluxdb_core::SqliteDialect.quote_identifier(&database)
        ))
        .bind(path.to_string_lossy().to_string())
        .execute(&mut connection)
        .await
        .map_err(sqlite_error)?;
    }
    Ok(connection)
}

fn sqlite_database_for_path(path: &ObjectPath) -> &str {
    path.database.as_deref().unwrap_or("main")
}

fn sqlite_qualified_table(database: &str, table: &str) -> String {
    format!(
        "{}.{}",
        fluxdb_core::SqliteDialect.quote_identifier(database),
        fluxdb_core::SqliteDialect.quote_identifier(table)
    )
}

fn sqlite_list_objects(
    config: &ConnectionConfig,
    path: Option<&ObjectPath>,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    if config.kind != DatabaseKind::Sqlite {
        return Err(Error::new(ErrorKind::Connection, "连接类型不匹配"));
    }

    if path.is_none() {
        let mut objects = vec![database_object(config.id, "main")];
        objects.extend(
            sqlite_attached_databases(config)
                .into_iter()
                .map(|(database, _)| database_object(config.id, &database)),
        );
        return Ok(objects);
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let connect = tokio::time::timeout(Duration::from_secs(5), sqlite_connect(config)).await;
        let mut connection = match connect {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(Error::new(ErrorKind::Connection, "连接超时")),
        };

        let database = path.map(sqlite_database_for_path).unwrap_or("main");
        let rows = sqlx::query(&format!(
            r#"
            SELECT name, type
            FROM {}.sqlite_schema
            WHERE type IN ('table', 'view')
              AND name NOT LIKE 'sqlite_%'
            ORDER BY type, name
            "#,
            fluxdb_core::SqliteDialect.quote_identifier(database)
        ))
        .fetch_all(&mut connection)
        .await
        .map_err(sqlite_error)?;

        let mut objects = Vec::with_capacity(rows.len());
        for row in rows {
            let name: String = row.try_get("name").map_err(sqlite_error)?;
            let object_type: String = row.try_get("type").map_err(sqlite_error)?;
            let kind = if object_type == "view" {
                ObjectKind::View
            } else {
                ObjectKind::Table
            };

            objects.push(ObjectSummary {
                path: ObjectPath {
                    connection_id: config.id,
                    database: Some(database.to_string()),
                    schema: None,
                    name,
                    kind,
                },
                rows: None,
                size_bytes: None,
                modified_at: None,
                comment: None,
                stable: None,
            });
        }

        connection.close().await.map_err(sqlite_error)?;
        Ok(objects)
    })
}

fn sqlite_create_database(
    config: &ConnectionConfig,
    request: &CreateDatabaseRequest,
) -> fluxdb_core::Result<()> {
    if config.kind != DatabaseKind::Sqlite {
        return Err(Error::new(ErrorKind::Connection, "连接类型不支持新建数据库"));
    }
    if config.id != request.connection_id {
        return Err(Error::new(ErrorKind::Connection, "连接不匹配"));
    }
    if request.name.trim().is_empty() {
        return Err(Error::new(ErrorKind::Query, "数据库名称不能为空"));
    }
    if matches!(&config.endpoint, Endpoint::SqliteFile { read_only: true, .. }) {
        return Err(Error::new(ErrorKind::Permission, "只读 SQLite 连接不支持新建数据库"));
    }

    let path = request
        .path
        .as_ref()
        .ok_or_else(|| Error::new(ErrorKind::Connection, "SQLite 新建数据库需要文件路径"))?;
    if path.as_os_str().is_empty() || path == Path::new(":memory:") {
        return Err(Error::new(ErrorKind::Connection, "SQLite 文件路径不能为空"));
    }
    if path.exists() {
        return Err(Error::new(
            ErrorKind::Connection,
            format!("SQLite 文件已存在：{}", path.display()),
        ));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        return Err(Error::new(
            ErrorKind::Connection,
            format!("SQLite 文件目录不存在：{}", parent.display()),
        ));
    }

    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let connect = tokio::time::timeout(Duration::from_secs(5), options.connect()).await;
        let connection = match connect {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(sqlite_error(error)),
            Err(_) => return Err(Error::new(ErrorKind::Connection, "连接超时")),
        };
        connection.close().await.map_err(sqlite_error)
    })
}

/// 摘要列投影：SQLite 走客户端哈希，这里直接取原值（文本按 UTF-8、BLOB 按原始字节），
/// 避免依赖 sqlx 内置 SQLite 是否编译了 `sha3()`。
fn sqlite_select_expr_digest(column: &Column, digest_columns: &[String]) -> String {
    if digest_columns
        .iter()
        .any(|digest| digest.eq_ignore_ascii_case(&column.name))
    {
        let name = fluxdb_core::SqliteDialect.quote_identifier(&column.name);
        format!("{name} AS {name}")
    } else {
        sqlite_select_expr(column)
    }
}

/// 客户端摘要：文本按 UTF-8 字节、BLOB 按原始字节计算 SHA-256。
fn sqlite_digest_cell(row: &SqliteRow, column: &Column) -> CellValue {
    use sha2::{Digest, Sha256};
    let bytes = if let Ok(Some(text)) = row.try_get::<Option<String>, _>(column.name.as_str()) {
        text.into_bytes()
    } else if let Ok(Some(bytes)) = row.try_get::<Option<Vec<u8>>, _>(column.name.as_str()) {
        bytes
    } else {
        return CellValue::Null;
    };
    let digest = Sha256::digest(&bytes);
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    CellValue::Text(text)
}

fn sqlite_load_data(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
) -> fluxdb_core::Result<DataPage> {
    sqlite_load_data_with_expression(config, path, offset, limit, sort, filters, None, &[])
}

fn sqlite_load_data_digests(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    digest_columns: &[String],
) -> fluxdb_core::Result<DataPage> {
    sqlite_load_data_with_expression(
        config,
        path,
        offset,
        limit,
        sort,
        filters,
        None,
        digest_columns,
    )
}

fn sqlite_load_data_expression(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    expression: &fluxdb_core::FilterExpression,
) -> fluxdb_core::Result<DataPage> {
    sqlite_load_data_with_expression(
        config,
        path,
        offset,
        limit,
        sort,
        &[],
        Some(expression),
        &[],
    )
}

fn sqlite_load_data_with_expression(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    expression: Option<&fluxdb_core::FilterExpression>,
    digest_columns: &[String],
) -> fluxdb_core::Result<DataPage> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持数据读取"));
    }

    let pagination = Pagination::new(offset, limit);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let connect = tokio::time::timeout(Duration::from_secs(5), sqlite_connect(config)).await;
        let mut connection = match connect {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(Error::new(ErrorKind::Connection, "连接超时")),
        };

        let database = sqlite_database_for_path(path);
        let columns = sqlite_columns(&mut connection, database, &path.name).await?;
        let select_list = columns
            .iter()
            .map(|column| sqlite_select_expr_digest(column, digest_columns))
            .collect::<Vec<_>>()
            .join(", ");
        let mut builder = QueryBuilder::<Sqlite>::new(format!(
            "SELECT {select_list} FROM {}",
            sqlite_qualified_table(database, &path.name)
        ));
        if let Some(expression) = expression {
            if let Some(tree) = crate::filter_dialects::compile_filter_tree(
                DatabaseKind::Sqlite,
                expression,
                &columns,
            )
            .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))?
            {
                push_expression_where_clause(&mut builder, &tree, push_sqlite_filter_bind);
            }
        } else {
            push_data_where_clause(
                &mut builder,
                filters,
                &columns,
                |value| fluxdb_core::SqliteDialect.quote_identifier(value),
                push_sqlite_bind,
            );
        }
        builder.push(data_order_by_clause(
            sort,
            &columns,
            |value| fluxdb_core::SqliteDialect.quote_identifier(value),
        ));
        builder.push(" LIMIT ");
        builder.push_bind((pagination.limit + 1) as i64);
        builder.push(" OFFSET ");
        builder.push_bind(pagination.offset as i64);

        // 流式取行：与 MySQL 表浏览同一套预算规则，见 `collect_sqlx_page`。
        let stream = builder.build().fetch(&mut connection);
        let owner = fluxdb_core::table_content_owner(path);
        let digest_columns = digest_columns.to_vec();
        let (page, _read_rows) = collect_sqlx_page(
            stream,
            columns,
            pagination,
            0,
            &owner,
            move |row, _index, column| {
                // 摘要列由 SQL 端算成小写十六进制文本，直接按文本解码；
                // 其余列沿用表浏览的类型推断。
                if digest_columns
                    .iter()
                    .any(|digest| digest.eq_ignore_ascii_case(&column.name))
                {
                    return sqlite_digest_cell(row, column);
                }
                sqlite_cell_value(row, column)
            },
            sqlite_error,
        )
        .await?;
        connection.close().await.map_err(sqlite_error)?;
        Ok(page)
    })
}

fn push_sqlite_filter_bind(
    builder: &mut QueryBuilder<'_, Sqlite>,
    value: &fluxdb_core::FilterValue,
) {
    use fluxdb_core::FilterValue;
    match value {
        FilterValue::Null => {
            builder.push_bind(Option::<String>::None);
        }
        FilterValue::Text(value) => {
            builder.push_bind(value.clone());
        }
        FilterValue::Integer(value) => {
            builder.push_bind(*value);
        }
        FilterValue::Float(value) => {
            builder.push_bind(*value);
        }
        FilterValue::Boolean(value) => {
            builder.push_bind(*value);
        }
    }
}

/// 统计当前筛选条件下的总行数；只走计数查询，不读取数据行。
fn sqlite_count_data_expression(
    config: &ConnectionConfig,
    path: &ObjectPath,
    expression: &fluxdb_core::FilterExpression,
) -> fluxdb_core::Result<u64> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持统计行数"));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let connect = tokio::time::timeout(Duration::from_secs(5), sqlite_connect(config)).await;
        let mut connection = match connect {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(Error::new(ErrorKind::Connection, "连接超时")),
        };

        let database = sqlite_database_for_path(path);
        let columns = sqlite_columns(&mut connection, database, &path.name).await?;
        let table_name = sqlite_qualified_table(database, &path.name);
        let mut builder =
            QueryBuilder::<Sqlite>::new(format!("SELECT COUNT(*) AS row_count FROM {table_name}"));
        if let Some(tree) = crate::filter_dialects::compile_filter_tree(
            DatabaseKind::Sqlite,
            expression,
            &columns,
        )
        .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))?
        {
            push_expression_where_clause(&mut builder, &tree, push_sqlite_filter_bind);
        }
        let row = builder
            .build()
            .fetch_one(&mut connection)
            .await
            .map_err(sqlite_error)?;
        connection.close().await.map_err(sqlite_error)?;
        let count = row.try_get::<i64, _>("row_count").map_err(sqlite_error)?;
        Ok(count.max(0) as u64)
    })
}

fn sqlite_preview_data_export(
    config: &ConnectionConfig,
    path: &ObjectPath,
    fields: &[String],
    sort: &[SortSpec],
    filters: &[FilterSpec],
) -> fluxdb_core::Result<DataExportPreview> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持导出预览"));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let connect = tokio::time::timeout(Duration::from_secs(5), sqlite_connect(config)).await;
        let mut connection = match connect {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(Error::new(ErrorKind::Connection, "连接超时")),
        };

        let database = sqlite_database_for_path(path);
        let columns = sqlite_columns(&mut connection, database, &path.name).await?;
        let table_name = sqlite_qualified_table(database, &path.name);
        let mut builder =
            QueryBuilder::<Sqlite>::new(format!("SELECT COUNT(*) AS row_count FROM {table_name}"));
        push_data_where_clause(
            &mut builder,
            filters,
            &columns,
            |value| fluxdb_core::SqliteDialect.quote_identifier(value),
            push_sqlite_bind,
        );
        let row = builder
            .build()
            .fetch_one(&mut connection)
            .await
            .map_err(sqlite_error)?;
        connection.close().await.map_err(sqlite_error)?;
        let count = row.try_get::<i64, _>("row_count").map_err(sqlite_error)?;

        Ok(DataExportPreview {
            sql: data_export_preview_sql(
                &table_name,
                fields,
                sort,
                filters,
                &columns,
                |value| fluxdb_core::SqliteDialect.quote_identifier(value),
            ),
            row_count: count.max(0) as u64,
        })
    })
}

fn sqlite_completion_tables(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    filter: &str,
    limit: u64,
) -> fluxdb_core::Result<Vec<CompletionTable>> {
    sqlite_completion_tables_with_cancel(config, database, _schema, filter, limit, &|| false)
}

fn sqlite_completion_tables_with_cancel(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    filter: &str,
    limit: u64,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<CompletionTable>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let Some(mut connection) = await_with_cancel(sqlite_connect(config), should_cancel).await? else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "connect", "SQLite metadata connection cancelled");
            return Ok(Vec::new());
        };
        let database = database.unwrap_or("main");
        let rows = await_with_cancel(sqlx::query(&format!(
            r#"
            SELECT name, type
            FROM {}.sqlite_schema
            WHERE type IN ('table', 'view')
              AND name NOT LIKE 'sqlite_%'
              AND LOWER(name) LIKE ?
              ESCAPE '\'
            ORDER BY type, name
            LIMIT ?
            "#,
            fluxdb_core::SqliteDialect.quote_identifier(database)
        ))
        .bind(completion_fuzzy_like_pattern(filter))
        .bind(limit as i64)
        .fetch_all(&mut connection)
        , should_cancel)
        .await
        .map_err(sqlite_error)?;
        let Some(rows) = rows else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "tables", "SQLite metadata query cancelled");
            drop(connection);
            return Ok(Vec::new());
        };
        connection.close().await.map_err(sqlite_error)?;

        rows.into_iter()
            .map(|row| {
                let name: String = row.try_get("name").map_err(sqlite_error)?;
                let object_type: String = row.try_get("type").map_err(sqlite_error)?;
                Ok(CompletionTable {
                    database: Some(database.to_string()),
                    schema: None,
                    name,
                    kind: if object_type == "view" {
                        ObjectKind::View
                    } else {
                        ObjectKind::Table
                    },
                    comment: None,
                })
            })
            .collect()
    })
}

fn sqlite_completion_columns(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    table: &str,
) -> fluxdb_core::Result<Vec<CompletionColumn>> {
    sqlite_completion_columns_with_cancel(config, database, _schema, table, &|| false)
}

fn sqlite_completion_columns_with_cancel(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    table: &str,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<CompletionColumn>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let Some(mut connection) = await_with_cancel(sqlite_connect(config), should_cancel).await? else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "connect", "SQLite metadata connection cancelled");
            return Ok(Vec::new());
        };
        let columns = await_with_cancel(
            sqlite_columns(&mut connection, database.unwrap_or("main"), table),
            should_cancel,
        )
        .await?;
        let Some(columns) = columns else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "columns", table = %table, "SQLite metadata query cancelled");
            drop(connection);
            return Ok(Vec::new());
        };
        connection.close().await.map_err(sqlite_error)?;
        Ok(columns_to_completion(database, None, table, columns))
    })
}

fn sqlite_completion_columns_for_tables(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    tables: &[String],
) -> fluxdb_core::Result<Vec<CompletionColumn>> {
    sqlite_completion_columns_for_tables_with_cancel(config, database, _schema, tables, &|| false)
}

fn sqlite_completion_columns_for_tables_with_cancel(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    tables: &[String],
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<CompletionColumn>> {
    if tables.is_empty() {
        return Ok(Vec::new());
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let Some(mut connection) = await_with_cancel(sqlite_connect(config), should_cancel).await? else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "connect", "SQLite metadata connection cancelled");
            return Ok(Vec::new());
        };
        let database = database.unwrap_or("main");
        let mut result = Vec::new();
        for table in tables {
            if should_cancel() {
                drop(connection);
                return Ok(Vec::new());
            }
            let columns = await_with_cancel(sqlite_columns(&mut connection, database, table), should_cancel)
                .await?;
            let Some(columns) = columns else {
                tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "columns_batch", "SQLite metadata query cancelled");
                drop(connection);
                return Ok(Vec::new());
            };
            result.extend(columns_to_completion(Some(database), None, table, columns));
        }
        connection.close().await.map_err(sqlite_error)?;
        Ok(result)
    })
}

fn sqlite_completion_triggers(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    filter: &str,
    limit: u64,
) -> fluxdb_core::Result<Vec<CompletionTrigger>> {
    sqlite_completion_triggers_with_cancel(config, database, _schema, filter, limit, &|| false)
}

fn sqlite_completion_triggers_with_cancel(
    config: &ConnectionConfig,
    database: Option<&str>,
    _schema: Option<&str>,
    filter: &str,
    limit: u64,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<CompletionTrigger>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let Some(mut connection) = await_with_cancel(sqlite_connect(config), should_cancel).await? else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "connect", "SQLite metadata connection cancelled");
            return Ok(Vec::new());
        };
        let database = database.unwrap_or("main");
        let rows = await_with_cancel(sqlx::query(&format!(
            r#"
            SELECT name, tbl_name
            FROM {}.sqlite_schema
            WHERE type = 'trigger'
              AND LOWER(name) LIKE ?
              ESCAPE '\'
            ORDER BY name
            LIMIT ?
            "#,
            fluxdb_core::SqliteDialect.quote_identifier(database)
        ))
        .bind(completion_fuzzy_like_pattern(filter))
        .bind(limit as i64)
        .fetch_all(&mut connection)
        , should_cancel)
        .await
        .map_err(sqlite_error)?;
        let Some(rows) = rows else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "triggers", "SQLite metadata query cancelled");
            drop(connection);
            return Ok(Vec::new());
        };
        connection.close().await.map_err(sqlite_error)?;

        rows.into_iter()
            .map(|row| {
                Ok(CompletionTrigger {
                    schema: None,
                    name: row.try_get("name").map_err(sqlite_error)?,
                    table: row.try_get("tbl_name").ok(),
                })
            })
            .collect()
    })
}

fn sqlite_load_cell_binary(
    config: &ConnectionConfig,
    path: &ObjectPath,
    identity: &fluxdb_core::RowIdentity,
    column: &str,
) -> fluxdb_core::Result<Vec<u8>> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "仅表和视图支持二进制读取",
        ));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let connect = tokio::time::timeout(Duration::from_secs(5), sqlite_connect(config)).await;
        let mut connection = match connect {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(Error::new(ErrorKind::Connection, "连接超时")),
        };

        let database = sqlite_database_for_path(path);
        let columns = sqlite_columns(&mut connection, database, &path.name).await?;
        ensure_column_exists(column, &columns)?;
        let mut builder = QueryBuilder::<Sqlite>::new(format!(
            "SELECT {} FROM {}",
            fluxdb_core::SqliteDialect.quote_identifier(column),
            sqlite_qualified_table(database, &path.name)
        ));
        push_sqlite_identity_where(&mut builder, identity, &columns)?;
        builder.push(" LIMIT 1");
        let row = builder
            .build()
            .fetch_one(&mut connection)
            .await
            .map_err(sqlite_error)?;
        connection.close().await.map_err(sqlite_error)?;
        row.try_get::<Option<Vec<u8>>, _>(0)
            .map_err(sqlite_error)?
            .ok_or_else(|| Error::new(ErrorKind::Query, "二进制单元格为 NULL"))
    })
}

fn sqlite_load_cell_text(
    config: &ConnectionConfig,
    path: &ObjectPath,
    identity: &fluxdb_core::RowIdentity,
    column: &str,
) -> fluxdb_core::Result<String> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "仅表和视图支持文本读取",
        ));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let connect = tokio::time::timeout(Duration::from_secs(5), sqlite_connect(config)).await;
        let mut connection = match connect {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(Error::new(ErrorKind::Connection, "连接超时")),
        };

        let database = sqlite_database_for_path(path);
        let columns = sqlite_columns(&mut connection, database, &path.name).await?;
        ensure_column_exists(column, &columns)?;
        let mut builder = QueryBuilder::<Sqlite>::new(format!(
            "SELECT {} FROM {}",
            fluxdb_core::SqliteDialect.quote_identifier(column),
            sqlite_qualified_table(database, &path.name)
        ));
        push_sqlite_identity_where(&mut builder, identity, &columns)?;
        builder.push(" LIMIT 1");
        let row = builder
            .build()
            .fetch_one(&mut connection)
            .await
            .map_err(sqlite_error)?;
        connection.close().await.map_err(sqlite_error)?;
        row.try_get::<Option<String>, _>(0)
            .map_err(sqlite_error)?
            .ok_or_else(|| Error::new(ErrorKind::Query, "文本单元格为 NULL"))
    })
}

fn sqlite_apply_changes(
    config: &ConnectionConfig,
    changes: &DataChangeSet,
) -> fluxdb_core::Result<()> {
    validate_data_changes(changes)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let mut connection = sqlite_connect(config).await?;
        let result = async {
            let database = sqlite_database_for_path(&changes.object);
            let columns = sqlite_columns(&mut connection, database, &changes.object.name).await?;
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut connection)
                .await
                .map_err(sqlite_error)?;
            sqlite_apply_deletes(&mut connection, database, changes, &columns).await?;
            sqlite_apply_updates(&mut connection, database, changes, &columns).await?;
            sqlite_apply_inserts(&mut connection, database, changes, &columns).await?;
            sqlx::query("COMMIT")
                .execute(&mut connection)
                .await
                .map_err(|error| {
                    // 服务端回错误报文 = 已确定未提交；IO 断连 = 提交是否生效未知。
                    let unknown = !matches!(error, sqlx::Error::Database(_));
                    let error = sqlite_error(error);
                    if unknown {
                        error.mark_outcome_unknown("提交 SQLite 事务")
                    } else {
                        error
                    }
                })?;
            Ok(())
        }
        .await;

        if result.is_err() {
            let _ = sqlx::query("ROLLBACK").execute(&mut connection).await;
        }
        connection.close().await.map_err(sqlite_error)?;
        result
    })
}

async fn sqlite_apply_inserts(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    changes: &DataChangeSet,
    columns: &[Column],
) -> fluxdb_core::Result<()> {
    let table_name = sqlite_qualified_table(database, &changes.object.name);
    for row in &changes.inserts {
        let insert_values = non_null_insert_values(row, columns)?;
        if insert_values.is_empty() {
            sqlx::query(&format!("INSERT INTO {table_name} DEFAULT VALUES"))
                .execute(&mut *connection)
                .await
                .map_err(sqlite_error)?;
            continue;
        }

        let mut builder = QueryBuilder::<Sqlite>::new(format!("INSERT INTO {table_name} ("));
        push_insert_column_list(&mut builder, &insert_values, |value| fluxdb_core::SqliteDialect.quote_identifier(value));
        builder.push(") VALUES (");
        for (index, (_, value)) in insert_values.iter().enumerate() {
            if index > 0 {
                builder.push(", ");
            }
            push_sqlite_bind(&mut builder, *value);
        }
        builder.push(")");
        builder
            .build()
            .execute(&mut *connection)
            .await
            .map_err(sqlite_error)?;
    }

    Ok(())
}

async fn sqlite_apply_updates(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    changes: &DataChangeSet,
    columns: &[Column],
) -> fluxdb_core::Result<()> {
    let table_name = sqlite_qualified_table(database, &changes.object.name);
    for update in &changes.updates {
        if update.cells.is_empty() {
            continue;
        }
        validate_identity(&update.identity, columns)?;
        for cell in &update.cells {
            ensure_column_exists(&cell.column, columns)?;
        }

        let (plain, streamed) = split_update_cells(update);
        if !plain.is_empty() {
            let mut builder = QueryBuilder::<Sqlite>::new(format!("UPDATE {table_name} SET "));
            for (index, cell) in plain.iter().enumerate() {
                if index > 0 {
                    builder.push(", ");
                }
                builder
                    .push(fluxdb_core::SqliteDialect.quote_identifier(&cell.column))
                    .push(" = ");
                push_sqlite_bind(&mut builder, cell.value.placeholder());
            }
            push_sqlite_identity_where(&mut builder, &update.identity, columns)?;
            builder
                .build()
                .execute(&mut *connection)
                .await
                .map_err(sqlite_error)?;
        }

        // 流式大字段：清空后按块追加，每块一条 UPDATE。
        //
        // 关键坑：SQLite 的 `||` 在任一操作数不是 TEXT 时返回 TEXT，
        // `x'' || ?blob` 会用 TEXT 类型写回 BLOB 列（值看似正确，typeof 已变）。
        // 必须用 `CAST(... AS BLOB)` 把结果转回 blob，否则二进制内容会被当成文本服务。
        // 文本走 `COALESCE(c,'') || ?`，二进制必须 `CAST(... AS BLOB)`：
        // SQLite 的 `||` 在任一操作数不是 TEXT 时返回 TEXT，BLOB 列会被改类型。
        for (cell, stream) in streamed {
            let quoted = fluxdb_core::SqliteDialect.quote_identifier(&cell.column);
            let empty = if stream.is_text() { "''" } else { "x''" };
            let mut clear = QueryBuilder::<Sqlite>::new(format!(
                "UPDATE {table_name} SET {quoted} = {empty}"
            ));
            push_sqlite_identity_where(&mut clear, &update.identity, columns)?;
            let affected = clear
                .build()
                .execute(&mut *connection)
                .await
                .map_err(sqlite_error)?
                .rows_affected();
            require_single_streamed_row(affected, &cell.column)?;

            let mut offset = 0u64;
            while let Some(bytes) = streamed_chunk_at(stream, offset)? {
                offset += bytes.len() as u64;
                let mut builder = if stream.is_text() {
                    let text = String::from_utf8(bytes).map_err(|_| {
                        Error::new(
                            ErrorKind::Unsupported,
                            "待写入文本不是合法的 UTF-8，已取消提交",
                        )
                    })?;
                    let mut builder = QueryBuilder::<Sqlite>::new(format!(
                        "UPDATE {table_name} SET {quoted} = COALESCE({quoted}, '') || "
                    ));
                    builder.push_bind(text);
                    builder
                } else {
                    let mut builder = QueryBuilder::<Sqlite>::new(format!(
                        "UPDATE {table_name} SET {quoted} = CAST(COALESCE({quoted}, x'') || "
                    ));
                    builder.push_bind(bytes);
                    builder.push(" AS BLOB)");
                    builder
                };
                push_sqlite_identity_where(&mut builder, &update.identity, columns)?;
                builder
                    .build()
                    .execute(&mut *connection)
                    .await
                    .map_err(sqlite_error)?
                    .rows_affected()
                    .eq(&1)
                    .then_some(())
                    .ok_or_else(|| streamed_row_lost_error(&cell.column))?;
            }
        }
    }

    Ok(())
}

async fn sqlite_apply_deletes(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    changes: &DataChangeSet,
    columns: &[Column],
) -> fluxdb_core::Result<()> {
    let table_name = sqlite_qualified_table(database, &changes.object.name);
    for identity in &changes.deletes {
        validate_identity(identity, columns)?;

        let mut builder = QueryBuilder::<Sqlite>::new(format!("DELETE FROM {table_name}"));
        push_sqlite_identity_where(&mut builder, identity, columns)?;
        builder
            .build()
            .execute(&mut *connection)
            .await
            .map_err(sqlite_error)?;
    }

    Ok(())
}

async fn sqlite_columns(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<Vec<Column>> {
    // `table_info` 不返回生成列；`table_xinfo` 用 hidden 标记：
    // 0=普通列，1=虚拟表隐藏列，2/3=生成列（VIRTUAL/STORED）。
    // 生成列可查询、应展示；虚拟表隐藏列不可查询，跳过。
    let rows = sqlx::query(&format!(
        "PRAGMA {}.table_xinfo({})",
        fluxdb_core::SqliteDialect.quote_identifier(database),
        sqlite_quote_string(table)
    ))
        .fetch_all(connection)
        .await
        .map_err(sqlite_error)?;

    Ok(rows
        .into_iter()
        .filter(|row| row.try_get::<i64, _>("hidden").map(|h| h != 1).unwrap_or(true))
        .map(|row| {
            let name: String = row.try_get("name").map_err(sqlite_error)?;
            let type_name: String = row.try_get("type").map_err(sqlite_error)?;
            let not_null: i64 = row.try_get("notnull").map_err(sqlite_error)?;
            let pk: i64 = row.try_get("pk").map_err(sqlite_error)?;
            Ok(Column {
                name,
                type_name: Some(type_name).filter(|value| !value.is_empty()),
                nullable: not_null == 0,
                primary_key: pk > 0,
                comment: None,
            })
        })
        .collect::<fluxdb_core::Result<Vec<_>>>()?)
}

/// 从建表 DDL 解析生成列：`table_xinfo.hidden` 只标记是否生成列，表达式只在 DDL 里。
/// 复用工作区已有的 sqlparser，避免手写括号/引号切分漏掉表达式里的逗号或引号。
/// DDL 解析失败时返回空表：生成列仍会被列出，只是没有表达式。
fn sqlite_parse_generated_columns(ddl: &str) -> BTreeMap<String, fluxdb_core::GeneratedColumn> {
    use sqlparser::ast::{ColumnOption, GeneratedExpressionMode, Statement};
    use sqlparser::dialect::SQLiteDialect;
    use sqlparser::parser::Parser;

    let Ok(statements) = Parser::parse_sql(&SQLiteDialect {}, ddl) else {
        return BTreeMap::new();
    };
    let [Statement::CreateTable(created)] = statements.as_slice() else {
        return BTreeMap::new();
    };
    created
        .columns
        .iter()
        .filter_map(|definition| {
            let (expression, mode) = definition.options.iter().find_map(|option| {
                match &option.option {
                    ColumnOption::Generated {
                        generation_expr: Some(expr),
                        generation_expr_mode,
                        ..
                    } => Some((expr, generation_expr_mode)),
                    _ => None,
                }
            })?;
            Some((
                definition.name.value.clone(),
                fluxdb_core::GeneratedColumn {
                    expression: expression.to_string(),
                    stored: Some(matches!(mode, Some(GeneratedExpressionMode::Stored))),
                },
            ))
        })
        .collect()
}

/// 读取列默认表达式（`PRAGMA table_info.dflt_value`）；无默认值的列不出现在结果里。
async fn sqlite_load_column_defaults(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<BTreeMap<String, String>> {
    let rows = sqlx::query(&format!(
        "PRAGMA {}.table_info({})",
        fluxdb_core::SqliteDialect.quote_identifier(database),
        sqlite_quote_string(table)
    ))
    .fetch_all(connection)
    .await
    .map_err(sqlite_error)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let name: String = row.try_get("name").ok()?;
            let default: Option<String> = row.try_get("dflt_value").ok()?;
            default.map(|value| (name, value))
        })
        .collect())
}

fn sqlite_indexes(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<Vec<IndexInfo>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let mut connection = sqlite_connect(config).await?;
        let database = sqlite_database_for_path(path);
        let (indexes, _) = sqlite_load_indexes(&mut connection, database, &path.name).await?;
        connection.close().await.map_err(sqlite_error)?;
        Ok(indexes)
    })
}

/// 索引行 → `IndexInfo` + 结构同步附加属性。
///
/// 表达式索引在 `index_info` 里列名为 NULL：用 `index_xinfo` 的顺序占位无法还原表达式，
/// 标记 `has_expression` 让结构同步跳过，避免生成不完整索引。
async fn sqlite_load_indexes(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<(
    Vec<IndexInfo>,
    BTreeMap<String, fluxdb_core::IndexAttributes>,
)> {
    let sql = format!(
        "PRAGMA {}.index_list({})",
        fluxdb_core::SqliteDialect.quote_identifier(database),
        sqlite_quote_string(table)
    );
    let rows = sqlx::query(&sql)
        .fetch_all(&mut *connection)
        .await
        .map_err(sqlite_error)?;
    let mut indexes = Vec::with_capacity(rows.len());
    let mut attributes = BTreeMap::new();
    for row in rows {
        let name: String = row.try_get("name").map_err(sqlite_error)?;
        let unique: i64 = row.try_get("unique").map_err(sqlite_error)?;
        let origin: String = row.try_get("origin").map_err(sqlite_error)?;
        let partial: i64 = row.try_get("partial").map_err(sqlite_error)?;
        let info_sql = format!(
            "PRAGMA {}.index_info({})",
            fluxdb_core::SqliteDialect.quote_identifier(database),
            sqlite_quote_string(&name)
        );
        let info_rows = sqlx::query(&info_sql)
            .fetch_all(&mut *connection)
            .await
            .map_err(sqlite_error)?;
        let mut columns = Vec::with_capacity(info_rows.len());
        let mut has_expression = false;
        for info_row in info_rows {
            match info_row.try_get::<Option<String>, _>("name") {
                Ok(Some(column)) => columns.push(column),
                // 表达式索引没有列名，无法按名重建。
                Ok(None) => has_expression = true,
                Err(error) => return Err(sqlite_error(error)),
            }
        }
        // origin（c/u/pk）不是访问方法，且部分索引的 predicate 无法从 PRAGMA 还原；
        // 结构同步据此不做索引类型 / predicate 比对，避免生成丢掉 WHERE 的 DROP+CREATE。
        attributes.insert(
            name.clone(),
            fluxdb_core::IndexAttributes {
                index_type: None,
                predicate: None,
                has_expression,
            },
        );
        indexes.push(IndexInfo {
            name,
            columns,
            is_unique: unique != 0,
            is_primary: origin == "pk",
            index_type: Some(if partial != 0 { "PARTIAL" } else { &origin }.to_string()),
            comment: None,
        });
    }
    Ok((indexes, attributes))
}

fn sqlite_foreign_keys(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<Vec<ForeignKeyInfo>> {
    sqlite_foreign_keys_with_cancel(config, path, &|| false)
}

fn sqlite_foreign_keys_with_cancel(
    config: &ConnectionConfig,
    path: &ObjectPath,
    should_cancel: &dyn Fn() -> bool,
) -> fluxdb_core::Result<Vec<ForeignKeyInfo>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let Some(mut connection) = await_with_cancel(sqlite_connect(config), should_cancel).await? else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "connect", "SQLite metadata connection cancelled");
            return Ok(Vec::new());
        };
        let sql = format!(
            "PRAGMA {}.foreign_key_list({})",
            fluxdb_core::SqliteDialect.quote_identifier(sqlite_database_for_path(path)),
            sqlite_quote_string(&path.name)
        );
        let rows = await_with_cancel(sqlx::query(&sql).fetch_all(&mut connection), should_cancel)
            .await
            .map_err(sqlite_error)?;
        let Some(rows) = rows else {
            tracing::debug!(target: "fluxdb_connectors", op = "metadata_cancel", kind = "foreign_keys", table = %path.name, "SQLite metadata query cancelled");
            drop(connection);
            return Ok(Vec::new());
        };
        connection.close().await.map_err(sqlite_error)?;

        rows.into_iter()
            .map(|row| {
                let id: i64 = row.try_get("id").map_err(sqlite_error)?;
                Ok(ForeignKeyInfo {
                    name: format!("fk_{id}"),
                    column: row.try_get("from").map_err(sqlite_error)?,
                    ref_schema: None,
                    ref_table: row.try_get("table").map_err(sqlite_error)?,
                    ref_column: row.try_get("to").map_err(sqlite_error)?,
                    columns: Vec::new(),
                    ref_columns: Vec::new(),
                })
            })
            .collect()
    })
}

async fn sqlite_load_foreign_keys(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<(
    Vec<ForeignKeyInfo>,
    BTreeMap<String, fluxdb_core::ForeignKeyActions>,
)> {
    let sql = format!(
        "PRAGMA {}.foreign_key_list({})",
        fluxdb_core::SqliteDialect.quote_identifier(database),
        sqlite_quote_string(table)
    );
    let rows = sqlx::query(&sql)
        .fetch_all(&mut *connection)
        .await
        .map_err(sqlite_error)?;
    let mut keys = Vec::with_capacity(rows.len());
    let mut actions = BTreeMap::new();
    for row in rows {
        let id: i64 = row.try_get("id").map_err(sqlite_error)?;
        let name = format!("fk_{id}");
        actions.insert(
            name.clone(),
            fluxdb_core::ForeignKeyActions {
                on_delete: row.try_get("on_delete").ok(),
                on_update: row.try_get("on_update").ok(),
            },
        );
        keys.push(ForeignKeyInfo {
            name,
            column: row.try_get("from").map_err(sqlite_error)?,
            ref_schema: None,
            ref_table: row.try_get("table").map_err(sqlite_error)?,
            ref_column: row.try_get("to").map_err(sqlite_error)?,
            columns: Vec::new(),
            ref_columns: Vec::new(),
        });
    }
    Ok((keys, actions))
}

fn sqlite_triggers(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<Vec<TriggerInfo>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let mut connection = sqlite_connect(config).await?;
        let triggers =
            sqlite_load_triggers(&mut connection, sqlite_database_for_path(path), &path.name)
                .await?;
        connection.close().await.map_err(sqlite_error)?;
        Ok(triggers)
    })
}

async fn sqlite_load_triggers(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<Vec<TriggerInfo>> {
    let rows = sqlx::query(&format!(
        r#"
        SELECT name, sql
        FROM {}.sqlite_schema
        WHERE type = 'trigger' AND tbl_name = ?
        ORDER BY name
        "#,
        fluxdb_core::SqliteDialect.quote_identifier(database)
    ))
    .bind(table)
    .fetch_all(&mut *connection)
    .await
    .map_err(sqlite_error)?;

    rows.into_iter()
        .map(|row| {
            let sql: String = row.try_get("sql").map_err(sqlite_error)?;
            Ok(TriggerInfo {
                name: row.try_get("name").map_err(sqlite_error)?,
                event: sqlite_trigger_word(&sql, &["INSERT", "UPDATE", "DELETE"]),
                timing: sqlite_trigger_word(&sql, &["BEFORE", "AFTER", "INSTEAD OF"]),
                body: sqlite_trigger_body(&sql),
            })
        })
        .collect()
}

fn sqlite_table_ddl(config: &ConnectionConfig, path: &ObjectPath) -> fluxdb_core::Result<String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let mut connection = sqlite_connect(config).await?;
        let ddl =
            sqlite_load_table_ddl(&mut connection, sqlite_database_for_path(path), &path.name)
                .await?;
        connection.close().await.map_err(sqlite_error)?;
        Ok(ddl)
    })
}

async fn sqlite_load_table_ddl(
    connection: &mut sqlx::SqliteConnection,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<String> {
    let row: Option<(String,)> = sqlx::query_as(&format!(
        "SELECT sql FROM {}.sqlite_schema WHERE type IN ('table', 'view') AND name = ?",
        fluxdb_core::SqliteDialect.quote_identifier(database)
    ))
    .bind(table)
    .fetch_optional(&mut *connection)
    .await
    .map_err(sqlite_error)?;
    row.map(|row| row.0)
        .ok_or_else(|| Error::new(ErrorKind::Query, "表 DDL 不存在"))
}

/// 设计表专用快照：SQLite 虽为本地文件，也避免重复打开与重复 PRAGMA。
fn sqlite_load_table_design_metadata(
    config: &ConnectionConfig,
    path: &ObjectPath,
) -> fluxdb_core::Result<fluxdb_core::TableDesignMetadata> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;

    runtime.block_on(async {
        let mut connection = sqlite_connect(config).await?;
        let database = sqlite_database_for_path(path);
        let columns = sqlite_columns(&mut connection, database, &path.name).await?;
        let (indexes, index_attributes) =
            sqlite_load_indexes(&mut connection, database, &path.name).await?;
        let (foreign_keys, foreign_key_actions) =
            sqlite_load_foreign_keys(&mut connection, database, &path.name).await?;
        let triggers = sqlite_load_triggers(&mut connection, database, &path.name).await?;
        let column_defaults =
            sqlite_load_column_defaults(&mut connection, database, &path.name).await?;
        let ddl = sqlite_load_table_ddl(&mut connection, database, &path.name).await?;
        connection.close().await.map_err(sqlite_error)?;
        Ok(fluxdb_core::TableDesignMetadata {
            columns: columns_to_completion(path.database.as_deref(), None, &path.name, columns),
            indexes,
            foreign_keys,
            triggers,
            column_defaults,
            // SQLite 的自增由 INTEGER PRIMARY KEY 隐式承担，没有独立属性可读。
            auto_increment_columns: Default::default(),
            // 生成列表达式只存在于建表 DDL，从 DDL 解析。
            generated_columns: sqlite_parse_generated_columns(&ddl),
            index_attributes,
            foreign_key_actions,
            checks: Vec::new(),
            // SQLite 没有 check 约束目录；CHECK 只存在于建表 SQL 文本里，不做推断。
            checks_loaded: false,
            table_comment: None,
            ddl,
            details_loaded: true,
        })
    })
}

fn sqlite_trigger_body(sql: &str) -> Option<String> {
    let upper = sql.to_ascii_uppercase();
    let begin = upper.find("BEGIN")?;
    Some(sql[begin..].trim().trim_end_matches(';').to_string())
}

#[cfg(test)]
mod sqlite_generated_column_tests {
    use super::*;

    #[test]
    fn generated_columns_are_listed_with_expressions_and_modes() {
        let ddl = "CREATE TABLE test (id INTEGER PRIMARY KEY NOT NULL, \
                   doubled INTEGER AS (id * 2) STORED, \
                   label TEXT GENERATED ALWAYS AS ('#' || id), body TEXT)";
        let generated = sqlite_parse_generated_columns(ddl);
        assert_eq!(
            generated["doubled"],
            fluxdb_core::GeneratedColumn {
                expression: "id * 2".into(),
                stored: Some(true),
            }
        );
        assert_eq!(
            generated["label"],
            fluxdb_core::GeneratedColumn {
                expression: "'#' || id".into(),
                stored: Some(false),
            }
        );
        assert!(!generated.contains_key("id"));
        assert!(!generated.contains_key("body"));
    }

    #[test]
    fn unparseable_ddl_returns_empty_generated_map() {
        assert!(sqlite_parse_generated_columns("not sql").is_empty());
    }

    #[test]
    fn table_xinfo_lists_generated_columns_but_skips_virtual_table_hidden() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-sqlite-generated-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.db");
        let output = std::process::Command::new("sqlite3")
            .arg(&path)
            .arg("CREATE TABLE test(id INTEGER PRIMARY KEY, price REAL, total REAL AS (price*1.13) STORED);")
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

        let config = ConnectionConfig {
            id: ConnectionId(1),
            name: "test".into(),
            kind: DatabaseKind::Sqlite,
            endpoint: Endpoint::SqliteFile { path: path.clone(), read_only: false },
            options: BTreeMap::new(),
            redis_profile: None,
            mysql_profile: None,
            postgres_profile: None,
            dameng_profile: None,
            sqlserver_profile: None,
            mongo_profile: None,
            oracle_profile: None,
        };
        let connector = SqliteConnector::with_config(config);
        let object = ObjectPath {
            connection_id: ConnectionId(1),
            database: Some("main".into()),
            schema: None,
            name: "test".into(),
            kind: ObjectKind::Table,
        };
        let metadata = connector.load_table_design_metadata(&object).unwrap();
        let names: Vec<_> = metadata.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "price", "total"]);
        assert_eq!(
            metadata.generated_columns["total"],
            fluxdb_core::GeneratedColumn {
                expression: "price * 1.13".into(),
                stored: Some(true),
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
