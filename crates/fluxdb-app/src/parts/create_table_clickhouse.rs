// ClickHouse 建表/设计表 provider。
//
// 与关系型方言的关键差别：
// - 可空性是类型的一部分（`Nullable(T)`），没有 `NOT NULL`；Array/Map/Tuple
//   等复合类型不能再包 Nullable，LowCardinality 的写法是 `LowCardinality(Nullable(T))`。
// - 表必须声明引擎；MergeTree 系列还要求 ORDER BY，并可选 PARTITION BY/TTL/SETTINGS。
// - 没有传统主键/二级索引；字段页的勾选表示排序键列，Options 页可覆盖为表达式。
// - ALTER 只能改列、注释、TTL 与约束；引擎/排序键/分区键/SETTINGS 必须重建表。

/// 只列可直接落库的完整类型；Decimal(P,S)/FixedString(N)/Enum/Array 等需要
/// 参数或包装的类型走“自定义类型”，避免选了裸 `Decimal` 生成无效 DDL。
const CLICKHOUSE_CREATE_TABLE_TYPE_OPTIONS: &[&str] = &[
    "UInt8", "UInt16", "UInt32", "UInt64", "UInt128", "UInt256", "Int8", "Int16", "Int32",
    "Int64", "Int128", "Int256", "Float32", "Float64", "Boolean", "String", "Date", "Date32",
    "DateTime", "UUID", "IPv4", "IPv6", "JSON", "Dynamic",
];

struct ClickHouseCreateTableProvider;

impl CreateTableProvider for ClickHouseCreateTableProvider {
    fn type_options(&self) -> &'static [&'static str] {
        CLICKHOUSE_CREATE_TABLE_TYPE_OPTIONS
    }

    fn default_column_type(&self) -> &'static str {
        "String"
    }

    fn default_id_type(&self) -> &'static str {
        "UInt64"
    }

    fn default_length(&self, _: &str) -> Option<&'static str> {
        None
    }

    fn normalize_metadata_type(&self, raw_type: &str) -> String {
        // 外层 Nullable 由可空勾选承载；复合类型内部的 Nullable 必须原样保留。
        clickhouse_strip_outer_nullable(raw_type)
    }

    fn type_capabilities(&self, _: &str) -> CreateTableTypeCapabilities {
        // 长度/精度/自增等参数都在类型文本内，界面不拆成独立输入。
        CreateTableTypeCapabilities::default()
    }

    fn validation_error(&self, create: &CreateTableState) -> Option<&'static str> {
        create_table_clickhouse_validation_error(create)
    }

    fn sql_preview(&self, create: &CreateTableState) -> Result<String, String> {
        create_table_clickhouse_sql_preview(create)
    }

    fn design_sql_preview(&self, create: &CreateTableState) -> Result<String, String> {
        create_table_design_sql_preview_for_provider(self, create)
    }

    fn design_statements(&self, create: &CreateTableState) -> Result<Vec<String>, String> {
        create_table_clickhouse_design_statements(create)
    }
}

static CLICKHOUSE_CREATE_TABLE_PROVIDER: ClickHouseCreateTableProvider =
    ClickHouseCreateTableProvider;

fn create_table_clickhouse_sql_preview(create: &CreateTableState) -> Result<String, String> {
    if let Some(message) = create.validation_error() {
        return Err(message.to_string());
    }
    Ok(create_table_clickhouse_create_statements(create)?.join("\n"))
}

fn create_table_clickhouse_create_statements(
    create: &CreateTableState,
) -> Result<Vec<String>, String> {
    let table = create_table_clickhouse_qualified_table(create, create.table_name.trim());
    let mut lines = create
        .columns
        .iter()
        .filter_map(create_table_clickhouse_column_line)
        .collect::<Vec<_>>();
    lines.extend(create_table_clickhouse_check_lines(create)?);

    let mut sql = format!(
        "CREATE TABLE {table} (\n{}\n) ENGINE = {}",
        lines
            .into_iter()
            .map(|line| format!("  {line}"))
            .collect::<Vec<_>>()
            .join(",\n"),
        create.engine.trim()
    );
    let partition = create.partition_expression.trim();
    if !partition.is_empty() {
        sql.push_str("\nPARTITION BY ");
        sql.push_str(partition);
    }
    let order_by = create_table_clickhouse_effective_order_by(create);
    if !order_by.is_empty() {
        sql.push_str("\nORDER BY ");
        sql.push_str(&order_by);
    }
    let ttl = create.ttl.trim();
    if !ttl.is_empty() {
        sql.push_str("\nTTL ");
        sql.push_str(ttl);
    }
    let settings = create.settings.trim();
    if !settings.is_empty() {
        sql.push_str("\nSETTINGS ");
        sql.push_str(settings);
    }
    let comment = create.comment.trim();
    if !comment.is_empty() {
        sql.push_str("\nCOMMENT ");
        sql.push_str(&clickhouse_quote_string(comment));
    }
    sql.push(';');
    Ok(vec![sql])
}

