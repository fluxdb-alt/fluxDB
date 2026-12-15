/// 只接受可静态分析的 SQL dump 子集；解析失败明确拒绝，不重写目标库名。
fn validate_script(
    path: &Path,
    kind: DatabaseKind,
    cancel: &AtomicBool,
) -> fluxdb_core::Result<()> {
    let mut count = 0;
    for_each_statement(path, kind, cancel, &mut |statement| {
        validate_statement(statement.trim(), kind)?;
        count += 1;
        Ok(())
    })?;
    if count == 0 {
        return Err(task_error("SQL 文件没有可恢复的语句"));
    }
    Ok(())
}

/// 按 SQL 语句切分备份文件，逐条回调（回调内可校验/归类）。语句为去掉普通注释后的可执行文本。
/// 处理 `--`/`#` 注释、`/*!...*/` 可执行注释、反引号/单/双引号，按 `;` 切分；PG COPY 数据块原样跳过。
fn for_each_statement(
    path: &Path,
    kind: DatabaseKind,
    cancel: &AtomicBool,
    f: &mut dyn FnMut(&str) -> fluxdb_core::Result<()>,
) -> fluxdb_core::Result<()> {
    use std::io::BufRead;
    let mut input = std::io::BufReader::new(fs::File::open(path).map_err(io_error)?);
    let mut line = Vec::new();
    let mut statement = String::new();
    let mut quote = None;
    // SQL Server 方括号标识符可能包含 `;` 或 `--`，切分时必须整体跳过。
    let mut bracket = false;
    let mut block = false;
    let mut executable = false;
    let mut escaped = false;
    let mut copy_data = false;
    loop {
        canceled(cancel)?;
        line.clear();
        // 有界读取，过长语句不吞掉内存，也不冒险拆分后执行。
        let n = (&mut input)
            .take(16 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut line)
            .map_err(io_error)?;
        if n == 0 {
            break;
        }
        if n > 16 * 1024 * 1024 {
            return Err(task_error("SQL 行超过 16 MiB，暂不支持自动恢复"));
        }
        let text =
            std::str::from_utf8(&line).map_err(|_| task_error("SQL 恢复只支持 UTF-8 文本"))?;
        if copy_data {
            // COPY 数据保持原样交给 psql；其中的分号、反斜杠和引号不是 SQL。
            if text.trim_end_matches(['\r', '\n']) == "\\." {
                copy_data = false;
            }
            continue;
        }
        if quote.is_none() && !block && text.trim_start().starts_with('\\') {
            let cmd = text.split_whitespace().next().unwrap_or_default();
            if kind == DatabaseKind::Postgres && matches!(cmd, "\\restrict" | "\\unrestrict") {
                continue;
            }
            return Err(task_error(
                "脚本含客户端元命令/COPY 数据块，当前自动恢复不支持",
            ));
        }
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let ch = chars[i];
            let next = chars.get(i + 1).copied();
            if block {
                if ch == '*' && next == Some('/') {
                    block = false;
                    executable = false;
                    statement.push(' ');
                    i += 2;
                    continue;
                }
                if executable {
                    statement.push(ch);
                }
                i += 1;
                continue;
            }
            if let Some(q) = quote {
                statement.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    if next == Some(q) {
                        statement.push(q);
                        i += 1;
                    } else {
                        quote = None;
                    }
                }
            } else if bracket {
                statement.push(ch);
                if ch == ']' {
                    if next == Some(']') {
                        statement.push(']');
                        i += 1;
                    } else {
                        bracket = false;
                    }
                }
            } else if ch == '-' && next == Some('-') || ch == '#' && kind != DatabaseKind::Postgres
            {
                break;
            } else if ch == '/' && next == Some('*') {
                block = true;
                executable = chars.get(i + 2) == Some(&'!');
                i += if executable { 3 } else { 2 };
                if executable {
                    while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
                        i += 1;
                    }
                }
                continue;
            } else if matches!(ch, '\'' | '"' | '`') {
                quote = Some(ch);
                statement.push(ch);
            } else if ch == '[' && kind == DatabaseKind::SqlServer {
                bracket = true;
                statement.push(ch);
            } else if ch == ';' {
                if !statement.trim().is_empty() {
                    f(statement.trim())?;
                    copy_data = kind == DatabaseKind::Postgres
                        && statement
                            .trim_start()
                            .to_ascii_uppercase()
                            .starts_with("COPY ");
                    if copy_data && !chars[i + 1..].iter().all(|c| c.is_whitespace()) {
                        return Err(task_error("COPY 数据必须从下一行开始"));
                    }
                }
                statement.clear();
            } else {
                statement.push(ch);
            }
            i += 1;
        }
        statement.push('\n');
        if statement.len() > 16 * 1024 * 1024 {
            return Err(task_error("SQL 语句超过 16 MiB，暂不支持自动恢复"));
        }
    }
    if copy_data {
        return Err(task_error("COPY 数据块缺少结束标记，备份可能被截断"));
    }
    if quote.is_some() || block || bracket {
        return Err(task_error("SQL 备份被截断或包含不支持的引用语法"));
    }
    if !statement.trim().is_empty() {
        f(statement.trim())?;
    }
    Ok(())
}
/// 去掉 ClickHouse 建表语句末尾的顶层 `SETTINGS ...`，只用于解析校验。
fn clickhouse_strip_settings(sql: &str) -> String {
    let mut quote = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let chars: Vec<char> = sql.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(active) = quote {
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
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 && (ch == 's' || ch == 'S') => {
                let rest: String = chars[index..].iter().collect();
                let upper = rest.to_ascii_uppercase();
                if upper.starts_with("SETTINGS")
                    && chars
                        .get(index + "SETTINGS".len())
                        .is_none_or(|ch| !ch.is_ascii_alphanumeric() && *ch != '_')
                {
                    return chars[..index]
                        .iter()
                        .collect::<String>()
                        .trim_end()
                        .to_string();
                }
            }
            _ => {}
        }
        index += 1;
    }
    sql.to_string()
}

