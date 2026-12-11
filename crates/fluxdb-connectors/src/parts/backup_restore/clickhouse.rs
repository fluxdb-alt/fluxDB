// ClickHouse 逻辑备份/恢复。
//
// 没有可移植的原生 dump 工具：这里通过 HTTP 生成标准 SQL（DDL + `FORMAT SQLInsert`），
// 恢复时逐条执行。ClickHouse 无事务，失败前已执行的语句不会回滚，进度消息会如实说明。
//
// 一致性：ClickHouse 的 HTTP 接口没有跨请求快照；本模块在 manifest 中标记
// `consistent=false`，并发写入时备份可能包含不同时间点的数据。

// 单页行数。`SQLInsert` 把一页写成一条单行 `INSERT`；恢复端单行上限 16 MiB，
// 所以单行本身超过该上限的超大字段可以备份但无法自动恢复。分页仍需保留：
// 整表单条 INSERT 会更长，恢复端必须整条语句进内存。
const CLICKHOUSE_BACKUP_PAGE_ROWS: u64 = 1000;

fn logical_backup_clickhouse(
    request: &BackupRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DatabaseTaskProgress),
) -> fluxdb_core::Result<BackupManifest> {
    let resolved = resolve_backup_scope(request)?;
    let connector = connector_for(&request.config)?;
    let root = ObjectPath {
        connection_id: request.config.id,
        database: Some(request.database.clone()),
        schema: None,
        name: String::new(),
        kind: ObjectKind::Schema,
    };
    let objects = connector.list_objects(Some(&root))?;
    let selected: std::collections::BTreeSet<&str> =
        resolved.keys.iter().map(String::as_str).collect();
    let mut objects: Vec<_> = objects
        .into_iter()
        .filter(|object| {
            matches!(
                object.path.kind,
                ObjectKind::Table | ObjectKind::View | ObjectKind::Dictionary
            ) && selected.contains(object.path.name.as_str())
        })
        .collect();
    // 恢复按脚本顺序执行：字典先建（表的物化列/查询可能引用它），再建表，
    // 最后建视图（视图可能引用表）。排序值越大越晚。
    objects.sort_by_key(|object| match object.path.kind {
        ObjectKind::Dictionary => 0,
        ObjectKind::Table => 1,
        _ => 2,
    });
    if objects.len() != resolved.keys.len() {
        let found: std::collections::BTreeSet<&str> = objects
            .iter()
            .map(|object| object.path.name.as_str())
            .collect();
        let missing: Vec<&str> = resolved
            .keys
            .iter()
            .map(String::as_str)
            .filter(|key| !found.contains(key))
            .collect();
        return Err(task_error(format!(
            "所选对象在数据库中不存在：{}",
            missing.join("、")
        )));
    }

    let client = ClickHouseClient::connect(&request.config)?;
    let mut writer = std::io::BufWriter::new(new_output(&request.output)?);
    writeln!(writer, "-- fluxDB ClickHouse logical backup").map_err(io_error)?;
    let mut meta = manifest(request, Vec::new());
    let mut skipped = Vec::new();
    for object in objects {
        canceled(cancel)?;
        report(progress, "对象", format!("正在导出 {}", object.path.name));
        let is_dictionary = object.path.kind == ObjectKind::Dictionary;
        // 字典没有可导出的行数据；纯数据备份里它只会产生一个空对象。
        if is_dictionary && !request.include_schema {
            report(
                progress,
                "对象",
                format!("跳过字典 {}：数据备份不包含字典定义", object.path.name),
            );
            skipped.push(object.path.name);
            continue;
        }
        if request.include_schema {
            let (ddl, drop_keyword) =
                clickhouse_backup_ddl(&client, &request.database, &object.path)?;
            // 字典 DDL 可能带外部源凭据：23.3+ 默认脱敏为 [HIDDEN]，
            // 开启 display_secrets 后则是明文。两种都不能写进备份文件。
            // 外部数据源还会在恢复时发起网络访问，同样不进入自动恢复脚本。
            if is_dictionary
                && let Some(reason) = clickhouse_dictionary_export_blocker(&ddl)
            {
                report(
                    progress,
                    "对象",
                    format!("跳过字典 {}：{reason}", object.path.name),
                );
                skipped.push(object.path.name);
                continue;
            }
            // 普通表/视图也可能用外部引擎或表函数（S3、MySQL、remote 等）。
            // 这些定义在恢复时会被拒绝或发起外部访问，导出端提前跳过并如实标记。
            if !is_dictionary && clickhouse_contains_external_access(&ddl) {
                report(
                    progress,
                    "对象",
                    format!(
                        "跳过对象 {}：定义引用外部数据源，恢复时会访问外部系统",
                        object.path.name
                    ),
                );
                skipped.push(object.path.name);
                continue;
            }
            writeln!(
                writer,
                "DROP {drop_keyword} IF EXISTS {};",
                fluxdb_core::ClickHouseDialect.quote_identifier(&object.path.name)
            )
            .map_err(io_error)?;
            writeln!(writer, "{ddl};").map_err(io_error)?;
        }
        let rows = if request.include_data && object.path.kind == ObjectKind::Table {
            Some(clickhouse_backup_table_data(
                &client,
                &request.database,
                &object.path,
                &mut writer,
                cancel,
                progress,
            )?)
        } else {
            None
        };
        meta.objects.push(object.path.name.clone());
        meta.object_stats.push(BackupObjectStats {
            name: object.path.name,
            rows,
        });
    }
    // 跳过的字典不属于失败，但备份内容确实不完整；用 complete=false 让历史与 UI 如实展示。
    if !skipped.is_empty() {
        meta.complete = false;
        meta.failed_objects = skipped;
    }
    // HTTP 请求彼此独立，没有跨对象一致快照；明确标注，避免恢复时误称为一致备份。
    meta.consistent = Some(false);
    writer.flush().map_err(io_error)?;
    drop(writer);
    finalize_embedded_manifest(&request.output, &mut meta)?;
    Ok(meta)
}

