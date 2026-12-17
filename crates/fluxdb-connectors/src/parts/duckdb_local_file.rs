// 本地数据文件直读与写回（DuckDB `read_*` 源查询）。
//
// CSV/TSV/TXT 与 JSON 均为文本文件：只在内存中修改变更行，未修改记录按原始文本
// 保留，保存时校验外部修改并在同目录临时文件写入后原子替换。

fn duckdb_file_source(source_sql: &str) -> fluxdb_core::Result<&str> {
    let source = source_sql.trim();
    let source = source.strip_suffix(';').map(str::trim_end).unwrap_or(source);
    if source.is_empty() {
        return Err(Error::new(ErrorKind::Query, "本地数据文件源查询不能为空"));
    }
    Ok(source)
}

fn duckdb_load_local_file_data(
    config: &ConnectionConfig,
    source_sql: &str,
    offset: u64,
    limit: u64,
    sort: &[SortSpec],
    filters: &[FilterSpec],
    expression: Option<&fluxdb_core::FilterExpression>,
) -> fluxdb_core::Result<DataPage> {
    let source = duckdb_file_source(source_sql)?;
    let relation = format!("({source})");
    duckdb_read_relation(config, &relation, offset, limit, sort, filters, expression)
}

fn duckdb_count_local_file_data(
    config: &ConnectionConfig,
    source_sql: &str,
    expression: &fluxdb_core::FilterExpression,
) -> fluxdb_core::Result<u64> {
    let source = duckdb_file_source(source_sql)?;
    let relation = format!("({source})");
    duckdb_count_relation(config, &relation, expression)
}

fn local_file_stamp(path: &Path) -> fluxdb_core::Result<fluxdb_core::LocalFileStamp> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })?;
    Ok(fluxdb_core::LocalFileStamp::from_metadata(&metadata))
}

fn local_file_changed_error() -> Error {
    Error::new(
        ErrorKind::Query,
        "本地文件已被其他程序修改，请刷新后重试",
    )
}

fn ensure_local_file_unchanged(
    path: &Path,
    expected: &fluxdb_core::LocalFileStamp,
) -> fluxdb_core::Result<()> {
    if local_file_stamp(path)? != *expected {
        return Err(local_file_changed_error());
    }
    Ok(())
}

fn local_csv_delimiter(path: &Path, text: &str) -> u8 {
    if path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("tsv"))
    {
        return b'\t';
    }
    let first_line = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("");
    let mut counts = [0usize; 4];
    let candidates = *b",\t;|";
    let mut in_quotes = false;
    for byte in first_line.bytes() {
        if byte == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes
            && let Some(index) = candidates.iter().position(|candidate| *candidate == byte)
        {
            counts[index] += 1;
        }
    }
    let best = counts
        .iter()
        .enumerate()
        .max_by_key(|(index, count)| (**count, std::cmp::Reverse(*index)))
        .map(|(index, _)| index)
        .unwrap_or(0);
    if counts[best] == 0 { b',' } else { candidates[best] }
}

struct LocalCsvRecord {
    fields: Vec<String>,
    raw: String,
}

fn parse_local_csv_records(
    text: &str,
    delimiter: u8,
) -> fluxdb_core::Result<Vec<LocalCsvRecord>> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter)
        .from_reader(text.as_bytes());
    let mut parsed: Vec<(Vec<String>, usize)> = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let record = record.map_err(|error| {
            Error::new(
                ErrorKind::Query,
                format!("CSV 解析失败（第 {} 条记录附近）：{error}", index + 1),
            )
        })?;
        let mut start = record
            .position()
            .map(|position| position.byte() as usize)
            .unwrap_or(0);
        // csv crate 在 CRLF 文件里把后续记录的位置指向上一行终止符的 `\n`，
        // 跳过它才能让原始切片从该记录首字节开始，且保留完整行尾。
        if start > 0
            && text.as_bytes().get(start) == Some(&b'\n')
            && text.as_bytes().get(start - 1) == Some(&b'\r')
        {
            start += 1;
        }
        parsed.push((record.iter().map(str::to_string).collect(), start));
    }
    let mut records = Vec::with_capacity(parsed.len());
    for index in 0..parsed.len() {
        let start = parsed[index].1.min(text.len());
        let end = parsed
            .get(index + 1)
            .map(|(_, next_start)| *next_start)
            .unwrap_or(text.len())
            .max(start)
            .min(text.len());
        records.push(LocalCsvRecord {
            fields: parsed[index].0.clone(),
            raw: text[start..end].to_string(),
        });
    }
    Ok(records)
}

