// 内置使用手册：二进制打包的 docs/user-guide.md 作为离线基线，启动后按应用版本
// 从 GitHub 当前版本 tag 拉取更新，成功后写入知识库只读文档并重建 SAG2 索引。
//
// 已同步版本记录在 SQLite kv 中；与当前应用版本一致时启动不再联网，只有升级或
// 首次运行才拉取。拉取失败保留现有文档并在下次启动重试。


const USER_GUIDE_MARKDOWN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/user-guide.md"
));
const USER_GUIDE_TITLE: &str = "FluxDB 使用手册";
const USER_GUIDE_URL_PREFIX: &str = "https://raw.githubusercontent.com/fluxdb-alt/fluxDB/";
const MAX_MANUAL_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MANUAL_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_MANUAL_IMAGES_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MANUAL_IMAGE_COUNT: usize = 200;

fn manual_error(message: impl Into<String>) -> fluxdb_core::Error {
    fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, message.into())
}

fn manual_docs_url(version: &str, path: &str) -> String {
    format!("{USER_GUIDE_URL_PREFIX}v{version}/docs/{path}")
}

/// 当前应用版本对应的手册地址；版本号直接来自构建信息。
pub fn manual_url(version: &str) -> String {
    manual_docs_url(version, "user-guide.md")
}

/// 使用手册图片的本地缓存目录；图片随手册按版本下载，不随安装包内置。
pub fn builtin_manual_images_dir(storage: &fluxdb_storage::FileStorage) -> std::path::PathBuf {
    storage.root_dir().join("knowledge").join("builtin-manual")
}

/// 校验手册中的图片相对路径，返回用于 URL 与缓存文件的规范路径。
fn normalize_manual_image_path(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.contains('\\')
        || raw.contains(':')
        || raw.starts_with('/')
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    let mut segments = Vec::new();
    for component in std::path::Path::new(raw).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::Normal(segment) => {
                let segment = segment.to_str()?;
                if segment.is_empty() || segment == "." || segment == ".." {
                    return None;
                }
                segments.push(segment);
            }
            _ => return None,
        }
    }
    let file_name = segments.last()?;
    let extension = file_name.rsplit_once('.')?.1.to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg"
    ) {
        return None;
    }
    Some(segments.join("/"))
}

/// 把 Markdown 图片地址映射到手册图片缓存文件；非法或绝对地址返回 `None`。
pub fn builtin_manual_image_path(
    root: &std::path::Path,
    uri: &str,
) -> Option<std::path::PathBuf> {
    let relative = normalize_manual_image_path(uri)?;
    let mut path = root.to_path_buf();
    for segment in relative.split('/') {
        path.push(segment);
    }
    Some(path)
}

/// 提取手册 Markdown 中的相对图片路径（跳过代码块并去重）。
fn manual_image_paths(markdown: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut cursor = 0;
        while let Some(offset) = line[cursor..].find("![") {
            let alt_start = cursor + offset + 2;
            let Some(alt_end) = line[alt_start..].find("](") else {
                break;
            };
            let url_start = alt_start + alt_end + 2;
            let Some(url_end) = line[url_start..].find(')') else {
                break;
            };
            let raw = &line[url_start..url_start + url_end];
            let destination = raw
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|ch| ch == '<' || ch == '>');
            if let Some(path) = normalize_manual_image_path(destination)
                && !paths.iter().any(|existing| existing == &path)
            {
                paths.push(path);
            }
            cursor = url_start + url_end + 1;
        }
    }
    paths
}

fn write_manual_image(
    root: &std::path::Path,
    relative: &str,
    bytes: &[u8],
) -> std::result::Result<(), String> {
    let path = builtin_manual_image_path(root, relative)
        .ok_or_else(|| format!("非法手册图片路径：{relative}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("创建手册图片目录失败：{error}"))?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("非法手册图片文件名：{relative}"))?;
    let temp_path = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    std::fs::write(&temp_path, bytes)
        .map_err(|error| format!("写入手册图片临时文件失败：{error}"))?;
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!("替换旧手册图片失败：{error}"));
    }
    if let Err(error) = std::fs::rename(&temp_path, &path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!("保存手册图片失败：{error}"));
    }
    Ok(())
}

