// ClickHouse 数据写入。
//
// ClickHouse 没有事务，也没有唯一行标识：这里沿用 dbdelve 的安全模型——
// 用界面上这一行的全部完整值做定位条件，先 `count()`，命中恰好 1 行才执行
// `ALTER TABLE ... UPDATE/DELETE`，并要求 `mutations_sync = 2` 等服务端 mutation
// 完成后再返回。任何一项失败时，之前的 mutation/插入已经生效，错误消息必须
// 如实说明「已执行多少项」，不能让调用方误以为整体回滚。
//
// 只允许对 MergeTree 家族做 UPDATE/DELETE；其它引擎（Log、Distributed 等）
// 没有 mutation 语义。主键/排序/分区/采样键列与 ALIAS/MATERIALIZED 列不可更新。

pub(crate) fn clickhouse_create_database(
    config: &ConnectionConfig,
    request: &CreateDatabaseRequest,
) -> fluxdb_core::Result<()> {
    if config.id != request.connection_id {
        return Err(Error::new(ErrorKind::Connection, "连接不匹配"));
    }
    let name = request.name.trim();
    if name.is_empty() {
        return Err(Error::new(ErrorKind::Query, "数据库名称不能为空"));
    }
    // ClickHouse 没有字符集/排序规则参数，请求里的这些字段直接忽略。
    let sql = format!(
        "CREATE DATABASE {}",
        fluxdb_core::ClickHouseDialect.quote_identifier(name)
    );
    ClickHouseClient::connect(config)?.query_server(&sql, false)?;
    Ok(())
}

pub(crate) fn clickhouse_delete_database(
    config: &ConnectionConfig,
    connection_id: ConnectionId,
    database: &str,
) -> fluxdb_core::Result<()> {
    if config.id != connection_id {
        return Err(Error::new(ErrorKind::Connection, "连接不匹配"));
    }
    let database = database.trim();
    if database.is_empty() {
        return Err(Error::new(ErrorKind::Query, "数据库名称不能为空"));
    }
    let sql = format!(
        "DROP DATABASE {}",
        fluxdb_core::ClickHouseDialect.quote_identifier(database)
    );
    ClickHouseClient::connect(config)?.query_server(&sql, false)?;
    Ok(())
}