fn detect_local_line_ending(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn local_record_line_ending(raw: &str, fallback: &'static str) -> &'static str {
    if raw.ends_with("\r\n") {
        "\r\n"
    } else if raw.ends_with('\n') {
        "\n"
    } else if raw.ends_with('\r') {
        "\r"
    } else {
        fallback
    }
}

fn ends_with_line_break(text: &str) -> bool {
    text.ends_with('\n') || text.ends_with('\r')
}

fn encode_local_csv_record(
    fields: &[String],
    delimiter: u8,
    line_ending: &str,
) -> fluxdb_core::Result<String> {
    let mut writer = csv::WriterBuilder::new()
        .has_headers(false)
        .delimiter(delimiter)
        .terminator(csv::Terminator::Any(b'\n'))
        .from_writer(Vec::new());
    writer.write_record(fields).map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })?;
    let mut bytes = writer.into_inner().map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    let mut encoded = String::from_utf8(bytes).map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })?;
    encoded.push_str(line_ending);
    Ok(encoded)
}

fn local_cell_to_csv(value: &CellValue) -> fluxdb_core::Result<String> {
    match value {
        CellValue::Null => Ok(String::new()),
        CellValue::Bool(value) => Ok(value.to_string()),
        CellValue::I64(value) => Ok(value.to_string()),
        CellValue::F64(value) => Ok(value.to_string()),
        CellValue::Text(value) | CellValue::Json(value) => Ok(value.clone()),
        CellValue::Bytes(_)
        | CellValue::BinarySummary(_)
        | CellValue::TruncatedText { .. }
        | CellValue::LargeValue(_) => Err(Error::new(
            ErrorKind::Unsupported,
            "本地数据文件不支持写入二进制或超大字段",
        )),
    }
}

fn local_row_identity(columns: &[Column], row: &Row) -> RowIdentity {
    let mut values = BTreeMap::new();
    let primary = columns.iter().any(|column| column.primary_key);
    for (index, column) in columns.iter().enumerate() {
        if primary && !column.primary_key {
            continue;
        }
        let Some(value) = row.values.get(index) else {
            continue;
        };
        if value.is_truncated() || matches!(value, CellValue::BinarySummary(_)) {
            continue;
        }
        values.insert(column.name.clone(), value.clone());
    }
    RowIdentity { values }
}

fn local_file_matches_expected(
    path: &Path,
    expected: &fluxdb_core::LocalFileStamp,
) -> fluxdb_core::Result<()> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })?;
    if fluxdb_core::LocalFileStamp::from_metadata(&metadata) != *expected {
        return Err(local_file_changed_error());
    }
    Ok(())
}

fn write_local_file_atomically(
    path: &Path,
    bytes: &[u8],
    permissions: std::fs::Permissions,
    expected: &fluxdb_core::LocalFileStamp,
) -> fluxdb_core::Result<()> {
    use std::io::Write as _;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("data");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_path = parent.join(format!(
        ".{file_name}.fluxdb-{}-{nanos}.tmp",
        std::process::id()
    ));
    let result = (|| -> fluxdb_core::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|error| {
                Error::new(
                    ErrorKind::Query,
                    format!("本地数据文件保存失败：{error}"),
                )
            })?;
        file.write_all(bytes).map_err(|error| {
            Error::new(
                ErrorKind::Query,
                format!("本地数据文件保存失败：{error}"),
            )
        })?;
        file.sync_all().map_err(|error| {
            Error::new(
                ErrorKind::Query,
                format!("本地数据文件保存失败：{error}"),
            )
        })?;
        drop(file);
        std::fs::set_permissions(&temp_path, permissions).map_err(|error| {
            Error::new(
                ErrorKind::Query,
                format!("本地数据文件保存失败：{error}"),
            )
        })?;
        ensure_local_file_unchanged(path, expected)?;
        std::fs::rename(&temp_path, path).map_err(|error| {
            Error::new(
                ErrorKind::Query,
                format!("本地数据文件保存失败：{error}"),
            )
        })?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp_path);
    }
    result
}