/// 下载并写入手册引用的全部图片；任一张失败返回 `false`，留待下次启动重试。
fn sync_manual_images<F>(
    root: &std::path::Path,
    content: &str,
    version: &str,
    mut fetch_image: F,
) -> bool
where
    F: FnMut(&str, u64) -> std::result::Result<Vec<u8>, String>,
{
    let paths = manual_image_paths(content);
    if paths.len() > MAX_MANUAL_IMAGE_COUNT {
        tracing::warn!(
            count = paths.len(),
            limit = MAX_MANUAL_IMAGE_COUNT,
            "内置使用手册图片数量超出上限，跳过图片同步"
        );
        return false;
    }
    let mut total_bytes = 0u64;
    let mut complete = true;
    for relative in paths {
        if total_bytes >= MAX_MANUAL_IMAGES_TOTAL_BYTES {
            tracing::warn!("内置使用手册图片总大小超出上限，跳过剩余图片");
            complete = false;
            break;
        }
        let limit = MAX_MANUAL_IMAGE_BYTES.min(MAX_MANUAL_IMAGES_TOTAL_BYTES - total_bytes);
        let url = manual_docs_url(version, &relative);
        match fetch_image(&url, limit) {
            Ok(bytes) if !bytes.is_empty() => {
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                if let Err(error) = write_manual_image(root, &relative, &bytes) {
                    tracing::warn!(path = %relative, error = %error, "写入内置使用手册图片失败");
                    complete = false;
                }
            }
            Ok(_) => {
                tracing::warn!(path = %relative, "内置使用手册图片为空");
                complete = false;
            }
            Err(error) => {
                tracing::warn!(path = %relative, error = %error, "下载内置使用手册图片失败");
                complete = false;
            }
        }
    }
    complete
}

fn validate_manual_text(text: &str) -> std::result::Result<(), String> {
    if text.trim().is_empty() {
        return Err("使用手册内容为空".to_string());
    }
    if text.len() as u64 > MAX_MANUAL_BYTES {
        return Err("使用手册内容超出大小上限".to_string());
    }
    if !text.trim_start().starts_with('#') {
        return Err("使用手册内容不是 Markdown 文档".to_string());
    }
    Ok(())
}

fn builtin_manual_present(conn: &rusqlite::Connection) -> bool {
    match fluxdb_storage::knowledge_store::load_document(
        conn,
        fluxdb_core::BUILTIN_USER_GUIDE_ID,
    ) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(error = %error.message, "读取内置使用手册失败，将重新写入");
            false
        }
    }
}

fn write_builtin_manual(
    conn: &rusqlite::Connection,
    content: &str,
) -> fluxdb_core::Result<bool> {
    let current = match fluxdb_storage::knowledge_store::load_document(
        conn,
        fluxdb_core::BUILTIN_USER_GUIDE_ID,
    ) {
        Ok(Some(document)) => Some(document.content),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(error = %error.message, "内置使用手册文件缺失，将重新写入");
            None
        }
    };
    if current.as_deref() == Some(content) {
        return Ok(false);
    }
    let updated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    fluxdb_storage::knowledge_store::save_builtin_document(
        conn,
        USER_GUIDE_TITLE,
        content,
        updated_at,
    )?;
    Ok(true)
}

/// 启动同步第一步（本地、快速）：确保内置手册存在且对应当前应用版本。
///
/// 返回 `true` 表示需要后台拉取当前版本手册；`false` 表示该版本已同步过，可跳过网络。
pub fn ensure_bundled_manual(
    storage: &fluxdb_storage::FileStorage,
    version: &str,
) -> fluxdb_core::Result<bool> {
    let conn = storage.open_ai_connection()?;
    let synced = fluxdb_storage::knowledge_store::builtin_manual_version(&conn)?;
    if synced.as_deref() == Some(version) && builtin_manual_present(&conn) {
        let images_synced =
            fluxdb_storage::knowledge_store::builtin_manual_images_version(&conn)?.as_deref()
                == Some(version);
        return Ok(!images_synced);
    }
    write_builtin_manual(&conn, USER_GUIDE_MARKDOWN)?;
    Ok(true)
}

