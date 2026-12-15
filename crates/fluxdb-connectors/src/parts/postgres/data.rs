// PostgreSQL 数据读取 / 二进制预览 / 单元格全量读取（T09）。
//
// 与 mysql/sqlite 对齐：`pg_load_data` 走「真实列元数据 + 二进制投影」。
// - 二进制列（bytea 等）在 SELECT 里投影出 3 个派生列（is_null/byte_length/preview_hex），
//   与 mysql 的 `__is_null`/`__byte_length`/`__preview_hex` 语义一致，避免整块取值刷屏；
//   取值时按投影偏移回填 `BinaryCellSummary`。
// - 非二进制列按原生类型返回，交由 `pg_projected_cell_value` 按类型矩阵解码；
//   这样表浏览能看到 I64/Bool/F64/Text/Json 类型化 CellValue，而非一律字符串。
// - 过滤器参数化用 `$n` 占位 + `Vec<&dyn ToSql>` 绑定，杜绝拼接注入。
//
// PG 连接不经过 sqlx QueryBuilder；本文件自行拼 SQL，标识符一律 `SqlDialect::quote_identifier`。

use tokio_postgres::types::ToSql;

/// 数据页投影会把部分类型转成文本并沿用原列名作为输出别名；排序必须通过源表别名
/// 引用真实列，否则 PostgreSQL 会优先按 SELECT 输出别名排序，整数会退化为字典序。
const PG_DATA_SOURCE_ALIAS: &str = "__fluxdb_source";

fn pg_load_data(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
) -> fluxdb_core::Result<DataPage> {
    pg_load_data_with_expression(config, path, offset, limit, sort, filters, None, &[])
}

fn pg_load_data_digests(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    digest_columns: &[String],
) -> fluxdb_core::Result<DataPage> {
    pg_load_data_with_expression(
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

fn pg_load_data_expression(
    config: &ConnectionConfig,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    expression: &fluxdb_core::FilterExpression,
) -> fluxdb_core::Result<DataPage> {
    pg_load_data_with_expression(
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

fn pg_load_data_with_expression(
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
    let database = path
        .database
        .as_deref()
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    pg_runtime().block_on(async {
        let session = pg_connect(config, database).await?;
        pg_fetch_page(
            &session.client,
            database,
            path,
            offset,
            limit,
            sort,
            filters,
            expression,
            digest_columns,
        )
        .await
    })
}

/// 在既有连接上读取一页；备份快照复用同一事务连接。
#[allow(clippy::too_many_arguments)]
async fn pg_fetch_page(
    client: &tokio_postgres::Client,
    database: &str,
    path: &ObjectPath,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    expression: Option<&fluxdb_core::FilterExpression>,
    digest_columns: &[String],
) -> fluxdb_core::Result<DataPage> {
    let pagination = Pagination::new(offset, limit);
    let columns = pg_columns(client, database, path.schema.as_deref(), &path.name).await?;
        let (select_list, positions) = pg_select_list_and_positions(&columns, digest_columns);
        let table = pg_qualified_table(database, path.schema.as_deref(), &path.name);

        let mut sql = format!(
            "SELECT {select_list}\nFROM {table} AS {}",
            fluxdb_core::PostgresDialect.quote_identifier(PG_DATA_SOURCE_ALIAS)
        );
        let (where_sql, params) = match expression {
            Some(expression) => pg_expression_where_params(expression, &columns)?,
            None => pg_where_params(filters, &columns)?,
        };
        sql.push_str(&where_sql);
        sql.push_str(&pg_order_by_clause(sort, &columns));
        // limit+1 探测是否还有下一页。
        sql.push_str(&format!(" LIMIT {}", pagination.limit + 1));
        if pagination.offset > 0 {
            sql.push_str(&format!(" OFFSET {}", pagination.offset));
        }

        tracing::debug!(
            target: "fluxdb_connectors",
            database,
            schema = path.schema.as_deref().unwrap_or("public"),
            table = path.name.as_str(),
            sort_count = sort.len(),
            filter_count = filters.len(),
            sql = sql.as_str(),
            "PostgreSQL 数据页查询"
        );

        // 流式收行：`query` 会把整页原始行先攒进内存，一条 100 MB 的字段
        // 乘以行数就是几个 GB；这里边读边按预算收页、单格立刻外置。
        let stream = client
            .query_raw(&sql, pg_params_refs(&params))
            .await
            .map_err(pg_error)?;
        let owner = fluxdb_core::table_content_owner(path);
        let page = tokio::time::timeout(
            Duration::from_secs(30),
            pg_collect_data_page(
                columns,
                stream,
                &positions,
                pagination,
                &owner,
                digest_columns,
            ),
        )
        .await
        .map_err(|_| Error::new(ErrorKind::Query, "查询超时"))??;

        Ok(page)
}

/// 按主键键集读取下一页；无主键时返回 `Unsupported`，由调用方退回 OFFSET。
///
/// 条件用行构造器 `(pk1, pk2) > ($1, $2)`；参数经 `pg_bind_sql` 按列类型绑定，
/// 数值/文本/二进制主键都不需要手工拼字面量。
async fn pg_fetch_page_keyset(
    client: &tokio_postgres::Client,
    database: &str,
    path: &ObjectPath,
    after: &[CellValue],
    limit: u64,
) -> fluxdb_core::Result<DataPage> {
    let pagination = Pagination::new(0, limit);
    let columns = pg_columns(client, database, path.schema.as_deref(), &path.name).await?;
    let keys = columns
        .iter()
        .filter(|column| column.primary_key)
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "表没有主键，无法使用键集分页",
        ));
    }
    if !after.is_empty() && after.len() != keys.len() {
        return Err(Error::new(
            ErrorKind::Query,
            "键集游标与主键列数量不一致",
        ));
    }
    // 二进制主键的单元格只有摘要（无原始字节），绑定会退化成 NULL 并静默截断结果；
    // 整页预览/截断值同理。此时退回 OFFSET，不冒险用错误游标继续。
    if after.iter().any(|value| {
        matches!(
            value,
            CellValue::Null
                | CellValue::BinarySummary(_)
                | CellValue::LargeValue(_)
                | CellValue::TruncatedText { .. }
        )
    }) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "主键值无法安全绑定，退回偏移分页",
        ));
    }
    let (select_list, positions) = pg_select_list_and_positions(&columns, &[]);
    let table = pg_qualified_table(database, path.schema.as_deref(), &path.name);
    let mut sql = format!(
        "SELECT {select_list}\nFROM {table} AS {}",
        fluxdb_core::PostgresDialect.quote_identifier(PG_DATA_SOURCE_ALIAS)
    );
    let mut params: Vec<Box<dyn ToSql + Sync>> = Vec::new();
    if !after.is_empty() {
        let key_columns = keys
            .iter()
            .map(|column| pg_data_source_column(&column.name))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = keys
            .iter()
            .zip(after)
            .map(|(column, value)| pg_bind_sql(&mut params, column, value))
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!("\nWHERE ({key_columns}) > ({placeholders})"));
    }
    sql.push_str(" ORDER BY ");
    sql.push_str(
        &keys
            .iter()
            .map(|column| pg_data_source_column(&column.name))
            .collect::<Vec<_>>()
            .join(", "),
    );
    // limit+1 探测是否还有下一页。
    sql.push_str(&format!(" LIMIT {}", pagination.limit + 1));
    tracing::debug!(
        target: "fluxdb_connectors",
        database,
        schema = path.schema.as_deref().unwrap_or("public"),
        table = path.name.as_str(),
        sql = sql.as_str(),
        "PostgreSQL 键集数据页查询"
    );
    let stream = client
        .query_raw(&sql, pg_params_refs(&params))
        .await
        .map_err(pg_error)?;
    let owner = fluxdb_core::table_content_owner(path);
    let page = tokio::time::timeout(
        Duration::from_secs(30),
        pg_collect_data_page(columns, stream, &positions, pagination, &owner, &[]),
    )
    .await
    .map_err(|_| Error::new(ErrorKind::Query, "查询超时"))??;
    Ok(page)
}