fn duckdb_apply_local_file_changes(
    config: &ConnectionConfig,
    path: &Path,
    source_sql: &str,
    changes: &DataChangeSet,
    expected: &fluxdb_core::LocalFileStamp,
) -> fluxdb_core::Result<fluxdb_core::LocalFileStamp> {
    if changes.is_empty() {
        return local_file_stamp(path);
    }
    let Some(kind) = local_text_file_kind(path) else {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "当前本地文件类型不支持编辑，仅支持 CSV、TSV、TXT、JSON",
        ));
    };
    let metadata = std::fs::metadata(path).map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })?;
    if !metadata.is_file() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "本地数据文件不存在或不是普通文件",
        ));
    }
    if fluxdb_core::LocalFileStamp::from_metadata(&metadata) != *expected {
        return Err(local_file_changed_error());
    }
    let permissions = metadata.permissions();
    let bytes = std::fs::read(path).map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })?;
    if bytes.len() as u64 != expected.len {
        return Err(local_file_changed_error());
    }
    local_file_matches_expected(path, expected)?;
    let (has_bom, body) = match bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        Some(rest) => (true, rest),
        None => (false, bytes.as_slice()),
    };
    let text = std::str::from_utf8(body).map_err(|_| {
        Error::new(
            ErrorKind::Unsupported,
            "本地数据文件不是 UTF-8 文本，无法保存修改",
        )
    })?;
    if text.contains('\0') {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "本地数据文件包含二进制内容，无法保存修改",
        ));
    }

    let source = duckdb_file_source(source_sql)?;
    let relation = format!("({source})");
    let connection = duckdb_open(config)?;
    let sql = format!("SELECT * FROM {relation}");
    let typed = duckdb_query_page_with_params(&connection, &sql, &[], 0, 0, &|| false)?;
    // 写入前释放连接，避免 Windows 上仍持有文件句柄导致替换失败。
    drop(connection);
    let columns = &typed.columns;
    if columns.is_empty() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "本地数据文件没有可用列，无法保存修改",
        ));
    }

    let body = match kind {
        LocalTextFileKind::Csv => {
            apply_local_csv_changes(path, text, columns, &typed.rows, changes)?
        }
        LocalTextFileKind::Json => {
            apply_local_json_file_changes(path, text, columns, &typed.rows, changes)?
        }
    };
    let mut output = String::with_capacity(body.len() + usize::from(has_bom) * 3);
    if has_bom {
        output.push('\u{feff}');
    }
    output.push_str(&body);
    write_local_file_atomically(path, output.as_bytes(), permissions, expected)?;
    local_file_stamp(path)
}

enum LocalTextFileKind {
    Csv,
    Json,
}

fn local_text_file_kind(path: &Path) -> Option<LocalTextFileKind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "csv" | "tsv" | "txt" => Some(LocalTextFileKind::Csv),
        "json" | "jsonl" | "ndjson" => Some(LocalTextFileKind::Json),
        _ => None,
    }
}

fn local_structure_changed_error() -> Error {
    Error::new(
        ErrorKind::Query,
        "本地数据文件结构已变化，请刷新后重试",
    )
}