/// 取 ClickHouse 视图 DDL 顶层 `AS` 之后的查询文本（`SELECT`/`WITH` 开头）。
fn clickhouse_view_query(sql: &str) -> Option<&str> {
    let mut quote = None;
    let mut escaped = false;
    let mut depth = 0usize;
    let mut previous = None;
    for (index, ch) in sql.char_indices() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            previous = Some(ch);
            continue;
        }
        match ch {
            '\'' | '"' | '`' => quote = Some(ch),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0
                && previous.is_none_or(|c: char| !c.is_alphanumeric() && c != '_')
                && sql[index..]
                    .get(..2)
                    .is_some_and(|word| word.eq_ignore_ascii_case("as")) =>
            {
                let after = &sql[index + 2..];
                let query = after.trim_start();
                let boundary = after.len() != query.len();
                let starts_query = ["SELECT", "WITH"].iter().any(|p| {
                    query
                        .get(..p.len())
                        .is_some_and(|word| word.eq_ignore_ascii_case(p))
                });
                if boundary && starts_query {
                    return Some(query);
                }
            }
            _ => {}
        }
        previous = Some(ch);
    }
    None
}

/// ClickHouse 脚本是否包含可访问外部资源的表函数或引擎。
///
/// 先去掉字符串字面量和空白再匹配，避免把 INSERT 数据里的 `file(` 当成表函数。
fn clickhouse_contains_external_access(sql: &str) -> bool {
    let mut code = String::with_capacity(sql.len());
    let mut quote = None;
    let mut escaped = false;
    for ch in sql.chars() {
        if let Some(active) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == active {
                quote = None;
            }
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            continue;
        }
        if !ch.is_whitespace() {
            code.push(ch.to_ascii_lowercase());
        }
    }
    const BLOCKED_FUNCTIONS: &[&str] = &[
        "file(",
        "url(",
        "s3(",
        "s3cluster(",
        "hdfs(",
        "remote(",
        "remotesecure(",
        "mysql(",
        "postgresql(",
        "jdbc(",
        "odbc(",
        "mongodb(",
        "redis(",
        "sqlite(",
        "executable(",
        "input(",
        "cluster(",
        "clusterallreplicas(",
    ];
    const BLOCKED_ENGINES: &[&str] = &[
        "engine=file",
        "engine=url",
        "engine=s3",
        "engine=hdfs",
        "engine=mysql",
        "engine=postgresql",
        "engine=jdbc",
        "engine=odbc",
        "engine=mongodb",
        "engine=redis",
        "engine=sqlite",
        "engine=executable",
    ];
    BLOCKED_FUNCTIONS.iter().any(|pattern| code.contains(pattern))
        || BLOCKED_ENGINES
            .iter()
            .any(|pattern| code.contains(pattern))
}

