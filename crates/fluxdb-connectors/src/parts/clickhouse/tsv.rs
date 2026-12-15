// `TabSeparatedWithNamesAndTypes` 解析。
//
// 前两行是列名与 ClickHouse 类型名，之后每行一条记录；字段以真实 tab 分隔，
// tab/换行/反斜杠在值内部会被转义，因此按 tab 切分是安全的。NULL 固定为 `\N`。
//
// 类型只做保守映射：能无损放进 `CellValue` 的数值才转成数值，Array/Tuple/Map/
// Decimal/DateTime 保留 TSV 文本，避免把无法精确表示的值伪装成数字。

pub(crate) struct TsvPage {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
}

/// 解析一页 TSV。空响应表示命令型语句，返回 `None`。
pub(crate) fn parse_tsv_page(body: &str) -> fluxdb_core::Result<Option<TsvPage>> {
    let mut lines: Vec<&str> = body.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if lines.is_empty() {
        return Ok(None);
    }
    if lines.len() < 2 {
        return Err(Error::new(
            ErrorKind::Query,
            "ClickHouse 结果缺少列名或类型行",
        ));
    }

    let names = split_tsv_line(lines[0]);
    let types = split_tsv_line(lines[1]);
    if names.len() != types.len() {
        return Err(Error::new(
            ErrorKind::Query,
            format!(
                "ClickHouse 结果的列名与类型数量不一致：{} vs {}",
                names.len(),
                types.len()
            ),
        ));
    }

    let columns = names
        .iter()
        .zip(&types)
        .map(|(name, data_type)| Column {
            name: unescape_tsv(name),
            type_name: Some(data_type.to_string()),
            nullable: clickhouse_type_is_nullable(data_type),
            primary_key: false,
            comment: None,
        })
        .collect::<Vec<_>>();

    let mut rows = Vec::with_capacity(lines.len().saturating_sub(2));
    for line in &lines[2..] {
        let values = split_tsv_line(line);
        if values.len() > columns.len() {
            return Err(Error::new(
                ErrorKind::Query,
                format!(
                    "ClickHouse 结果行的字段数超过列数：{} vs {}",
                    values.len(),
                    columns.len()
                ),
            ));
        }
        let cells = columns
            .iter()
            .enumerate()
            .map(|(index, column)| {
                clickhouse_cell_value(
                    values.get(index).copied().unwrap_or_default(),
                    column.type_name.as_deref().unwrap_or("String"),
                )
            })
            .collect();
        rows.push(Row { values: cells });
    }

    Ok(Some(TsvPage { columns, rows }))
}

fn split_tsv_line(line: &str) -> Vec<&str> {
    line.strip_suffix('\r')
        .unwrap_or(line)
        .split('\t')
        .collect()
}

/// ClickHouse 对 TSV 的转义：`\N` 是 NULL；`\b \f \n \r \t \0 \\ \'` 是控制字符；
/// `\xHH` 是二进制字节。未知转义按普通字符处理，避免吞掉用户数据。
fn unescape_tsv(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some('\'') => out.push('\''),
            Some('x') => {
                let mut hex = String::with_capacity(2);
                for _ in 0..2 {
                    match chars.next() {
                        Some(digit) if digit.is_ascii_hexdigit() => hex.push(digit),
                        Some(other) => {
                            out.push('x');
                            out.push(other);
                            break;
                        }
                        None => break,
                    }
                }
                if hex.len() == 2
                    && let Ok(byte) = u8::from_str_radix(&hex, 16)
                {
                    out.push(byte as char);
                }
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

fn clickhouse_cell_value(raw: &str, data_type: &str) -> CellValue {
    if raw == "\\N" {
        return CellValue::Null;
    }
    let mut current = data_type.trim();
    loop {
        if let Some(inner) = current
            .strip_prefix("Nullable(")
            .and_then(|inner| inner.strip_suffix(')'))
        {
            current = inner;
            continue;
        }
        if let Some(inner) = current
            .strip_prefix("LowCardinality(")
            .and_then(|inner| inner.strip_suffix(')'))
        {
            current = inner;
            continue;
        }
        break;
    }
    let value = unescape_tsv(raw);
    let base = current.split('(').next().unwrap_or(current);
    match base {
        "Int8" | "Int16" | "Int32" | "Int64" => value
            .parse::<i64>()
            .map(CellValue::I64)
            .unwrap_or(CellValue::Text(value)),
        "UInt8" | "UInt16" | "UInt32" | "UInt64" => value
            .parse::<u64>()
            .ok()
            .and_then(|number| i64::try_from(number).ok())
            .map(CellValue::I64)
            .unwrap_or(CellValue::Text(value)),
        "Float32" | "Float64" => value
            .parse::<f64>()
            .map(CellValue::F64)
            .unwrap_or(CellValue::Text(value)),
        "Bool" => match value.as_str() {
            "true" | "1" => CellValue::Bool(true),
            "false" | "0" => CellValue::Bool(false),
            _ => CellValue::Text(value),
        },
        "Nothing" => CellValue::Null,
        _ => CellValue::Text(value),
    }
}

#[cfg(test)]
mod clickhouse_tsv_tests {
    use super::*;

    #[test]
    fn parses_names_types_and_null() {
        let body = "id\tname\nInt32\tNullable(String)\n1\t\\N\n2\thello\n";
        let page = parse_tsv_page(body).expect("valid tsv").expect("page");

        assert_eq!(page.columns.len(), 2);
        assert_eq!(page.columns[1].type_name.as_deref(), Some("Nullable(String)"));
        assert!(page.columns[1].nullable);
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0].values[1], CellValue::Null);
        assert_eq!(page.rows[1].values[1], CellValue::Text("hello".into()));
    }

    #[test]
    fn unescapes_control_characters_and_binary() {
        assert_eq!(unescape_tsv(r"a\tb\nc\\d\x41"), "a\tb\nc\\dA");
    }

    #[test]
    fn keeps_unsigned_integers_beyond_i64_as_text() {
        let value = clickhouse_cell_value("18446744073709551615", "UInt64");
        assert_eq!(value, CellValue::Text("18446744073709551615".into()));
    }

    #[test]
    fn empty_body_is_a_command_result() {
        assert!(parse_tsv_page("").expect("empty is valid").is_none());
    }
}