/// 后台拉取当前版本手册；成功时覆盖正文、重建索引并记录版本。
///
/// 返回 `true` 表示手册内容有更新，`false` 表示已是最新或本次未拉取。
pub fn fetch_builtin_manual(
    storage: &fluxdb_storage::FileStorage,
    version: &str,
) -> fluxdb_core::Result<bool> {
    let agent = network_agent(std::time::Duration::from_secs(20));
    let markdown_agent = agent.clone();
    fetch_builtin_manual_with(
        storage,
        version,
        move |url| {
            let bytes = fetch_bytes(
                &markdown_agent,
                url,
                MAX_MANUAL_BYTES,
                "读取内置使用手册失败",
            )
            .map_err(|error| error.detail)?;
            String::from_utf8(bytes).map_err(|error| format!("使用手册不是有效 UTF-8：{error}"))
        },
        move |url, limit| {
            fetch_bytes(&agent, url, limit, "读取内置使用手册图片失败")
                .map_err(|error| error.detail)
        },
    )
}

fn fetch_builtin_manual_with<F, G>(
    storage: &fluxdb_storage::FileStorage,
    version: &str,
    fetch: F,
    fetch_image: G,
) -> fluxdb_core::Result<bool>
where
    F: FnOnce(&str) -> std::result::Result<String, String>,
    G: FnMut(&str, u64) -> std::result::Result<Vec<u8>, String>,
{
    let conn = storage.open_ai_connection()?;
    let synced = fluxdb_storage::knowledge_store::builtin_manual_version(&conn)?;
    let present = builtin_manual_present(&conn);
    let images_synced = fluxdb_storage::knowledge_store::builtin_manual_images_version(&conn)?
        .as_deref()
        == Some(version);
    let images_root = builtin_manual_images_dir(storage);
    if synced.as_deref() == Some(version) && present {
        if images_synced {
            return Ok(false);
        }
        // 正文已同步但图片缺失（上次下载失败或旧版本无图片缓存），只补拉图片。
        let content = fluxdb_storage::knowledge_store::load_document(
            &conn,
            fluxdb_core::BUILTIN_USER_GUIDE_ID,
        )
        .ok()
        .flatten()
        .map(|document| document.content)
        .unwrap_or_default();
        let images_done = sync_manual_images(&images_root, &content, version, fetch_image);
        if images_done {
            fluxdb_storage::knowledge_store::set_builtin_manual_images_version(&conn, version)?;
            return Ok(true);
        }
        return Ok(false);
    }
    let content = fetch(&manual_url(version)).map_err(manual_error)?;
    validate_manual_text(&content).map_err(manual_error)?;
    let changed = write_builtin_manual(&conn, &content)?;
    fluxdb_storage::knowledge_store::set_builtin_manual_version(&conn, version)?;
    let images_done = sync_manual_images(&images_root, &content, version, fetch_image);
    if images_done {
        fluxdb_storage::knowledge_store::set_builtin_manual_images_version(&conn, version)?;
    }
    Ok(changed || images_done)
}

#[cfg(test)]
mod builtin_manual_tests {
    use super::*;