/// 把 `Vec<Box<dyn ToSql>>` 转为 tokio-postgres 需要的 `&[&(dyn ToSql + Sync)]`。
fn pg_params_refs(params: &[Box<dyn ToSql + Sync>]) -> Vec<&(dyn ToSql + Sync)> {
    params.iter().map(|param| param.as_ref()).collect()
}

/// 生成 SELECT 列表并同步返回各列的首投影位置表。
fn pg_select_list_and_positions(
    columns: &[Column],
    digest_columns: &[String],
) -> (String, Vec<(Vec<usize>, usize)>) {
    let mut parts = Vec::with_capacity(columns.len());
    let mut position = 0usize;
    let mut positions = Vec::with_capacity(columns.len());
    for (col_idx, column) in columns.iter().enumerate() {
        let name = fluxdb_core::PostgresDialect.quote_identifier(&column.name);
        let expr = if digest_columns
            .iter()
            .any(|digest| digest.eq_ignore_ascii_case(&column.name))
        {
            // 摘要只用于同类型库比对：bytea 直接哈希字节，文本按 UTF-8 字节哈希。
            let payload = if is_binary_column(column) {
                name.clone()
            } else {
                format!("convert_to({name}::text, 'UTF8')")
            };
            positions.push((vec![position], col_idx));
            position += 1;
            format!("encode(sha256({payload}), 'hex') AS {name}")
        } else if is_binary_column(column) {
            let name = fluxdb_core::PostgresDialect.quote_identifier(&column.name);
            let is_null = fluxdb_core::PostgresDialect.quote_identifier(&binary_alias(&column.name, "is_null"));
            let byte_length = fluxdb_core::PostgresDialect.quote_identifier(&binary_alias(&column.name, "byte_length"));
            let preview_hex = fluxdb_core::PostgresDialect.quote_identifier(&binary_alias(&column.name, "preview_hex"));
            let expr = format!(
                "({name} IS NULL) AS {is_null}, octet_length({name}) AS {byte_length}, \
                 encode(substr({name}, 1, 64), 'hex') AS {preview_hex}"
            );
            positions.push((vec![position, position + 1, position + 2], col_idx));
            position += 3;
            expr
        } else if pg_server_text_type(&column.type_name) {
            // 无法原生解码的类型（money/interval/xml 等）：服务端 `::text` 投影，保真文本。
            let expr = format!(
                "{}::text AS {}",
                fluxdb_core::PostgresDialect.quote_identifier(&column.name),
                fluxdb_core::PostgresDialect.quote_identifier(&column.name)
            );
            positions.push((vec![position], col_idx));
            position += 1;
            expr
        } else {
            // 保持原生类型，交由类型矩阵解码。
            let expr = format!("{} AS {}", fluxdb_core::PostgresDialect.quote_identifier(&column.name), fluxdb_core::PostgresDialect.quote_identifier(&column.name));
            positions.push((vec![position], col_idx));
            position += 1;
            expr
        };
        parts.push(expr);
    }
    (parts.join(", "), positions)
}

/// 该列类型无法被驱动原生解码为 String/数值，需在 SELECT 里以 `::text` 服务端投影。
/// numeric/decimal/money 走文本保精度（tokio-postgres 无本地 decimal 解码），interval/xml 及
/// 数组/未知类型同样以服务端文本为唯一保真路径（数组须在剥 `[]` 前判定）。
fn pg_server_text_type(type_name: &Option<String>) -> bool {
    // 除 bytea 的摘要专用投影外，统一服务端文本输出；覆盖 domain/enum/网络/时间/扩展类型。
    type_name.as_deref() != Some("bytea")
}

/// 把查询行按投影位置回填为 DataPage；`positions` 描述了每个真实列（下标 → SELECT 投影下标）。
/// 表浏览的流式收页：列结构已知（`columns` + `positions` 投影表），逐行解码进预算。
///
/// SQL 自带 `OFFSET`，所以不做 `skip`；`LIMIT n+1` 多取的那一行只用来判断
/// 是否「正常还有更多」——它本身不收进页，也不消耗额外内存（读到就停）。
async fn pg_collect_data_page(
    columns: Vec<Column>,
    stream: impl futures_util::Stream<
        Item = std::result::Result<tokio_postgres::Row, tokio_postgres::Error>,
    >,
    positions: &[(Vec<usize>, usize)],
    pagination: Pagination,
    owner: &str,
    digest_columns: &[String],
) -> fluxdb_core::Result<DataPage> {
    let capacity = pagination.limit as usize;
    let mut page = DataPage {
        columns,
        rows: Vec::new(),
        offset: pagination.offset,
        limit: pagination.limit,
        has_more: false,
        incomplete: None,
    };
    futures_util::pin_mut!(stream);
    while let Some(row) = futures_util::StreamExt::next(&mut stream).await {
        let row = row.map_err(pg_error)?;
        // `LIMIT n+1` 的探测行：页已满，说明正常还有更多。
        if page.rows.len() >= capacity {
            page.has_more = true;
            break;
        }
        let mut values = positions
            .iter()
            .map(|(idxs, col_idx)| {
                let column = &page.columns[*col_idx];
                if digest_columns
                    .iter()
                    .any(|digest| digest.eq_ignore_ascii_case(&column.name))
                {
                    // 摘要列是服务端算好的十六进制文本。
                    return idxs
                        .first()
                        .and_then(|index| {
                            row.try_get::<_, Option<String>>(*index).ok().flatten()
                        })
                        .map(CellValue::Text)
                        .unwrap_or(CellValue::Null);
                }
                pg_projected_position_value(&row, idxs, column)
            })
            .collect::<Vec<_>>();
        spill_large_cells(owner, &mut values)?;
        page.rows.push(Row { values });
    }
    if page.incomplete.is_some() {
        page.has_more = false;
    }
    Ok(page)
}