fn apply_local_csv_changes(
    path: &Path,
    text: &str,
    columns: &[Column],
    typed_rows: &[Row],
    changes: &DataChangeSet,
) -> fluxdb_core::Result<String> {
    let delimiter = local_csv_delimiter(path, text);
    let raw_records = parse_local_csv_records(text, delimiter)?;
    let has_header = if raw_records.len() == typed_rows.len() + 1 {
        true
    } else if raw_records.len() == typed_rows.len() {
        false
    } else {
        return Err(Error::new(
            ErrorKind::Query,
            "本地数据文件结构已变化，请刷新后重试",
        ));
    };
    if has_header
        && raw_records
            .first()
            .is_some_and(|record| record.fields.len() != columns.len())
    {
        return Err(Error::new(
            ErrorKind::Query,
            "本地数据文件结构已变化，请刷新后重试",
        ));
    }
    let header_raw = has_header.then(|| raw_records[0].raw.clone());
    let data_records: Vec<LocalCsvRecord> = raw_records
        .into_iter()
        .skip(usize::from(has_header))
        .collect();
    if data_records
        .iter()
        .any(|record| record.fields.len() != columns.len())
    {
        return Err(Error::new(
            ErrorKind::Query,
            "本地数据文件结构已变化，请刷新后重试",
        ));
    }
    let mut rows: Vec<Option<LocalCsvRecord>> = data_records.into_iter().map(Some).collect();
    let identities: Vec<RowIdentity> = typed_rows
        .iter()
        .map(|row| local_row_identity(columns, row))
        .collect();
    let mut changed = vec![false; rows.len()];

    for identity in &changes.deletes {
        let index = rows
            .iter()
            .enumerate()
            .position(|(index, row)| {
                row.is_some() && identities.get(index) == Some(identity)
            })
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Query,
                    "本地数据文件结构已变化，请刷新后重试",
                )
            })?;
        rows[index] = None;
    }

    for update in &changes.updates {
        let index = rows
            .iter()
            .enumerate()
            .position(|(index, row)| {
                row.is_some() && identities.get(index) == Some(&update.identity)
            })
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Query,
                    "本地数据文件结构已变化，请刷新后重试",
                )
            })?;
        let record = rows[index].as_mut().ok_or_else(|| {
            Error::new(
                ErrorKind::Query,
                "本地数据文件结构已变化，请刷新后重试",
            )
        })?;
        for cell in &update.cells {
            let column_index = columns
                .iter()
                .position(|column| column.name == cell.column)
                .ok_or_else(|| {
                    Error::new(
                        ErrorKind::Query,
                        "本地数据文件结构已变化，请刷新后重试",
                    )
                })?;
            let value = match &cell.value {
                fluxdb_core::CellUpdateValue::Value(value) => local_cell_to_csv(value)?,
                fluxdb_core::CellUpdateValue::Stream(_) => {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "本地数据文件不支持流式写入大字段",
                    ));
                }
            };
            if record.fields.len() <= column_index {
                record.fields.resize(column_index + 1, String::new());
            }
            record.fields[column_index] = value;
        }
        changed[index] = true;
    }

    let mut inserted_rows = Vec::with_capacity(changes.inserts.len());
    for row in &changes.inserts {
        if row.values.len() != columns.len() {
            return Err(Error::new(
                ErrorKind::Query,
                "本地数据文件结构已变化，请刷新后重试",
            ));
        }
        let fields = row
            .values
            .iter()
            .map(local_cell_to_csv)
            .collect::<fluxdb_core::Result<Vec<_>>>()?;
        inserted_rows.push(fields);
    }

    let line_ending = detect_local_line_ending(text);
    let original_ended_with_newline = text.ends_with('\n') || text.ends_with('\r');
    let mut output = String::with_capacity(text.len().saturating_add(256));
    let has_content = |output: &str| !output.is_empty();
    if let Some(header) = header_raw {
        output.push_str(&header);
    }
    for (index, record) in rows.into_iter().enumerate() {
        let Some(record) = record else {
            continue;
        };
        if changed[index] {
            if has_content(&output) && !ends_with_line_break(&output) {
                output.push_str(line_ending);
            }
            let ending = local_record_line_ending(&record.raw, line_ending);
            output.push_str(&encode_local_csv_record(
                &record.fields,
                delimiter,
                ending,
            )?);
        } else {
            output.push_str(&record.raw);
        }
    }
    for fields in inserted_rows {
        if has_content(&output) && !ends_with_line_break(&output) {
            output.push_str(line_ending);
        }
        output.push_str(&encode_local_csv_record(
            &fields,
            delimiter,
            line_ending,
        )?);
    }
    if !original_ended_with_newline {
        while output.ends_with('\n') || output.ends_with('\r') {
            output.pop();
        }
    }
    Ok(output)
}

