// Included in crate-root scope by ../../src/main.rs.
//
// 单实例守卫（方案 §12.1，选定方案 A）：
// - Unix（macOS/Linux）：对锁文件 flock 独占；锁随进程退出（含强杀）自动释放，
//   不存在"崩溃后无法再启动"的陈旧锁。
// - Windows：命名互斥量 `Global\FluxDBSingleInstance[-<标识>]`，生命周期由 OS 管理。
// 第二实例：带 `.sql` 参数时转发给主实例后静默退出（文件关联双击依赖此路径），
// 否则明确提示并退出，不静默失败。锁基础设施失败时降级放行（单实例是并发
// 保护而非安全边界），并输出诊断日志。
//
// 实例标识（`FLUXDB_PROFILE`）参与锁的命名：不同标识的实例允许同时运行，同一标识
// 仍受单实例保护。锁的归属与持久化数据目录保持一致，见 fluxdb-storage。

/// 单实例获取结果。
pub enum SingleInstance {
    /// 本进程持有锁，并已启动「打开 SQL 文件」请求监听。
    Primary,
    /// 已有实例在运行，本次启动的 SQL 文件路径已转发给它。
    Forwarded,
    /// 已有实例在运行，但没有可转发的 SQL 文件（或转发失败）。
    AlreadyRunning,
}

/// 尝试成为唯一实例。
///
/// 主实例会启动一个本地监听，接收后续实例转发的 `.sql` 文件路径；
/// 第二实例若带 `.sql` 参数，则把路径转发给主实例后退出，
/// 避免「双击文件只激活旧窗口、不打开文件」。
pub fn acquire_single_instance(
    sql_open_tx: futures::channel::mpsc::UnboundedSender<Vec<std::path::PathBuf>>,
    startup_sql_files: &[std::path::PathBuf],
) -> SingleInstance {
    #[cfg(unix)]
    {
        acquire_single_instance_unix(sql_open_tx, startup_sql_files)
    }
    #[cfg(windows)]
    {
        acquire_single_instance_windows(sql_open_tx, startup_sql_files)
    }
    #[cfg(not(any(unix, windows)))]
    {
        // 非目标平台：无对应锁原语，放行（本项目首版仅支持三大平台）。
        let _ = (sql_open_tx, startup_sql_files);
        SingleInstance::Primary
    }
}

/// 解析转发消息：每行一个路径，只保留 `.sql`，并去除重复项。
fn parse_sql_open_request(bytes: &[u8]) -> Vec<std::path::PathBuf> {
    let mut seen = std::collections::BTreeSet::new();
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|path| fluxdb_app::is_sql_file_path(path))
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// 构建转发消息；路径按行分隔。超过消息上限时放弃转发（调用方回退为提示后退出）。
fn sql_open_request_payload(paths: &[std::path::PathBuf]) -> Option<String> {
    const MAX_PAYLOAD_BYTES: usize = 60 * 1024;
    let payload = paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    (!payload.is_empty() && payload.len() <= MAX_PAYLOAD_BYTES).then_some(payload)
}

#[cfg(unix)]
fn acquire_single_instance_unix(
    sql_open_tx: futures::channel::mpsc::UnboundedSender<Vec<std::path::PathBuf>>,
    startup_sql_files: &[std::path::PathBuf],
) -> SingleInstance {
    let lock_path = fluxdb_storage::runtime_lock_file();
    if let Some(parent) = lock_path.parent() {
        // 锁文件目录缺失时尽力创建（XDG_RUNTIME_DIR 通常已存在）。
        let _ = std::fs::create_dir_all(parent);
    }
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(err) => {
            tracing::warn!(
                target: "fluxdb_desktop",
                error = %err,
                path = %lock_path.display(),
                "单实例锁文件无法创建，降级放行（无并发保护）"
            );
            return SingleInstance::Primary;
        }
    };

    // 独占非阻塞 flock：失败即已有实例。Flock 句柄需持有到进程结束才保持锁，
    // 这里用 forget 避开其 Drop 解锁（进程退出由 OS 回收并释放锁）。
    match nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock) {
        Ok(locked) => {
            std::mem::forget(locked);
            start_unix_sql_open_listener(sql_open_tx);
            SingleInstance::Primary
        }
        Err(_) => {
            if !startup_sql_files.is_empty() && forward_sql_open_request_unix(startup_sql_files).is_ok()
            {
                SingleInstance::Forwarded
            } else {
                SingleInstance::AlreadyRunning
            }
        }
    }
}

#[cfg(unix)]
fn sql_open_socket_path() -> std::path::PathBuf {
    fluxdb_storage::runtime_lock_file().with_extension("sql-open.sock")
}