pub(crate) fn clickhouse_apply_changes(
    config: &ConnectionConfig,
    changes: &DataChangeSet,
) -> fluxdb_core::Result<AppliedChangeOutcome> {
    validate_data_changes(changes)?;

    let database = changes
        .object
        .database
        .as_deref()
        .filter(|database| !database.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::Query, "缺少数据库名称"))?;
    // `system` / `information_schema` 是只读元数据，不能通过表格编辑入口修改。
    if DatabaseKind::ClickHouse.is_system_database_name(database) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "ClickHouse 系统库为只读，不能修改数据",
        ));
    }
    let client = ClickHouseClient::connect(config)?;
    let columns = clickhouse_write_columns(&client, database, &changes.object.name)?;
    let table = format!(
        "{}.{}",
        fluxdb_core::ClickHouseDialect.quote_identifier(database),
        fluxdb_core::ClickHouseDialect.quote_identifier(&changes.object.name)
    );

    let needs_mutation = !changes.updates.is_empty() || !changes.deletes.is_empty();
    let mut update_spelling = ClickHouseUpdateSpelling::Mutation;
    if needs_mutation {
        let (engine, engine_full) =
            clickhouse_table_engine(&client, database, &changes.object.name)?;
        if !engine.ends_with("MergeTree") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!(
                    "ClickHouse 表引擎 {engine} 不支持行更新/删除；仅 MergeTree 家族支持"
                ),
            ));
        }
        if !changes.updates.is_empty() {
            update_spelling = clickhouse_update_spelling(&client, &engine, &engine_full)?;
        }
    }

    let mut done = 0usize;
    for identity in &changes.deletes {
        clickhouse_identity_count(&client, database, &table, identity, &columns)?;
        let sql = format!(
            "ALTER TABLE {table} DELETE WHERE {} SETTINGS mutations_sync = 2",
            clickhouse_identity_where(identity, &columns)?
        );
        clickhouse_run_mutation(&client, database, &sql, done)?;
        done += 1;
    }

    for update in &changes.updates {
        if update.cells.is_empty() {
            continue;
        }
        let (plain, streamed) = split_update_cells(update);
        let mut assignments = Vec::with_capacity(update.cells.len());
        // 流式正文先写进 Memory 临时表，mutation 再从临时表取值。
        // ClickHouse 不支持分块追加；这样大文件只走请求体流式传输，
        // 不会把正文拼成超长 SQL，也不需要整份内容进内存。
        let mut temp_tables = Vec::with_capacity(streamed.len());
        let result = (|| {
            for cell in &plain {
                let column = clickhouse_write_column(&columns, &cell.column)?;
                clickhouse_ensure_updatable(column)?;
                assignments.push(format!(
                    "{} = {}",
                    fluxdb_core::ClickHouseDialect.quote_identifier(&column.column.name),
                    clickhouse_value_expression(cell.value.placeholder(), &column.type_name)
                ));
            }
            for (cell, stream) in &streamed {
                let column = clickhouse_write_column(&columns, &cell.column)?;
                clickhouse_ensure_updatable(column)?;
                let qualified =
                    clickhouse_stage_streamed_value(&client, database, stream)?;
                temp_tables.push(qualified.clone());
                assignments.push(format!(
                    "{} = CAST((SELECT `v` FROM {qualified} LIMIT 1) AS {})",
                    fluxdb_core::ClickHouseDialect.quote_identifier(&column.column.name),
                    column.type_name
                ));
            }
            clickhouse_identity_count(&client, database, &table, &update.identity, &columns)?;
            let where_clause = clickhouse_identity_where(&update.identity, &columns)?;
            let assignments = assignments.join(", ");
            // 流式值通过子查询从临时表取值；轻量 UPDATE 不支持子查询，必须走 mutation。
            let spelling = if streamed.is_empty() {
                update_spelling
            } else {
                ClickHouseUpdateSpelling::Mutation
            };
            let sql = match spelling {
                // 服务端与表都启用了轻量更新：直接 UPDATE，避免整 part 重写。
                ClickHouseUpdateSpelling::Lightweight => {
                    format!("UPDATE {table} SET {assignments} WHERE {where_clause}")
                }
                ClickHouseUpdateSpelling::Mutation => format!(
                    "ALTER TABLE {table} UPDATE {assignments} WHERE {where_clause} \
                     SETTINGS mutations_sync = 2"
                ),
            };
            clickhouse_run_mutation(&client, database, &sql, done)
        })();
        // 无论 mutation 成败都清理临时表；清理失败不能覆盖真正的写入错误。
        for qualified in temp_tables {
            let _ = client.query_on(&format!("DROP TABLE IF EXISTS {qualified}"), false, Some(database));
        }
        result?;
        done += 1;
    }

    if !changes.inserts.is_empty() {
        clickhouse_apply_inserts(&client, database, &table, &columns, changes, done)?;
    }

    Ok(AppliedChangeOutcome::default())
}

fn clickhouse_apply_inserts(
    client: &ClickHouseClient,
    database: &str,
    table: &str,
    columns: &[write_column::Column],
    changes: &DataChangeSet,
    done: usize,
) -> fluxdb_core::Result<()> {
    for (index, row) in changes.inserts.iter().enumerate() {
        if row.values.len() != columns.len() {
            return Err(Error::new(
                ErrorKind::Query,
                "新增行字段数量和当前表结构不一致",
            ));
        }
        // 按完整列序取行值：ALIAS/MATERIALIZED 列由服务端生成，必须跳过；
        // NULL 视为「未填写」，交给列默认值，与其它连接器的新增行语义一致。
        let values = columns
            .iter()
            .zip(&row.values)
            .filter(|(column, value)| {
                !column.is_computed() && !matches!(value, CellValue::Null)
            })
            .collect::<Vec<_>>();
        if values.is_empty() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "ClickHouse 新增行至少需要填写一个字段",
            ));
        }
        let column_list = values
            .iter()
            .map(|(column, _)| {
                fluxdb_core::ClickHouseDialect.quote_identifier(&column.column.name)
            })
            .collect::<Vec<_>>()
            .join(", ");
        // INSERT 由服务端按列类型解析文本；Map/Array/Tuple 用 CAST 反而会失败，
        // 直接写字面量与 ClickHouse 自身语法一致。
        let value_list = values
            .iter()
            .map(|(_, value)| clickhouse_literal(value))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("INSERT INTO {table} ({column_list}) VALUES ({value_list})");
        client
            .query_on(&sql, false, Some(database))
            .map_err(|error| partial_write_error(error, done + index))?;
    }
    Ok(())
}