fn local_json_parse_error() -> Error {
    Error::new(
        ErrorKind::Query,
        "本地 JSON 文件解析失败，无法保存修改",
    )
}

fn local_json_shape_error() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "本地 JSON 文件仅支持对象数组或每行一个对象",
    )
}

fn local_json_nested_error() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "嵌套 JSON 字段必须是合法 JSON",
    )
}

fn local_json_single_object_error() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "单个 JSON 对象文件不支持新增或删除记录",
    )
}

fn local_json_non_finite_error() -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "本地数据文件不支持写入非有限浮点数",
    )
}

fn local_json_skip_ws(bytes: &[u8], mut index: usize) -> usize {
    while bytes
        .get(index)
        .is_some_and(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'))
    {
        index += 1;
    }
    index
}

struct LocalJsonRow {
    object: serde_json::Map<String, serde_json::Value>,
    raw: String,
}

type LocalJsonObject = serde_json::Map<String, serde_json::Value>;
type LocalJsonRowChangeResult = (Vec<bool>, Vec<LocalJsonObject>);

fn local_json_row_from_value(
    value: serde_json::Value,
    raw: String,
) -> fluxdb_core::Result<LocalJsonRow> {
    let serde_json::Value::Object(object) = value else {
        return Err(local_json_shape_error());
    };
    Ok(LocalJsonRow { object, raw })
}

fn serialize_local_json_object(
    object: &serde_json::Map<String, serde_json::Value>,
) -> fluxdb_core::Result<String> {
    serde_json::to_string(object).map_err(|error| {
        Error::new(
            ErrorKind::Query,
            format!("本地数据文件保存失败：{error}"),
        )
    })
}

fn local_column_is_nested(column: &Column) -> bool {
    column.type_name.as_deref().is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        name.starts_with("struct") || name.starts_with("map") || name.contains("list")
    })
}

fn local_cell_to_json(value: &CellValue, nested: bool) -> fluxdb_core::Result<serde_json::Value> {
    use serde_json::Value;
    match value {
        CellValue::Null => Ok(Value::Null),
        CellValue::Bool(value) => Ok(Value::Bool(*value)),
        CellValue::I64(value) => Ok(Value::Number((*value).into())),
        CellValue::F64(value) => serde_json::Number::from_f64(*value)
            .map(Value::Number)
            .ok_or_else(local_json_non_finite_error),
        CellValue::Text(value) | CellValue::Json(value) => {
            if nested {
                let parsed: Value =
                    serde_json::from_str(value).map_err(|_| local_json_nested_error())?;
                if matches!(parsed, Value::Null | Value::Object(_) | Value::Array(_)) {
                    Ok(parsed)
                } else {
                    Err(local_json_nested_error())
                }
            } else {
                Ok(Value::String(value.clone()))
            }
        }
        CellValue::Bytes(_)
        | CellValue::BinarySummary(_)
        | CellValue::TruncatedText { .. }
        | CellValue::LargeValue(_) => Err(Error::new(
            ErrorKind::Unsupported,
            "本地数据文件不支持写入二进制或超大字段",
        )),
    }
}

