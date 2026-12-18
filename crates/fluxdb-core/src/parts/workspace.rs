// 工作区恢复快照：退出时记住标签，下次启动重新打开。
//
// 只存恢复标签所需的最小信息；查询 SQL 与 API 草稿可能含敏感内容，
// 持久化层必须加密保存，不得写入日志、事件或普通配置。

/// 一次退出时的工作区状态。
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceSnapshot {
    /// 按标签栏顺序排列，仅包含支持恢复的标签类型。
    pub tabs: Vec<WorkspaceTab>,
    /// 退出前活动标签在 `tabs` 中的下标；越界或缺失时恢复后回首页。
    pub active: Option<usize>,
}

impl std::fmt::Debug for WorkspaceSnapshot {
    // 草稿可能含凭据，调试输出只给标签数量与活动下标。
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkspaceSnapshot")
            .field("tabs", &self.tabs.len())
            .field("active", &self.active)
            .finish()
    }
}

/// 可恢复的标签描述。
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceTab {
    /// SQL / Redis / MongoDB 查询编辑器。
    Query {
        connection_id: u64,
        database: Option<String>,
        schema: Option<String>,
        /// 当前聚焦屏的文本；多屏布局按单屏恢复。
        text: String,
        title: String,
    },
    /// 表数据编辑器：只恢复对象身份，数据在激活时按既有流程加载。
    DataEditor { object: ObjectPathIdentity, title: String },
    /// API 请求编辑器（含未保存草稿）。
    Http {
        title: String,
        name: Option<String>,
        /// 已保存接口 id；恢复后侧边栏点击才能复用这个标签，而不是再开一个。
        #[serde(default)]
        saved_request_id: Option<String>,
        method: String,
        url: String,
        host_override: Option<String>,
        headers: String,
        body: String,
        transport: HttpTransportSettings,
    },
    /// 旧版本快照里的 API 首页占位标签；已废弃，恢复时忽略。
    HttpHome,
}

/// 表对象的稳定身份；与 `ObjectPath` 字段一致，避免恢复时依赖标签标题。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObjectPathIdentity {
    pub connection_id: u64,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
}