fn create_table_clickhouse_qualified_table(create: &CreateTableState, table: &str) -> String {
    match create
        .database
        .as_deref()
        .map(str::trim)
        .filter(|database| !database.is_empty())
    {
        Some(database) => format!(
            "{}.{}",
            clickhouse_quote_identifier(database),
            clickhouse_quote_identifier(table)
        ),
        None => clickhouse_quote_identifier(table),
    }
}

fn create_table_clickhouse_column_line(column: &CreateTableColumn) -> Option<String> {
    let name = column.name.trim();
    if name.is_empty() {
        return None;
    }
    let mut sql = format!(
        "{} {}",
        clickhouse_quote_identifier(name),
        create_table_clickhouse_column_type(column)
    );
    if !column.default_value.trim().is_empty() {
        sql.push_str(" DEFAULT ");
        sql.push_str(column.default_value.trim());
    }
    if !column.comment.trim().is_empty() {
        sql.push_str(" COMMENT ");
        sql.push_str(&clickhouse_quote_string(column.comment.trim()));
    }
    Some(sql)
}

/// 类型文本：可空性展平为 `Nullable(T)`；已带包装的类型不重复包裹。
fn create_table_clickhouse_column_type(column: &CreateTableColumn) -> String {
    let data_type = column.data_type.trim();
    if data_type.is_empty() {
        return "String".to_string();
    }
    if !column.nullable || clickhouse_type_is_nullable(data_type) {
        return data_type.to_string();
    }
    if let Some(inner) = clickhouse_unwrap_type(data_type, "LowCardinality") {
        // ClickHouse 不接受 Nullable(LowCardinality(T))，正确写法在外层。
        return format!("LowCardinality(Nullable({}))", inner.trim());
    }
    if !clickhouse_type_can_be_nullable(data_type) {
        return data_type.to_string();
    }
    format!("Nullable({data_type})")
}

fn create_table_clickhouse_check_lines(create: &CreateTableState) -> Result<Vec<String>, String> {
    let mut names = BTreeSet::new();
    let mut lines = Vec::with_capacity(create.checks.len());
    for check in &create.checks {
        let name = check.name.trim();
        if name.is_empty() {
            return Err("ClickHouse 检查约束需要填写名称".to_string());
        }
        if !names.insert(name.to_string()) {
            return Err(format!("检查名称重复：{name}"));
        }
        let expression = check.expression.trim();
        if expression.is_empty() {
            return Err("检查表达式不能为空".to_string());
        }
        if check.not_enforced {
            return Err("ClickHouse 不支持 NOT ENFORCED 检查约束".to_string());
        }
        lines.push(format!(
            "CONSTRAINT {} CHECK ({expression})",
            clickhouse_quote_identifier(name)
        ));
    }
    Ok(lines)
}

fn create_table_clickhouse_validation_error(create: &CreateTableState) -> Option<&'static str> {
    if create.table_name.trim().is_empty() {
        return Some("请输入表名");
    }
    if create.engine.trim().is_empty() {
        return Some("请输入表引擎");
    }

    let named_columns = create
        .columns
        .iter()
        .filter(|column| !column.name.trim().is_empty())
        .collect::<Vec<_>>();
    if named_columns.is_empty() {
        return Some("请至少填写一个字段");
    }

    let mut names = BTreeSet::new();
    for column in &named_columns {
        if !names.insert(column.name.trim().to_string()) {
            return Some("字段名不能重复");
        }
        if column.data_type.trim().is_empty() {
            return Some("字段类型不能为空");
        }
        if column.nullable && !clickhouse_type_can_be_nullable(&column.data_type) {
            return Some("Array/Map/Tuple 等复合类型不能使用 Nullable");
        }
    }

    if create.checks.iter().any(|check| check.name.trim().is_empty()) {
        return Some("ClickHouse 检查约束需要填写名称");
    }
    if let Some(message) = create_table_check_validation_error(create) {
        return Some(message);
    }

    let merge_tree = create_table_clickhouse_is_merge_tree(create);
    let order_by = create_table_clickhouse_effective_order_by(create);
    if merge_tree && order_by.is_empty() {
        return Some("MergeTree 引擎需要填写排序键（ORDER BY）");
    }
    if !merge_tree
        && (!order_by.is_empty()
            || !create.partition_expression.trim().is_empty()
            || !create.ttl.trim().is_empty())
    {
        return Some("只有 MergeTree 系列引擎支持排序键、分区键和 TTL");
    }
    None
}

fn create_table_clickhouse_is_merge_tree(create: &CreateTableState) -> bool {
    create
        .engine
        .trim()
        .to_ascii_lowercase()
        .contains("mergetree")
}

fn create_table_clickhouse_effective_order_by(create: &CreateTableState) -> String {
    let explicit = create.order_by.trim();
    if !explicit.is_empty() {
        explicit.to_string()
    } else if create_table_clickhouse_is_merge_tree(create) {
        create_table_clickhouse_order_by(&create.columns)
    } else {
        // 非 MergeTree 引擎不支持排序键；字段页的排序键勾选不应被当成显式 ORDER BY
        // 去触发表引擎校验或生成非法 DDL。
        String::new()
    }
}