fn local_json_row_changes(
    rows: &mut [Option<LocalJsonRow>],
    identities: &[RowIdentity],
    columns: &[Column],
    changes: &DataChangeSet,
) -> fluxdb_core::Result<LocalJsonRowChangeResult> {
    let mut changed = vec![false; rows.len()];
    for identity in &changes.deletes {
        let index = rows
            .iter()
            .enumerate()
            .position(|(index, row)| row.is_some() && identities.get(index) == Some(identity))
            .ok_or_else(local_structure_changed_error)?;
        rows[index] = None;
    }
    for update in &changes.updates {
        let index = rows
            .iter()
            .enumerate()
            .position(|(index, row)| {
                row.is_some() && identities.get(index) == Some(&update.identity)
            })
            .ok_or_else(local_structure_changed_error)?;
        let record = rows[index]
            .as_mut()
            .ok_or_else(local_structure_changed_error)?;
        for cell in &update.cells {
            let column_index = columns
                .iter()
                .position(|column| column.name == cell.column)
                .ok_or_else(local_structure_changed_error)?;
            let column = &columns[column_index];
            let nested = local_column_is_nested(column)
                || record.object.get(&cell.column).is_some_and(|value| {
                    matches!(
                        value,
                        serde_json::Value::Object(_) | serde_json::Value::Array(_)
                    )
                });
            let value = match &cell.value {
                fluxdb_core::CellUpdateValue::Value(value) => local_cell_to_json(value, nested)?,
                fluxdb_core::CellUpdateValue::Stream(_) => {
                    return Err(Error::new(
                        ErrorKind::Unsupported,
                        "本地数据文件不支持流式写入大字段",
                    ));
                }
            };
            record.object.insert(cell.column.clone(), value);
        }
        changed[index] = true;
    }
    let mut inserted = Vec::with_capacity(changes.inserts.len());
    for row in &changes.inserts {
        if row.values.len() != columns.len() {
            return Err(local_structure_changed_error());
        }
        let mut object = serde_json::Map::new();
        for (column, value) in columns.iter().zip(&row.values) {
            let nested = local_column_is_nested(column);
            let value = local_cell_to_json(value, nested)?;
            object.insert(column.name.clone(), value);
        }
        inserted.push(object);
    }
    Ok((changed, inserted))
}

struct LocalJsonSpan {
    start: usize,
    end: usize,
}

fn parse_local_json_stream(
    text: &str,
) -> fluxdb_core::Result<Vec<(serde_json::Value, LocalJsonSpan)>> {
    let bytes = text.as_bytes();
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
    let mut records = Vec::new();
    let mut previous_end = 0usize;
    loop {
        let start = local_json_skip_ws(bytes, previous_end);
        match stream.next() {
            None => break,
            Some(Err(_)) => return Err(local_json_parse_error()),
            Some(Ok(value)) => {
                let offset = stream.byte_offset().min(text.len()).max(start);
                let end = start
                    + text[start..offset]
                        .trim_end_matches([' ', '\n', '\r', '\t'])
                        .len();
                if end <= start {
                    return Err(local_json_parse_error());
                }
                records.push((value, LocalJsonSpan { start, end }));
                previous_end = end;
            }
        }
    }
    if local_json_skip_ws(bytes, previous_end) != bytes.len() {
        return Err(local_json_parse_error());
    }
    Ok(records)
}

fn scan_local_json_value_end(bytes: &[u8], start: usize) -> fluxdb_core::Result<usize> {
    let Some(&first) = bytes.get(start) else {
        return Err(local_json_parse_error());
    };
    if matches!(first, b'{' | b'[') {
        let mut depth = 0usize;
        let mut in_string = false;
        let mut index = start;
        while index < bytes.len() {
            let byte = bytes[index];
            if in_string {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    in_string = false;
                }
            } else {
                match byte {
                    b'"' => in_string = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return Ok(index + 1);
                        }
                    }
                    _ => {}
                }
            }
            index += 1;
        }
        return Err(local_json_parse_error());
    }
    if first == b'"' {
        let mut index = start + 1;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index += 2,
                b'"' => return Ok(index + 1),
                _ => index += 1,
            }
        }
        return Err(local_json_parse_error());
    }
    let mut index = start;
    while index < bytes.len()
        && !matches!(
            bytes[index],
            b' ' | b'\n' | b'\r' | b'\t' | b',' | b']' | b'}'
        )
    {
        index += 1;
    }
    if index == start {
        Err(local_json_parse_error())
    } else {
        Ok(index)
    }
}