/// 返回 `(DDL, DROP 关键字)`。普通视图用 `DROP VIEW`；物化/窗口/实时视图
/// 与表一样必须 `DROP TABLE`。实参从 DDL 前缀推导，避免再查一次引擎。
fn clickhouse_backup_ddl(
    client: &ClickHouseClient,
    database: &str,
    path: &ObjectPath,
) -> fluxdb_core::Result<(String, &'static str)> {
    let sql = format!(
        "SELECT create_table_query FROM system.tables \
         WHERE database = {} AND name = {}",
        clickhouse_sql_string(database),
        clickhouse_sql_string(&path.name)
    );
    let page = clickhouse_query_page(client, &sql)?;
    let ddl = page
        .rows
        .first()
        .and_then(|row| row.values.first())
        .and_then(clickhouse_cell_text)
        .filter(|ddl| !ddl.is_empty())
        .ok_or_else(|| task_error("ClickHouse 未返回建表语句"))?;
    let upper = ddl.trim_start().to_ascii_uppercase();
    let drop_keyword = if upper.starts_with("CREATE VIEW ") {
        "VIEW"
    } else if upper.starts_with("CREATE DICTIONARY ") {
        "DICTIONARY"
    } else if [
        "CREATE TABLE ",
        "CREATE MATERIALIZED VIEW ",
        "CREATE LIVE VIEW ",
        "CREATE WINDOW VIEW ",
    ]
    .iter()
    .any(|prefix| upper.starts_with(prefix))
    {
        "TABLE"
    } else {
        return Err(task_error(format!(
            "暂不支持备份该 ClickHouse 对象类型：{}",
            ddl.lines().next().unwrap_or_default()
        )));
    };
    Ok((clickhouse_unqualify_database(&ddl, database), drop_keyword))
}

/// 备份可导出的字典必须满足：源是本机 ClickHouse、且定义不含凭据。
///
/// 外部源（MySQL/S3/HTTP/远端 ClickHouse 等）会在恢复时发起网络访问，
/// 既越过自动恢复的外部访问限制，也通常带凭据；直接跳过并提示。
fn clickhouse_dictionary_export_blocker(ddl: &str) -> Option<&'static str> {
    let upper = ddl.to_ascii_uppercase();
    if upper.contains("[HIDDEN]")
        || upper.contains("PASSWORD")
        || upper.contains("SECRET_ACCESS_KEY")
    {
        return Some("定义含外部源凭据，备份文件不保存凭据");
    }
    if !clickhouse_dictionary_source_is_local(&upper) {
        return Some("定义引用外部数据源，恢复时会访问外部系统");
    }
    None
}

/// 只接受 `SOURCE(CLICKHOUSE(...))` 且未显式指向远端主机（含命名集合）的定义。
fn clickhouse_dictionary_source_is_local(ddl_upper: &str) -> bool {
    let Some(source) = ddl_upper.find("SOURCE(CLICKHOUSE(") else {
        return false;
    };
    let source = &ddl_upper[source..];
    if source.contains("NAMED_COLLECTION") {
        return false;
    }
    let Some(host) = source.find("HOST") else {
        return true;
    };
    let value = source[host + "HOST".len()..]
        .split('\'')
        .nth(1)
        .map(str::trim)
        .unwrap_or_default();
    matches!(value, "LOCALHOST" | "127.0.0.1" | "::1")
}

