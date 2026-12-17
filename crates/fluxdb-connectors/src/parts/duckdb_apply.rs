// DuckDB 表数据编辑提交。
//
// 与其它关系库一致：删 → 更新 → 插入在单事务内执行，任何一步失败整体回滚。
// 标识符经 DuckDB 方言引用，值一律参数绑定；大字段流式写入暂不支持，入口显式拒绝。

fn duckdb_bind_cell(value: &CellValue) -> fluxdb_core::Result<duckdb::types::Value> {
    use duckdb::types::Value;
    match value {
        CellValue::Null => Ok(Value::Null),
        CellValue::Bool(value) => Ok(Value::Boolean(*value)),
        CellValue::I64(value) => Ok(Value::BigInt(*value)),
        CellValue::F64(value) => Ok(Value::Double(*value)),
        CellValue::Text(value) | CellValue::Json(value) => Ok(Value::Text(value.clone())),
        CellValue::Bytes(value) => Ok(Value::Blob(value.clone())),
        CellValue::BinarySummary(_) => Err(Error::new(
            ErrorKind::Unsupported,
            "行身份或写入值包含未完整加载的大字段，无法安全写入",
        )),
        CellValue::TruncatedText { .. } | CellValue::LargeValue(_) => Err(Error::new(
            ErrorKind::Unsupported,
            "提交包含只加载了预览的内容，请先加载完整值再保存",
        )),
    }
}

fn duckdb_push_identity_where(
    sql: &mut String,
    params: &mut Vec<duckdb::types::Value>,
    identity: &fluxdb_core::RowIdentity,
    columns: &[Column],
) -> fluxdb_core::Result<()> {
    validate_identity(identity, columns)?;
    sql.push_str(" WHERE ");
    for (index, (column, value)) in identity.values.iter().enumerate() {
        if index > 0 {
            sql.push_str(" AND ");
        }
        sql.push_str(&fluxdb_core::DuckDbDialect.quote_identifier(column));
        if matches!(value, CellValue::Null) {
            sql.push_str(" IS NULL");
        } else {
            sql.push_str(" = ?");
            params.push(duckdb_bind_cell(value)?);
        }
    }
    Ok(())
}

fn duckdb_apply_inserts(
    connection: &Connection,
    table: &str,
    changes: &DataChangeSet,
    columns: &[Column],
) -> fluxdb_core::Result<()> {
    let quote = |value: &str| fluxdb_core::DuckDbDialect.quote_identifier(value);
    for row in &changes.inserts {
        let insert_values = non_null_insert_values(row, columns)?;
        if insert_values.is_empty() {
            connection
                .execute(&format!("INSERT INTO {table} DEFAULT VALUES"), [])
                .map_err(duckdb_error)?;
            continue;
        }
        let mut sql = format!("INSERT INTO {table} (");
        let mut params = Vec::with_capacity(insert_values.len());
        for (index, (column, value)) in insert_values.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&quote(&column.name));
            params.push(duckdb_bind_cell(value)?);
        }
        sql.push_str(") VALUES (");
        for index in 0..params.len() {
            if index > 0 {
                sql.push_str(", ");
            }
            sql.push('?');
        }
        sql.push(')');
        connection
            .execute(&sql, duckdb::params_from_iter(params.iter()))
            .map_err(duckdb_error)?;
    }
    Ok(())
}

fn duckdb_apply_updates(
    connection: &Connection,
    table: &str,
    changes: &DataChangeSet,
    columns: &[Column],
) -> fluxdb_core::Result<()> {
    let quote = |value: &str| fluxdb_core::DuckDbDialect.quote_identifier(value);
    for update in &changes.updates {
        if update.cells.is_empty() {
            continue;
        }
        validate_identity(&update.identity, columns)?;
        for cell in &update.cells {
            ensure_column_exists(&cell.column, columns)?;
        }
        let (plain, _streamed) = split_update_cells(update);
        let mut sql = format!("UPDATE {table} SET ");
        let mut params = Vec::with_capacity(plain.len() + update.identity.values.len());
        for (index, cell) in plain.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&quote(&cell.column));
            sql.push_str(" = ?");
            params.push(duckdb_bind_cell(cell.value.placeholder())?);
        }
        duckdb_push_identity_where(&mut sql, &mut params, &update.identity, columns)?;
        connection
            .execute(&sql, duckdb::params_from_iter(params.iter()))
            .map_err(duckdb_error)?;
    }
    Ok(())
}

fn duckdb_apply_deletes(
    connection: &Connection,
    table: &str,
    changes: &DataChangeSet,
    columns: &[Column],
) -> fluxdb_core::Result<()> {
    for identity in &changes.deletes {
        let mut sql = format!("DELETE FROM {table}");
        let mut params = Vec::with_capacity(identity.values.len());
        duckdb_push_identity_where(&mut sql, &mut params, identity, columns)?;
        connection
            .execute(&sql, duckdb::params_from_iter(params.iter()))
            .map_err(duckdb_error)?;
    }
    Ok(())
}

fn duckdb_apply_changes(
    config: &ConnectionConfig,
    changes: &DataChangeSet,
) -> fluxdb_core::Result<()> {
    validate_data_changes(changes)?;
    reject_streamed_values(changes)?;
    let connection = duckdb_open(config)?;
    let table = duckdb_qualified_table(&changes.object);
    let columns = duckdb_relation_columns(&connection, &table)?;
    connection
        .execute("BEGIN TRANSACTION", [])
        .map_err(duckdb_error)?;
    let result = (|| {
        duckdb_apply_deletes(&connection, &table, changes, &columns)?;
        duckdb_apply_updates(&connection, &table, changes, &columns)?;
        duckdb_apply_inserts(&connection, &table, changes, &columns)
    })();
    match result {
        Ok(()) => connection
            .execute("COMMIT", [])
            .map_err(duckdb_error)
            .map(|_| ()),
        Err(error) => {
            let _ = connection.execute("ROLLBACK", []);
            Err(error)
        }
    }
}