/// 字段页勾选的排序键列 → `ORDER BY` 列清单。
fn create_table_clickhouse_order_by(columns: &[CreateTableColumn]) -> String {
    columns
        .iter()
        .filter(|column| column.primary_key && !column.name.trim().is_empty())
        .map(|column| clickhouse_quote_identifier(column.name.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn clickhouse_quote_identifier(value: &str) -> String {
    fluxdb_core::ClickHouseDialect.quote_identifier(value)
}

/// ClickHouse 字符串字面量：反斜杠与单引号都走反斜杠转义。
fn clickhouse_quote_string(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn clickhouse_unquote_string(value: &str) -> String {
    let value = value.trim();
    let inner = value
        .strip_prefix('\'')
        .and_then(|value| value.strip_suffix('\''))
        .unwrap_or(value);
    let mut result = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                result.push(next);
            }
        } else if ch == '\'' && chars.peek() == Some(&'\'') {
            chars.next();
            result.push('\'');
        } else {
            result.push(ch);
        }
    }
    result
}

fn clickhouse_unquote_identifier(value: &str) -> String {
    let value = value.trim();
    if let Some(inner) = value.strip_prefix('`').and_then(|value| value.strip_suffix('`')) {
        return inner.replace("``", "`");
    }
    if let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    {
        return inner.replace("\"\"", "\"");
    }
    value.to_string()
}

/// `Name(inner)` → inner；括号必须包住整个类型，避免 `String(1) + X` 之类误拆。
fn clickhouse_unwrap_type<'a>(data_type: &'a str, name: &str) -> Option<&'a str> {
    let data_type = data_type.trim();
    let rest = data_type.get(..name.len())?;
    if !rest.eq_ignore_ascii_case(name) {
        return None;
    }
    let rest = data_type[name.len()..].trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let open = data_type.len() - rest.len();
    let close = create_table_matching_paren(data_type, open)?;
    if !data_type[close + 1..].trim().is_empty() {
        return None;
    }
    Some(&data_type[open + 1..close])
}

fn clickhouse_type_is_nullable(data_type: &str) -> bool {
    clickhouse_strip_outer_nullable(data_type) != data_type.trim()
}

/// 去掉最外层 Nullable；`LowCardinality(Nullable(T))` 化成 `LowCardinality(T)`。
fn clickhouse_strip_outer_nullable(data_type: &str) -> String {
    let data_type = data_type.trim();
    if let Some(inner) = clickhouse_unwrap_type(data_type, "Nullable") {
        return inner.trim().to_string();
    }
    if let Some(inner) = clickhouse_unwrap_type(data_type, "LowCardinality")
        && let Some(nullable_inner) = clickhouse_unwrap_type(inner, "Nullable")
    {
        return format!("LowCardinality({})", nullable_inner.trim());
    }
    data_type.to_string()
}

fn clickhouse_type_can_be_nullable(data_type: &str) -> bool {
    let data_type = data_type.trim();
    if data_type.is_empty() || clickhouse_type_is_nullable(data_type) {
        return true;
    }
    // 复合类型没有 Nullable 变体；LowCardinality 由生成逻辑改用外层写法。
    !["Array", "Map", "Tuple", "Nested", "AggregateFunction", "SimpleAggregateFunction"]
        .iter()
        .any(|wrapper| clickhouse_unwrap_type(data_type, wrapper).is_some())
        && !data_type.eq_ignore_ascii_case("Nothing")
}

// —— 设计表：从服务端 DDL 还原基线 ——

fn create_table_apply_clickhouse_design_ddl(create: &mut CreateTableState, ddl: Option<&str>) {
    let Some(ddl) = ddl else {
        return;
    };
    let suffix = create_table_ddl_suffix(ddl);
    for (keyword, value) in clickhouse_ddl_clauses(suffix) {
        match keyword {
            "ENGINE" => {
                let value = value
                    .strip_prefix('=')
                    .unwrap_or(&value)
                    .trim()
                    .to_string();
                if !value.is_empty() {
                    create.engine = value;
                }
            }
            "ORDER BY" => create.order_by = value,
            "PARTITION BY" => create.partition_expression = value,
            "TTL" => create.ttl = value,
            "SETTINGS" => create.settings = value,
            "COMMENT" => create.comment = clickhouse_unquote_string(&value),
            _ => {}
        }
    }
    // 简单列清单的 ORDER BY 同步到字段勾选，用户继续勾选时文本能保持一致；
    // 表达式排序键保持原样，避免误拆。
    if let Some(names) = clickhouse_simple_order_by_columns(&create.order_by) {
        for column in &mut create.columns {
            // ClickHouse 标识符区分大小写。
            column.primary_key = names.iter().any(|name| name.as_str() == column.name.trim());
        }
        // 保留 DDL 的 ORDER BY 原文：重排简单列清单会改变排序键语义。
    }

    for entry in create_table_ddl_entries(ddl) {
        let Some(name) = clickhouse_entry_identifier(&entry) else {
            continue;
        };
        let Some(column) = create
            .columns
            .iter_mut()
            .find(|column| column.name.trim() == name.as_str())
        else {
            continue;
        };
        let (default, comment, _) = clickhouse_ddl_column_parts(&entry);
        if let Some(default) = default {
            column.default_value = default;
        }
        if let Some(comment) = comment {
            column.comment = comment;
        }
    }
    create.checks = create_table_clickhouse_checks_from_ddl(ddl);
}