/// 列元数据：除展示用的 `Column` 外，保留 mutation 不能碰的计算列/键列信息。
mod write_column {
    pub(super) struct Column {
        pub column: fluxdb_core::Column,
        pub type_name: String,
        pub default_kind: String,
        pub in_primary_key: bool,
        pub in_sorting_key: bool,
        pub in_partition_key: bool,
        pub in_sampling_key: bool,
    }

    impl Column {
        pub(super) fn is_key(&self) -> bool {
            self.in_primary_key
                || self.in_sorting_key
                || self.in_partition_key
                || self.in_sampling_key
        }

        pub(super) fn is_computed(&self) -> bool {
            matches!(self.default_kind.as_str(), "ALIAS" | "MATERIALIZED" | "EPHEMERAL")
        }
    }
}
use write_column::Column as WriteColumn;

fn clickhouse_write_columns(
    client: &ClickHouseClient,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<Vec<WriteColumn>> {
    let sql = format!(
        "SELECT name, type, is_in_primary_key, is_in_sorting_key, \
         is_in_partition_key, is_in_sampling_key, default_kind \
         FROM system.columns \
         WHERE database = {} AND table = {} \
         ORDER BY position",
        clickhouse_sql_string(database),
        clickhouse_sql_string(table)
    );
    let page = clickhouse_query_page(client, &sql)?;
    let columns = page
        .rows
        .into_iter()
        .filter_map(|row| {
            let name = row.values.first().and_then(clickhouse_cell_text)?;
            let type_name = row.values.get(1).and_then(clickhouse_cell_text)?;
            let flag = |index: usize| {
                row.values
                    .get(index)
                    .and_then(clickhouse_cell_u64)
                    .is_some_and(|value| value != 0)
            };
            Some(WriteColumn {
                column: Column {
                    name,
                    nullable: clickhouse_type_is_nullable(&type_name),
                    type_name: Some(type_name.clone()),
                    primary_key: false,
                    comment: None,
                },
                type_name,
                default_kind: row
                    .values
                    .get(6)
                    .and_then(clickhouse_cell_text)
                    .unwrap_or_default(),
                in_primary_key: flag(2),
                in_sorting_key: flag(3),
                in_partition_key: flag(4),
                in_sampling_key: flag(5),
            })
        })
        .collect::<Vec<_>>();
    if columns.is_empty() {
        return Err(Error::new(
            ErrorKind::Query,
            format!("表 {database}.{table} 不存在或没有可写列"),
        ));
    }
    Ok(columns)
}

fn clickhouse_write_column<'a>(
    columns: &'a [WriteColumn],
    name: &str,
) -> fluxdb_core::Result<&'a WriteColumn> {
    columns
        .iter()
        .find(|column| column.column.name == name)
        .ok_or_else(|| Error::new(ErrorKind::Query, format!("字段不存在或已变更：{name}")))
}

fn clickhouse_table_engine(
    client: &ClickHouseClient,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<(String, String)> {
    let sql = format!(
        "SELECT engine, engine_full FROM system.tables \
         WHERE database = {} AND name = {}",
        clickhouse_sql_string(database),
        clickhouse_sql_string(table)
    );
    let page = clickhouse_query_page(client, &sql)?;
    let row = page
        .rows
        .first()
        .ok_or_else(|| Error::new(ErrorKind::Query, "ClickHouse 未返回表引擎"))?;
    let engine = row
        .values
        .first()
        .and_then(clickhouse_cell_text)
        .ok_or_else(|| Error::new(ErrorKind::Query, "ClickHouse 未返回表引擎"))?;
    let engine_full = row
        .values
        .get(1)
        .and_then(clickhouse_cell_text)
        .unwrap_or_default();
    Ok((engine, engine_full))
}

/// 更新语句形态：轻量 `UPDATE` 或异步 mutation。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClickHouseUpdateSpelling {
    Lightweight,
    Mutation,
}

