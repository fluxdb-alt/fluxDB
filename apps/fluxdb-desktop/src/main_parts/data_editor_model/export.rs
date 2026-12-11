// Included in crate-root scope by ../data_editor_model.rs; grouped by table export formatting.

impl DataRowExportFormat {
    fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::Markdown => "Markdown",
            Self::SqlInsert => "SQL INSERT",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Markdown => "md",
            Self::SqlInsert => "sql",
        }
    }
}

fn default_data_export_directory() -> PathBuf {
    // 默认导出目录由 fluxdb-storage 统一解析（AI-01，方案 §12.4）：
    // 平台下载目录（Known Folder / XDG）→ 用户主目录 → 临时目录；
    // 不再回退到进程工作目录/安装目录（Windows 下可能是 System32 等不可写位置）。
    fluxdb_storage::FileStorage::default_download_dir()
}

fn data_row_export_suggested_name(object: &ObjectPath, format: DataRowExportFormat) -> String {
    let timestamp = Local::now().format("%Y%m%d-%H%M%S");
    format!(
        "{}-{timestamp}.{}",
        safe_data_export_filename_segment(&object.name),
        format.extension()
    )
}

fn table_data_export_suggested_name(
    object: &ObjectPath,
    format: TableDataExportFormat,
) -> String {
    let timestamp = Local::now().format("%Y%m%d-%H%M%S");
    format!(
        "{}-{timestamp}.{}",
        safe_data_export_filename_segment(&object.name),
        format.extension()
    )
}

fn safe_data_export_path(path: PathBuf, format: DataRowExportFormat) -> PathBuf {
    safe_data_export_path_with_extension(path, format.extension())
}

fn safe_data_export_path_with_extension(mut path: PathBuf, extension: &str) -> PathBuf {
    if path.extension().is_none() {
        path.set_extension(extension);
    }
    path
}

fn safe_table_data_export_path(path: PathBuf, format: TableDataExportFormat) -> PathBuf {
    safe_data_export_path_with_extension(path, format.extension())
}

fn safe_data_export_filename_segment(value: &str) -> String {
    let mut segment = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else if ch.is_whitespace() {
                '_'
            } else {
                '_'
            }
        })
        .collect::<String>();
    while segment.contains("__") {
        segment = segment.replace("__", "_");
    }
    let segment = segment.trim_matches(['_', '.', '-']).to_string();
    if segment.is_empty() {
        "data".to_string()
    } else {
        segment
    }
}

fn write_data_row_export_file(
    path: &Path,
    format: DataRowExportFormat,
    object: Option<&ObjectPath>,
    rows: &[Vec<RowFieldSnapshot>],
    db_kind: DatabaseKind,
) -> io::Result<()> {
    let file = fs::File::create(path)?;
    let mut writer = BufWriter::new(file);
    write_data_row_export(&mut writer, format, object, rows, db_kind)?;
    writer.flush()
}

fn write_data_selection_export_file(path: &Path, export: &DataTableSelectionExport) -> io::Result<()> {
    let file = fs::File::create(path)?;
    let mut writer = BufWriter::new(file);
    writer.write_all(export.text.as_bytes())?;
    writer.flush()
}

struct TableDataExportWriter {
    /// 文本格式逐个写入；Excel 由 `xlsx` 独占，避免提前创建同名文件。
    writer: Option<BufWriter<fs::File>>,
    xlsx: Option<XlsxExportSink>,
    format: TableDataExportFormat,
    object: ObjectPath,
    fields: Vec<String>,
    /// 查询结果导出按列下标取值：结果列允许重名，不能再用列名匹配。
    source_indexes: Option<Vec<usize>>,
    wrote_rows: bool,
    /// 方言：SQL INSERT 字面量/标识符按此渲染（PG 双引号 + `'\x..'::bytea`）。
    db_kind: DatabaseKind,
}

struct XlsxExportSink {
    path: PathBuf,
    workbook: rust_xlsxwriter::Workbook,
    /// 下一条待写行；首行是表头。
    row: u32,
}

impl XlsxExportSink {
    fn create(path: &Path) -> io::Result<Self> {
        let mut workbook = rust_xlsxwriter::Workbook::new();
        // 大表导出不把整份工作表留在内存；按行顺序写入即可。
        let worksheet = workbook
            .add_worksheet_with_constant_memory()
            .map_err(xlsx_io_error)?;
        worksheet.set_freeze_panes(1, 0).map_err(xlsx_io_error)?;
        Ok(Self {
            path: path.to_path_buf(),
            workbook,
            row: 0,
        })
    }