fn scan_local_json_array(text: &str) -> fluxdb_core::Result<(usize, Vec<LocalJsonSpan>)> {
    let bytes = text.as_bytes();
    let mut index = local_json_skip_ws(bytes, 0);
    if bytes.get(index) != Some(&b'[') {
        return Err(local_json_parse_error());
    }
    index += 1;
    let mut spans = Vec::new();
    loop {
        index = local_json_skip_ws(bytes, index);
        if bytes.get(index) == Some(&b']') {
            let close_index = index;
            index += 1;
            if local_json_skip_ws(bytes, index) != bytes.len() {
                return Err(local_json_parse_error());
            }
            return Ok((close_index, spans));
        }
        let start = index;
        let end = scan_local_json_value_end(bytes, start)?;
        spans.push(LocalJsonSpan { start, end });
        index = local_json_skip_ws(bytes, end);
        match bytes.get(index) {
            Some(b',') => index += 1,
            Some(b']') => {
                let close_index = index;
                index += 1;
                if local_json_skip_ws(bytes, index) != bytes.len() {
                    return Err(local_json_parse_error());
                }
                return Ok((close_index, spans));
            }
            _ => return Err(local_json_parse_error()),
        }
    }
}

fn local_json_array_default_separator(prefix: &str) -> String {
    if let Some(index) = prefix.rfind('\n') {
        let indent = &prefix[index + 1..];
        if indent.chars().all(|character| character == ' ' || character == '\t') {
            let newline = if prefix.contains("\r\n") {
                ",\r\n"
            } else {
                ",\n"
            };
            return format!("{newline}{indent}");
        }
    }
    ",".to_string()
}

struct LocalJsonArrayLayout {
    prefix: String,
    separators: Vec<String>,
    suffix: String,
    rows: Vec<LocalJsonRow>,
    default_separator: String,
}

fn parse_local_json_array_layout(text: &str) -> fluxdb_core::Result<LocalJsonArrayLayout> {
    let (close_index, spans) = scan_local_json_array(text)?;
    if spans.is_empty() {
        let prefix = text[..close_index].to_string();
        let suffix = text[close_index..].to_string();
        let default_separator = local_json_array_default_separator(&prefix);
        return Ok(LocalJsonArrayLayout {
            prefix,
            separators: Vec::new(),
            suffix,
            rows: Vec::new(),
            default_separator,
        });
    }
    let mut rows = Vec::with_capacity(spans.len());
    for span in &spans {
        let raw = text[span.start..span.end].to_string();
        let value: serde_json::Value =
            serde_json::from_str(&raw).map_err(|_| local_json_parse_error())?;
        rows.push(local_json_row_from_value(value, raw)?);
    }
    let prefix = text[..spans[0].start].to_string();
    let separators = spans
        .windows(2)
        .map(|pair| text[pair[0].end..pair[1].start].to_string())
        .collect::<Vec<_>>();
    let suffix = text[spans[spans.len() - 1].end..].to_string();
    let default_separator = separators
        .first()
        .cloned()
        .unwrap_or_else(|| local_json_array_default_separator(&prefix));
    Ok(LocalJsonArrayLayout {
        prefix,
        separators,
        suffix,
        rows,
        default_separator,
    })
}

struct LocalJsonStreamRecord {
    prefix: String,
    row: LocalJsonRow,
}

struct LocalJsonStreamLayout {
    records: Vec<LocalJsonStreamRecord>,
    trailing: String,
    single_object: bool,
}