fn pg_data_rows_to_page(
    columns: Vec<Column>,
    rows: Vec<tokio_postgres::Row>,
    positions: Vec<(Vec<usize>, usize)>,
    pagination: Pagination,
) -> DataPage {
    let has_more = rows.len() > pagination.limit as usize;
    let page_rows = rows
        .into_iter()
        .take(pagination.limit as usize)
        .map(|row| Row {
            values: positions
                .iter()
                .map(|(idxs, col_idx)| {
                    pg_projected_position_value(&row, idxs, &columns[*col_idx])
                })
                .collect(),
        })
        .collect();

    DataPage {
        columns,
        rows: page_rows,
        offset: pagination.offset,
        limit: pagination.limit,
        has_more,
        incomplete: None,
    }
}

/// 单列回填：二进制列读 3 个投影列 → BinarySummary；否则用类型矩阵原生解码。
fn pg_projected_position_value(
    row: &tokio_postgres::Row,
    idxs: &[usize],
    column: &Column,
) -> CellValue {
    if is_binary_column(column) {
        let [is_null_idx, byte_length_idx, preview_idx] = idxs else {
            return CellValue::Null;
        };
        let is_null = row
            .try_get::<_, Option<bool>>(*is_null_idx)
            .ok()
            .flatten()
            .unwrap_or(false);
        // octet_length 返回 integer(int4)；按 i64 先试、i32 兜底（驱动类型差异容错）。
        let byte_length = row
            .try_get::<_, Option<i64>>(*byte_length_idx)
            .or_else(|_| {
                row.try_get::<_, Option<i32>>(*byte_length_idx)
                    .map(|v| v.map(|x| x as i64))
            })
            .ok()
            .flatten()
            .unwrap_or(0)
            .max(0) as u64;
        let preview_hex = row
            .try_get::<_, Option<String>>(*preview_idx)
            .ok()
            .flatten()
            .filter(|value| !value.is_empty());
        CellValue::BinarySummary(binary_summary(column, is_null, byte_length, preview_hex))
    } else {
        pg_projected_cell_value(row, idxs[0], column)
    }
}

/// 统计当前筛选条件下的总行数；只走计数查询，不读取数据行。
fn pg_count_data_expression(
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
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let table = pg_qualified_table(database, path.schema.as_deref(), &path.name);

    pg_runtime().block_on(async {
        let session = pg_connect(config, database).await?;
        let columns = pg_columns(&session.client, database, path.schema.as_deref(), &path.name).await?;
        let (where_sql, params) = pg_expression_where_params(expression, &columns)?;
        let count_sql = format!("SELECT count(*) AS c FROM {table}{where_sql}");
        let row = session
            .client
            .query_one(&count_sql, &pg_params_refs(&params))
            .await
            .map_err(pg_error)?;
        let count: i64 = row.get(0);
        Ok(count.max(0) as u64)
    })
}

/// 预览导出：返回行数统计 + 可直接执行的导出 SQL（不落库）。
fn pg_preview_data_export(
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
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;

    let table = pg_qualified_table(database, path.schema.as_deref(), &path.name);

    pg_runtime().block_on(async {
        let session = pg_connect(config, database).await?;
        let columns = pg_columns(&session.client, database, path.schema.as_deref(), &path.name).await?;

        let (where_sql, params) = pg_where_params(filters, &columns)?;
        let count_sql = format!("SELECT count(*) AS c FROM {table}{where_sql}");
        let row = session
            .client
            .query_one(&count_sql, &pg_params_refs(&params))
            .await
            .map_err(pg_error)?;
        let count: i64 = row.get(0);

        Ok(DataExportPreview {
            sql: data_export_preview_sql(&table, fields, sort, filters, &columns, |value| fluxdb_core::PostgresDialect.quote_identifier(value)),
            row_count: count.max(0) as u64,
        })
    })
}

/// 全量读取单个二进制单元格（十六进制编辑/文件保存用）。
fn pg_load_cell_binary(
    config: &ConnectionConfig,
    path: &ObjectPath,
    identity: &fluxdb_core::RowIdentity,
    column: &str,
) -> fluxdb_core::Result<Vec<u8>> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持二进制读取"));
    }
    let database = path
        .database
        .as_deref()
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let table = pg_qualified_table(database, path.schema.as_deref(), &path.name);

    pg_runtime().block_on(async {
        let session = pg_connect(config, database).await?;
        let columns = pg_columns(&session.client, database, path.schema.as_deref(), &path.name).await?;
        ensure_column_exists(column, &columns)?;

        let mut sql = format!("SELECT {} FROM {table}", fluxdb_core::PostgresDialect.quote_identifier(column));
        let (where_sql, params) = pg_identity_params(identity, &columns)?;
        sql.push_str(&where_sql);
        sql.push_str(" LIMIT 1");

        let row = session
            .client
            .query_opt(&sql, &pg_params_refs(&params))
            .await
            .map_err(pg_error)?
            .ok_or_else(|| Error::new(ErrorKind::Query, "未找到目标行"))?;

        row.try_get::<_, Option<Vec<u8>>>(0)
            .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))?
            .ok_or_else(|| Error::new(ErrorKind::Query, "二进制单元格为 NULL"))
    })
}

fn pg_load_cell_text(
    config: &ConnectionConfig,
    path: &ObjectPath,
    identity: &fluxdb_core::RowIdentity,
    column: &str,
) -> fluxdb_core::Result<String> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持文本读取"));
    }
    let database = path
        .database
        .as_deref()
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    let table = pg_qualified_table(database, path.schema.as_deref(), &path.name);

    pg_runtime().block_on(async {
        let session = pg_connect(config, database).await?;
        let columns = pg_columns(&session.client, database, path.schema.as_deref(), &path.name).await?;
        ensure_column_exists(column, &columns)?;

        let mut sql = format!("SELECT {} FROM {table}", fluxdb_core::PostgresDialect.quote_identifier(column));
        let (where_sql, params) = pg_identity_params(identity, &columns)?;
        sql.push_str(&where_sql);
        sql.push_str(" LIMIT 1");

        let row = session
            .client
            .query_opt(&sql, &pg_params_refs(&params))
            .await
            .map_err(pg_error)?
            .ok_or_else(|| Error::new(ErrorKind::Query, "未找到目标行"))?;

        row.try_get::<_, Option<String>>(0)
            .map_err(|error| Error::new(ErrorKind::Query, error.to_string()))?
            .ok_or_else(|| Error::new(ErrorKind::Query, "文本单元格为 NULL"))
    })
}