/// ClickHouse SHOW CREATE 的 CHECK 表达式不带外层括号，不能复用要求括号的通用解析。
fn create_table_clickhouse_checks_from_ddl(ddl: &str) -> Vec<CreateTableCheck> {
    create_table_ddl_entries(ddl)
        .into_iter()
        .filter_map(|entry| {
            let check_pos = create_table_find_ci(&entry, "CHECK")?;
            let name = create_table_constraint_name(entry[..check_pos].trim()).unwrap_or_default();
            let after = entry[check_pos + "CHECK".len()..].trim();
            let expression = if after.starts_with('(') {
                create_table_parenthesized(after).unwrap_or_else(|| after.to_string())
            } else {
                after.to_string()
            };
            (!expression.is_empty()).then_some(CreateTableCheck {
                id: 0,
                name,
                expression,
                not_enforced: false,
            })
        })
        .enumerate()
        .map(|(position, mut check)| {
            check.id = position as u64 + 1;
            check
        })
        .collect()
}

const CLICKHOUSE_CLAUSE_KEYWORDS: &[&str] = &[
    "ENGINE",
    "PARTITION BY",
    "PRIMARY KEY",
    "ORDER BY",
    "SAMPLE BY",
    "TTL",
    "SETTINGS",
    "COMMENT",
];

fn clickhouse_ddl_clauses(suffix: &str) -> Vec<(&'static str, String)> {
    let positions = clickhouse_keyword_positions(suffix, CLICKHOUSE_CLAUSE_KEYWORDS);
    positions
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let (offset, keyword) = *entry;
            let start = offset + keyword.len();
            let end = positions
                .get(index + 1)
                .map(|(offset, _)| *offset)
                .unwrap_or(suffix.len());
            (keyword, suffix[start..end].trim().to_string())
        })
        .collect()
}

/// 在顶层（括号与引号之外）查找关键字位置；关键字边界不能是标识符字符。
fn clickhouse_keyword_positions(
    text: &str,
    keywords: &[&'static str],
) -> Vec<(usize, &'static str)> {
    let upper = text.to_ascii_uppercase();
    let bytes = text.as_bytes();
    let chars = text.char_indices().collect::<Vec<_>>();
    let mut positions = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut index = 0usize;
    'scan: while index < chars.len() {
        let (offset, ch) = chars[index];
        if let Some(end_quote) = quote {
            if ch == '\\' {
                // ClickHouse 字符串用反斜杠转义；跳过被转义的字符，避免引号奇偶错乱。
                index += 2;
                continue;
            }
            if ch == end_quote {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                index += 1;
                continue;
            }
            '(' => {
                depth += 1;
                index += 1;
                continue;
            }
            ')' => {
                depth = (depth - 1).max(0);
                index += 1;
                continue;
            }
            _ => {}
        }
        if depth == 0 {
            for keyword in keywords {
                if upper[offset..].starts_with(*keyword) {
                    let before_ok =
                        offset == 0 || !clickhouse_is_identifier_byte(bytes[offset - 1]);
                    let end = offset + keyword.len();
                    let after_ok =
                        end >= bytes.len() || !clickhouse_is_identifier_byte(bytes[end]);
                    if before_ok && after_ok {
                        positions.push((offset, *keyword));
                        while index < chars.len() && chars[index].0 < end {
                            index += 1;
                        }
                        continue 'scan;
                    }
                }
            }
        }
        index += 1;
    }
    positions
}

fn clickhouse_is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn clickhouse_entry_identifier(entry: &str) -> Option<String> {
    let entry = entry.trim_start();
    if let Some(rest) = entry.strip_prefix('`') {
        let end = rest.find('`')?;
        return Some(rest[..end].replace("``", "`"));
    }
    if let Some(rest) = entry.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].replace("\"\"", "\""));
    }
    let name = entry.split_whitespace().next()?;
    // INDEX/PROJECTION/CONSTRAINT 等表内声明不是列。
    if matches!(
        name.to_ascii_uppercase().as_str(),
        "INDEX" | "PROJECTION" | "CONSTRAINT" | "PRIMARY" | "ORDER" | "SAMPLE"
    ) {
        return None;
    }
    Some(name.to_string())
}

