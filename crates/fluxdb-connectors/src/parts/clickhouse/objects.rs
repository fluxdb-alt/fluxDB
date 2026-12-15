// ClickHouse 对象树：database → table/view，没有 schema 层。
//
// `system.tables` 的 `total_rows/total_bytes` 是服务端统计值，可能滞后；
// 只作为体积/行数提示，不参与任何一致性判断。

pub(crate) fn clickhouse_list_objects(
    config: &ConnectionConfig,
    path: Option<&ObjectPath>,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    let client = ClickHouseClient::connect(config)?;
    match path {
        None => clickhouse_databases(config.id, &client),
        Some(path) => {
            let database = path
                .database
                .as_deref()
                .filter(|database| !database.is_empty())
                .unwrap_or(&path.name);
            clickhouse_relations(config.id, &client, database)
        }
    }
}

fn clickhouse_databases(
    connection_id: ConnectionId,
    client: &ClickHouseClient,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    let page = clickhouse_query_page(client, "SELECT name FROM system.databases ORDER BY name")?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| row.values.first().and_then(clickhouse_cell_text))
        .map(|name| database_object(connection_id, &name))
        .collect())
}

fn clickhouse_relations(
    connection_id: ConnectionId,
    client: &ClickHouseClient,
    database: &str,
) -> fluxdb_core::Result<Vec<ObjectSummary>> {
    let sql = format!(
        "SELECT name, engine, total_rows, total_bytes \
         FROM system.tables \
         WHERE database = {} AND NOT is_temporary AND NOT startsWith(name, '.inner') \
         ORDER BY name",
        clickhouse_sql_string(database)
    );
    let page = clickhouse_query_page(client, &sql)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| {
            let name = row.values.first().and_then(clickhouse_cell_text)?;
            let engine = row.values.get(1).and_then(clickhouse_cell_text).unwrap_or_default();
            let rows = row.values.get(2).and_then(clickhouse_cell_u64);
            let size_bytes = row.values.get(3).and_then(clickhouse_cell_u64);
            let kind = clickhouse_relation_kind(&engine);
            Some(ObjectSummary {
                path: ObjectPath {
                    connection_id,
                    database: Some(database.to_string()),
                    schema: None,
                    name,
                    kind,
                },
                rows,
                size_bytes,
                modified_at: None,
                comment: None,
                stable: None,
            })
        })
        .collect())
}

/// `system.tables` 里字典的引擎名是 `Dictionary`；它们与表同处一个命名空间，
/// 但 DDL 是 `CREATE DICTIONARY`，不能按普通表读取数据或设计。
fn clickhouse_relation_kind(engine: &str) -> ObjectKind {
    match engine {
        "View" | "LiveView" | "WindowView" | "MaterializedView" => ObjectKind::View,
        "Dictionary" => ObjectKind::Dictionary,
        _ => ObjectKind::Table,
    }
}

#[cfg(test)]
mod clickhouse_objects_tests {
    use super::*;

    #[test]
    fn null_statistics_are_not_reported_as_zero() {
        assert_eq!(clickhouse_cell_u64(&CellValue::Null), None);
        assert_eq!(clickhouse_cell_u64(&CellValue::I64(12)), Some(12));
        assert_eq!(clickhouse_cell_u64(&CellValue::F64(3.9)), Some(3));
        assert_eq!(clickhouse_cell_u64(&CellValue::F64(-1.0)), None);
        assert_eq!(clickhouse_cell_u64(&CellValue::F64(f64::NAN)), None);
    }

    #[test]
    fn dictionary_engine_is_its_own_object_kind() {
        assert_eq!(clickhouse_relation_kind("Dictionary"), ObjectKind::Dictionary);
        assert_eq!(clickhouse_relation_kind("MergeTree"), ObjectKind::Table);
        assert_eq!(clickhouse_relation_kind("MaterializedView"), ObjectKind::View);
    }
}