/// 去掉同库限定名，让 DDL 恢复到目标库而不是源库。
///
/// 只处理引号外的 `db.` / `` `db`. ``；字符串字面量与其它库的限定名保持原样
/// （后者会被恢复校验拒绝，避免误连外部数据库）。
fn clickhouse_unqualify_database(sql: &str, database: &str) -> String {
    let raw = format!("{database}.");
    let quoted = format!("{}.", fluxdb_core::ClickHouseDialect.quote_identifier(database));
    let mut output = String::with_capacity(sql.len());
    let mut quote = None;
    let mut escaped = false;
    let chars: Vec<char> = sql.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            index += 1;
            continue;
        }
        // 先匹配库限定名：带引号的库名本身以反引号开头，不能先进入引号状态。
        let rest: String = chars[index..].iter().collect();
        if rest.starts_with(&quoted) {
            index += quoted.chars().count();
            continue;
        }
        if rest.starts_with(&raw) {
            index += raw.chars().count();
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            output.push(ch);
            index += 1;
            continue;
        }
        output.push(ch);
        index += 1;
    }
    output
}

/// 把一张表的数据写成 `INSERT ... VALUES ...;` 并直接流式写入备份文件。
///
/// `FORMAT SQLInsert` 由服务端负责转义与类型格式化；分页只控制单次响应体大小，
/// 每页仍直接写文件，不在进程内存里拼接整表。
fn clickhouse_backup_table_data(
    client: &ClickHouseClient,
    database: &str,
    path: &ObjectPath,
    writer: &mut impl Write,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DatabaseTaskProgress),
) -> fluxdb_core::Result<u64> {
    let columns = clickhouse_backup_columns(client, database, &path.name)?;
    if columns.is_empty() {
        return Ok(0);
    }
    let select_list = columns
        .iter()
        .map(|column| fluxdb_core::ClickHouseDialect.quote_identifier(column))
        .collect::<Vec<_>>()
        .join(", ");
    let table = fluxdb_core::ClickHouseDialect.qualified_object_name(path);
    let count_sql = format!("SELECT count() FROM {table}");
    let count_page = clickhouse_query_page(client, &count_sql)?;
    let total = count_page
        .rows
        .first()
        .and_then(|row| row.values.first())
        .and_then(clickhouse_cell_u64)
        .ok_or_else(|| task_error("ClickHouse 未返回表行数"))?;
    if total == 0 {
        return Ok(0);
    }

    let quoted_name = fluxdb_core::ClickHouseDialect.quote_identifier(&path.name);
    let settings = format!(
        "output_format_sql_insert_table_name = {}",
        clickhouse_sql_string(&quoted_name)
    );
    let mut offset = 0u64;
    while offset < total {
        canceled(cancel)?;
        // 分页必须按整行全序：没有 ORDER BY 时服务端可因 part 顺序/合并在两次
        // 请求间重排行，OFFSET 分页就会重复或漏掉记录。`ORDER BY ALL` 对可比较
        // 类型给出稳定的全行排序；遇到不可比较类型时宁可报错，不能静默丢数据。
        let sql = format!(
            "SELECT {select_list} FROM {table} ORDER BY ALL \
             LIMIT {CLICKHOUSE_BACKUP_PAGE_ROWS} OFFSET {offset} \
             FORMAT SQLInsert SETTINGS {settings}"
        );
        client.query_to_writer(&sql, Some(database), writer, cancel)?;
        offset = offset.saturating_add(CLICKHOUSE_BACKUP_PAGE_ROWS);
        if total > CLICKHOUSE_BACKUP_PAGE_ROWS {
            report(
                progress,
                "对象",
                format!(
                    "{} 已导出 {} / {} 行",
                    path.name,
                    offset.min(total),
                    total
                ),
            );
        }
    }
    Ok(total)
}

/// 可插入列：ALIAS/MATERIALIZED/EPHEMERAL 由服务端生成，不能出现在 INSERT 中。
fn clickhouse_backup_columns(
    client: &ClickHouseClient,
    database: &str,
    table: &str,
) -> fluxdb_core::Result<Vec<String>> {
    let sql = format!(
        "SELECT name FROM system.columns \
         WHERE database = {} AND table = {} \
         AND default_kind NOT IN ('ALIAS', 'MATERIALIZED', 'EPHEMERAL') \
         ORDER BY position",
        clickhouse_sql_string(database),
        clickhouse_sql_string(table)
    );
    let page = clickhouse_query_page(client, &sql)?;
    Ok(page
        .rows
        .into_iter()
        .filter_map(|row| row.values.first().and_then(clickhouse_cell_text))
        .collect())
}

