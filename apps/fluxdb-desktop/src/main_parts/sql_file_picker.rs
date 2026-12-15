// Included in crate-root scope by ../main.rs.
//
// 原生 `.sql` 文件选择框：GPUI 的 PathPromptOptions 不支持扩展名过滤，
// 打开 SQL 的入口统一走这里，让三端文件对话框只展示 `.sql`。

// 三端选择框都必须异步呈现：在 UI 线程上开模态循环会阻塞 GPUI 事件循环，
// 表现为点击后长时间无响应甚至卡死。
#[cfg(target_os = "macos")]
async fn pick_sql_file(title: &str) -> Option<PathBuf> {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};

    // 原生面板必须跑在主线程；调用方在 GPUI 前台任务里，正常满足。
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(false);
    if !title.is_empty() {
        panel.setTitle(Some(&NSString::from_str(title)));
    }
    #[allow(deprecated)] // setAllowedFileTypes 已标记弃用，但仍直接对应 Finder 的扩展名过滤。
    {
        let sql_type = NSString::from_str("sql");
        let allowed = NSArray::from_retained_slice(&[sql_type]);
        panel.setAllowedFileTypes(Some(&allowed));
        panel.setAllowsOtherFileTypes(false);
    }

    // beginWithCompletionHandler 立即返回，不进入嵌套事件循环。
    let (tx, rx) = futures::channel::oneshot::channel();
    let tx = std::cell::Cell::new(Some(tx));
    let handler_panel = panel.clone();
    let handler = RcBlock::new(move |response: NSModalResponse| {
        let Some(tx) = tx.take() else {
            return;
        };
        let path = if response == NSModalResponseOK {
            handler_panel
                .URL()
                .and_then(|url| url.path())
                .map(|path| PathBuf::from(path.to_string()))
        } else {
            None
        };
        let _ = tx.send(path);
    });
    panel.beginWithCompletionHandler(&handler);

    // 与 :file: URL 解析保持一致：再次校验扩展名，防止面板行为差异。
    rx.await
        .ok()
        .flatten()
        .filter(|path| fluxdb_app::is_sql_file_path(path))
}

#[cfg(windows)]
async fn pick_sql_file(title: &str) -> Option<PathBuf> {
    let title = title.to_owned();
    // COM 模态框放到阻塞线程，避免在 GPUI 事件循环里嵌套系统消息循环。
    smol::unblock(move || pick_sql_file_blocking(&title)).await
}

#[cfg(windows)]
fn pick_sql_file_blocking(title: &str) -> Option<PathBuf> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };

    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    // RPC_E_CHANGED_MODE 表示当前线程已用其他模型初始化 COM，可直接继续；
    // 其他失败（含未安装 COM）走取消路径，不弹无过滤的选择框。
    let uninit = init.is_ok();
    if !uninit && init.0 != 0x8001_0106u32 as i32 {
        return None;
    }

    let result = (|| -> windows::core::Result<PathBuf> {
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)? };
        let title = HSTRING::from(title);
        let filter_name = HSTRING::from("SQL");
        let filter_spec = HSTRING::from("*.sql");
        let filters = [COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: PCWSTR(filter_spec.as_ptr()),
        }];
        let extension = HSTRING::from("sql");
        unsafe {
            dialog.SetTitle(PCWSTR(title.as_ptr()))?;
            dialog.SetFileTypes(&filters)?;
            dialog.SetFileTypeIndex(1)?;
            dialog.SetDefaultExtension(PCWSTR(extension.as_ptr()))?;
            dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
            // 用户在对话框内取消时 Show 返回错误码；统一按取消处理。
            dialog.Show(None)?;
        }
        let item = unsafe { dialog.GetResult()? };
        let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? };
        let text = unsafe { name.to_string() };
        unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
        let path = PathBuf::from(text?);
        Ok(path)
    })();

    if uninit {
        unsafe { CoUninitialize() };
    }
    let path = result.ok()?;
    fluxdb_app::is_sql_file_path(&path).then_some(path)
}

#[cfg(target_os = "linux")]
async fn pick_sql_file(title: &str) -> Option<PathBuf> {
    use ashpd::desktop::file_chooser::{FileFilter, OpenFileRequest};

    // 通过 xdg-desktop-portal 打开系统选择框，过滤器使用 glob + MIME，
    // 与 .desktop 声明的 application/sql 保持一致。
    let request = OpenFileRequest::default()
        .title(title)
        .multiple(false)
        .directory(false)
        .filter(
            FileFilter::new("SQL")
                .glob("*.sql")
                .mimetype("application/sql"),
        )
        .send()
        .await
        .ok()?;
    let files = request.response().ok()?;
    let uri = files.uris().first()?;
    let path = url::Url::parse(uri.as_str()).ok()?.to_file_path().ok()?;
    fluxdb_app::is_sql_file_path(&path).then_some(path)
}