fn parse_local_json_stream_layout(
    text: &str,
    single_object: bool,
) -> fluxdb_core::Result<LocalJsonStreamLayout> {
    let parsed = parse_local_json_stream(text)?;
    let mut records = Vec::with_capacity(parsed.len());
    let mut previous_end = 0usize;
    for (value, span) in parsed {
        let prefix = text[previous_end..span.start].to_string();
        let raw = text[span.start..span.end].to_string();
        let row = local_json_row_from_value(value, raw)?;
        records.push(LocalJsonStreamRecord { prefix, row });
        previous_end = span.end;
    }
    let trailing = text[previous_end..].to_string();
    let single_object = single_object && records.len() == 1;
    Ok(LocalJsonStreamLayout {
        records,
        trailing,
        single_object,
    })
}

fn apply_local_json_file_changes(
    path: &Path,
    text: &str,
    columns: &[Column],
    typed_rows: &[Row],
    changes: &DataChangeSet,
) -> fluxdb_core::Result<String> {
    let is_json_extension = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
    let first = local_json_skip_ws(text.as_bytes(), 0);
    if text.as_bytes().get(first) == Some(&b'[') {
        let mut layout = parse_local_json_array_layout(text)?;
        if layout.rows.len() != typed_rows.len() {
            return Err(local_structure_changed_error());
        }
        let identities: Vec<RowIdentity> = typed_rows
            .iter()
            .map(|row| local_row_identity(columns, row))
            .collect();
        let mut rows: Vec<Option<LocalJsonRow>> =
            layout.rows.drain(..).map(Some).collect();
        let (changed, inserted) =
            local_json_row_changes(&mut rows, &identities, columns, changes)?;
        let mut output = String::with_capacity(text.len().saturating_add(256));
        output.push_str(&layout.prefix);
        let mut previous_index: Option<usize> = None;
        let mut emitted = false;
        for (index, row) in rows.into_iter().enumerate() {
            let Some(row) = row else {
                continue;
            };
            if emitted {
                if previous_index.is_some_and(|previous| previous + 1 == index) {
                    if let Some(separator) = layout.separators.get(index - 1) {
                        output.push_str(separator);
                    } else {
                        output.push_str(&layout.default_separator);
                    }
                } else {
                    output.push_str(&layout.default_separator);
                }
            }
            if changed[index] {
                output.push_str(&serialize_local_json_object(&row.object)?);
            } else {
                output.push_str(&row.raw);
            }
            emitted = true;
            previous_index = Some(index);
        }
        for object in inserted {
            if emitted {
                output.push_str(&layout.default_separator);
            }
            output.push_str(&serialize_local_json_object(&object)?);
            emitted = true;
        }
        output.push_str(&layout.suffix);
        return Ok(output);
    }

    let layout = parse_local_json_stream_layout(text, is_json_extension)?;
    if layout.records.len() != typed_rows.len() {
        return Err(local_structure_changed_error());
    }
    if layout.single_object && (!changes.inserts.is_empty() || !changes.deletes.is_empty()) {
        return Err(local_json_single_object_error());
    }
    let prefixes: Vec<String> = layout
        .records
        .iter()
        .map(|record| record.prefix.clone())
        .collect();
    let mut rows: Vec<Option<LocalJsonRow>> = layout
        .records
        .into_iter()
        .map(|record| Some(record.row))
        .collect();
    let identities: Vec<RowIdentity> = typed_rows
        .iter()
        .map(|row| local_row_identity(columns, row))
        .collect();
    let (changed, inserted) =
        local_json_row_changes(&mut rows, &identities, columns, changes)?;
    let mut output = String::with_capacity(text.len().saturating_add(256));
    for (index, row) in rows.into_iter().enumerate() {
        let Some(row) = row else {
            continue;
        };
        output.push_str(&prefixes[index]);
        if changed[index] {
            output.push_str(&serialize_local_json_object(&row.object)?);
        } else {
            output.push_str(&row.raw);
        }
    }
    if !inserted.is_empty() {
        let line_ending = detect_local_line_ending(text);
        if !output.is_empty() {
            output.push_str(line_ending);
        }
        for (index, object) in inserted.iter().enumerate() {
            if index > 0 {
                output.push_str(line_ending);
            }
            output.push_str(&serialize_local_json_object(object)?);
        }
    }
    output.push_str(&layout.trailing);
    Ok(output)
}
