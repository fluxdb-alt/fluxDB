/// 是否为 `.sql` 文件（扩展名大小写不敏感）。
///
/// 打开链路（对话框、拖拽、系统关联、第二实例转发）统一走此判断，
/// 与 [`read_sql_file`] 的校验保持一致，避免各入口规则漂移。
pub fn is_sql_file_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|v| v.to_str())
        .is_some_and(|v| v.eq_ignore_ascii_case("sql"))
}

/// 把系统传入的 `file://` URL 转成本地路径；非文件 URL 或非 `.sql` 返回 `None`。
///
/// macOS 的 `application:openURLs:` 传的是百分号编码 URL，不能直接当路径用。
pub fn sql_file_path_from_url(url: &str) -> Option<std::path::PathBuf> {
    let url = url::Url::parse(url).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let path = url.to_file_path().ok()?;
    is_sql_file_path(&path).then_some(path)
}

/// 从命令行参数中筛出 `.sql` 文件路径。
///
/// Windows/Linux 通过文件关联启动时，文件路径作为普通参数传入；
/// 以 `-` 开头的参数按启动开关处理，不当文件打开。
pub fn sql_file_paths_from_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Vec<std::path::PathBuf> {
    args.into_iter()
        .map(std::path::PathBuf::from)
        .filter(|path| !path.to_string_lossy().starts_with('-'))
        .filter(|path| is_sql_file_path(path))
        .collect()
}

/// 读取用户明确选择的本地 SQL 文本；由 UI 在后台调用，不执行 SQL、不修改原文件。
pub fn read_sql_file(path: &std::path::Path) -> fluxdb_core::Result<String> {
    use std::io::Read;
    let fail = |message: &str| Error::new(ErrorKind::Internal, message);
    if !is_sql_file_path(path) {
        return Err(fail("请选择 .sql 文件"));
    }
    let mut file =
        std::fs::File::open(path).map_err(|_| fail("SQL 文件无法打开，请检查路径与权限"))?;
    if !file
        .metadata()
        .map_err(|_| fail("SQL 文件信息不可读"))?
        .is_file()
    {
        return Err(fail("请选择普通 SQL 文件"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| fail("SQL 文件读取失败"))?;
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|_| fail("SQL 文件不是 UTF-8 文本，请转换编码后打开"))?;
    if text.contains('\0') {
        return Err(fail("SQL 文件包含二进制内容，无法作为文本打开"));
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod sql_files_tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn sql_extension_is_case_insensitive() {
        assert!(is_sql_file_path(std::path::Path::new("query.sql")));
        assert!(is_sql_file_path(std::path::Path::new("QUERY.SQL")));
        assert!(!is_sql_file_path(std::path::Path::new("query.txt")));
        assert!(!is_sql_file_path(std::path::Path::new("sql")));
    }

    #[test]
    fn file_url_round_trips_to_local_path() {
        let path = std::env::temp_dir().join("fluxdb a b.sql");
        let url = url::Url::from_file_path(&path).expect("临时路径应能生成 file URL");
        assert_eq!(sql_file_path_from_url(url.as_str()), Some(path));
        assert_eq!(
            sql_file_path_from_url("https://example.com/query.sql"),
            None
        );
        assert_eq!(
            sql_file_path_from_url("file:///tmp/query.txt"),
            None
        );
    }

    #[test]
    fn cli_args_keep_only_sql_files_and_drop_flags() {
        let paths = sql_file_paths_from_args([
            OsString::from("--update"),
            OsString::from("/tmp/a.sql"),
            OsString::from("/tmp/b.SQL"),
            OsString::from("/tmp/c.txt"),
        ]);
        assert_eq!(
            paths,
            vec![
                std::path::PathBuf::from("/tmp/a.sql"),
                std::path::PathBuf::from("/tmp/b.SQL"),
            ]
        );
    }
}