/// 判断能否使用轻量更新（ClickHouse 25.x）。
///
/// 三个条件缺一不可：服务端开启 `enable_lightweight_update`；表引擎属于
/// 支持轻量更新的 MergeTree 家族；表启用了 block number/offset 两个隐藏列。
/// 任一不满足都回落到 `ALTER TABLE ... UPDATE`，不尝试后失败再猜。
fn clickhouse_update_spelling(
    client: &ClickHouseClient,
    engine: &str,
    engine_full: &str,
) -> fluxdb_core::Result<ClickHouseUpdateSpelling> {
    if !clickhouse_lightweight_update_engine(engine) {
        return Ok(ClickHouseUpdateSpelling::Mutation);
    }
    let server_enabled = clickhouse_query_page(
        client,
        "SELECT value FROM system.settings WHERE name = 'enable_lightweight_update'",
    )?
    .rows
    .first()
    .and_then(|row| row.values.first())
    .and_then(clickhouse_cell_text)
    .is_some_and(|value| clickhouse_setting_is_on(&value));
    let table_ready = clickhouse_engine_setting_is_on(engine_full, "enable_block_number_column")
        && clickhouse_engine_setting_is_on(engine_full, "enable_block_offset_column");
    Ok(if server_enabled && table_ready {
        ClickHouseUpdateSpelling::Lightweight
    } else {
        ClickHouseUpdateSpelling::Mutation
    })
}

/// Summing/Aggregating/Graphite/Coalescing 的合并语义与逐行更新冲突，
/// 与 dbdelve 一致排除。
fn clickhouse_lightweight_update_engine(engine: &str) -> bool {
    engine.ends_with("MergeTree")
        && !matches!(
            engine,
            "SummingMergeTree" | "AggregatingMergeTree" | "GraphiteMergeTree" | "CoalescingMergeTree"
        )
}

/// 从 `system.tables.engine_full` 的 SETTINGS 子句里读取表级设置。
fn clickhouse_engine_setting_is_on(engine_full: &str, name: &str) -> bool {
    let Some(start) = engine_full.find(name) else {
        return false;
    };
    let tail = &engine_full[start + name.len()..];
    let Some(value) = tail.split_once('=').map(|(_, value)| value) else {
        return false;
    };
    let value = value
        .split([',', '\n'])
        .next()
        .unwrap_or_default()
        .trim();
    clickhouse_setting_is_on(value)
}

fn clickhouse_setting_is_on(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "on" | "yes"
    )
}

/// 全值定位条件。逐列按类型选择比较方式：标量直接比较，文本无法精确往返的
/// 类型（DateTime/Decimal/浮点/复合类型）用 `toString`，未知类型拒绝定位。
/// 不能统一 `CAST`：`CAST('...' AS Map(...))` 在 ClickHouse 直接报 Code 53。
fn clickhouse_identity_where(
    identity: &RowIdentity,
    columns: &[WriteColumn],
) -> fluxdb_core::Result<String> {
    if identity.values.is_empty() {
        return Err(Error::new(ErrorKind::Query, "缺少行身份条件，已取消提交"));
    }
    let mut conditions = Vec::with_capacity(identity.values.len());
    for (name, value) in &identity.values {
        let column = clickhouse_write_column(columns, name)?;
        if value.is_truncated() || matches!(value, CellValue::BinarySummary(_)) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "行身份包含未完整加载的大字段，无法安全定位行；请刷新后重试",
            ));
        }
        let quoted = fluxdb_core::ClickHouseDialect.quote_identifier(&column.column.name);
        conditions.push(match value {
            CellValue::Null => format!("isNull({quoted})"),
            _ => {
                let literal = clickhouse_literal(value);
                match clickhouse_spelling(&column.type_name) {
                    ClickHouseSpelling::Equal => format!("{quoted} = {literal}"),
                    ClickHouseSpelling::Text => format!("toString({quoted}) = {literal}"),
                    ClickHouseSpelling::Unmatchable => {
                        return Err(Error::new(
                            ErrorKind::Unsupported,
                            format!(
                                "字段 {} 的类型 {} 无法按文本精确匹配，不能安全定位行",
                                column.column.name, column.type_name
                            ),
                        ));
                    }
                }
            }
        });
    }
    Ok(conditions.join(" AND "))
}

