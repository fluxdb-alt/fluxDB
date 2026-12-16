// 连接访问级别：替代历史上的布尔 read_only，统一表达可写性与颜色。
//
// 连接通过 `options["access_level_id"]` 绑定级别；级别定义持久化在 Settings 中。
// 运行时由设置解析出有效只读标记（写入连接 options，落盘前会被剥离），
// 连接器与只读护栏统一读取 `ConnectionConfig::is_read_only()`。

/// 连接绑定访问级别的持久化 option 键。
pub const ACCESS_LEVEL_OPTION: &str = "access_level_id";
/// 运行时解析出的基础只读标记；仅供进程内判定，不落盘。
/// 保留用于兼容连接器与旧测试；三档判定优先读 `ACCESS_LEVEL_WRITE_ACCESS_OPTION`。
pub const ACCESS_LEVEL_READ_ONLY_OPTION: &str = "access_level_read_only";
/// 运行时解析出的写权限档位；仅供进程内判定，不落盘。
pub const ACCESS_LEVEL_WRITE_ACCESS_OPTION: &str = "access_level_write_access";
/// 历史定时解锁运行时标记；机制已移除，仅用于保存前剥离遗留数据。
const LEGACY_ACCESS_LEVEL_UNLOCK_UNTIL_OPTION: &str = "access_level_unlock_until";

pub const DEFAULT_DEV_ACCESS_LEVEL_ID: &str = "development";
pub const DEFAULT_TEST_ACCESS_LEVEL_ID: &str = "testing";
pub const DEFAULT_PROD_ACCESS_LEVEL_ID: &str = "production";

/// 访问级别的写权限档位。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessWriteAccess {
    /// 只读：拒绝全部写入。
    ReadOnly,
    /// 读写：允许常规数据写入，拒绝结构、管理与破坏性变更。
    ReadWrite,
    /// 完全访问：允许全部读写与结构/管理操作。
    Full,
}

impl AccessWriteAccess {
    pub const fn as_option_value(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ReadWrite => "read_write",
            Self::Full => "full",
        }
    }

    pub fn from_option_value(value: &str) -> Option<Self> {
        match value {
            "read_only" => Some(Self::ReadOnly),
            "read_write" => Some(Self::ReadWrite),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn is_read_only(self) -> bool {
        matches!(self, Self::ReadOnly)
    }

    pub fn allows_regular_write(self) -> bool {
        !self.is_read_only()
    }

    pub fn allows_admin_write(self) -> bool {
        matches!(self, Self::Full)
    }
}

/// 一个可配置的连接访问级别。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AccessLevel {
    /// 稳定 id，连接绑定与持久化使用；界面不可改。
    pub id: String,
    pub name: String,
    /// 十六进制颜色（如 `#12c95b`），用于页签、编辑器头部与侧边栏标记。
    pub color: String,
    #[serde(default = "default_write_access")]
    pub write_access: AccessWriteAccess,
}

fn default_write_access() -> AccessWriteAccess {
    AccessWriteAccess::ReadOnly
}

impl AccessLevel {
    pub fn is_read_only(&self) -> bool {
        self.write_access.is_read_only()
    }
}

/// 默认的三个访问级别：开发（完全访问）、测试（读写）、生产（只读）。
pub fn default_access_levels() -> Vec<AccessLevel> {
    vec![
        AccessLevel {
            id: DEFAULT_DEV_ACCESS_LEVEL_ID.to_string(),
            name: "开发".to_string(),
            color: "#12c95b".to_string(),
            write_access: AccessWriteAccess::Full,
        },
        AccessLevel {
            id: DEFAULT_TEST_ACCESS_LEVEL_ID.to_string(),
            name: "测试".to_string(),
            color: "#fbbc04".to_string(),
            write_access: AccessWriteAccess::ReadWrite,
        },
        AccessLevel {
            id: DEFAULT_PROD_ACCESS_LEVEL_ID.to_string(),
            name: "生产".to_string(),
            color: "#ff3b45".to_string(),
            write_access: AccessWriteAccess::ReadOnly,
        },
    ]
}

/// 运行时只读标记键（含历史定时解锁遗留键），保存连接前必须剥离，避免把临时状态持久化。
pub fn is_runtime_access_option(key: &str) -> bool {
    key == ACCESS_LEVEL_READ_ONLY_OPTION
        || key == ACCESS_LEVEL_WRITE_ACCESS_OPTION
        || key == LEGACY_ACCESS_LEVEL_UNLOCK_UNTIL_OPTION
}