    fn write_header(&mut self, fields: &[String]) -> io::Result<()> {
        let row = self.row;
        let worksheet = self.worksheet()?;
        for (column, field) in fields.iter().enumerate() {
            worksheet
                .write_string(row, column as u16, field.as_str())
                .map_err(xlsx_io_error)?;
        }
        self.row += 1;
        Ok(())
    }

    fn write_row(&mut self, fields: &[RowFieldSnapshot]) -> io::Result<()> {
        let row = self.row;
        let worksheet = self.worksheet()?;
        for (column, field) in fields.iter().enumerate() {
            let column = column as u16;
            match &field.value {
                // 空值不写单元格，由 Excel 保持空白。
                CellValue::Null => {}
                CellValue::Bool(value) => {
                    worksheet
                        .write_boolean(row, column, *value)
                        .map_err(xlsx_io_error)?;
                }
                // Excel 数字是 f64，超过 2^53 的整数会静默丢精度，改按文本写入。
                CellValue::I64(value) if value.unsigned_abs() <= (1u64 << 53) => {
                    worksheet
                        .write_number(row, column, *value as f64)
                        .map_err(xlsx_io_error)?;
                }
                CellValue::F64(value) if value.is_finite() => {
                    worksheet
                        .write_number(row, column, *value)
                        .map_err(xlsx_io_error)?;
                }
                other => {
                    worksheet
                        .write_string(row, column, cell_value_label(other))
                        .map_err(xlsx_io_error)?;
                }
            }
        }
        self.row += 1;
        Ok(())
    }

    fn worksheet(&mut self) -> io::Result<&mut rust_xlsxwriter::Worksheet> {
        self.workbook
            .worksheet_from_index(0)
            .map_err(xlsx_io_error)
    }

    fn save(mut self) -> io::Result<()> {
        self.workbook.save(&self.path).map_err(xlsx_io_error)
    }
}

fn xlsx_io_error(error: rust_xlsxwriter::XlsxError) -> io::Error {
    io::Error::other(format!("写入 Excel 失败：{error}"))
}

impl TableDataExportWriter {
    fn create(
        path: &Path,
        format: TableDataExportFormat,
        object: ObjectPath,
        fields: Vec<String>,
        db_kind: DatabaseKind,
    ) -> io::Result<Self> {
        Self::create_with_source_indexes(path, format, object, fields, None, db_kind)
    }

    /// 按列下标导出（查询结果）：`fields` 与 `source_indexes` 一一对应。
    fn create_indexed(
        path: &Path,
        format: TableDataExportFormat,
        object: ObjectPath,
        fields: Vec<String>,
        source_indexes: Vec<usize>,
        db_kind: DatabaseKind,
    ) -> io::Result<Self> {
        Self::create_with_source_indexes(
            path,
            format,
            object,
            fields,
            Some(source_indexes),
            db_kind,
        )
    }

    fn create_with_source_indexes(
        path: &Path,
        format: TableDataExportFormat,
        object: ObjectPath,
        fields: Vec<String>,
        source_indexes: Option<Vec<usize>>,
        db_kind: DatabaseKind,
    ) -> io::Result<Self> {
        if format == TableDataExportFormat::Xlsx && fields.len() > 16_384 {
            return Err(io::Error::other("Excel 单表最多支持 16384 列"));
        }
        let (writer, xlsx) = match format {
            // xlsx 直接由 Workbook 保存到目标路径，不预先创建空文件。
            TableDataExportFormat::Xlsx => (None, Some(XlsxExportSink::create(path)?)),
            _ => (Some(BufWriter::new(fs::File::create(path)?)), None),
        };
        let mut export = Self {
            writer,
            xlsx,
            format,
            object,
            fields,
            source_indexes,
            wrote_rows: false,
            db_kind,
        };
        export.write_header()?;
        Ok(export)
    }

    fn write_header(&mut self) -> io::Result<()> {
        if let Some(xlsx) = &mut self.xlsx {
            return xlsx.write_header(&self.fields);
        }
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("导出写入器未初始化"))?;
        match self.format {
            TableDataExportFormat::Sql | TableDataExportFormat::Xlsx => Ok(()),
            TableDataExportFormat::Txt => {
                writeln!(
                    writer,
                    "{}",
                    self.fields
                        .iter()
                        .map(|field| tsv_cell(field))
                        .collect::<Vec<_>>()
                        .join("\t")
                )
            }
            TableDataExportFormat::Csv => {
                write_csv_bom(writer)?;
                writeln!(
                    writer,
                    "{}",
                    self.fields
                        .iter()
                        .map(|field| csv_cell(field))
                        .collect::<Vec<_>>()
                        .join(",")
                )
            }
            TableDataExportFormat::Json => writer.write_all(b"[\n"),
            TableDataExportFormat::Xml => {
                writeln!(writer, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
                writeln!(writer, "<rows>")
            }
        }
    }