/// 列定义里的 DEFAULT/COMMENT 与需要原样保留的 CODEC/TTL 子句。
fn clickhouse_ddl_column_parts(entry: &str) -> (Option<String>, Option<String>, Vec<String>) {
    let positions = clickhouse_keyword_positions(
        entry,
        &[
            "DEFAULT",
            "MATERIALIZED",
            "ALIAS",
            "CODEC",
            "TTL",
            "COMMENT",
            "SETTINGS",
            "STATISTICS",
        ],
    );
    if positions
        .iter()
        .any(|(_, keyword)| matches!(*keyword, "MATERIALIZED" | "ALIAS"))
    {
        // 计算列的表达式不是 DEFAULT，改列时整体改写会改变语义。
        return (None, None, Vec::new());
    }
    let value_after = |name: &str| {
        let index = positions
            .iter()
            .position(|(_, keyword)| *keyword == name)?;
        let (offset, keyword) = positions[index];
        let start = offset + keyword.len();
        let end = positions
            .get(index + 1)
            .map(|(offset, _)| *offset)
            .unwrap_or(entry.len());
        let value = entry[start..end].trim();
        (!value.is_empty()).then(|| value.to_string())
    };
    let default = value_after("DEFAULT");
    let comment = value_after("COMMENT").map(|value| clickhouse_unquote_string(&value));
    // 图形界面不展示 CODEC/TTL/SETTINGS/STATISTICS；改列时原样带上，避免静默丢失。
    let extras = positions
        .iter()
        .enumerate()
        .filter(|(_, position)| {
            !matches!(
                position.1,
                "DEFAULT" | "COMMENT" | "MATERIALIZED" | "ALIAS"
            )
        })
        .map(|(index, position)| {
            let offset = position.0;
            let end = positions
                .get(index + 1)
                .map(|(offset, _)| *offset)
                .unwrap_or(entry.len());
            entry[offset..end].trim().to_string()
        })
        .collect();
    (default, comment, extras)
}

fn clickhouse_ddl_column_entry(ddl: &str, name: &str) -> Option<String> {
    create_table_ddl_entries(ddl).into_iter().find(|entry| {
        clickhouse_entry_identifier(entry)
            .is_some_and(|entry_name| entry_name == name.trim())
    })
}

fn clickhouse_simple_order_by_columns(expression: &str) -> Option<Vec<String>> {
    let expression = expression.trim();
    if expression.is_empty() {
        return None;
    }
    let expression = if expression.starts_with('(')
        && create_table_matching_paren(expression, 0) == Some(expression.len() - 1)
    {
        expression[1..expression.len() - 1].trim()
    } else {
        expression
    };
    let parts = create_table_split_top_level(expression);
    if parts.is_empty() {
        return None;
    }
    let mut names = Vec::with_capacity(parts.len());
    for part in parts {
        let mut words = part.split_whitespace();
        let name = words.next()?;
        // 带 ASC/DESC 或表达式的排序键保留原文，避免规范化时丢掉方向。
        if words.next().is_some() {
            return None;
        }
        let name = clickhouse_unquote_identifier(name);
        if name.is_empty()
            || !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return None;
        }
        names.push(name);
    }
    Some(names)
}

// —— 设计表：差异语句 ——

fn create_table_clickhouse_design_statements(
    create: &CreateTableState,
) -> Result<Vec<String>, String> {
    let CreateTableMode::Design {
        object,
        original,
        original_ddl,
    } = &create.mode
    else {
        return Ok(Vec::new());
    };

    // 引擎/排序键/分区键/SETTINGS 不能在原地修改；明确拒绝而不是生成无效 ALTER。
    if create.engine.trim() != original.engine.trim() {
        return Err("ClickHouse 不支持直接修改表引擎，请重建表".to_string());
    }
    if create.order_by.trim() != original.order_by.trim() {
        return Err("ClickHouse 不支持直接修改排序键，请重建表".to_string());
    }
    if create.partition_expression.trim() != original.partition_expression.trim() {
        return Err("ClickHouse 不支持直接修改分区键，请重建表".to_string());
    }
    if create.settings.trim() != original.settings.trim() {
        return Err("ClickHouse 不支持直接修改 SETTINGS，请重建表".to_string());
    }

    let mut statements = Vec::new();
    let old_name = object.name.trim();
    let new_name = create.table_name.trim();
    let old_table = create_table_clickhouse_qualified_table(create, old_name);
    let table = create_table_clickhouse_qualified_table(create, new_name);
    if old_name != new_name {
        statements.push(format!(
            "RENAME TABLE {old_table} TO {table};"
        ));
    }

    for column in &original.columns {
        if !create.columns.iter().any(|current| current.id == column.id) {
            statements.push(format!(
                "ALTER TABLE {table} DROP COLUMN {};",
                clickhouse_quote_identifier(column.name.trim())
            ));
        }
    }

    for column in &create.columns {
        let Some(added_line) = create_table_clickhouse_column_line(column) else {
            continue;
        };
        match original
            .columns
            .iter()
            .find(|original| original.id == column.id)
        {
            None => statements.push(format!("ALTER TABLE {table} ADD COLUMN {added_line};")),
            Some(previous) if previous != column => {
                let entry = original_ddl
                    .as_deref()
                    .and_then(|ddl| clickhouse_ddl_column_entry(ddl, previous.name.trim()));
                if entry
                    .as_deref()
                    .is_some_and(clickhouse_entry_is_generated_column)
                {
                    return Err(
                        "ClickHouse 暂不支持在设计表中修改 MATERIALIZED/ALIAS 计算列".to_string()
                    );
                }
                let extras = entry
                    .as_deref()
                    .map(|entry| clickhouse_ddl_column_parts(entry).2)
                    .unwrap_or_default();
                statements.extend(clickhouse_column_change_statements(
                    &table,
                    previous,
                    column,
                    &extras,
                ));
            }
            Some(_) => {}
        }
    }

    // 约束（CHECK）：名字是 DROP/ADD 的锚点，基线解析已保证非空。
    for check in &original.checks {
        let unchanged = create
            .checks
            .iter()
            .any(|current| current.id == check.id && current == check);
        if !unchanged && !check.name.trim().is_empty() {
            statements.push(format!(
                "ALTER TABLE {table} DROP CONSTRAINT {};",
                clickhouse_quote_identifier(check.name.trim())
            ));
        }
    }
    for check in create_table_changed_items(&original.checks, &create.checks) {
        let name = check.name.trim();
        let expression = check.expression.trim();
        if name.is_empty() {
            return Err("ClickHouse 检查约束需要填写名称".to_string());
        }
        if expression.is_empty() {
            return Err("检查表达式不能为空".to_string());
        }
        if check.not_enforced {
            return Err("ClickHouse 不支持 NOT ENFORCED 检查约束".to_string());
        }
        statements.push(format!(
            "ALTER TABLE {table} ADD CONSTRAINT {} CHECK ({expression});",
            clickhouse_quote_identifier(name)
        ));
    }

    if create.comment.trim() != original.comment.trim() {
        statements.push(format!(
            "ALTER TABLE {table} MODIFY COMMENT {};",
            clickhouse_quote_string(create.comment.trim())
        ));
    }

    if create.ttl.trim() != original.ttl.trim() {
        if create.ttl.trim().is_empty() {
            statements.push(format!("ALTER TABLE {table} REMOVE TTL;"));
        } else {
            statements.push(format!(
                "ALTER TABLE {table} MODIFY TTL {};",
                create.ttl.trim()
            ));
        }
    }

    Ok(statements)
}