/// 查询真实列元数据：名字/类型/nullable/主键/注释（T08 已建 pg_columns，复用表结构路径）。
async fn pg_columns(
    client: &tokio_postgres::Client,
    database: &str,
    schema: Option<&str>,
    table: &str,
) -> fluxdb_core::Result<Vec<Column>> {
    let _ = database; // PG 以 schema 定位对象，不依赖目标库名（连接已指定库）。
    let schema_name = schema.unwrap_or("public");
    let rows = client
        .query(
            r#"
            SELECT a.attname AS name,
                   format_type(a.atttypid, a.atttypmod) AS type_name,
                   NOT a.attnotnull AS nullable,
                   COALESCE(a.attnum = ANY(pk.conkey), false) AS primary_key,
                   COALESCE(col_description(a.attrelid, a.attnum), '') AS comment
            FROM pg_attribute a
            JOIN pg_class c ON c.oid = a.attrelid
            JOIN pg_namespace n ON n.oid = c.relnamespace
            LEFT JOIN (
                SELECT conrelid, conkey FROM pg_constraint
                WHERE contype = 'p'
            ) pk ON pk.conrelid = c.oid
            WHERE c.relname = $1 AND n.nspname = $2 AND a.attnum > 0 AND NOT a.attisdropped
            ORDER BY a.attnum
            "#,
            &[&table, &schema_name],
        )
        .await
        .map_err(pg_error)?;

    rows.into_iter()
        .map(|row| {
            let formatted_type: String = row.get(1);
            Ok(Column {
                name: row.get(0),
                type_name: Some(pg_type_display_name(&formatted_type)),
                nullable: row.get(2),
                primary_key: row.get(3),
                comment: Some(row.get::<_, String>(4)).filter(|value| !value.is_empty()),
            })
        })
        .collect::<fluxdb_core::Result<Vec<_>>>()
}

/// 拼限定表名：`"schema"."table"`（schema 默认 public）。
fn pg_qualified_table(database: &str, schema: Option<&str>, table: &str) -> String {
    let _ = database; // 目标库由连接指定；三级限定对 PG 无意义，仅用于一致。
    let schema = schema.unwrap_or("public");
    format!(
        "{}.{}",
        fluxdb_core::PostgresDialect.quote_identifier(schema),
        fluxdb_core::PostgresDialect.quote_identifier(table)
    )
}

/// 用户排序后面追加主键作为稳定 tie breaker（设计 7.2），避免同值行分页随并发漂移。
/// 主键列若已在用户排序中出现则跳过；无主键时保持共享排序原样。
fn pg_order_by_clause(sort: &[SortSpec], columns: &[Column]) -> String {
    let user_clause = data_order_by_clause(sort, columns, pg_data_source_column);
    let sorted: Vec<&str> = sort.iter().map(|spec| spec.field.as_str()).collect();
    let tie: Vec<String> = columns
        .iter()
        .filter(|column| column.primary_key && !sorted.contains(&column.name.as_str()))
        .map(|column| pg_data_source_column(&column.name))
        .collect();
    if tie.is_empty() {
        return user_clause;
    }
    // 用户排序存在则给同一 ORDER BY 追加 tie 列（逗号分隔）；否则新建一个。
    let tie_list = tie.join(", ");
    if user_clause.is_empty() {
        format!(" ORDER BY {tie_list}")
    } else {
        format!("{}, {tie_list}", user_clause.trim_end())
    }
}

fn pg_data_source_column(column: &str) -> String {
    format!(
        "{}.{}",
        fluxdb_core::PostgresDialect.quote_identifier(PG_DATA_SOURCE_ALIAS),
        fluxdb_core::PostgresDialect.quote_identifier(column)
    )
}

/// 拼参数化 WHERE 与绑定参数（`$1..$n`）。
/// 对齐设计 7.2：无法翻译的过滤（列不存在、缺值操作）显式报错，不静默忽略。
fn pg_where_params(filters: &[FilterSpec], columns: &[Column]) -> fluxdb_core::Result<(String, Vec<Box<dyn ToSql + Sync>>)> {
    let mut params: Vec<Box<dyn ToSql + Sync>> = Vec::new();
    let mut clauses = Vec::new();
    for filter in filters.iter().filter(|filter| filter.enabled) {
        if !data_filter_clause_is_pushable(filter) {
            // 缺值操作（空 IN、缺比较值/BETWEEN 端点）属于非法过滤，报错而非丢弃。
            return Err(filter_clause_error(filter));
        }
        let column = columns
            .iter()
            .find(|column| column.name == filter.field)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Query,
                    format!("过滤引用了不存在的列: {}", filter.field),
                )
            })?;
        clauses.push(pg_filter_clause(filter, column, &mut params)?);
    }
    if clauses.is_empty() {
        Ok((String::new(), params))
    } else {
        Ok((format!("\nWHERE {}", clauses.join("\n  AND ")), params))
    }
}

fn pg_expression_where_params(
    expression: &fluxdb_core::FilterExpression,
    columns: &[Column],
) -> fluxdb_core::Result<(String, Vec<Box<dyn ToSql + Sync>>)> {
    let mut params: Vec<Box<dyn ToSql + Sync>> = Vec::new();
    let sql = pg_expression_sql(expression, columns, &mut params)?;
    if sql.trim().is_empty() {
        Ok((String::new(), params))
    } else {
        Ok((format!("\nWHERE {sql}"), params))
    }
}