    fn write_page(&mut self, page: &DataPage) -> io::Result<u64> {
        let indexes = match &self.source_indexes {
            Some(source_indexes) => source_indexes
                .iter()
                .enumerate()
                .filter_map(|(field_index, source_index)| {
                    page.columns.get(*source_index).map(|_| {
                        (
                            self.fields
                                .get(field_index)
                                .cloned()
                                .unwrap_or_else(|| source_index.to_string()),
                            *source_index,
                        )
                    })
                })
                .collect::<Vec<_>>(),
            None => self
                .fields
                .iter()
                .filter_map(|field| {
                    page.columns
                        .iter()
                        .position(|column| column.name == *field)
                        .map(|index| (field.clone(), index))
                })
                .collect::<Vec<_>>(),
        };
        let mut written = 0;
        for row in &page.rows {
            let fields = indexes
                .iter()
                .enumerate()
                .map(|(field_index, (name, source_index))| {
                    let column = &page.columns[*source_index];
                    RowFieldSnapshot {
                        index: field_index + 1,
                        name: name.clone(),
                        type_name: column
                            .type_name
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string()),
                        primary_key: column.primary_key,
                        comment: column.comment.clone(),
                        value: row.values.get(*source_index).cloned().unwrap_or(CellValue::Null),
                    }
                })
                .collect::<Vec<_>>();
            self.write_row(fields.as_slice())?;
            written += 1;
        }
        Ok(written)
    }

    fn write_row(&mut self, fields: &[RowFieldSnapshot]) -> io::Result<()> {
        reject_truncated_fields(fields)?;
        if let Some(xlsx) = &mut self.xlsx {
            xlsx.write_row(fields)?;
            self.wrote_rows = true;
            return Ok(());
        }
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("导出写入器未初始化"))?;
        match self.format {
            TableDataExportFormat::Sql => writeln!(
                writer,
                "{}",
                row_insert_sql(&self.object, fields, false, self.db_kind)
            )?,
            TableDataExportFormat::Txt => writeln!(
                writer,
                "{}",
                fields
                    .iter()
                    .map(|field| tsv_cell(cell_value_label(&field.value).as_str()))
                    .collect::<Vec<_>>()
                    .join("\t")
            )?,
            TableDataExportFormat::Csv => writeln!(
                writer,
                "{}",
                fields
                    .iter()
                    .map(|field| csv_cell(cell_value_label(&field.value).as_str()))
                    .collect::<Vec<_>>()
                    .join(",")
            )?,
            TableDataExportFormat::Json => {
                if self.wrote_rows {
                    writer.write_all(b",\n")?;
                }
                let row = row_json_value(fields);
                let text = serde_json::to_string_pretty(&row).unwrap_or_default();
                for line in text.lines() {
                    writer.write_all(b"  ")?;
                    writer.write_all(line.as_bytes())?;
                    writer.write_all(b"\n")?;
                }
            }
            TableDataExportFormat::Xml => {
                writeln!(writer, "  <row>")?;
                for field in fields {
                    writeln!(
                        writer,
                        "    <field name=\"{}\">{}</field>",
                        xml_escape(field.name.as_str()),
                        xml_escape(cell_value_label(&field.value).as_str())
                    )?;
                }
                writeln!(writer, "  </row>")?;
            }
            TableDataExportFormat::Xlsx => unreachable!("Excel 行由 XlsxExportSink 写入"),
        }
        self.wrote_rows = true;
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        if let Some(xlsx) = self.xlsx.take() {
            return xlsx.save();
        }
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| io::Error::other("导出写入器未初始化"))?;
        match self.format {
            TableDataExportFormat::Json => writer.write_all(b"]\n")?,
            TableDataExportFormat::Xml => writeln!(writer, "</rows>")?,
            _ => {}
        }
        writer.flush()
    }
}

/// 导出前拒绝只加载了预览的文本。
///
/// 预览是片段：写进导出文件等于交付一份静默截断的数据，而导出本身看起来「成功」。
/// 这里直接失败并提示改用完整读取，不把半截内容混进结果。
fn reject_truncated_fields(fields: &[RowFieldSnapshot]) -> io::Result<()> {
    if let Some(field) = fields.iter().find(|field| field.value.is_truncated()) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            tr("app.data_export.error.truncated_value").replace("%{column}", &field.name),
        ));
    }
    Ok(())
}