fn clickhouse_entry_is_generated_column(entry: &str) -> bool {
    clickhouse_keyword_positions(entry, &["MATERIALIZED", "ALIAS"])
        .into_iter()
        .any(|(_, keyword)| matches!(keyword, "MATERIALIZED" | "ALIAS"))
}

fn clickhouse_column_change_statements(
    table: &str,
    previous: &CreateTableColumn,
    current: &CreateTableColumn,
    extras: &[String],
) -> Vec<String> {
    let mut statements = Vec::new();
    let previous_name = previous.name.trim();
    if previous_name != current.name.trim() {
        statements.push(format!(
            "ALTER TABLE {table} RENAME COLUMN {} TO {};",
            clickhouse_quote_identifier(previous_name),
            clickhouse_quote_identifier(current.name.trim())
        ));
    }

    let type_changed =
        create_table_clickhouse_column_type(previous) != create_table_clickhouse_column_type(current);
    let default_changed = previous.default_value.trim() != current.default_value.trim();
    let comment_changed = previous.comment.trim() != current.comment.trim();
    if (type_changed || default_changed || comment_changed)
        && let Some(mut line) = create_table_clickhouse_column_line(current)
    {
        // CODEC/TTL 不在图形编辑器里展示，改列时必须原样带上，避免静默丢失。
        for extra in extras {
            line.push(' ');
            line.push_str(extra);
        }
        statements.push(format!("ALTER TABLE {table} MODIFY COLUMN {line};"));
    }
    statements
}

// —— 表操作（重命名/复制/删除/清空）——

struct ClickHouseTableActionSqlProvider;

impl TableActionSqlProvider for ClickHouseTableActionSqlProvider {
    fn rename_table_sql(
        &self,
        _: Option<&str>,
        old_name: &str,
        new_name: &str,
    ) -> Result<String, String> {
        if new_name.contains('.') {
            return Err("重命名只接受单段新表名（不带数据库）".to_string());
        }
        Ok(format!(
            "RENAME TABLE {} TO {};",
            clickhouse_quote_identifier(old_name),
            clickhouse_quote_identifier(new_name)
        ))
    }

    fn copy_table_sql(
        &self,
        _: Option<&str>,
        source_name: &str,
        target_name: &str,
        copy_data: bool,
        _: Option<&str>,
    ) -> Result<String, String> {
        let source = clickhouse_quote_identifier(source_name);
        let target = clickhouse_quote_identifier(target_name);
        // `CREATE TABLE new AS old` 复制列、引擎与表结构。
        let mut statements = vec![format!("CREATE TABLE {target} AS {source};")];
        if copy_data {
            statements.push(format!("INSERT INTO {target} SELECT * FROM {source};"));
        }
        Ok(statements.join("\n"))
    }

    fn drop_table_sql(
        &self,
        _: ObjectKind,
        _: Option<&str>,
        table_name: &str,
    ) -> Result<String, String> {
        // ClickHouse 的物化视图/窗口视图也用 DROP TABLE 删除，DROP VIEW 只接受普通视图。
        Ok(format!("DROP TABLE {};", clickhouse_quote_identifier(table_name)))
    }

    fn truncate_table_sql(
        &self,
        _: Option<&str>,
        table_name: &str,
        _: bool,
    ) -> Result<String, String> {
        Ok(format!(
            "TRUNCATE TABLE {};",
            clickhouse_quote_identifier(table_name)
        ))
    }
}

static CLICKHOUSE_TABLE_ACTION_SQL_PROVIDER: ClickHouseTableActionSqlProvider =
    ClickHouseTableActionSqlProvider;