/// 逐条执行恢复 SQL。ClickHouse 没有客户端工具，也没有事务。
fn clickhouse_restore_script(
    request: &RestoreRequest,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DatabaseTaskProgress),
) -> fluxdb_core::Result<()> {
    let client = ClickHouseClient::connect(&request.config)?;
    // 逐表模式先把过滤后的脚本落到临时文件，执行路径与整库一致。
    let temp_sql_path = if request.table_decisions.is_empty() {
        None
    } else {
        let (parts, stmts) = partition_statements(&request.source, DatabaseKind::ClickHouse, cancel)?;
        let connector = connector_for(&request.config)?;
        let existing = target_table_keys(DatabaseKind::ClickHouse, request, &*connector)?;
        let skeys = structure_keys(&parts, &request.table_decisions, &existing);
        let (sql, warnings) =
            reconstruct_sql(DatabaseKind::ClickHouse, &stmts, &request.table_decisions, &skeys);
        for warning in warnings {
            report(progress, "恢复", format!("提示：{warning}"));
        }
        let temp = std::env::temp_dir().join(format!(
            "fluxdb-restore-ch-{}-{}.sql",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        fs::write(&temp, sql).map_err(io_error)?;
        Some(temp)
    };
    let path = temp_sql_path.as_deref().unwrap_or(&request.source);
    report(progress, "恢复", "正在导入 SQL，遇错停止；ClickHouse 无事务");
    let mut count = 0usize;
    let outcome = for_each_statement(path, DatabaseKind::ClickHouse, cancel, &mut |statement| {
        canceled(cancel)?;
        client
            .query_on(statement, false, Some(&request.target))
            .map_err(|error| {
                task_error(format!(
                    "第 {} 条语句执行失败：{}；此前已执行的语句不会回滚",
                    count + 1,
                    error.message
                ))
            })?;
        count += 1;
        if count.is_multiple_of(100) {
            report(progress, "恢复", format!("已执行 {count} 条语句"));
        }
        Ok(())
    });
    if let Some(path) = temp_sql_path {
        let _ = fs::remove_file(path);
    }
    outcome?;
    report(progress, "恢复", format!("SQL 执行完成，共 {count} 条语句"));
    Ok(())
}

#[cfg(test)]
mod clickhouse_backup_tests {
    use super::*;

    #[test]
    fn unqualifies_only_same_database_outside_literals() {
        let sql = "CREATE VIEW db.v AS SELECT * FROM db.t WHERE s = 'db.t'";
        assert_eq!(
            clickhouse_unqualify_database(sql, "db"),
            "CREATE VIEW v AS SELECT * FROM t WHERE s = 'db.t'"
        );
        assert_eq!(
            clickhouse_unqualify_database("SELECT * FROM other.t", "db"),
            "SELECT * FROM other.t"
        );
    }

    #[test]
    fn unqualifies_quoted_database() {
        let sql = "SELECT * FROM `db`.`t`";
        assert_eq!(clickhouse_unqualify_database(sql, "db"), "SELECT * FROM `t`");
    }

    #[test]
    fn dictionary_export_rejects_credentials_and_external_sources() {
        for ddl in [
            "CREATE DICTIONARY `d` (...) SOURCE(CLICKHOUSE(password '[HIDDEN]'))",
            "CREATE DICTIONARY `d` (...) SOURCE(MYSQL(user 'u' password 'p'))",
            "CREATE DICTIONARY `d` (...) SOURCE(S3(secret_access_key 's'))",
            "CREATE DICTIONARY `d` (...) SOURCE(CLICKHOUSE(host 'remote' table 'src'))",
            "CREATE DICTIONARY `d` (...) SOURCE(CLICKHOUSE(named_collection 'c'))",
        ] {
            assert!(clickhouse_dictionary_export_blocker(ddl).is_some(), "{ddl}");
        }
        for ddl in [
            "CREATE DICTIONARY `d` (`id` UInt64) PRIMARY KEY id SOURCE(CLICKHOUSE(table 'src')) LAYOUT(HASHED()) LIFETIME(0)",
            "CREATE DICTIONARY `d` (`id` UInt64) PRIMARY KEY id SOURCE(CLICKHOUSE(host 'localhost' table 'src')) LAYOUT(HASHED()) LIFETIME(0)",
        ] {
            assert!(clickhouse_dictionary_export_blocker(ddl).is_none(), "{ddl}");
        }
    }
}