/// 结果列允许重名（如 `SELECT a.id, b.id`）：按出现顺序追加 `_2`、`_3` 生成唯一表头。
///
/// 只保证导出列内部唯一，不改写查询结果本身；`id_2` 已存在时继续递增后缀。
fn unique_data_export_labels<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut used = std::collections::HashSet::new();
    names
        .into_iter()
        .map(|name| {
            let mut label = name.to_string();
            let mut suffix = 2;
            while !used.insert(label.clone()) {
                label = format!("{name}_{suffix}");
                suffix += 1;
            }
            label
        })
        .collect()
}

fn write_data_row_export<W: Write>(
    writer: &mut W,
    format: DataRowExportFormat,
    object: Option<&ObjectPath>,
    rows: &[Vec<RowFieldSnapshot>],
    db_kind: DatabaseKind,
) -> io::Result<()> {
    for fields in rows {
        reject_truncated_fields(fields)?;
    }
    match format {
        DataRowExportFormat::Csv => write_data_row_csv_export(writer, rows),
        DataRowExportFormat::Json => write_data_row_json_export(writer, rows),
        DataRowExportFormat::Markdown => write_data_row_markdown_export(writer, rows),
        DataRowExportFormat::SqlInsert => {
            let Some(object) = object else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    tr("app.data_export.error.insert_needs_table").as_ref(),
                ));
            };
            write_data_row_insert_export(writer, object, rows, db_kind)
        }
    }
}

fn write_data_row_csv_export<W: Write>(
    writer: &mut W,
    rows: &[Vec<RowFieldSnapshot>],
) -> io::Result<()> {
    let Some(fields) = rows.first() else {
        return Ok(());
    };
    write_csv_bom(writer)?;
    writeln!(
        writer,
        "{}",
        fields
            .iter()
            .map(|field| csv_cell(field.name.as_str()))
            .collect::<Vec<_>>()
            .join(",")
    )?;
    for fields in rows {
        writeln!(
            writer,
            "{}",
            fields
                .iter()
                .map(|field| csv_cell(cell_value_label(&field.value).as_str()))
                .collect::<Vec<_>>()
                .join(",")
        )?;
    }
    Ok(())
}

fn write_data_row_json_export<W: Write>(
    writer: &mut W,
    rows: &[Vec<RowFieldSnapshot>],
) -> io::Result<()> {
    writer.write_all(b"[\n")?;
    for (index, fields) in rows.iter().enumerate() {
        if index > 0 {
            writer.write_all(b",\n")?;
        }
        let row = row_json_text(fields.as_slice());
        for line in row.lines() {
            writer.write_all(b"  ")?;
            writer.write_all(line.as_bytes())?;
            writer.write_all(b"\n")?;
        }
    }
    writer.write_all(b"]")?;
    Ok(())
}

fn write_data_row_markdown_export<W: Write>(
    writer: &mut W,
    rows: &[Vec<RowFieldSnapshot>],
) -> io::Result<()> {
    let Some(fields) = rows.first() else {
        return Ok(());
    };
    writeln!(
        writer,
        "| {} |",
        fields
            .iter()
            .map(|field| markdown_cell(field.name.as_str()))
            .collect::<Vec<_>>()
            .join(" | ")
    )?;
    writeln!(
        writer,
        "| {} |",
        std::iter::repeat("---")
            .take(fields.len())
            .collect::<Vec<_>>()
            .join(" | ")
    )?;
    for fields in rows {
        writeln!(
            writer,
            "| {} |",
            fields
                .iter()
                .map(|field| markdown_cell(cell_value_label(&field.value).as_str()))
                .collect::<Vec<_>>()
                .join(" | ")
        )?;
    }
    Ok(())
}

fn write_data_row_insert_export<W: Write>(
    writer: &mut W,
    object: &ObjectPath,
    rows: &[Vec<RowFieldSnapshot>],
    db_kind: DatabaseKind,
) -> io::Result<()> {
    for fields in rows {
        writeln!(writer, "{}", row_insert_sql(object, fields.as_slice(), false, db_kind))?;
    }
    Ok(())
}