#[cfg(test)]
mod clickhouse_create_table_tests {
    use super::*;
    use fluxdb_core::{CompletionColumn, ConnectionId, ObjectKind, ObjectPath};

    fn completion(name: &str, type_name: &str, nullable: bool) -> CompletionColumn {
        CompletionColumn {
            database: Some("db".into()),
            schema: None,
            table: "items".into(),
            name: name.into(),
            type_name: Some(type_name.into()),
            nullable,
            primary_key: false,
            comment: None,
            stable: None,
        }
    }

    fn design(columns: Vec<CompletionColumn>, ddl: &str) -> CreateTableState {
        CreateTableState::design(
            ObjectPath {
                connection_id: ConnectionId(1),
                database: Some("db".into()),
                schema: None,
                name: "items".into(),
                kind: ObjectKind::Table,
            },
            DatabaseKind::ClickHouse,
            columns,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Some(ddl.to_string()),
        )
    }

    #[test]
    fn create_preview_wraps_nullable_and_uses_engine_order_by() {
        let mut create = CreateTableState::new(ConnectionId(1), Some("db".into()), DatabaseKind::ClickHouse);
        create.table_name = "events".into();
        create.comment = "日志".into();
        create.set_column_field(1, CreateTableColumnField::Name, "id".into());
        create.set_column_field(1, CreateTableColumnField::DataType, "UInt64".into());
        create.add_column();
        create.set_column_field(2, CreateTableColumnField::Name, "amount".into());
        create.set_column_field(
            2,
            CreateTableColumnField::DataType,
            "Decimal(10, 2)".into(),
        );

        let sql = create.sql_preview().expect("ClickHouse create preview");
        assert!(sql.contains("ENGINE = MergeTree"), "{sql}");
        assert!(sql.contains("ORDER BY `id`"), "{sql}");
        assert!(sql.contains("`amount` Nullable(Decimal(10, 2))"), "{sql}");
        assert!(sql.contains("COMMENT '日志'"), "{sql}");
        // 排序键列不应再生成 NOT NULL 或 Nullable。
        assert!(!sql.contains("NOT NULL"), "{sql}");
        assert!(!sql.contains("`id` Nullable"), "{sql}");
    }

    #[test]
    fn design_parses_clickhouse_ddl_and_keeps_generated_columns_intact() {
        let ddl = "CREATE TABLE db.items (\
            `id` UInt64, \
            `name` Nullable(String) DEFAULT 'x' COMMENT '名称', \
            `lc` LowCardinality(Nullable(String)), \
            `codec` String CODEC(ZSTD(1))\
            ) ENGINE = ReplacingMergeTree(ver) \
            PARTITION BY toYYYYMM(id) \
            ORDER BY id \
            TTL id + INTERVAL 1 DAY \
            SETTINGS index_granularity = 8192 \
            COMMENT '表注释'";
        let create = design(
            vec![
                completion("id", "UInt64", false),
                completion("name", "Nullable(String)", true),
                completion("lc", "LowCardinality(Nullable(String))", true),
                completion("codec", "String", false),
            ],
            ddl,
        );

        assert_eq!(create.engine, "ReplacingMergeTree(ver)");
        assert_eq!(create.order_by, "id");
        assert_eq!(create.partition_expression, "toYYYYMM(id)");
        assert_eq!(create.ttl, "id + INTERVAL 1 DAY");
        assert_eq!(create.settings, "index_granularity = 8192");
        assert_eq!(create.comment, "表注释");
        assert!(create.columns[0].primary_key);
        assert_eq!(create.columns[1].data_type, "String");
        assert!(create.columns[1].nullable);
        assert_eq!(create.columns[1].default_value, "'x'");
        assert_eq!(create.columns[1].comment, "名称");
        assert_eq!(create.columns[2].data_type, "LowCardinality(String)");
        assert!(create.columns[2].nullable);
        assert!(
            create_table_clickhouse_design_statements(&create)
                .expect("design")
                .is_empty()
        );

        // 勾选新排序列会改动 ORDER BY，而 ClickHouse 不能原地改排序键。
        let mut changed = create.clone();
        changed.columns[3].primary_key = true;
        changed.order_by = create_table_clickhouse_order_by(&changed.columns);
        let error = create_table_clickhouse_design_statements(&changed)
            .expect_err("order by is immutable");
        assert!(error.contains("排序键"), "{error}");
    }

    #[test]
    fn design_modifies_column_and_preserves_codec_ttl() {
        let ddl = "CREATE TABLE db.items (\
            `id` UInt64, \
            `value` String CODEC(ZSTD(1)) TTL id + INTERVAL 1 DAY\
            ) ENGINE = MergeTree ORDER BY id";
        let mut create = design(
            vec![
                completion("id", "UInt64", false),
                completion("value", "String", false),
            ],
            ddl,
        );
        create.set_column_field(2, CreateTableColumnField::DataType, "UInt64".into());
        let statements = create_table_clickhouse_design_statements(&create)
            .expect("design statements");
        assert!(
            statements.iter().any(|sql| {
                sql.contains("MODIFY COLUMN `value` UInt64")
                    && sql.contains("CODEC(ZSTD(1))")
                    && sql.contains("TTL id + INTERVAL 1 DAY")
            }),
            "{statements:?}"
        );
    }