    fn temp_storage(tag: &str) -> (fluxdb_storage::FileStorage, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-builtin-manual-{tag}-{}",
            uuid::Uuid::new_v4()
        ));
        (fluxdb_storage::FileStorage::new(root.clone()), root)
    }

    #[test]
    fn ensure_writes_bundled_manual_and_skips_fetch_once_synced() {
        let (storage, root) = temp_storage("ensure");
        assert!(
            ensure_bundled_manual(&storage, "0.1.24").expect("ensure bundled"),
            "首次运行需要拉取"
        );
        let conn = storage.open_ai_connection().expect("conn");
        let document = fluxdb_storage::knowledge_store::load_document(
            &conn,
            fluxdb_core::BUILTIN_USER_GUIDE_ID,
        )
        .expect("load")
        .expect("exists");
        assert_eq!(document.content, USER_GUIDE_MARKDOWN);
        assert!(
            fluxdb_storage::knowledge_store::list_documents(&conn)
                .expect("list")
                .is_empty(),
            "内置手册不进用户文档列表"
        );
        assert!(fluxdb_storage::knowledge_store::save_document(&conn, &document).is_err());
        assert!(
            fluxdb_storage::knowledge_store::delete_document(
                &conn,
                fluxdb_core::BUILTIN_USER_GUIDE_ID
            )
            .is_err()
        );

        let fetched = fetch_builtin_manual_with(
            &storage,
            "0.1.24",
            |url| {
                assert_eq!(url, manual_url("0.1.24"));
                Ok(format!("{USER_GUIDE_MARKDOWN}\n\n补充说明\n"))
            },
            |url, _| {
                assert!(
                    url.starts_with(
                        "https://raw.githubusercontent.com/fluxdb-alt/fluxDB/v0.1.24/docs/screenshots/manual/"
                    ),
                    "图片应指向当前版本 docs 目录：{url}"
                );
                Ok(vec![1, 2, 3])
            },
        )
        .expect("fetch");
        assert!(fetched);
        assert_eq!(
            fluxdb_storage::knowledge_store::builtin_manual_version(&conn)
                .expect("version")
                .as_deref(),
            Some("0.1.24")
        );
        assert_eq!(
            fluxdb_storage::knowledge_store::builtin_manual_images_version(&conn)
                .expect("images version")
                .as_deref(),
            Some("0.1.24")
        );
        assert!(
            !ensure_bundled_manual(&storage, "0.1.24").expect("ensure again"),
            "已同步版本不再拉取"
        );
        assert!(
            !fetch_builtin_manual_with(
                &storage,
                "0.1.24",
                |_| panic!("已同步版本不应再请求网络"),
                |_, _| panic!("已同步版本不应再请求图片"),
            )
            .expect("skip fetch")
        );

        // 应用升级后版本不一致，重新拉取并覆盖旧正文。
        assert!(ensure_bundled_manual(&storage, "0.1.25").expect("upgrade ensure"));
        let updated = fetch_builtin_manual_with(
            &storage,
            "0.1.25",
            |_| Ok("# FluxDB 操作手册\n\n新版正文\n".to_string()),
            |_, _| panic!("新正文没有图片"),
        )
        .expect("upgrade fetch");
        assert!(updated);
        let document = fluxdb_storage::knowledge_store::load_document(
            &conn,
            fluxdb_core::BUILTIN_USER_GUIDE_ID,
        )
        .expect("load")
        .expect("exists");
        assert_eq!(document.content, "# FluxDB 操作手册\n\n新版正文\n");
        let hits = fluxdb_storage::knowledge_store::search_documents(&conn, "新版正文", 5)
            .expect("search");
        assert!(
            hits.iter()
                .any(|hit| hit.document_id == fluxdb_core::BUILTIN_USER_GUIDE_ID)
        );
        drop(conn);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_remote_manual_keeps_existing_content() {
        let (storage, root) = temp_storage("invalid");
        ensure_bundled_manual(&storage, "0.1.24").expect("ensure");
        let error = fetch_builtin_manual_with(
            &storage,
            "0.1.24",
            |_| Ok("   ".to_string()),
            |_, _| panic!("无效正文不应请求图片"),
        )
        .expect_err("empty manual rejected");
        assert!(error.message.contains("为空"), "{}", error.message);
        let conn = storage.open_ai_connection().expect("conn");
        assert_eq!(
            fluxdb_storage::knowledge_store::builtin_manual_version(&conn).expect("version"),
            None
        );
        let document = fluxdb_storage::knowledge_store::load_document(
            &conn,
            fluxdb_core::BUILTIN_USER_GUIDE_ID,
        )
        .expect("load")
        .expect("exists");
        assert_eq!(document.content, USER_GUIDE_MARKDOWN);
        drop(conn);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn manual_image_paths_skip_code_fences_and_unsafe_paths() {
        let markdown = r#"
![主界面](screenshots/manual/a.png)
![重复](./screenshots/manual/a.png "标题")
![大写扩展名](screenshots/manual/b.JPG)
![远程](https://example.com/c.png)
![绝对路径](/etc/passwd.png)
![上级目录](../secret.png)
![穿越](screenshots/manual/../../secret.png)
![非图片](screenshots/manual/a.exe)
```md
![代码块](screenshots/manual/code.png)
```
"#;
        assert_eq!(
            manual_image_paths(markdown),
            vec!["screenshots/manual/a.png", "screenshots/manual/b.JPG"]
        );

        let root = std::path::Path::new("/tmp/manual-cache");
        assert_eq!(
            builtin_manual_image_path(root, "./screenshots/manual/a.png"),
            Some(root.join("screenshots/manual/a.png"))
        );
        assert_eq!(builtin_manual_image_path(root, "../a.png"), None);
        assert_eq!(
            builtin_manual_image_path(root, "https://example.com/a.png"),
            None
        );
    }

    #[test]
    fn fetch_downloads_images_and_retries_failed_images_without_refetching_markdown() {
        let (storage, root) = temp_storage("images");
        ensure_bundled_manual(&storage, "0.1.24").expect("ensure");
        let markdown = "# 手册\n\n![主界面](screenshots/manual/home.png)\n![重复](screenshots/manual/home.png)\n";
        let mut requested = Vec::new();
        let fetched = fetch_builtin_manual_with(
            &storage,
            "0.1.24",
            |url| {
                assert_eq!(url, manual_url("0.1.24"));
                Ok(markdown.to_string())
            },
            |url, limit| {
                requested.push((url.to_string(), limit));
                Ok(vec![1, 2, 3])
            },
        )
        .expect("fetch");
        assert!(fetched);
        assert_eq!(requested.len(), 1, "重复引用只下载一次");
        assert_eq!(
            requested[0].0,
            "https://raw.githubusercontent.com/fluxdb-alt/fluxDB/v0.1.24/docs/screenshots/manual/home.png"
        );
        assert_eq!(requested[0].1, MAX_MANUAL_IMAGE_BYTES);
        let image_path = builtin_manual_images_dir(&storage).join("screenshots/manual/home.png");
        assert_eq!(std::fs::read(&image_path).expect("image"), vec![1, 2, 3]);

        let conn = storage.open_ai_connection().expect("conn");
        assert_eq!(
            fluxdb_storage::knowledge_store::builtin_manual_images_version(&conn)
                .expect("images version")
                .as_deref(),
            Some("0.1.24")
        );
        assert!(
            !fetch_builtin_manual_with(
                &storage,
                "0.1.24",
                |_| panic!("正文已同步"),
                |_, _| panic!("图片已同步"),
            )
            .expect("skip synced")
        );

        // 升级版本时图片下载失败：正文照常更新，但图片标记不前进，下次只补拉图片。
        assert!(ensure_bundled_manual(&storage, "0.1.25").expect("upgrade ensure"));
        let updated_markdown = "# 手册\n\n![新界面](screenshots/manual/new.png)\n";
        let fetched = fetch_builtin_manual_with(
            &storage,
            "0.1.25",
            |_| Ok(updated_markdown.to_string()),
            |_, _| Err("网络失败".to_string()),
        )
        .expect("fetch markdown only");
        assert!(fetched);
        assert_eq!(
            fluxdb_storage::knowledge_store::builtin_manual_version(&conn)
                .expect("version")
                .as_deref(),
            Some("0.1.25")
        );
        assert_eq!(
            fluxdb_storage::knowledge_store::builtin_manual_images_version(&conn)
                .expect("images version")
                .as_deref(),
            Some("0.1.24")
        );
        let new_path = builtin_manual_images_dir(&storage).join("screenshots/manual/new.png");
        assert!(!new_path.exists());

        // 本地启动检查应要求补图片，但不能用随包手册覆盖已同步的新正文。
        assert!(ensure_bundled_manual(&storage, "0.1.25").expect("images pending"));
        let document = fluxdb_storage::knowledge_store::load_document(
            &conn,
            fluxdb_core::BUILTIN_USER_GUIDE_ID,
        )
        .expect("load")
        .expect("exists");
        assert_eq!(document.content, updated_markdown);

        let mut retried = Vec::new();
        let fetched = fetch_builtin_manual_with(
            &storage,
            "0.1.25",
            |_| panic!("正文已同步，不应重拉"),
            |url, _| {
                retried.push(url.to_string());
                Ok(vec![4, 5, 6])
            },
        )
        .expect("retry images");
        assert!(fetched);
        assert_eq!(
            retried,
            vec![
                "https://raw.githubusercontent.com/fluxdb-alt/fluxDB/v0.1.25/docs/screenshots/manual/new.png"
            ]
        );
        assert_eq!(std::fs::read(&new_path).expect("new image"), vec![4, 5, 6]);
        assert_eq!(
            fluxdb_storage::knowledge_store::builtin_manual_images_version(&conn)
                .expect("images version")
                .as_deref(),
            Some("0.1.25")
        );
        assert!(!ensure_bundled_manual(&storage, "0.1.25").expect("ensure synced"));
        drop(conn);
        let _ = std::fs::remove_dir_all(root);
    }
}