fn validate_statement(sql: &str, kind: DatabaseKind) -> fluxdb_core::Result<()> {
    use sqlparser::{
        ast::{
            CopySource, CopyTarget, Expr, FunctionArg, FunctionArgExpr, FunctionArguments,
            Statement, Value, visit_expressions, visit_relations,
        },
        dialect::{
            ClickHouseDialect as SqlparserClickHouseDialect, MySqlDialect, PostgreSqlDialect,
        },
        parser::Parser,
    };
    use std::ops::ControlFlow;
    let dialect: &dyn sqlparser::dialect::Dialect = match kind {
        DatabaseKind::Postgres => &PostgreSqlDialect {},
        DatabaseKind::ClickHouse => &SqlparserClickHouseDialect {},
        _ => &MySqlDialect {},
    };
    // mysqldump 的 ALTER TABLE ... DISABLE/ENABLE KEYS 是临时禁用/启用索引，
    // 只影响目标表索引，安全；sqlparser 的 MySqlDialect 解析不了，单独放行。
    let upper = sql.trim().to_ascii_uppercase();
    if kind == DatabaseKind::ClickHouse {
        let allowed = [
            "CREATE TABLE ",
            "CREATE VIEW ",
            "CREATE MATERIALIZED VIEW ",
            "CREATE LIVE VIEW ",
            "CREATE WINDOW VIEW ",
            "DROP TABLE IF EXISTS ",
            "DROP VIEW IF EXISTS ",
            "CREATE DICTIONARY ",
            "DROP DICTIONARY IF EXISTS ",
            "INSERT INTO ",
            "TRUNCATE TABLE ",
        ];
        if !allowed.iter().any(|prefix| upper.starts_with(prefix)) {
            return Err(task_error(
                "ClickHouse 恢复只接受建表/建视图、删表、插入和清空语句；请人工检查",
            ));
        }
        if upper.starts_with("INSERT INTO ") && !upper.contains(" VALUES ") {
            return Err(task_error(
                "ClickHouse 恢复只接受带 VALUES 的插入语句，禁止 INSERT ... SELECT",
            ));
        }
        if clickhouse_contains_external_access(sql) {
            return Err(task_error(
                "脚本包含可访问外部资源的 ClickHouse 表函数或引擎，禁止自动恢复",
            ));
        }
        // sqlparser 的 ClickHouse 方言不解析 CREATE/DROP DICTIONARY；
        // 前缀白名单与外部源扫描已在上方完成，这里直接放行。
        if upper.starts_with("CREATE DICTIONARY ") {
            if !clickhouse_dictionary_source_is_local(&upper) {
                return Err(task_error(
                    "字典定义引用外部数据源，恢复时会访问外部系统；请人工检查",
                ));
            }
            return Ok(());
        }
        if upper.starts_with("DROP DICTIONARY ") {
            return Ok(());
        }
    }
    if upper.starts_with("ALTER TABLE ")
        && (upper.trim_end().ends_with(" DISABLE KEYS")
            || upper.trim_end().ends_with(" ENABLE KEYS"))
    {
        return Ok(());
    }
    // sqlparser 不支持物化/实时/窗口视图的 ENGINE、SETTINGS、POPULATE 等子句，
    // 只解析定义查询：仍能拦截跨库引用；外部表函数/引擎已由整句扫描拦截。
    if kind == DatabaseKind::ClickHouse
        && (upper.starts_with("CREATE MATERIALIZED VIEW ")
            || upper.starts_with("CREATE LIVE VIEW ")
            || upper.starts_with("CREATE WINDOW VIEW "))
    {
        let (name, schema) = read_qualified_ident(sql, 3);
        if name.is_none() || schema.is_some() {
            return Err(task_error(
                "脚本包含显式数据库限定名，不能保证只恢复到选定目标",
            ));
        }
        let query = clickhouse_view_query(sql)
            .ok_or_else(|| task_error("无法解析视图定义中的查询语句，请人工检查脚本"))?;
        let statements = Parser::parse_sql(dialect, query)
            .map_err(|_| task_error("SQL 含无法可靠解析的语句，自动恢复已停止；请人工检查脚本"))?;
        for statement in &statements {
            let relations = visit_relations(statement, |name| {
                if name.0.len() > 1 {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            });
            if relations.is_break() {
                return Err(task_error(
                    "脚本包含显式数据库限定名，不能保证只恢复到选定目标",
                ));
            }
        }
        return Ok(());
    }
    // sqlparser 的 ClickHouseDialect 不解析建表末尾的 SETTINGS 子句；
    // 它只是表级参数，去掉后再做结构校验，执行时仍使用原始语句。
    let parse_sql = if kind == DatabaseKind::ClickHouse {
        clickhouse_strip_settings(sql)
    } else {
        sql.to_string()
    };
    let statements = Parser::parse_sql(dialect, &parse_sql)
        .map_err(|_| task_error("SQL 含无法可靠解析的语句，自动恢复已停止；请人工检查脚本"))?;
    if statements.len() != 1 {
        return Err(task_error("恢复语句边界不明确"));
    }
    for statement in &statements {
        let rendered = statement.to_string().to_ascii_uppercase();
        let copy = matches!(statement, Statement::Copy {
            source: CopySource::Table { .. }, to: false, target: CopyTarget::Stdin,
            options, legacy_options, ..
        } if kind == DatabaseKind::Postgres && options.is_empty() && legacy_options.is_empty());
        let allowed = [
            "CREATE SCHEMA ",
            "CREATE TABLE ",
            "CREATE VIEW ",
            "CREATE MATERIALIZED VIEW ",
            "CREATE SEQUENCE ",
            "CREATE INDEX ",
            "CREATE UNIQUE INDEX ",
            "ALTER TABLE ",
            "ALTER SEQUENCE ",
            "INSERT INTO ",
            "DROP TABLE IF EXISTS ",
            "DROP VIEW IF EXISTS ",
            "SET ",
            // mysqldump 标准锁表语句：只锁目标表，安全。
            "LOCK TABLE ",
            "LOCK TABLES ",
            "UNLOCK TABLES",
            // 仅 ClickHouse 使用；已在上面的 CH 专属白名单中校验。
            "TRUNCATE TABLE ",
        ];
        let sequence = rendered.starts_with("SELECT PG_CATALOG.SETVAL(")
            || rendered.starts_with("SELECT PG_CATALOG.SET_CONFIG('SEARCH_PATH', '', FALSE)");
        if !allowed.iter().any(|p| rendered.starts_with(p)) && !sequence && !copy {
            return Err(task_error(
                "脚本包含当前不支持的对象、数据库切换或动态 SQL；请人工检查",
            ));
        }
        // SET 必须为会话设置；不允许修改实例状态或改变后续解析的字符串语义。
        if rendered.starts_with("SET ")
            && (rendered.contains("GLOBAL")
                || rendered.contains("GTID")
                || rendered.contains("PERSIST")
                || rendered.contains("ROLE")
                || rendered.contains("AUTHORIZATION"))
        {
            return Err(task_error("脚本包含实例级或身份设置，禁止自动恢复"));
        }
        if rendered.contains("DEFINER")
            || rendered.contains("INTO OUTFILE")
            || rendered.contains("INTO DUMPFILE")
            || rendered.contains("DIRECTORY")
            || rendered.contains("TABLESPACE")
            // CREATE TABLE ... AS SELECT 会把数据来源藏进 DDL；视图的 AS SELECT 是定义本身。
            || (rendered.contains(" AS SELECT ")
                && !(kind == DatabaseKind::ClickHouse
                    && (rendered.starts_with("CREATE VIEW ")
                        || rendered.starts_with("CREATE MATERIALIZED VIEW ")
                        || rendered.starts_with("CREATE LIVE VIEW ")
                        || rendered.starts_with("CREATE WINDOW VIEW "))))
        {
            return Err(task_error("脚本包含无法安全限定范围的对象定义"));
        }
        if kind == DatabaseKind::TiDb
            && (rendered.contains("FOREIGN KEY") || rendered.starts_with("CREATE SEQUENCE"))
        {
            return Err(task_error(
                "此 TiDB 恢复包含需要版本相关检查的外键/序列，当前不支持自动恢复",
            ));
        }
        let relations = visit_relations(statement, |name| {
            if name.0.len() > if kind == DatabaseKind::Postgres { 2 } else { 1 } {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        if relations.is_break() {
            return Err(task_error(
                "脚本包含显式数据库限定名，不能保证只恢复到选定目标",
            ));
        }
        // 收集首个被拦的函数名，报错时点名，方便用户定位是哪张表/默认值触发。
        let blocked_function = std::cell::RefCell::new(None);
        let expressions = visit_expressions(statement, |expr| {
            if let Expr::Function(function) = expr {
                // ClickHouse 的标量函数数量多且持续新增，逐个白名单会让合法备份无法恢复；
                // 外部资源访问已在语句级按表函数/引擎名拦截。
                if kind == DatabaseKind::ClickHouse {
                    return ControlFlow::Continue(());
                }
                let name = function.name.to_string().to_ascii_lowercase();
                // MySQL 前缀索引 `KEY idx (col(255))` 会被解析成函数 `col(255)`。
                // 参数全为纯数字字面量且名字是单段标识符时按列前缀对待，不是真正的函数调用。
                // 双段名（如 otherdb.func(1)）不当作索引前缀，避免跨库函数被放行。
                let prefix_args = match &function.args {
                    FunctionArguments::List(list) => Some(&list.args),
                    _ => None,
                };
                let is_simple_name = function.name.0.len() == 1;
                let index_prefix = is_simple_name
                    && prefix_args.is_some_and(|args| {
                        !args.is_empty()
                            && args.iter().all(|a| {
                                matches!(
                                    a,
                                    FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Value(
                                        sqlparser::ast::ValueWithSpan {
                                            value: Value::Number(..),
                                            ..
                                        }
                                    )))
                                )
                            })
                    });
                // 白名单：只放行只读/会话内、无跨库读写的函数。MySQL 额外放行常用
                // 内建函数（uuid/随机/日期/字符串/数值聚合等）；Postgres 保持最小集。
                let mut allowed_functions: Vec<&str> =
                    vec!["nextval", "now", "current_timestamp"];
                if kind.is_mysql_family() {
                    allowed_functions.extend([
                        "pg_catalog.setval",
                        "pg_catalog.set_config",
                        "uuid",
                        "uuid_short",
                        "current_date",
                        "current_time",
                        "curdate",
                        "curtime",
                        "sysdate",
                        "localtime",
                        "localtimestamp",
                        "unix_timestamp",
                        "from_unixtime",
                        "date_format",
                        "date",
                        "time",
                        "year",
                        "month",
                        "day",
                        "hour",
                        "minute",
                        "second",
                        "datediff",
                        "date_add",
                        "date_sub",
                        "last_day",
                        "dayofweek",
                        "dayofmonth",
                        "dayofyear",
                        "coalesce",
                        "ifnull",
                        "nullif",
                        "if",
                        "concat",
                        "concat_ws",
                        "greatest",
                        "least",
                        "length",
                        "char_length",
                        "character_length",
                        "octet_length",
                        "bit_length",
                        "upper",
                        "lower",
                        "ucase",
                        "lcase",
                        "trim",
                        "ltrim",
                        "rtrim",
                        "replace",
                        "substring",
                        "substr",
                        "left",
                        "right",
                        "mid",
                        "lpad",
                        "rpad",
                        "repeat",
                        "reverse",
                        "locate",
                        "instr",
                        "find_in_set",
                        "ascii",
                        "ord",
                        "hex",
                        "unhex",
                        "round",
                        "abs",
                        "floor",
                        "ceil",
                        "ceiling",
                        "mod",
                        "sign",
                        "sqrt",
                        "pow",
                        "power",
                        "exp",
                        "ln",
                        "log",
                        "log2",
                        "log10",
                        "pi",
                        "truncate",
                        "rand",
                        "cast",
                        "convert",
                        "version",
                        "database",
                        "schema",
                        "user",
                        "current_user",
                        "session_user",
                        "system_user",
                    ]);
                } else {
                    allowed_functions.extend([
                        "pg_catalog.setval",
                        "pg_catalog.set_config",
                        // PG 常用只读/无副作用函数：uuid 生成、当前值与序列。
                        "gen_random_uuid",
                        "uuid_generate_v4",
                        "uuid_generate_v1",
                        "uuid_nil",
                        "uuid_ns_dns",
                        "uuid_ns_url",
                        "uuid_ns_oid",
                        "uuid_ns_x500",
                        "current_date",
                        "current_time",
                        "localtime",
                        "localtimestamp",
                    ]);
                }
                if !index_prefix && !allowed_functions.contains(&name.as_str()) {
                    if blocked_function.borrow().is_none() {
                        *blocked_function.borrow_mut() = Some(name);
                    }
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        });
        if expressions.is_break() {
            return Err(task_error(format!(
                "脚本含暂不能确认作用范围的函数调用「{}」，无法保证只恢复到选定目标",
                blocked_function.borrow().clone().unwrap_or_default()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod clickhouse_restore_script_tests {
    use super::*;

    #[test]
    fn accepts_clickhouse_ddl_and_values_insert() {
        for sql in [
            "CREATE TABLE `t` (`id` UInt64, `s` Nullable(String)) ENGINE = MergeTree ORDER BY id SETTINGS index_granularity = 8192",
            "CREATE VIEW `v` (`id` UInt64) AS SELECT `id` FROM `t`",
            "CREATE MATERIALIZED VIEW `mv` TO `t` AS SELECT `id` FROM `src`",
            "CREATE MATERIALIZED VIEW `mv` ENGINE = MergeTree ORDER BY `id` AS SELECT `id` FROM `src`",
            "CREATE MATERIALIZED VIEW `mv` ENGINE = MergeTree ORDER BY 名称 AS SELECT `id` FROM `src`",
            "CREATE LIVE VIEW `lv` AS SELECT `id` FROM `src`",
            "CREATE WINDOW VIEW `wv` AS SELECT `id` FROM `src`",
            "CREATE DICTIONARY `d` (`id` UInt64, `v` String) PRIMARY KEY id SOURCE(CLICKHOUSE(table 'src')) LAYOUT(HASHED()) LIFETIME(0)",
            "CREATE DICTIONARY `d` (`id` UInt64, `v` String) PRIMARY KEY id SOURCE(CLICKHOUSE(host 'localhost' table 'src')) LAYOUT(HASHED()) LIFETIME(0)",
            "DROP DICTIONARY IF EXISTS `d`",
            "INSERT INTO `t` (`id`, `s`) VALUES (1, 'a')",
            "DROP TABLE IF EXISTS `t`",
            "TRUNCATE TABLE `t`",
        ] {
            validate_statement(sql, DatabaseKind::ClickHouse).expect(sql);
        }
    }

    #[test]
    fn rejects_clickhouse_insert_select_and_external_access() {
        for sql in [
            "INSERT INTO `t` (`id`) SELECT `id` FROM `other`",
            "CREATE TABLE `t` ENGINE = File(CSV, 'x.csv')",
            "CREATE TABLE `t` AS SELECT * FROM file('x.csv')",
            "ALTER TABLE `t` DELETE WHERE 1",
            "CREATE MATERIALIZED VIEW `other`.`mv` AS SELECT `id` FROM `src`",
            "CREATE MATERIALIZED VIEW `mv` AS SELECT `id` FROM `other`.`t`",
            "CREATE LIVE VIEW `lv` AS SELECT `id` FROM `other`.`t`",
            "CREATE DICTIONARY `d` (`id` UInt64) PRIMARY KEY id SOURCE(MYSQL(host 'x' port 3306 user 'u' password 'p' db 'db' table 't')) LAYOUT(HASHED()) LIFETIME(0)",
            "CREATE DICTIONARY `d` (`id` UInt64) PRIMARY KEY id SOURCE(CLICKHOUSE(host 'remote' table 't')) LAYOUT(HASHED()) LIFETIME(0)",
        ] {
            assert!(
                validate_statement(sql, DatabaseKind::ClickHouse).is_err(),
                "{sql}"
            );
        }
    }
}