    #[test]
    fn composite_types_reject_nullable_and_low_cardinality_uses_outer_wrapper() {
        let mut create = design(
            vec![
                completion("tags", "Array(String)", false),
                completion("label", "LowCardinality(String)", false),
            ],
            "CREATE TABLE db.items (`tags` Array(String), `label` LowCardinality(String)) \
             ENGINE = MergeTree ORDER BY tuple()",
        );
        create.table_name = "items".into();
        create.mode = CreateTableMode::Create;
        // 勾选会被拒绝；即使状态被外部改成可空，校验也会拦住。
        create.toggle_column_flag(1, CreateTableColumnFlag::Nullable);
        assert!(!create.columns[0].nullable);
        create.columns[0].nullable = true;
        assert_eq!(
            create.validation_error(),
            Some("Array/Map/Tuple 等复合类型不能使用 Nullable")
        );

        create.toggle_column_flag(2, CreateTableColumnFlag::Nullable);
        assert_eq!(
            create_table_clickhouse_column_type(&create.columns[1]),
            "LowCardinality(Nullable(String))"
        );
    }

    #[test]
    fn composite_type_clears_nullable_and_rename_updates_derived_order_by() {
        let mut create =
            CreateTableState::new(ConnectionId(1), Some("db".into()), DatabaseKind::ClickHouse);
        create.set_column_field(1, CreateTableColumnField::DataType, "Array(String)".into());
        assert!(
            !create.columns[0].nullable,
            "Array cannot stay nullable after switching type"
        );
        create.add_column();
        create.set_column_field(2, CreateTableColumnField::Name, "ts".into());
        create.set_column_field(2, CreateTableColumnField::DataType, "DateTime".into());
        create.toggle_column_flag(2, CreateTableColumnFlag::PrimaryKey);
        assert_eq!(create.order_by, "`id`, `ts`");

        create.set_column_field(2, CreateTableColumnField::Name, "created_at".into());
        assert_eq!(create.order_by, "`id`, `created_at`");
        create.remove_column(2);
        assert_eq!(create.order_by, "`id`");
    }

    #[test]
    fn non_merge_tree_engine_ignores_column_sort_keys() {
        let mut create =
            CreateTableState::new(ConnectionId(1), Some("db".into()), DatabaseKind::ClickHouse);
        create.table_name = "logs".into();
        create.engine = "Log".into();
        assert_eq!(create.validation_error(), None);
        let sql = create.sql_preview().expect("Log engine preview");
        assert!(sql.contains("ENGINE = Log"), "{sql}");
        assert!(!sql.contains("ORDER BY"), "{sql}");
    }

    #[test]
    fn design_keeps_order_by_text_and_parses_unparenthesized_checks() {
        let ddl = "CREATE TABLE db.items (\
            `id` UInt64, \
            `ts` DateTime, \
            CONSTRAINT c CHECK length(toString(id)) > 0\
            ) ENGINE = MergeTree ORDER BY (ts, id)";
        let mut create = design(
            vec![
                completion("id", "UInt64", false),
                completion("ts", "DateTime", false),
            ],
            ddl,
        );
        assert_eq!(create.order_by, "(ts, id)");
        assert!(create.columns[0].primary_key);
        assert!(create.columns[1].primary_key);
        assert_eq!(create.checks.len(), 1);
        assert_eq!(create.checks[0].name, "c");
        assert_eq!(create.checks[0].expression, "length(toString(id)) > 0");
        create.table_name = "items".into();
        assert!(
            create_table_clickhouse_design_statements(&create)
                .expect("design")
                .is_empty()
        );
    }

    #[test]
    fn identifiers_are_case_sensitive_and_escaped_quotes_keep_parsing() {
        let ddl = r"CREATE TABLE db.items (`a` String, `A` String COMMENT 'it\'s ok') ENGINE = MergeTree ORDER BY a";
        let mut create = design(
            vec![
                completion("a", "String", false),
                completion("A", "String", false),
            ],
            ddl,
        );
        assert!(create.columns[0].primary_key);
        assert!(!create.columns[1].primary_key);
        assert_eq!(create.columns[1].comment, "it's ok");
        create.table_name = "items".into();
        create.mode = CreateTableMode::Create;
        assert_eq!(create.validation_error(), None);
    }

    #[test]
    fn table_actions_cover_clickhouse_syntax() {
        let provider = ClickHouseTableActionSqlProvider;
        assert_eq!(
            provider.rename_table_sql(None, "old", "new"),
            Ok("RENAME TABLE `old` TO `new`;".to_string())
        );
        assert_eq!(
            provider.copy_table_sql(None, "src", "dst", true, None),
            Ok("CREATE TABLE `dst` AS `src`;\nINSERT INTO `dst` SELECT * FROM `src`;".to_string())
        );
        assert_eq!(
            provider.drop_table_sql(ObjectKind::View, None, "v"),
            Ok("DROP TABLE `v`;".to_string())
        );
        assert_eq!(
            provider.truncate_table_sql(None, "t", false),
            Ok("TRUNCATE TABLE `t`;".to_string())
        );
    }
}