fn csv_cell(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// 写 CSV 的 UTF-8 BOM（EF BB BF）。
///
/// 跨平台适配 §12.3.1：无 BOM 的 UTF-8 CSV 在 Windows 简体中文环境的 Excel 按 ANSI(CP936)
/// 打开，中文全部乱码；带 BOM 后 Excel 能识别为 UTF-8。默认统一带 BOM，标签/文档已说明；
/// 若有工具不接受 BOM 再作为独立选项决策。
fn write_csv_bom<W: Write>(writer: &mut W) -> io::Result<()> {
    writer.write_all(b"\xEF\xBB\xBF")
}

fn markdown_cell(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "<br>")
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod unique_data_export_labels_tests {
    use super::unique_data_export_labels;

    #[test]
    fn deduplicates_duplicate_column_names() {
        assert_eq!(
            unique_data_export_labels(["id", "name", "id", "id"]),
            vec!["id", "name", "id_2", "id_3"]
        );
    }

    #[test]
    fn skips_suffix_already_taken_by_real_column() {
        assert_eq!(
            unique_data_export_labels(["id", "id_2", "id"]),
            vec!["id", "id_2", "id_3"]
        );
    }
}

#[cfg(test)]
mod indexed_data_export_tests {
    use super::*;

    #[test]
    fn writes_selected_duplicate_columns_by_position() {
        let path = std::env::temp_dir().join(format!(
            "fluxdb-export-test-{}-{}.csv",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let page = DataPage {
            columns: vec![
                GdbColumn {
                    name: "id".to_string(),
                    type_name: None,
                    nullable: false,
                    primary_key: false,
                    comment: None,
                },
                GdbColumn {
                    name: "id".to_string(),
                    type_name: None,
                    nullable: false,
                    primary_key: false,
                    comment: None,
                },
            ],
            rows: vec![Row {
                values: vec![CellValue::I64(1), CellValue::I64(2)],
            }],
            offset: 0,
            limit: 10,
            has_more: false,
            incomplete: None,
        };
        let object = ObjectPath {
            connection_id: ConnectionId(1),
            database: None,
            schema: None,
            name: "query-result".to_string(),
            kind: ObjectKind::Table,
        };
        let mut writer = TableDataExportWriter::create_indexed(
            &path,
            TableDataExportFormat::Csv,
            object,
            vec!["id".to_string(), "id_2".to_string()],
            vec![0, 1],
            DatabaseKind::MySql,
        )
        .expect("create export writer");
        assert_eq!(writer.write_page(&page).expect("write page"), 1);
        writer.finish().expect("finish export");
        let text = std::fs::read_to_string(&path).expect("read exported csv");
        let _ = std::fs::remove_file(&path);
        assert!(text.contains("id,id_2"), "header: {text}");
        assert!(text.contains("1,2"), "row: {text}");
    }

    #[test]
    fn writes_xlsx_with_native_cells_and_text_for_large_ints() {
        use calamine::{Data, Reader, open_workbook_auto};

        let path = std::env::temp_dir().join(format!(
            "fluxdb-export-test-{}-{}.xlsx",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let columns = ["id", "name", "amount", "enabled", "big"]
            .map(|name| GdbColumn {
                name: name.to_string(),
                type_name: None,
                nullable: false,
                primary_key: false,
                comment: None,
            })
            .to_vec();
        let page = DataPage {
            columns,
            rows: vec![Row {
                values: vec![
                    CellValue::I64(1),
                    CellValue::Text("alpha".into()),
                    CellValue::F64(12.5),
                    CellValue::Bool(true),
                    CellValue::I64(9_007_199_254_740_993),
                ],
            }],
            offset: 0,
            limit: 10,
            has_more: false,
            incomplete: None,
        };
        let object = ObjectPath {
            connection_id: ConnectionId(1),
            database: None,
            schema: None,
            name: "orders".to_string(),
            kind: ObjectKind::Table,
        };
        let mut writer = TableDataExportWriter::create(
            &path,
            TableDataExportFormat::Xlsx,
            object,
            ["id", "name", "amount", "enabled", "big"]
                .map(str::to_string)
                .to_vec(),
            DatabaseKind::MySql,
        )
        .expect("create xlsx writer");
        assert_eq!(writer.write_page(&page).expect("write page"), 1);
        writer.finish().expect("finish xlsx");

        let mut workbook = open_workbook_auto(&path).expect("open xlsx");
        let range = workbook
            .worksheet_range_at(0)
            .expect("worksheet")
            .expect("range");
        let _ = std::fs::remove_file(&path);
        assert_eq!(range.get((0, 0)), Some(&Data::String("id".into())));
        assert_eq!(range.get((1, 0)), Some(&Data::Float(1.0)));
        assert_eq!(range.get((1, 1)), Some(&Data::String("alpha".into())));
        assert_eq!(range.get((1, 2)), Some(&Data::Float(12.5)));
        assert_eq!(range.get((1, 3)), Some(&Data::Bool(true)));
        assert_eq!(
            range.get((1, 4)),
            Some(&Data::String("9007199254740993".into()))
        );
    }
}