/// 定位条件里展示文本与列值的比较方式。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClickHouseSpelling {
    /// 字面量能精确转成列类型：`col = literal`，主键索引仍可用。
    Equal,
    /// 字面量无法精确往返，或文本可能对应多个值：`toString(col) = literal`。
    Text,
    /// 未知类型，fail closed，不定位也不写入。
    Unmatchable,
}

/// 去掉 `Nullable(...)` / `LowCardinality(...)` 包装，返回基础类型（可能仍带参数）。
fn clickhouse_base_type(type_name: &str) -> &str {
    let mut current = type_name.trim();
    loop {
        let inner = current
            .strip_prefix("Nullable(")
            .or_else(|| current.strip_prefix("LowCardinality("))
            .and_then(|rest| rest.strip_suffix(')'));
        match inner {
            Some(inner) => current = inner.trim(),
            None => return current,
        }
    }
}

fn clickhouse_spelling(type_name: &str) -> ClickHouseSpelling {
    let base = clickhouse_base_type(type_name);
    match base.split('(').next().unwrap_or(base) {
        "String" | "FixedString" | "Enum8" | "Enum16" | "Bool" | "UUID" | "IPv4" | "IPv6"
        | "Date" | "Date32" | "UInt8" | "UInt16" | "UInt32" | "UInt64" | "UInt128" | "UInt256"
        | "Int8" | "Int16" | "Int32" | "Int64" | "Int128" | "Int256" => ClickHouseSpelling::Equal,
        // DateTime 有时区/重复小时，浮点与 Decimal 的文本不一定精确往返；
        // Array/Tuple/Map 等复合类型的文本只保证能解析，不保证与原值逐位相同。
        "DateTime" | "DateTime64" | "Float32" | "Float64" | "BFloat16" | "Decimal" | "Decimal32"
        | "Decimal64" | "Decimal128" | "Decimal256" | "Time" | "Time64" | "Array" | "Tuple"
        | "Map" | "Nested" | "Point" | "Ring" | "LineString" | "MultiLineString" | "Polygon"
        | "MultiPolygon" => ClickHouseSpelling::Text,
        _ => ClickHouseSpelling::Unmatchable,
    }
}

fn clickhouse_value_expression(value: &CellValue, type_name: &str) -> String {
    match value {
        CellValue::Null => "NULL".to_string(),
        // 显式 CAST 到列类型：TSV 里 Decimal/DateTime/Enum/Array 等都以文本回读，
        // 直接写字符串字面量可能被当成 String 或触发隐式转换。
        _ => format!(
            "CAST({} AS {})",
            clickhouse_literal(value),
            type_name
        ),
    }
}

fn clickhouse_ensure_updatable(column: &WriteColumn) -> fluxdb_core::Result<()> {
    // Map/AggregateFunction 不能从字符串 CAST 或赋值，必须从源头拒绝，
    // 否则服务端报 `Code: 53 Unsupported types to CAST AS Map`。
    let base = clickhouse_base_type(&column.type_name);
    let kind = base.split('(').next().unwrap_or(base);
    if matches!(kind, "Map" | "AggregateFunction") {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "字段 {} 是 {kind} 类型，ClickHouse 不支持从文本更新",
                column.column.name
            ),
        ));
    }
    if column.is_key() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "字段 {} 属于 ClickHouse 主键/排序/分区/采样键，不能直接更新",
                column.column.name
            ),
        ));
    }
    if column.is_computed() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!(
                "字段 {} 是 ALIAS/MATERIALIZED 列，不能直接更新",
                column.column.name
            ),
        ));
    }
    Ok(())
}