#[cfg(unix)]
fn start_unix_sql_open_listener(
    sql_open_tx: futures::channel::mpsc::UnboundedSender<Vec<std::path::PathBuf>>,
) {
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixDatagram;

    let socket_path = sql_open_socket_path();
    // 主实例持锁后才走到这里，旧 socket 只可能是上次异常退出遗留，直接清理。
    let _ = std::fs::remove_file(&socket_path);
    let listener = match UnixDatagram::bind(&socket_path) {
        Ok(listener) => listener,
        Err(err) => {
            tracing::warn!(
                target: "fluxdb_desktop",
                error = %err,
                path = %socket_path.display(),
                "SQL 文件打开请求监听创建失败，第二实例无法转发文件"
            );
            return;
        }
    };
    // 仅当前用户可发送；路径位于运行时目录/应用数据目录。
    let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));

    let spawn = std::thread::Builder::new()
        .name("fluxdb-sql-open".to_string())
        .spawn(move || {
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                match listener.recv(&mut buffer) {
                    Ok(len) => {
                        let paths = parse_sql_open_request(&buffer[..len]);
                        if !paths.is_empty() {
                            let _ = sql_open_tx.unbounded_send(paths);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            target: "fluxdb_desktop",
                            error = %err,
                            "SQL 文件打开请求监听已停止"
                        );
                        break;
                    }
                }
            }
        });
    if let Err(err) = spawn {
        tracing::warn!(
            target: "fluxdb_desktop",
            error = %err,
            "SQL 文件打开请求监听线程创建失败"
        );
    }
}

#[cfg(unix)]
fn forward_sql_open_request_unix(paths: &[std::path::PathBuf]) -> std::io::Result<()> {
    use std::os::unix::net::UnixDatagram;

    let Some(payload) = sql_open_request_payload(paths) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "SQL 文件路径过多",
        ));
    };
    let socket = UnixDatagram::unbound()?;
    let socket_path = sql_open_socket_path();
    // 主实例刚拿到锁、监听线程可能尚未 bind；重试一小段时间再判定转发失败。
    let mut last_error = None;
    for _ in 0..20 {
        match socket.send_to(payload.as_bytes(), &socket_path) {
            Ok(_) => return Ok(()),
            Err(err) => {
                last_error = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    Err(last_error.expect("循环至少执行一次"))
}

#[cfg(windows)]
fn sql_open_pipe_name() -> String {
    // 与单实例互斥量同样的标识维度：profile + 便携副本，避免不同实例互相串消息。
    let profile = match fluxdb_storage::instance_profile() {
        Ok(Some(profile)) => format!("-{profile}"),
        _ => String::new(),
    };
    let portable = fluxdb_storage::portable_lock_suffix()
        .map(|suffix| format!("-{suffix}"))
        .unwrap_or_default();
    format!("\\\\.\\pipe\\FluxDB{profile}{portable}-sql-open")
}

#[cfg(windows)]
fn acquire_single_instance_windows(
    sql_open_tx: futures::channel::mpsc::UnboundedSender<Vec<std::path::PathBuf>>,
    startup_sql_files: &[std::path::PathBuf],
) -> SingleInstance {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    // 标识非法时退回默认互斥量名：保住单实例保护，非法标识由数据目录解析处报错退出。
    let mut mutex_name_str = match fluxdb_storage::instance_profile() {
        Ok(Some(profile)) => format!("Global\\FluxDBSingleInstance-{profile}"),
        _ => "Global\\FluxDBSingleInstance".to_string(),
    };
    // 便携副本按数据目录区分：同一台机器上从不同文件夹运行互不阻塞，
    // 与便携模式各自独立的数据目录保持一致。
    if let Some(suffix) = fluxdb_storage::portable_lock_suffix() {
        mutex_name_str.push('-');
        mutex_name_str.push_str(&suffix);
    }
    let mutex_name: Vec<u16> = format!("{mutex_name_str}\0")
        .encode_utf16()
        .collect();
    // 命名互斥量：持有句柄存活期间锁有效，进程退出（含强杀）由 OS 释放。
    match unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) } {
        Ok(handle) => {
            // GetLastError 必须紧跟创建调用读取：已有实例时句柄同样有效但错误码为 ALREADY_EXISTS。
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                if !startup_sql_files.is_empty() && forward_sql_open_request_windows(startup_sql_files).is_ok()
                {
                    SingleInstance::Forwarded
                } else {
                    SingleInstance::AlreadyRunning
                }
            } else {
                // HANDLE 是裸句柄包装（Copy，无 Drop）：无需也无法显式持有，
                // 命名互斥量随进程退出由 OS 统一释放。
                let _ = handle;
                start_windows_sql_open_listener(sql_open_tx);
                SingleInstance::Primary
            }
        }
        Err(err) => {
            tracing::warn!(
                target: "fluxdb_desktop",
                error = %err,
                "单实例命名互斥量创建失败，降级放行（无并发保护）"
            );
            SingleInstance::Primary
        }
    }
}