impl Settings {
    pub fn access_level(&self, id: &str) -> Option<&AccessLevel> {
        self.access_levels.iter().find(|level| level.id == id)
    }
}

#[cfg(test)]
mod access_level_tests {
    use super::*;
    use crate::{ConnectionConfig, ConnectionId, DatabaseKind, Endpoint};
    use std::collections::BTreeMap;

    fn config_with_level(level_id: &str) -> ConnectionConfig {
        let mut options = BTreeMap::new();
        options.insert(
            ACCESS_LEVEL_OPTION.to_string(),
            level_id.to_string(),
        );
        ConnectionConfig {
            id: ConnectionId(1),
            name: "test".into(),
            kind: DatabaseKind::MySql,
            endpoint: Endpoint::Tcp {
                host: "127.0.0.1".into(),
                port: 3306,
                database: None,
            },
            options,
            redis_profile: None,
            mysql_profile: None,
            postgres_profile: None,
            dameng_profile: None,
            sqlserver_profile: None,
            mongo_profile: None,
            oracle_profile: None,
        }
    }

    #[test]
    fn default_levels_resolve_read_only_and_unknown_fails_closed() {
        let levels = default_access_levels();
        let mut dev = config_with_level(DEFAULT_DEV_ACCESS_LEVEL_ID);
        dev.resolve_access_level(&levels);
        assert!(!dev.is_read_only());
        assert_eq!(dev.write_access(), AccessWriteAccess::Full);

        let mut test = config_with_level(DEFAULT_TEST_ACCESS_LEVEL_ID);
        test.resolve_access_level(&levels);
        assert_eq!(test.write_access(), AccessWriteAccess::ReadWrite);

        let mut prod = config_with_level(DEFAULT_PROD_ACCESS_LEVEL_ID);
        prod.resolve_access_level(&levels);
        assert!(prod.is_read_only());

        let mut unknown = config_with_level("deleted-level");
        unknown.resolve_access_level(&levels);
        assert!(unknown.is_read_only(), "未知级别必须失败关闭为只读");
        assert_eq!(unknown.write_access(), AccessWriteAccess::ReadOnly);
    }

    #[test]
    fn legacy_read_only_marker_maps_to_full_or_read_only() {
        let levels = default_access_levels();
        let mut legacy_writable = config_with_level(DEFAULT_DEV_ACCESS_LEVEL_ID);
        legacy_writable.options.insert(
            ACCESS_LEVEL_READ_ONLY_OPTION.to_string(),
            "false".to_string(),
        );
        assert_eq!(legacy_writable.write_access(), AccessWriteAccess::Full);

        let mut legacy_read_only = config_with_level(DEFAULT_PROD_ACCESS_LEVEL_ID);
        legacy_read_only.options.insert(
            ACCESS_LEVEL_READ_ONLY_OPTION.to_string(),
            "true".to_string(),
        );
        assert_eq!(legacy_read_only.write_access(), AccessWriteAccess::ReadOnly);
        legacy_read_only.resolve_access_level(&levels);
        assert_eq!(legacy_read_only.write_access(), AccessWriteAccess::ReadOnly);
    }

    #[test]
    fn legacy_unlock_marker_does_not_unlock_read_only_connection() {
        let levels = default_access_levels();
        let mut prod = config_with_level(DEFAULT_PROD_ACCESS_LEVEL_ID);
        prod.resolve_access_level(&levels);
        prod.options.insert(
            LEGACY_ACCESS_LEVEL_UNLOCK_UNTIL_OPTION.to_string(),
            "9999999999".to_string(),
        );
        assert!(prod.is_read_only(), "旧解锁标记不得再放开只读级别");
        assert_eq!(prod.write_access(), AccessWriteAccess::ReadOnly);
    }

    #[test]
    fn persisted_eq_ignores_runtime_markers_only() {
        let mut left = config_with_level(DEFAULT_PROD_ACCESS_LEVEL_ID);
        let right = config_with_level(DEFAULT_PROD_ACCESS_LEVEL_ID);
        left.resolve_access_level(&default_access_levels());
        left.options.insert(
            LEGACY_ACCESS_LEVEL_UNLOCK_UNTIL_OPTION.to_string(),
            "9999999999".to_string(),
        );
        assert!(left.persisted_eq(&right));

        let mut changed = right.clone();
        changed
            .options
            .insert(ACCESS_LEVEL_OPTION.to_string(), DEFAULT_DEV_ACCESS_LEVEL_ID.to_string());
        assert!(!right.persisted_eq(&changed));
    }
}