/// 把流式正文写进一张 Memory 临时表，返回已引用的表名。
///
/// 正文通过 HTTP 请求体的 `RawBLOB` 格式发送，进程内存只占一个分块。
/// 临时表只在本次 mutation 内存在；失败路径由调用方统一清理。
fn clickhouse_stage_streamed_value(
    client: &ClickHouseClient,
    database: &str,
    stream: &fluxdb_core::StreamedValue,
) -> fluxdb_core::Result<String> {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let table = format!(
        "_fluxdb_stream_{}_{}",
        std::process::id(),
        sequence
    );
    let qualified = format!(
        "{}.{}",
        fluxdb_core::ClickHouseDialect.quote_identifier(database),
        fluxdb_core::ClickHouseDialect.quote_identifier(&table)
    );
    client.query_on(
        &format!("CREATE TABLE {qualified} (`v` String) ENGINE = Memory"),
        false,
        Some(database),
    )?;
    let result = (|| {
        if stream.is_text() {
            clickhouse_validate_streamed_text(stream)?;
        }
        if stream.byte_length == 0 {
            return client
                .query_on(
                    &format!("INSERT INTO {qualified} (`v`) VALUES ('')"),
                    false,
                    Some(database),
                )
                .map(|_| ());
        }
        let mut reader = ClickHouseStreamReader::new(stream);
        client
            .query_with_body(
                &format!("INSERT INTO {qualified} (`v`) FORMAT RawBLOB"),
                Some(database),
                &mut reader,
            )
            .map(|_| ())
    })();
    if let Err(error) = result {
        let _ = client.query_on(&format!("DROP TABLE IF EXISTS {qualified}"), false, Some(database));
        return Err(error);
    }
    Ok(qualified)
}

/// 文本上传在写库前按分块校验 UTF-8：非法字节不能悄悄写进 String 列。
fn clickhouse_validate_streamed_text(
    stream: &fluxdb_core::StreamedValue,
) -> fluxdb_core::Result<()> {
    let mut offset = 0u64;
    while let Some(chunk) = streamed_chunk_at(stream, offset)? {
        if std::str::from_utf8(&chunk).is_err() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "文件不是合法的 UTF-8 文本，无法写入文本字段",
            ));
        }
        offset += chunk.len() as u64;
    }
    Ok(())
}

/// 把受控内容存储里的正文按块喂给 HTTP 请求体。
struct ClickHouseStreamReader<'a> {
    stream: &'a fluxdb_core::StreamedValue,
    offset: u64,
    buffer: Vec<u8>,
    position: usize,
}

impl<'a> ClickHouseStreamReader<'a> {
    fn new(stream: &'a fluxdb_core::StreamedValue) -> Self {
        Self {
            stream,
            offset: 0,
            buffer: Vec::new(),
            position: 0,
        }
    }
}

impl std::io::Read for ClickHouseStreamReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if self.position >= self.buffer.len() {
            let Some(chunk) = streamed_chunk_at(self.stream, self.offset).map_err(|error| {
                std::io::Error::other(format!("读取待写入内容失败：{}", error.message))
            })?
            else {
                return Ok(0);
            };
            self.offset += chunk.len() as u64;
            self.buffer = chunk;
            self.position = 0;
        }
        let available = &self.buffer[self.position..];
        let take = available.len().min(output.len());
        output[..take].copy_from_slice(&available[..take]);
        self.position += take;
        Ok(take)
    }
}

/// 先确认全值条件命中唯一一行。0 行=行已变化，>1 行=存在完全相同的重复行；
/// 两种情况都无法安全定位，直接取消。
fn clickhouse_identity_count(
    client: &ClickHouseClient,
    database: &str,
    table: &str,
    identity: &RowIdentity,
    columns: &[WriteColumn],
) -> fluxdb_core::Result<()> {
    let sql = format!(
        "SELECT count() FROM {table} WHERE {}",
        clickhouse_identity_where(identity, columns)?
    );
    let reply = client.query_on(&sql, true, Some(database))?;
    let page = parse_tsv_page(&reply.body)?.ok_or_else(|| {
        Error::new(ErrorKind::Query, "ClickHouse 未返回行数，已取消提交")
    })?;
    let count = page
        .rows
        .first()
        .and_then(|row| row.values.first())
        .and_then(clickhouse_cell_u64)
        .unwrap_or(0);
    if count == 1 {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::Query,
            format!(
                "行身份命中 {count} 行（需要恰好 1 行），已取消提交；请刷新后重试"
            ),
        ))
    }
}

fn clickhouse_run_mutation(
    client: &ClickHouseClient,
    database: &str,
    sql: &str,
    done: usize,
) -> fluxdb_core::Result<()> {
    client
        .query_on(sql, false, Some(database))
        .map(|_| ())
        .map_err(|error| partial_write_error(error, done))
}