fn pg_expression_sql(
    expression: &fluxdb_core::FilterExpression,
    columns: &[Column],
    params: &mut Vec<Box<dyn ToSql + Sync>>,
) -> fluxdb_core::Result<String> {
    use fluxdb_core::FilterExpression;
    Ok(match expression {
        FilterExpression::Condition(condition) => {
            let column = columns
                .iter()
                .find(|column| column.name == condition.field)
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::Query,
                        format!("过滤引用了不存在的列: {}", condition.field),
                    )
                })?;
            pg_filter_expression_condition(condition, column, params)?
        }
        FilterExpression::And(items) => {
            let sql = items
                .iter()
                .map(|item| pg_expression_sql(item, columns, params))
                .collect::<fluxdb_core::Result<Vec<_>>>()?
                .into_iter()
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>();
            if sql.len() <= 1 {
                sql.into_iter().next().unwrap_or_default()
            } else {
                format!("({})", sql.join(" AND "))
            }
        }
        FilterExpression::Or(items) => {
            let sql = items
                .iter()
                .map(|item| pg_expression_sql(item, columns, params))
                .collect::<fluxdb_core::Result<Vec<_>>>()?
                .into_iter()
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>();
            if sql.len() <= 1 {
                sql.into_iter().next().unwrap_or_default()
            } else {
                format!("({})", sql.join(" OR "))
            }
        }
        FilterExpression::Not(inner) => {
            format!("NOT ({})", pg_expression_sql(inner, columns, params)?)
        }
        FilterExpression::Raw(raw) => raw.clone(),
    })
}

