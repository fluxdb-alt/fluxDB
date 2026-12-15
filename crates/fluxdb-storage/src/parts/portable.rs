// 便携模式：可执行文件同级的 `portable.ini` 存在时，数据目录跟随程序目录
// （`<exe目录>/data`），整个文件夹可以拷走或删除，不写系统应用数据目录。
//
// 标记文件必须由用户或便携包显式提供，不能根据“exe 目录是否可写”推断：
// 安装版位于 Program Files 等只读目录时判断会随权限漂移，行为不稳定。
// 标记只影响持久化根目录与日志目录；单实例锁在便携模式下按数据目录区分，
// 避免同一台机器上的多个便携副本互相阻塞。

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// 便携模式标记文件名，放在可执行文件同级。
pub const PORTABLE_MARKER: &str = "portable.ini";

/// 便携模式的数据目录名（位于 exe 同级）。
const PORTABLE_DATA_DIR: &str = "data";

/// 便携模式的基础目录（exe 同级，数据目录名由调用方追加）。
///
/// 标记文件不存在或无法解析当前可执行文件路径时返回 `None`，调用方按默认
/// 系统目录处理。
pub fn base_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    base_dir_for(&exe)
}

fn base_dir_for(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    dir.join(PORTABLE_MARKER)
        .is_file()
        .then(|| dir.to_path_buf())
}

/// 便携模式下数据目录的默认名（不含实例标识后缀）。
pub(crate) fn data_dir_name() -> &'static str {
    PORTABLE_DATA_DIR
}

/// 便携模式的单实例锁身份后缀：按数据目录路径生成稳定摘要，让不同便携副本
/// 可以同时运行；非便携模式返回 `None`，沿用历史互斥量命名。
pub fn lock_suffix() -> Option<String> {
    let base = base_dir()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    base.hash(&mut hasher);
    Some(format!("portable-{:016x}", hasher.finish()))
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fluxdb-portable-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn marker_next_to_exe_enables_portable_mode() {
        let dir = temp_dir("marker");
        std::fs::write(dir.join(PORTABLE_MARKER), "").expect("write marker");
        let exe = dir.join("fluxdb-desktop.exe");

        assert_eq!(base_dir_for(&exe), Some(dir.clone()));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_marker_keeps_default_root() {
        let dir = temp_dir("no-marker");
        let exe = dir.join("fluxdb-desktop.exe");

        assert_eq!(base_dir_for(&exe), None);

        let _ = std::fs::remove_dir_all(dir);
    }
}