/// ClickHouse 无事务：失败前已执行的项已经生效，必须写进错误消息。
fn partial_write_error(error: Error, done: usize) -> Error {
    if done == 0 {
        return error;
    }
    Error::new(
        error.kind,
        format!(
            "ClickHouse 没有事务；失败前已成功提交 {done} 项更改且已生效。后续失败原因：{}",
            error.message
        ),
    )
}

#[cfg(test)]
mod clickhouse_write_tests {
    use super::*;

    fn column(name: &str, type_name: &str) -> WriteColumn {
        WriteColumn {
            column: Column {
                name: name.to_string(),
                type_name: Some(type_name.to_string()),
                nullable: false,
                primary_key: false,
                comment: None,
            },
            type_name: type_name.to_string(),
            default_kind: String::new(),
            in_primary_key: false,
            in_sorting_key: false,
            in_partition_key: false,
            in_sampling_key: false,
        }
    }

    fn columns() -> Vec<WriteColumn> {
        vec![column("id", "UInt64")]
    }

    #[test]
    fn identity_compares_scalar_by_literal() {
        let identity = RowIdentity {
            values: [("id".to_string(), CellValue::Text("18446744073709551615".into()))]
                .into_iter()
                .collect(),
        };
        assert_eq!(
            clickhouse_identity_where(&identity, &columns()).expect("condition"),
            "`id` = '18446744073709551615'"
        );
    }

    #[test]
    fn identity_compares_composite_by_text() {
        let identity = RowIdentity {
            values: [("m".to_string(), CellValue::Text("{'a':1}".into()))]
                .into_iter()
                .collect(),
        };
        assert_eq!(
            clickhouse_identity_where(&identity, &[column("m", "Map(String, UInt8)")])
                .expect("condition"),
            "toString(`m`) = '{''a'':1}'"
        );
    }

    #[test]
    fn identity_refuses_unknown_type() {
        let identity = RowIdentity {
            values: [("v".to_string(), CellValue::Text("x".into()))]
                .into_iter()
                .collect(),
        };
        let error =
            clickhouse_identity_where(&identity, &[column("v", "SomethingNew")]).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    }

    #[test]
    fn map_and_aggregate_columns_are_not_updatable() {
        for type_name in [
            "Map(String, UInt8)",
            "Nullable(Map(String, UInt8))",
            "AggregateFunction(sum, UInt64)",
        ] {
            let error = clickhouse_ensure_updatable(&column("v", type_name)).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported, "{type_name}");
        }
        assert!(clickhouse_ensure_updatable(&column("v", "Array(UInt8)")).is_ok());
    }

    #[test]
    fn spelling_peels_nullable_and_low_cardinality() {
        assert_eq!(
            clickhouse_spelling("Nullable(UInt64)"),
            ClickHouseSpelling::Equal
        );
        assert_eq!(
            clickhouse_spelling("LowCardinality(Nullable(DateTime))"),
            ClickHouseSpelling::Text
        );
        assert_eq!(
            clickhouse_spelling("Array(Tuple(UInt8, String))"),
            ClickHouseSpelling::Text
        );
    }

    #[test]
    fn lightweight_update_needs_both_hidden_columns() {
        let engine_full = "MergeTree ORDER BY id SETTINGS enable_block_number_column = 1, \
                           enable_block_offset_column = true";
        assert!(clickhouse_engine_setting_is_on(
            engine_full,
            "enable_block_number_column"
        ));
        assert!(clickhouse_engine_setting_is_on(
            engine_full,
            "enable_block_offset_column"
        ));
        assert!(!clickhouse_engine_setting_is_on(
            "MergeTree ORDER BY id SETTINGS enable_block_number_column = 0",
            "enable_block_number_column"
        ));
        assert!(clickhouse_lightweight_update_engine("ReplicatedMergeTree"));
        assert!(!clickhouse_lightweight_update_engine("SummingMergeTree"));
    }

    #[test]
    fn identity_null_uses_is_null() {
        let identity = RowIdentity {
            values: [("id".to_string(), CellValue::Null)].into_iter().collect(),
        };
        assert_eq!(
            clickhouse_identity_where(&identity, &columns()).expect("condition"),
            "isNull(`id`)"
        );
    }
}