fn pg_filter_expression_condition(
    condition: &fluxdb_core::FilterCondition,
    column: &Column,
    params: &mut Vec<Box<dyn ToSql + Sync>>,
) -> fluxdb_core::Result<String> {
    let field = fluxdb_core::PostgresDialect.quote_identifier(&column.name);
    let bind = |params: &mut Vec<Box<dyn ToSql + Sync>>, value: &fluxdb_core::FilterValue| {
        pg_bind_sql(params, column, &pg_filter_value_cell(value))
    };
    let first = condition.values.first();
    let field_sql = match condition.op {
        fluxdb_core::FilterOperator::Eq => {
            format!("{field} = {}", bind(params, first.ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少值"))?))
        }
        fluxdb_core::FilterOperator::Ne => {
            format!("{field} != {}", bind(params, first.ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少值"))?))
        }
        fluxdb_core::FilterOperator::Lt => {
            format!("{field} < {}", bind(params, first.ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少值"))?))
        }
        fluxdb_core::FilterOperator::Le => {
            format!("{field} <= {}", bind(params, first.ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少值"))?))
        }
        fluxdb_core::FilterOperator::Gt => {
            format!("{field} > {}", bind(params, first.ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少值"))?))
        }
        fluxdb_core::FilterOperator::Ge => {
            format!("{field} >= {}", bind(params, first.ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少值"))?))
        }
        fluxdb_core::FilterOperator::IsNull => format!("{field} IS NULL"),
        fluxdb_core::FilterOperator::IsNotNull => format!("{field} IS NOT NULL"),
        fluxdb_core::FilterOperator::IsEmpty => format!("{field} = ''"),
        fluxdb_core::FilterOperator::IsNotEmpty => format!("{field} != ''"),
        fluxdb_core::FilterOperator::Contains
        | fluxdb_core::FilterOperator::NotContains
        | fluxdb_core::FilterOperator::StartsWith
        | fluxdb_core::FilterOperator::NotStartsWith
        | fluxdb_core::FilterOperator::EndsWith
        | fluxdb_core::FilterOperator::NotEndsWith => {
            let value = first.ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少值"))?;
            let text = fluxdb_core::filter_value_text(value);
            let pattern = crate::filter_dialects::like_pattern(condition.op, &text)
                .ok_or_else(|| Error::new(ErrorKind::Query, "未知的 LIKE 运算符"))?;
            let negative = matches!(condition.op, fluxdb_core::FilterOperator::NotContains | fluxdb_core::FilterOperator::NotStartsWith | fluxdb_core::FilterOperator::NotEndsWith);
            let like_field = if pg_text_ok_column(column.type_name.as_deref().unwrap_or("")) {
                field.clone()
            } else {
                format!("CAST({field} AS TEXT)")
            };
            format!(
                "{like_field}{} LIKE {}{}",
                if negative { " NOT" } else { "" },
                bind(params, &fluxdb_core::FilterValue::Text(pattern)),
                if crate::filter_dialects::like_value_needs_escape(&text) {
                    crate::filter_dialects::LIKE_ESCAPE_CLAUSE
                } else {
                    ""
                }
            )
        }
        fluxdb_core::FilterOperator::Between | fluxdb_core::FilterOperator::NotBetween => {
            let start = condition.values.first().ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少区间起点"))?;
            let end = condition.values.get(1).ok_or_else(|| Error::new(ErrorKind::Query, "过滤条件缺少区间终点"))?;
            format!("{field}{} BETWEEN {} AND {}", if condition.op == fluxdb_core::FilterOperator::NotBetween { " NOT" } else { "" }, bind(params, start), bind(params, end))
        }
        fluxdb_core::FilterOperator::InList | fluxdb_core::FilterOperator::NotInList => {
            if condition.values.is_empty() {
                return Err(Error::new(ErrorKind::Query, "过滤条件缺少列表值"));
            }
            let values = condition.values.iter().map(|value| bind(params, value)).collect::<Vec<_>>().join(", ");
            format!("{field}{} IN ({values})", if condition.op == fluxdb_core::FilterOperator::NotInList { " NOT" } else { "" })
        }
    };
    Ok(field_sql)
}

fn pg_filter_value_cell(value: &fluxdb_core::FilterValue) -> CellValue {
    match value {
        fluxdb_core::FilterValue::Text(value) => CellValue::Text(value.clone()),
        fluxdb_core::FilterValue::Integer(value) => CellValue::I64(*value),
        fluxdb_core::FilterValue::Float(value) => CellValue::F64(*value),
        fluxdb_core::FilterValue::Boolean(value) => CellValue::Bool(*value),
        fluxdb_core::FilterValue::Null => CellValue::Null,
    }
}

/// 缺值过滤的明确错误（对齐「非法操作不静默忽略」）。
fn filter_clause_error(filter: &FilterSpec) -> fluxdb_core::Error {
    let op = format!("{:?}", filter.op).to_uppercase();
    Error::new(
        ErrorKind::Query,
        format!("过滤操作 {op} 缺少必要的比较值"),
    )
}

/// 单条过滤器 → 带 `$n` 的 SQL 子句；并收集绑定参数。
/// 由 `pg_where_params` 保证：值类过滤（Between/InList/比较）已带足够值，此处不再判空。
fn pg_filter_clause(
    filter: &FilterSpec,
    column: &Column,
    params: &mut Vec<Box<dyn ToSql + Sync>>,
) -> fluxdb_core::Result<String> {
    let col = column;
    let column = fluxdb_core::PostgresDialect.quote_identifier(&column.name);
    Ok(match filter.op {
        FilterOp::IsNull | FilterOp::NotExists => format!("{column} IS NULL"),
        FilterOp::IsNotNull | FilterOp::Exists => format!("{column} IS NOT NULL"),
        FilterOp::IsEmpty => format!("{column} = {}", pg_next_param(params, &CellValue::Text(String::new()), None)),
        FilterOp::IsNotEmpty => {
            format!("{column} != {}", pg_next_param(params, &CellValue::Text(String::new()), None))
        }
        FilterOp::Between | FilterOp::NotBetween => {
            let (start, end) = (&filter.values[0], &filter.values[1]);
            let neg = if filter.op == FilterOp::NotBetween { " NOT" } else { "" };
            format!(
                "{column}{neg} BETWEEN {} AND {}",
                pg_bind_sql(params, col, start),
                pg_bind_sql(params, col, end)
            )
        }
        FilterOp::InList | FilterOp::NotInList => {
            let neg = if filter.op == FilterOp::NotInList { " NOT" } else { "" };
            let placeholders = filter
                .values
                .iter()
                .map(|value| pg_bind_sql(params, col, value))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{column}{neg} IN ({placeholders})")
        }
        FilterOp::Eq | FilterOp::NotEq => {
            let op = if filter.op == FilterOp::Eq { "=" } else { "!=" };
            format!("{column} {op} {}", pg_bind_sql(params, col, &filter.values[0]))
        }
        FilterOp::Contains
        | FilterOp::NotContains
        | FilterOp::StartsWith
        | FilterOp::NotStartsWith
        | FilterOp::EndsWith
        | FilterOp::NotEndsWith => {
            let neg = matches!(
                filter.op,
                FilterOp::NotContains | FilterOp::NotStartsWith | FilterOp::NotEndsWith
            );
            let operator = match filter.op {
                FilterOp::Contains => fluxdb_core::FilterOperator::Contains,
                FilterOp::NotContains => fluxdb_core::FilterOperator::NotContains,
                FilterOp::StartsWith => fluxdb_core::FilterOperator::StartsWith,
                FilterOp::NotStartsWith => fluxdb_core::FilterOperator::NotStartsWith,
                FilterOp::EndsWith => fluxdb_core::FilterOperator::EndsWith,
                FilterOp::NotEndsWith => fluxdb_core::FilterOperator::NotEndsWith,
                _ => unreachable!(),
            };
            let pattern = crate::filter_dialects::like_pattern(operator, &pg_text(&filter.values[0]))
                .ok_or_else(|| Error::new(ErrorKind::Query, "未知的 LIKE 运算符"))?;
            let param = pg_next_param(params, &CellValue::Text(pattern), None);
            let like_column = if pg_text_ok_column(col.type_name.as_deref().unwrap_or("")) {
                column.clone()
            } else {
                format!("CAST({column} AS TEXT)")
            };
            let text = pg_text(&filter.values[0]);
            format!(
                "{like_column}{} LIKE {param}{}",
                if neg { " NOT" } else { "" },
                if crate::filter_dialects::like_value_needs_escape(&text) {
                    crate::filter_dialects::LIKE_ESCAPE_CLAUSE
                } else {
                    ""
                }
            )
        }
        FilterOp::GreaterThan
        | FilterOp::GreaterThanOrEqual
        | FilterOp::LessThan
        | FilterOp::LessThanOrEqual => {
            let op = match filter.op {
                FilterOp::GreaterThan => ">",
                FilterOp::GreaterThanOrEqual => ">=",
                FilterOp::LessThan => "<",
                FilterOp::LessThanOrEqual => "<=",
                _ => unreachable!(),
            };
            format!("{column} {op} {}", pg_bind_sql(params, col, &filter.values[0]))
        }
    })
}

/// 追加绑定参数并返回其 `$n` 占位。NULL 以 `Option::<String>::None` 绑定。
///
/// `int_kind` 按目标列宽度选型：`I64` 对 int4/int2 列须降宽（i64 序列化为 int8，列不匹配即失败）。
fn pg_next_param(
    params: &mut Vec<Box<dyn ToSql + Sync>>,
    value: &CellValue,
    int_kind: Option<PgIntKind>,
) -> String {
    let index = params.len() + 1;
    match value {
        CellValue::Null => params.push(Box::new(Option::<String>::None)),
        CellValue::Bool(value) => params.push(Box::new(*value)),
        CellValue::I64(value) => match int_kind {
            Some(PgIntKind::Small) => params.push(Box::new(*value as i16)),
            Some(PgIntKind::Integer) => params.push(Box::new(*value as i32)),
            Some(PgIntKind::Big) | None => params.push(Box::new(*value)),
        },
        CellValue::F64(value) => params.push(Box::new(*value)),
        CellValue::Text(value) | CellValue::Json(value) => params.push(Box::new(value.clone())),
        // 截断文本只作为筛选条件的前缀参与比较；写入路径已在
        // `validate_data_changes` 拒绝，不会把预览落库。
        CellValue::TruncatedText { preview, .. } => params.push(Box::new(preview.clone())),
        // 大字段同样只有预览：筛选只能按前缀比较；写入值由
        // `validate_data_changes` 拒绝，行身份由 PG 提交前的原值过滤与
        // `pg_identity_where` 兜底拒绝，预览不会进入 WHERE。
        CellValue::LargeValue(large) => params.push(Box::new(large.preview.clone())),
        // 文件/预览二进制：真实内容走 Bytes；BinarySummary 只读预览不参与过滤筛选内容。
        CellValue::Bytes(value) => params.push(Box::new(value.clone())),
        CellValue::BinarySummary(_) => params.push(Box::new(Option::<String>::None)),
    }
    format!("${index}")
}

/// 文本值是否是字符串列的占位（无需 `CAST`）。
/// 数组（`text[]`/`_text`）不属于字符串列：其占位参数被推断为数组类型，String 无法直绑，需转成
/// `text[]` 再让服务端转换，故此处对数组返回 false。
fn pg_text_ok_column(column_type: &str) -> bool {
    if column_type.contains('[') || column_type.starts_with('_') {
        return false;
    }
    matches!(
        pg_type_base(column_type),
        "text" | "varchar" | "character varying" | "char" | "character" | "bpchar" | "name"
            | "citext"
    )
}

/// 目标列非字符串列（numeric/money/float/jsonb/数组/…）且绑定非 NULL 标量时，须用**文本参数桥接**：
/// - 内层参数以 String（text）绑定，`CAST($n AS text)` 让 PG 推断 `$n` 为 text，从而通过
///   客户端 String ToSql 校验——tokio-postgres 无 numeric/bigdecimal 解码，f64/i64 无法
///   直接序列化到 numeric 等推断参数类型（网格编辑数值 → F64 绑定 numeric 会报
///   `error serializing parameter 0`）；
/// - 外层 `AS <type>` 在服务端把 text 转成目标列类型完成赋值。
///
/// 字符串列（text/varchar/char/bpchar/name/citext）与整型列直绑原生值即可。
fn pg_bind_sql(params: &mut Vec<Box<dyn ToSql + Sync>>, column: &Column, value: &CellValue) -> String {
    let type_name = column.type_name.as_deref().unwrap_or("");
    let int_kind = pg_column_int_kind(column);
    let base = pg_type_base(type_name);
    // 整型列直绑原生整数；float 列由 F64 原生直绑（回归零）。
    // 其余非字符串列（numeric/money/jsonb/数组/时间…）F64/I64 无法被 tokio-postgres
    // 序列化到其推断参数类型，一律以 text 参数桥接。
    let needs_text_bridge = !pg_text_ok_column(type_name)
        && !matches!(
            value,
            CellValue::Null
                | CellValue::Bytes(_)
                | CellValue::BinarySummary(_)
        )
        && int_kind.is_none()
        && !matches!(base, "float4" | "float8" | "real" | "double precision");
    if needs_text_bridge {
        let index = params.len() + 1;
        params.push(Box::new(pg_text(value)));
        let ty = type_name;
        format!("CAST(CAST(${index} AS text) AS {ty})")
    } else {
        pg_next_param(params, value, int_kind)
    }
}

/// 行身份 → 参数化 WHERE；NULL 身份用 `IS NULL`。
fn pg_identity_params(
    identity: &fluxdb_core::RowIdentity,
    columns: &[Column],
) -> fluxdb_core::Result<(String, Vec<Box<dyn ToSql + Sync>>)> {
    let mut params: Vec<Box<dyn ToSql + Sync>> = Vec::new();
    let mut clauses = Vec::new();
    for (column, value) in &identity.values {
        let col = columns
            .iter()
            .find(|col| &col.name == column)
            .ok_or_else(|| Error::new(ErrorKind::Query, "行身份引用了不存在的列"))?;
        let quoted = fluxdb_core::PostgresDialect.quote_identifier(column);
        if matches!(value, CellValue::Null) {
            clauses.push(format!("{quoted} IS NULL"));
        } else {
            clauses.push(format!("{quoted} = {}", pg_bind_sql(&mut params, col, value)));
        }
    }
    if clauses.is_empty() {
        return Err(Error::new(ErrorKind::Query, "缺少行身份条件，已取消提交"));
    }
    Ok((format!(" WHERE {}", clauses.join(" AND ")), params))
}

fn pg_text(value: &CellValue) -> String {
    match value {
        CellValue::Text(value) | CellValue::Json(value) => value.clone(),
        other => other.display_label(),
    }
}

/// PG 一致快照导出（T23）：在**单个** REPEATABLE READ 事务内分页读取整表，回调逐页写出。
///
/// 相比桌面按 `load_data` 逐页各开新会话（并发写会让行在页间漂移），本函数在同一事务快照下
/// 分页（`LIMIT..OFFSET` + 主键 tie-breaker 稳定序），保证全量一致且内存有界（一次只持一页）；
/// 每页后检测 `on_cancel`，取消即终止并释放事务（回滚）。`on_page` 返回 false 表示提前停止。
/// 为纯连接器能力（可对隔离库真库验证），供导出驱动接线。
#[allow(clippy::too_many_arguments)]
pub fn pg_export_pages(
    config: &ConnectionConfig,
    path: &ObjectPath,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    cancel: &dyn Fn() -> bool,
    on_page: &mut dyn FnMut(DataPage) -> bool,
) -> fluxdb_core::Result<()> {
    if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
        return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持导出"));
    }
    let database = path
        .database
        .as_deref()
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    // 回调（例如跨连接传输的写目标表）可能再次进入 PostgreSQL runtime 并 block_on；
    // 若在 runtime 线程里直接回调，会触发「Cannot start a runtime from within a runtime」。
    // 因此由独立线程跑异步读取，通过有界通道把页交回调用线程执行回调。
    let (sender, receiver) = std::sync::mpsc::sync_channel::<DataPage>(1);
    std::thread::scope(|scope| {
        let producer = scope.spawn(move || {
            pg_runtime().block_on(async {
                let session = pg_connect(config, database).await?;
                let client = session.client.as_ref();
                // 单一 REPEATABLE READ 快照：整个导出看到一致视图；导出结束/取消时连接释放即回滚。
                client
                    .batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ")
                    .await
                    .map_err(pg_error)?;
                let result: fluxdb_core::Result<()> = async {
                    let columns =
                        pg_columns(client, database, path.schema.as_deref(), &path.name).await?;
                    let (select_list, positions) =
                        pg_select_list_and_positions(&columns, &[]);
                    let table = pg_qualified_table(database, path.schema.as_deref(), &path.name);
                    let (where_sql, params) = pg_where_params(filters, &columns)?;
                    let order = pg_order_by_clause(sort, &columns);
                    // 有排序键时逐页 OFFSET；无用户排序时靠主键 tie-breaker 保持稳定序（见 pg_order_by_clause）。
                    let mut offset: u64 = 0;
                    let batch: u64 = 4096;
                    loop {
                        // 用 offset 游标；每页取多一行探测 has_more。
                        let sql = format!(
                            "SELECT {select_list}\nFROM {table} AS {}{where_sql}{order} LIMIT {} OFFSET {}",
                            fluxdb_core::PostgresDialect.quote_identifier(PG_DATA_SOURCE_ALIAS),
                            batch + 1,
                            offset
                        );
                        let rows = client
                            .query(&sql, &pg_params_refs(&params))
                            .await
                            .map_err(pg_error)?;
                        let has_more = rows.len() > batch as usize;
                        let count = rows.len().min(batch as usize);
                        let truncated = rows.into_iter().take(count).collect::<Vec<_>>();
                        let page = pg_data_rows_to_page(
                            columns.clone(),
                            truncated,
                            positions.clone(),
                            Pagination::new(offset, count as u64),
                        );
                        // 调用方已停止接收（取消或回调返回 false）时直接结束。
                        if sender.send(page).is_err() {
                            return Ok(());
                        }
                        offset += count as u64;
                        if !has_more || count == 0 {
                            return Ok(());
                        }
                    }
                }
                .await;
                let _ = client.batch_execute("ROLLBACK").await;
                result
            })
        });
        while let Ok(page) = receiver.recv() {
            if cancel() || !on_page(page) {
                break;
            }
        }
        // 先断开接收端，让生产者在下一页发送时立即退出，再等待线程收尾。
        drop(receiver);
        match producer.join() {
            Ok(result) => result,
            Err(_) => Err(Error::new(ErrorKind::Internal, "PostgreSQL 导出线程异常退出")),
        }
    })
}

#[cfg(test)]
mod pg_filter_binding_tests {
    use super::*;

    fn column(name: &str, type_name: &str) -> Column {
        Column {
            name: name.into(),
            type_name: Some(type_name.into()),
            nullable: false,
            primary_key: false,
            comment: None,
        }
    }

    #[test]
    fn digest_columns_project_single_hashed_value() {
        let columns = [column("body", "bytea"), column("note", "text")];
        let (select_list, positions) =
            pg_select_list_and_positions(&columns, &["body".into(), "note".into()]);
        assert_eq!(positions, vec![(vec![0], 0), (vec![1], 1)]);
        assert!(select_list.contains("encode(sha256(\"body\"), 'hex')"), "{select_list}");
        assert!(
            select_list.contains("convert_to(\"note\"::text, 'UTF8')"),
            "{select_list}"
        );
    }

    #[test]
    fn numeric_filter_uses_text_bridge_for_float_value() {
        let columns = [column("amount", "numeric(12,4)")];
        let expression = fluxdb_core::FilterExpression::Condition(fluxdb_core::FilterCondition {
            field: "amount".into(),
            op: fluxdb_core::FilterOperator::Eq,
            values: vec![fluxdb_core::FilterValue::Float(2.5)],
        });

        let (sql, params) =
            pg_expression_where_params(&expression, &columns).expect("PostgreSQL filter SQL");

        assert_eq!(
            sql,
            "\nWHERE \"amount\" = CAST(CAST($1 AS text) AS numeric(12,4))"
        );
        assert_eq!(params.len(), 1);
    }

    #[test]
    fn integer_filter_binds_native_integer_width() {
        let columns = [column("id", "integer")];
        let expression = fluxdb_core::FilterExpression::Condition(fluxdb_core::FilterCondition {
            field: "id".into(),
            op: fluxdb_core::FilterOperator::Eq,
            values: vec![fluxdb_core::FilterValue::Integer(1)],
        });

        let (sql, params) =
            pg_expression_where_params(&expression, &columns).expect("PostgreSQL filter SQL");

        assert_eq!(sql, "\nWHERE \"id\" = $1");
        assert_eq!(params.len(), 1);
        assert!(matches!(
            params[0].to_sql_checked(
                &tokio_postgres::types::Type::INT4,
                &mut tokio_postgres::types::private::BytesMut::new()
            ),
            Ok(tokio_postgres::types::IsNull::No)
        ));
    }

    #[test]
    fn integer_contains_casts_to_text_and_binds_escaped_pattern() {
        let columns = [column("id", "integer")];
        let expression = fluxdb_core::FilterExpression::Condition(fluxdb_core::FilterCondition {
            field: "id".into(),
            op: fluxdb_core::FilterOperator::Contains,
            values: vec![fluxdb_core::FilterValue::Text("10%_1".into())],
        });

        let (sql, params) =
            pg_expression_where_params(&expression, &columns).expect("PostgreSQL LIKE SQL");

        assert_eq!(
            sql,
            "\nWHERE CAST(\"id\" AS TEXT) LIKE $1 ESCAPE '!'"
        );
        assert_eq!(params.len(), 1);
        assert!(matches!(
            params[0].to_sql_checked(
                &tokio_postgres::types::Type::TEXT,
                &mut tokio_postgres::types::private::BytesMut::new()
            ),
            Ok(tokio_postgres::types::IsNull::No)
        ));
    }
}

/// PostgreSQL 备份一致快照：单连接 `REPEATABLE READ READ ONLY` 事务。
///
/// DDL（`pg_catalog_table_ddl`）与数据页都走同一连接，备份期间提交的写入不会混入。
struct PgBackupSnapshot {
    session: PgSession,
    database: String,
    snapshot_id: Option<String>,
    finished: bool,
}

impl PgBackupSnapshot {
    fn begin(config: &ConnectionConfig, database: &str) -> fluxdb_core::Result<Self> {
        pg_runtime().block_on(async {
            let session = pg_connect(config, database).await?;
            session
                .client
                .batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await
                .map_err(pg_error)?;
            // 位点用于排障与跨备份比对；查询失败不影响快照本身。
            let snapshot_id = session
                .client
                .query_one("SELECT pg_current_snapshot()::text", &[])
                .await
                .ok()
                .map(|row| row.get::<_, String>(0));
            Ok(Self {
                session,
                database: database.to_string(),
                snapshot_id,
                finished: false,
            })
        })
    }
}

impl fluxdb_core::BackupSnapshot for PgBackupSnapshot {
    fn table_ddl(&mut self, path: &ObjectPath) -> fluxdb_core::Result<String> {
        let schema = path
            .schema
            .as_deref()
            .filter(|schema| !schema.is_empty())
            .ok_or_else(|| Error::new(ErrorKind::Query, "缺少 schema 上下文"))?;
        pg_runtime().block_on(pg_catalog_table_ddl(
            &self.session.client,
            &self.database,
            schema,
            &path.name,
        ))
    }

    fn load_data(
        &mut self,
        path: &ObjectPath,
        offset: u64,
        limit: u64,
    ) -> fluxdb_core::Result<DataPage> {
        if !matches!(path.kind, ObjectKind::Table | ObjectKind::View) {
            return Err(Error::new(ErrorKind::Unsupported, "仅表和视图支持数据读取"));
        }
        pg_runtime().block_on(pg_fetch_page(
            &self.session.client,
            &self.database,
            path,
            offset,
            limit,
            &[],
            &[],
            None,
            &[],
        ))
    }

    fn load_data_keyset(
        &mut self,
        path: &ObjectPath,
        after: &[CellValue],
        limit: u64,
    ) -> fluxdb_core::Result<DataPage> {
        if !matches!(path.kind, ObjectKind::Table) {
            return Err(Error::new(ErrorKind::Unsupported, "仅表支持键集分页"));
        }
        pg_runtime().block_on(pg_fetch_page_keyset(
            &self.session.client,
            &self.database,
            path,
            after,
            limit,
        ))
    }

    fn snapshot_id(&self) -> Option<String> {
        self.snapshot_id.clone()
    }

    fn finish(&mut self) -> fluxdb_core::Result<()> {
        if self.finished {
            return Ok(());
        }
        pg_runtime().block_on(self.session.client.batch_execute("ROLLBACK"))
            .map_err(pg_error)?;
        self.finished = true;
        Ok(())
    }
}