#[cfg(windows)]
fn start_windows_sql_open_listener(
    sql_open_tx: futures::channel::mpsc::UnboundedSender<Vec<std::path::PathBuf>>,
) {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        ReadFile, FILE_FLAGS_AND_ATTRIBUTES, PIPE_ACCESS_INBOUND,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
        PIPE_TYPE_MESSAGE, PIPE_WAIT,
    };

    let spawn = std::thread::Builder::new()
        .name("fluxdb-sql-open".to_string())
        .spawn(move || {
            let pipe_name = HSTRING::from(sql_open_pipe_name());
            // 消息模式：一次 WriteFile 对应一次 ReadFile，路径不用额外分帧。
            let pipe: HANDLE = match unsafe {
                CreateNamedPipeW(
                    &pipe_name,
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                    1,
                    64 * 1024,
                    64 * 1024,
                    0,
                    None,
                )
            } {
                pipe if !pipe.is_invalid() => pipe,
                pipe => {
                    tracing::warn!(
                        target: "fluxdb_desktop",
                        error = ?unsafe { windows::Win32::Foundation::GetLastError() },
                        "SQL 文件打开请求命名管道创建失败"
                    );
                    let _ = pipe;
                    return;
                }
            };

            loop {
                // 客户端可能在 ConnectNamedPipe 前已连上（ERROR_PIPE_CONNECTED），
                // 这时直接读取即可；读失败后断连重试。
                let _ = unsafe { ConnectNamedPipe(pipe, None) };
                let mut buffer = vec![0u8; 64 * 1024];
                let mut read = 0u32;
                let read_ok = unsafe {
                    ReadFile(pipe, Some(&mut buffer), Some(&mut read), None).is_ok()
                };
                let _ = unsafe { DisconnectNamedPipe(pipe) };
                if read_ok {
                    let paths = parse_sql_open_request(&buffer[..read as usize]);
                    if !paths.is_empty() {
                        let _ = sql_open_tx.unbounded_send(paths);
                    }
                }
            }
        });
    if let Err(err) = spawn {
        tracing::warn!(
            target: "fluxdb_desktop",
            error = %err,
            "SQL 文件打开请求监听线程创建失败"
        );
    }
}

#[cfg(windows)]
fn forward_sql_open_request_windows(paths: &[std::path::PathBuf]) -> std::io::Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING, WriteFile,
    };

    let Some(payload) = sql_open_request_payload(paths) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "SQL 文件路径过多",
        ));
    };
    let pipe_name = HSTRING::from(sql_open_pipe_name());
    // 主实例刚拿到互斥量、命名管道可能尚未创建；重试一小段时间再判定转发失败。
    let mut last_error = None;
    for _ in 0..20 {
        let opened = unsafe {
            CreateFileW(
                &pipe_name,
                GENERIC_WRITE.0,
                FILE_SHARE_MODE::default(),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES::default(),
                None,
            )
        };
        match opened {
            Ok(pipe) => {
                let write_result = unsafe { WriteFile(pipe, Some(payload.as_bytes()), None, None) };
                let _ = unsafe { CloseHandle(pipe) };
                return write_result.map_err(|err| std::io::Error::other(err.message()));
            }
            Err(err) => {
                last_error = Some(std::io::Error::other(err.message()));
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    Err(last_error.expect("循环至少执行一次"))
}

#[cfg(test)]
mod single_instance_tests {
    use super::*;

    #[test]
    fn forwarded_request_keeps_only_sql_files_and_dedupes() {
        let payload = "/tmp/a.sql\n/tmp/a.sql\n/tmp/b.txt\n\n/tmp/c.SQL\n";
        assert_eq!(
            parse_sql_open_request(payload.as_bytes()),
            vec![
                std::path::PathBuf::from("/tmp/a.sql"),
                std::path::PathBuf::from("/tmp/c.SQL"),
            ]
        );
    }

    #[test]
    fn payload_round_trips_through_parser() {
        let paths = vec![
            std::path::PathBuf::from("/tmp/带空格 a.sql"),
            std::path::PathBuf::from("/tmp/b.sql"),
        ];
        let payload = sql_open_request_payload(&paths).expect("路径应能生成转发消息");
        assert_eq!(parse_sql_open_request(payload.as_bytes()), paths);
        assert!(sql_open_request_payload(&[]).is_none());
    }
}

/// 第二实例的提示与退出：Windows GUI 子系统无控制台，用系统消息框保证可见；
/// macOS/Linux 用 stderr。均以非零码退出（§10.4-4：失败必须有证据）。
pub fn notify_second_instance_and_exit() -> ! {
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONINFORMATION, MB_OK,
        };
        let title = HSTRING::from("FluxDB");
        // 提示带上标识：多标识并行时用户能分辨是哪一个实例已占用。
        let text = HSTRING::from(match fluxdb_storage::instance_profile() {
            Ok(Some(profile)) => {
                tr("app.single_instance.already_running_profile").replace("%{profile}", &profile)
            }
            _ => tr("app.single_instance.already_running").to_string(),
        });
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                PCWSTR(title.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
    match fluxdb_storage::instance_profile() {
        Ok(Some(profile)) => eprintln!("FluxDB（{profile}）已在运行，本次启动退出。"),
        _ => eprintln!("FluxDB 已在运行，本次启动退出。"),
    }
    std::process::exit(1);
}
