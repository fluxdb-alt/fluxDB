// 对外 MCP Server 的共享执行服务（设计 §20.4–20.6、§28.4–28.8、§29.1，T054/T059/T065）。
//
// 内部 Agent 与外部 MCP Client 走**同一条执行服务**——相同的 schema 校验、
// 风险分类、强制审计、授权、连接器与回执；只换 Caller/Owner，不复制第二套实现，
// 也不创建假 Turn。协议层（Streamable HTTP/JSON-RPC）在应用内端点，UI 在桌面端，
// 两者都经由本模块对外部请求执行。
//
// 数据源模型：用户显式把某个连接加入对外服务，并为其选择「只读 / 允许读写 / 默认」。
// 没有表/Key 范围与写规则配置：数据范围等于该连接自身的授权范围。目标句柄为
// `conn:<id>[/db:<database>][/schema:<schema>]`，只有已加入数据源的连接可用。

// 本文件以 include! 引入 crate 根作用域：BTreeSet/Arc/Mutex 及内核类型（AuditOutcome 等）
// 已在 lib.rs 顶部导入，这里不重复 use（重复导入会触发 E0252）。

/// 对外 MCP 工具的稳定映射：MCP 名称 ↔ 内部 stable ToolId。
///
/// 外部用普通下划线名称方便 CLI 精确授权；内部不重复建第二实现。
/// `fluxdb_connections_list`/`fluxdb_operation_status` 由服务内实现（内部 id 为空），
/// 其余映射到既有工具 ID。
///
/// 不提供「取消进行中请求」的工具：客户端断开/协议取消已经真正中断执行，
/// 再暴露一个只能改账面状态、动不了正在跑的操作的入口只会误导调用方。
pub const MCP_TOOL_MAPPINGS: &[(&str, &str)] = &[
    ("fluxdb_connections_list", ""),
    ("fluxdb_search_objects", "db.search_objects"),
    ("fluxdb_describe_object", "db.describe_object"),
    ("fluxdb_run", "db.run"),
    ("fluxdb_get_relationships", "db.get_relationships"),
    ("fluxdb_find_join_paths", "db.find_join_paths"),
    ("fluxdb_redis_scan", "redis.scan"),
    ("fluxdb_redis_inspect", "redis.inspect"),
    ("fluxdb_redis_execute", "redis.execute"),
    ("fluxdb_redis_subscribe", "redis.subscribe"),
    ("fluxdb_redis_server_info", "redis.server_info"),
    ("fluxdb_result_page", "result.read_page"),
    ("fluxdb_operation_status", ""),
    ("fluxdb_http_search_requests", "http.search_requests"),
    ("fluxdb_http_describe_request", "http.describe_request"),
    ("fluxdb_http_send_request", "http.send_request"),
    ("fluxdb_http_create_request", "http.create_request"),
    ("fluxdb_http_page_request", "http.page_request"),
    ("fluxdb_knowledge_search", KNOWLEDGE_MCP_SEARCH_TOOL_ID),
    ("fluxdb_knowledge_read_document", KNOWLEDGE_MCP_READ_TOOL_ID),
    ("fluxdb_knowledge_list_folders", KNOWLEDGE_MCP_LIST_FOLDERS_TOOL_ID),
    ("fluxdb_knowledge_write_document", KNOWLEDGE_MCP_WRITE_DOCUMENT_TOOL_ID),
];

/// MCP 工具名 → 内部 ToolId；服务内实现的工具返回 `None`。
pub fn mcp_tool_internal_id(mcp_name: &str) -> Option<&'static str> {
    MCP_TOOL_MAPPINGS
        .iter()
        .find(|(name, _)| *name == mcp_name)
        .map(|(_, internal)| *internal)
        .filter(|internal| !internal.is_empty())
}

/// 内部 ToolId → MCP 工具名。
pub fn mcp_tool_name(internal_id: &str) -> Option<&'static str> {
    MCP_TOOL_MAPPINGS
        .iter()
        .find(|(_, internal)| *internal == internal_id)
        .map(|(name, _)| *name)
}

/// MCP 工具名 → 用于全局工具开关比对的内部 id；服务内实现的工具用点号别名。
pub fn mcp_permission_tool_id(name: &str) -> Option<&'static str> {
    mcp_tool_internal_id(name).or(match name {
        "fluxdb_connections_list" => Some("connections.list"),
        "fluxdb_operation_status" => Some("operation.status"),
        _ => None,
    })
}

/// Profile options 中显式授权知识库只读 MCP 工具的键；缺省关闭。
pub const MCP_KNOWLEDGE_ENABLED_OPTION: &str = "knowledge_enabled";

/// 读取 Profile 的知识库授权开关；损坏或缺失按未授权处理。
pub fn profile_knowledge_enabled(options_json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(options_json)
        .ok()
        .and_then(|value| {
            value
                .get(MCP_KNOWLEDGE_ENABLED_OPTION)
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

/// 保留 Profile 的其它 options，只更新知识库授权开关。
pub fn set_profile_knowledge_enabled(options_json: &str, enabled: bool) -> String {
    let mut object = serde_json::from_str::<serde_json::Value>(options_json)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    object.insert(
        MCP_KNOWLEDGE_ENABLED_OPTION.into(),
        serde_json::Value::Bool(enabled),
    );
    serde_json::Value::Object(object).to_string()
}

/// Profile options 中显式授权知识库写入 MCP 工具的键；缺省关闭，且依赖只读授权开启。
pub const MCP_KNOWLEDGE_WRITE_ENABLED_OPTION: &str = "knowledge_write_enabled";

/// 读取 Profile 的知识库写入授权开关；损坏或缺失按未授权处理。
pub fn profile_knowledge_write_enabled(options_json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(options_json)
        .ok()
        .and_then(|value| {
            value
                .get(MCP_KNOWLEDGE_WRITE_ENABLED_OPTION)
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

/// 保留 Profile 的其它 options，只更新知识库写入授权开关。
pub fn set_profile_knowledge_write_enabled(options_json: &str, enabled: bool) -> String {
    let mut object = serde_json::from_str::<serde_json::Value>(options_json)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    object.insert(
        MCP_KNOWLEDGE_WRITE_ENABLED_OPTION.into(),
        serde_json::Value::Bool(enabled),
    );
    serde_json::Value::Object(object).to_string()
}

/// 资源类型（决定暴露哪些工具，不做跨类型放行）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpResourceKind {
    Relational,
    Redis,
}

impl McpResourceKind {
    fn from_db_kind(kind: fluxdb_core::DatabaseKind) -> Self {
        match kind {
            fluxdb_core::DatabaseKind::Redis => McpResourceKind::Redis,
            _ => McpResourceKind::Relational,
        }
    }
}

/// 由连接配置推导资源类型（无配置时按关系型处理）。
fn resource_kind_for_config(config: Option<&fluxdb_core::ConnectionConfig>) -> McpResourceKind {
    config
        .map(|c| McpResourceKind::from_db_kind(c.kind))
        .unwrap_or(McpResourceKind::Relational)
}

/// 一个已加入对外服务的数据源：连接 + 有效写入策略。
///
/// 句柄不携带 endpoint/凭据；`read_only` 是「全局策略 + 数据源覆盖 + 连接只读标记」
/// 的最终结论，调用时据此拒绝写工具。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpDatasourceHandle {
    pub connection_id: fluxdb_core::ConnectionId,
    /// 对外发布的句柄 `conn:<id>`（不含库/schema；由调用参数补充且仍受连接约束）。
    pub target: String,
    pub label: String,
    pub kind: McpResourceKind,
    /// 具体数据库类型（mysql/tidb/postgres/...），供外部模型选择正确 SQL 方言。
    pub database_kind: String,
    /// 有效只读：为 true 时写工具不列出也拒绝。
    pub read_only: bool,
    /// 库名提示：来自用户「选择展示数据库」设置，回落连接自带默认库；空表示无从得知。
    ///
    /// 只是静态提示，不探活、不代表授权新增范围；模型仍须在 target 里显式写 `/db:<database>`。
    pub databases: Vec<String>,
}

/// 桌面端「显示数据库」保存的 `options` 键（换行分隔的库名）。
const VISIBLE_DATABASES_OPTION: &str = "visible_databases";

/// 数据源的静态库清单：用户配置的可见库优先，其次连接默认库；按出现顺序去重。
fn configured_databases(config: &fluxdb_core::ConnectionConfig) -> Vec<String> {
    let visible = config
        .options
        .get(VISIBLE_DATABASES_OPTION)
        .map(|value| value.lines().map(str::trim))
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty());
    let mut databases: Vec<String> = Vec::new();
    for name in visible.chain(default_database(config)) {
        if !databases.iter().any(|existing| existing == name) {
            databases.push(name.to_string());
        }
    }
    databases
}

/// 由连接配置与数据源写入策略装配句柄。
pub fn datasource_handle(
    connection_id: u64,
    label: String,
    config: Option<&fluxdb_core::ConnectionConfig>,
    allows_write: bool,
) -> McpDatasourceHandle {
    let kind = resource_kind_for_config(config);
    let connection_read_only = config.is_some_and(connection_is_read_only);
    // 具体库类型由 DatabaseKind 的 serde 名转小写得到（MySql→mysql、TiDb→tidb、
    // SqlServer→sqlserver），供外部模型按方言写 SQL；无配置时留空。
    let database_kind = config
        .map(|config| {
            serde_json::to_value(config.kind)
                .ok()
                .and_then(|value| value.as_str().map(str::to_ascii_lowercase))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    McpDatasourceHandle {
        connection_id: fluxdb_core::ConnectionId(connection_id),
        target: format!("conn:{connection_id}"),
        label,
        kind,
        database_kind,
        read_only: !allows_write || connection_read_only,
        databases: config.map(configured_databases).unwrap_or_default(),
    }
}

/// 一个已授权的 MCP HTTP 文件夹数据源：授权覆盖该文件夹整棵子树（根授权覆盖整个集合）。
///
/// 句柄只含文件夹标识与策略结论，不含请求头、环境变量或任何凭据。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpHttpSourceHandle {
    pub folder_id: String,
    pub label: String,
    pub write_policy: fluxdb_storage::ai_platform::mcp_server::DatasourceWritePolicy,
    pub revision: i64,
    /// 结合全局默认写入策略解析后的最终可写结论。
    pub allows_write: bool,
}

impl McpHttpSourceHandle {
    pub fn from_view(
        view: &fluxdb_storage::ai_platform::mcp_server::HttpSourceView,
        label: String,
        global: fluxdb_core::McpWritePolicy,
    ) -> Self {
        Self {
            folder_id: view.folder_id.clone(),
            label,
            write_policy: view.write_policy,
            revision: view.revision,
            allows_write: view.write_policy.allows_write(global),
        }
    }
}

/// 已授权数据源集合：按连接 id 精确解析模型提交的 target。
///
/// 模型提交的 target 必须指向某个已加入数据源的连接；未命中返回 `STALE_RESOURCE`，
/// 绝不静默换绑。库/schema 后缀由调用参数补充，仍受该连接权限约束。
pub struct McpDatasourceResolver {
    handles: Vec<McpDatasourceHandle>,
}

impl McpDatasourceResolver {
    pub fn new(handles: Vec<McpDatasourceHandle>) -> Self {
        Self { handles }
    }

    pub fn handles(&self) -> &[McpDatasourceHandle] {
        &self.handles
    }

    /// 解析模型提交的 target：连接必须是已加入的数据源。
    pub fn resolve(&self, target: &str) -> std::result::Result<&McpDatasourceHandle, McpCallError> {
        let parsed = AiSqlTarget::parse(target).map_err(|error| {
            McpCallError::new("invalid_target", error.message, false)
        })?;
        self.handles
            .iter()
            .find(|handle| handle.connection_id == parsed.connection_id)
            .ok_or_else(|| {
                McpCallError::new(
                    "STALE_RESOURCE",
                    format!(
                        "未授权或已失效的数据源句柄: {target}；请先调用 fluxdb_connections_list 获取有效 target"
                    ),
                    false,
                )
            })
    }
}

/// 受控调用错误（映射到 MCP `isError=true` 的 tool result）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpCallError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl McpCallError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable,
        }
    }
}

/// 一次调用产生的强制审计事实（供宿主落 `ai_tool_audits`，绑定 mcp_request_id）。
///
/// 服务本身不持有存储连接，因此把审计事实作为结果的一部分返回；宿主据此持久化。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpAuditFact {
    pub tool_id: String,
    pub tool_version: u32,
    pub plan_hash: String,
    /// `allow` / `deny` / `require_approval`。
    pub decision: &'static str,
    pub risk: String,
    /// 命中的规则 ID（机器键）；内核规则集没命中时为空。
    pub rule_ids: Vec<String>,
    /// 命中的原因码；只放规则标签与对象名，不含参数值。
    pub reason_codes: Vec<String>,
    /// 判定时使用的规则集版本。
    pub ruleset_version: String,
}

/// 一次外部调用的结果投影。
#[derive(Clone, Debug)]
pub struct McpCallOutcome {
    pub ok: bool,
    /// 结构化结果（object 顶层）；失败时为错误结构。
    pub structured: serde_json::Value,
    /// 可读 text JSON 投影（客户端不支持结构字段时的等价投影）。
    pub text: String,
    pub error: Option<McpCallError>,
    /// 本次调用的强制审计事实；服务内工具（无内核审计）为 `None`。
    pub audit: Option<McpAuditFact>,
}

impl McpCallOutcome {
    fn success(structured: serde_json::Value) -> Self {
        let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".into());
        Self {
            ok: true,
            structured,
            text,
            error: None,
            audit: None,
        }
    }

    /// 公开的失败构造：供协议层在工具线程异常时给出受控错误。
    pub fn failure_of(error: McpCallError) -> Self {
        Self::failure(error)
    }

    /// 附加强制审计事实（宿主持久化用）。
    fn with_audit(mut self, audit: McpAuditFact) -> Self {
        self.audit = Some(audit);
        self
    }

    fn failure(error: McpCallError) -> Self {
        let structured = serde_json::json!({
            "ok": false,
            "code": error.code,
            "message": error.message,
            "retryable": error.retryable,
        });
        let text = serde_json::to_string(&structured).unwrap_or_else(|_| "{}".into());
        Self {
            ok: false,
            structured,
            text,
            error: Some(error),
            audit: None,
        }
    }
}

/// 宿主提供的 request 仓储：实现 `fluxdb_operation_status`。
///
/// 执行服务本身不持有存储连接（保持可测试、无 IO），由宿主（应用内 HTTP 端点）注入。
/// 未注入时该工具返回 `operation_unsupported`，不静默假装成功。
pub trait McpRequestHost: Send + Sync {
    fn request_status(
        &self,
        identity: &McpCallIdentity,
        request_id: &str,
    ) -> std::result::Result<serde_json::Value, McpCallError>;
}

/// 对外可见的一个工具条目（`tools/list` 投影）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpToolView {
    /// 对外 MCP 名称。
    pub name: String,
    /// 内部工具版本（供审计与状态查询）。
    pub internal_id: Option<String>,
    pub version: u32,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub risk: fluxdb_core::ToolRisk,
}

/// 由数据源集合装配对外工具集。
///
/// 没有对应的数据源类型就不出现该类工具；写工具只在至少一个数据源允许写时列出
/// （可见性不是授权：调用时仍按目标连接的有效策略再判定一次）。全局停用的工具不列出。
pub fn visible_tools(
    handles: &[McpDatasourceHandle],
    globally_disabled: &BTreeSet<String>,
    relationships_available: bool,
    database_enabled: bool,
    http_enabled: bool,
    http_available: bool,
    knowledge_enabled: bool,
    knowledge_write_enabled: bool,
) -> fluxdb_core::Result<Vec<McpToolView>> {
    let has_relational = handles
        .iter()
        .any(|h| h.kind == McpResourceKind::Relational);
    let has_redis = handles.iter().any(|h| h.kind == McpResourceKind::Redis);
    let relational_writable = handles
        .iter()
        .any(|h| h.kind == McpResourceKind::Relational && !h.read_only);
    let redis_writable = handles
        .iter()
        .any(|h| h.kind == McpResourceKind::Redis && !h.read_only);

    let mut views = Vec::new();
    if has_relational {
        for spec in standard_sql_tool_specs()? {
            // `db.run` 在目录里按最坏情况标 Write，但真实风险由 SQL 分类；
            // 只读数据源也要看到它，实际写语句在调用边界被拒绝。
            if spec.id != "db.run"
                && spec.risk == fluxdb_core::ToolRisk::Write
                && !relational_writable
            {
                continue;
            }
            if let Some(view) = tool_view_from_spec(&spec)? {
                views.push(view);
            }
        }
        // 关系/路径只读工具：与内部会话共用实现与 schema。`er.propose_relationships`
        // 不在此列——本地 ER 审阅流程不属于对外数据源的授权范围，MCP 目录里也没有它的实现。
        // 未接入关系目录时不列出：列出却调不动，会被当成「没有关系」而不是「工具不可用」。
        if relationships_available {
            for spec in crate::er_relationship_tool_specs()? {
                if let Some(view) = tool_view_from_spec(&spec)? {
                    views.push(view);
                }
            }
        }
    }
    if has_redis {
        for spec in standard_redis_tool_specs()? {
            if spec.risk == fluxdb_core::ToolRisk::Write && !redis_writable {
                continue;
            }
            if let Some(view) = tool_view_from_spec(&spec)? {
                views.push(view);
            }
        }
    }
    // HTTP 工具：创建请求只要求模块开启且允许写全部文件夹；搜索/描述/发送仍要求
    // 至少一个已授权文件夹，只读授权下允许 GET/HEAD/OPTIONS，写方法按授权范围拒绝。
    if http_enabled {
        for (id, description, input_schema, risk) in crate::ai_http_tool_specs() {
            if id != "http.create_request" && !http_available {
                continue;
            }
            if let Some(name) = mcp_tool_name(id) {
                views.push(McpToolView {
                    name: name.to_string(),
                    internal_id: Some(id.to_string()),
                    version: 1,
                    description: description.to_string(),
                    input_schema,
                    risk,
                });
            }
        }
        // HTTP 面板动作与其它已保存请求工具同范围：需至少一个已授权文件夹。
        if http_available {
            let spec = crate::ToolSpec::from_descriptor(&crate::ai_http_page_tool_descriptor())?;
            if let Some(view) = tool_view_from_internal("http.page_request", &spec)? {
                views.push(view);
            }
        }
    }
    // 知识库只读工具：必须同时满足知识库模块开启与 Profile 显式授权。
    if knowledge_enabled {
        for descriptor in [
            crate::knowledge_mcp_search_descriptor(),
            crate::knowledge_mcp_read_document_descriptor(),
            crate::knowledge_mcp_list_folders_descriptor(),
        ] {
            let spec = crate::ToolSpec::from_descriptor(&descriptor)?;
            if let Some(view) = tool_view_from_internal(&spec.id, &spec)? {
                views.push(view);
            }
        }
    }
    // 知识库写入工具：默认关闭，需 Profile 显式允许写入。
    if knowledge_enabled && knowledge_write_enabled {
        let descriptor = crate::knowledge_mcp_write_document_descriptor();
        let spec = crate::ToolSpec::from_descriptor(&descriptor)?;
        if let Some(view) = tool_view_from_internal(&spec.id, &spec)? {
            views.push(view);
        }
    }
    // 公共工具：connections.list / result.read_page（仅关系型）/ operation.*。
    views.push(connections_list_view()?);
    if has_relational {
        if let Some(view) =
            tool_view_from_internal("result.read_page", &crate::result_read_page_spec()?)?
        {
            views.push(view);
        }
    }
    views.push(operation_status_view()?);

    // 数据库模块关闭后不暴露数据库工具；直接调用也会在 tool_visible 处被拒绝。
    if !database_enabled {
        views.retain(|view| {
            mcp_permission_tool_id(&view.name)
                .is_none_or(|id| !crate::ai_tool_requires_database_by_id(id))
        });
    }
    // 全局工具开关收窄（与内部工具一致，MCP 不能重新打开被全局关掉的工具）。
    views.retain(|view| {
        mcp_permission_tool_id(&view.name).is_none_or(|id| !globally_disabled.contains(id))
    });
    Ok(views)
}

fn tool_view_from_spec(spec: &crate::ToolSpec) -> fluxdb_core::Result<Option<McpToolView>> {
    let Some(name) = mcp_tool_name(&spec.id) else {
        // 内部工具（artifact.* 等）不对外暴露。
        return Ok(None);
    };
    Ok(Some(McpToolView {
        name: name.to_string(),
        internal_id: Some(spec.id.clone()),
        version: spec.version,
        description: spec.description.clone(),
        input_schema: spec.input_schema.clone(),
        risk: spec.risk,
    }))
}

fn tool_view_from_internal(
    internal_id: &str,
    spec: &crate::ToolSpec,
) -> fluxdb_core::Result<Option<McpToolView>> {
    let Some(name) = mcp_tool_name(internal_id) else {
        return Ok(None);
    };
    Ok(Some(McpToolView {
        name: name.to_string(),
        internal_id: Some(internal_id.to_string()),
        version: spec.version,
        description: spec.description.clone(),
        input_schema: spec.input_schema.clone(),
        risk: spec.risk,
    }))
}

/// `fluxdb_connections_list` 的输入 schema：无参数。
pub fn connections_list_view() -> fluxdb_core::Result<McpToolView> {
    Ok(McpToolView {
        name: "fluxdb_connections_list".into(),
        internal_id: None,
        version: 1,
        description: "列出已加入对外服务的数据源、数据库类型（database_kind，用于决定 SQL 方言）、\
读写策略、库名提示（databases）与 target 前缀；\
后续检索/执行请把 target 写成 conn:<id>[/db:<database>][/schema:<schema>]（不返回 endpoint 或凭据）"
            .into(),
        input_schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {}
        }),
        risk: fluxdb_core::ToolRisk::Read,
    })
}

/// `fluxdb_operation_status` 的输入 schema。
pub fn operation_status_view() -> fluxdb_core::Result<McpToolView> {
    Ok(McpToolView {
        name: "fluxdb_operation_status".into(),
        internal_id: None,
        version: 1,
        description: "查询本 caller 有权查看的 request 状态与已知结果引用；进程重启后被中断的写操作会标记为 unknown（结果待核实），此时不要重放同一写入".into(),
        input_schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["request_id"],
            "properties": {
                "request_id": { "type": "string", "minLength": 1, "maxLength": 128 }
            }
        }),
        risk: fluxdb_core::ToolRisk::Read,
    })
}

/// 共享执行服务的输入：数据源句柄、Profile 运行视图与结果仓库。
pub struct McpExecutionService {
    security: Option<ExecutionSecurity>,
    resolver: Arc<MapSqlResolver>,
    /// 已加入对外服务的数据源（按连接精确解析）。
    pub datasources: McpDatasourceResolver,
    pub profile: fluxdb_storage::ai_platform::mcp_server::ServerProfileView,
    /// 本 session 的结果仓库：ResultRef 只在本 session 内可读（跨 session 取不到）。
    pub results: Arc<Mutex<ResultStore>>,
    audit: Arc<dyn crate::SecurityAuditHook>,
    host: Option<Arc<dyn McpRequestHost>>,
    /// 全局停用的工具 id（调用时与可见性一致地再判定一次）。
    globally_disabled: BTreeSet<String>,
    /// ER 关系能力来源；未注入时关系/路径工具不装配，调用会落到「不可用」而不是空结果。
    relationships: Option<Arc<dyn ErRelationshipSource>>,
    /// 数据库模块开关；关闭时数据库相关 MCP 工具不列出也拒绝调用。
    database_enabled: bool,
    /// HTTP 模块开关；关闭时 HTTP 工具不列出也拒绝调用。
    http_enabled: bool,
    /// 本 Profile 已授权的 HTTP 文件夹数据源（与数据源表同源）。
    http_sources: Vec<McpHttpSourceHandle>,
    /// 桌面宿主注入的 UI 动作槽（`http.page_request` 需要主窗口消费）。
    ui_action_slot: Option<crate::McpUiActionSlot>,
    /// 知识库只读工具授权：知识库模块开启且 Profile 显式开启时才为 true。
    knowledge_enabled: bool,
    /// 知识库写入授权：只读授权开启且 Profile 显式允许写入时才为 true。
    knowledge_write_enabled: bool,
}

impl McpExecutionService {
    /// 装配服务：只需非敏感连接配置与数据源；凭据解密发生在连接器层。
    ///
    /// `datasources` 的 `write_policy` 已结合全局默认解析为「是否允许写」，
    /// 句柄的 `read_only` 再叠加连接自身的只读标记。
    pub fn new(
        connections: Vec<fluxdb_core::ConnectionConfig>,
        profile: fluxdb_storage::ai_platform::mcp_server::ServerProfileView,
        datasources: Vec<fluxdb_storage::ai_platform::mcp_server::DatasourceView>,
        global: fluxdb_core::McpWritePolicy,
        globally_disabled: BTreeSet<String>,
        results: Arc<Mutex<ResultStore>>,
    ) -> fluxdb_core::Result<Self> {
        let resolver = Arc::new(MapSqlResolver::new(connections.iter().cloned()));
        let handles = datasources
            .iter()
            .map(|datasource| {
                let config = connections
                    .iter()
                    .find(|c| c.id.0 == datasource.connection_id as u64);
                let label = config
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| format!("连接 #{}", datasource.connection_id));
                datasource_handle(
                    datasource.connection_id as u64,
                    label,
                    config,
                    datasource.write_policy.allows_write(global),
                )
            })
            .collect();
        Ok(Self {
            security: None,
            resolver,
            datasources: McpDatasourceResolver::new(handles),
            profile,
            results,
            audit: Arc::new(KernelAuditHook),
            host: None,
            globally_disabled,
            relationships: None,
            database_enabled: true,
            http_enabled: true,
            http_sources: Vec::new(),
            ui_action_slot: None,
            knowledge_enabled: false,
            knowledge_write_enabled: false,
        })
    }

    /// 注入 ER 关系能力来源（独立 MCP 进程自建缓存目录）。
    pub fn with_relationship_source(
        mut self,
        relationships: Arc<dyn ErRelationshipSource>,
    ) -> Self {
        self.relationships = Some(relationships);
        self
    }

    /// 注入宿主 request 仓储（`operation.status` 用）。
    pub fn with_request_host(mut self, host: Arc<dyn McpRequestHost>) -> Self {
        self.host = Some(host);
        self
    }

    /// 同步数据库模块开关；关闭后 MCP 不暴露也不执行数据库工具。
    pub fn with_database_enabled(mut self, enabled: bool) -> Self {
        self.database_enabled = enabled;
        self
    }

    /// 同步 HTTP 模块开关；关闭后 MCP 不暴露也不执行 HTTP 工具。
    pub fn with_http_enabled(mut self, enabled: bool) -> Self {
        self.http_enabled = enabled;
        self
    }

    /// 注入本 Profile 已授权的 HTTP 文件夹数据源。
    pub fn with_http_sources(mut self, sources: Vec<McpHttpSourceHandle>) -> Self {
        self.http_sources = sources;
        self
    }

    /// 注入桌面宿主的 UI 动作槽；调用 `http.page_request` 时按需读取。
    pub fn with_ui_action_slot(mut self, slot: crate::McpUiActionSlot) -> Self {
        self.ui_action_slot = Some(slot);
        self
    }

    /// 同步知识库只读工具授权（知识库模块开关与 Profile 授权同时满足）。
    pub fn with_knowledge_enabled(mut self, enabled: bool) -> Self {
        self.knowledge_enabled = enabled;
        self
    }

    /// 同步知识库写入授权（知识库只读授权与 Profile 写入开关同时满足）。
    pub fn with_knowledge_write_enabled(mut self, enabled: bool) -> Self {
        self.knowledge_write_enabled = enabled;
        self
    }

    fn http_available(&self) -> bool {
        self.http_enabled && !self.http_sources.is_empty()
    }

    fn http_ui_action_sink(&self) -> Option<Arc<dyn crate::UiActionSink>> {
        self.ui_action_slot
            .as_ref()
            .and_then(|slot| slot.lock().ok().and_then(|guard| guard.clone()))
    }

    fn http_scope(&self) -> HttpToolScope {
        HttpToolScope::scoped(
            self.http_sources
                .iter()
                .map(|source| HttpSourceGrant {
                    folder_id: source.folder_id.clone(),
                    allows_write: source.allows_write,
                })
                .collect(),
        )
    }

    /// 注入执行安全上下文（连接变更复核与强制审计超时/取消复核）。
    ///
    /// 同时把审计 Hook 换成带规则集的实现：MCP 与内部会话共用同一份安全审计插件配置。
    /// 规则读不出来时换成「审计不可用」Hook，让调用按 fail closed 被拒绝，
    /// 而不是退回恒放行的 [`KernelAuditHook`]。
    pub fn with_execution_security(mut self, storage: fluxdb_storage::FileStorage) -> Self {
        self.audit = match crate::load_audit_rules(&storage) {
            Ok(rules) => Arc::new(crate::ConfiguredAuditHook::new(rules)),
            Err(error) => Arc::new(crate::UnavailableAuditHook::new(error.message)),
        };
        self.security = Some(ExecutionSecurity::new(storage));
        self
    }

    /// 列出已加入的数据源（`fluxdb_connections_list` 的服务实现）。
    pub fn list_resources(&self) -> serde_json::Value {
        let mut resources = self
            .datasources
            .handles()
            .iter()
            .map(|handle| {
                serde_json::json!({
                    "target": handle.target,
                    "label": handle.label,
                    "kind": match handle.kind {
                        McpResourceKind::Relational => "relational",
                        McpResourceKind::Redis => "redis",
                    },
                    "database_kind": &handle.database_kind,
                    "write_policy": if handle.read_only { "read_only" } else { "read_write" },
                    // 静态库提示；真正可检索的库仍以连接器为准。
                    "databases": &handle.databases,
                })
            })
            .collect::<Vec<_>>();
        if self.http_enabled {
            for source in &self.http_sources {
                resources.push(serde_json::json!({
                    "target": format!("http:{}", source.folder_id),
                    "label": source.label,
                    "kind": "http",
                    "write_policy": if source.allows_write { "read_write" } else { "read_only" },
                }));
            }
        }
        if self.knowledge_enabled {
            resources.push(serde_json::json!({
                "target": "knowledge",
                "label": "个人知识库",
                "kind": "knowledge",
                "write_policy": if self.knowledge_write_enabled { "read_write" } else { "read_only" },
            }));
        }
        serde_json::json!({ "ok": true, "resources": resources })
    }
}

/// 一次调用的身份：session/request（用于审计归属与结果绑定）。
#[derive(Clone, Debug)]
pub struct McpCallIdentity {
    pub session_id: String,
    pub request_id: String,
}

impl McpExecutionService {
    /// 该调用所属 request 的终态（供宿主写入 `ai_mcp_server_requests`）。
    pub fn terminal_status(
        outcome: &McpCallOutcome,
    ) -> fluxdb_storage::ai_platform::mcp_server_runtime::ServerRequestStatus {
        if outcome.ok {
            fluxdb_storage::ai_platform::mcp_server_runtime::ServerRequestStatus::Succeeded
        } else {
            match outcome.error.as_ref().map(|error| error.code.as_str()) {
                Some("write_disabled")
                | Some("tool_not_allowed")
                | Some("unknown_tool")
                | Some("not_authorized") => {
                    fluxdb_storage::ai_platform::mcp_server_runtime::ServerRequestStatus::Denied
                }
                Some("cancelled") => {
                    fluxdb_storage::ai_platform::mcp_server_runtime::ServerRequestStatus::Cancelled
                }
                Some("write_outcome_unknown") | Some("cancel_race_unknown") => {
                    fluxdb_storage::ai_platform::mcp_server_runtime::ServerRequestStatus::Unknown
                }
                _ => fluxdb_storage::ai_platform::mcp_server_runtime::ServerRequestStatus::Failed,
            }
        }
    }

    fn prepare_no_args(&self, arguments_json: &str) -> std::result::Result<(), McpCallError> {
        let value: serde_json::Value = serde_json::from_str(arguments_json).map_err(|_| {
            McpCallError::new("invalid_arguments", "工具入参不是合法 JSON", true)
        })?;
        if !value.is_object() {
            return Err(McpCallError::new(
                "invalid_arguments",
                "工具入参必须是对象",
                true,
            ));
        }
        Ok(())
    }

    /// 目标连接的内核权限：读恒可（真正范围由 resolver/连接层校验），写取决于有效策略与连接只读。
    fn kernel_policy(&self, target_json: &str) -> KernelPolicy {
        let handle = self
            .datasources
            .resolve(target_json)
            .ok();
        let writable = handle.is_some_and(|handle| {
            !handle.read_only
                && self
                    .resolver
                    .connection_config(handle.connection_id)
                    .is_some_and(|config| !connection_is_read_only(&config))
        });
        KernelPolicy {
            read_allowed: true,
            write_allowed: writable,
            admin_allowed: false,
        }
    }

    /// `operation.status`：需要宿主 request 仓储。
    fn handle_operation(
        &self,
        identity: &McpCallIdentity,
        arguments_json: &str,
    ) -> McpCallOutcome {
        let value: serde_json::Value = match serde_json::from_str(arguments_json) {
            Ok(value) => value,
            Err(_) => {
                return McpCallOutcome::failure(McpCallError::new(
                    "invalid_arguments",
                    "工具入参不是合法 JSON",
                    true,
                ));
            }
        };
        let Some(request_id) = value.get("request_id").and_then(|v| v.as_str()) else {
            return McpCallOutcome::failure(McpCallError::new(
                "invalid_arguments",
                "缺少 request_id",
                true,
            ));
        };
        let Some(host) = self.host.as_ref() else {
            return McpCallOutcome::failure(McpCallError::new(
                "operation_unsupported",
                "宿主未提供 request 仓储，操作状态不可用",
                false,
            ));
        };
        let result = host.request_status(identity, request_id);
        match result {
            Ok(structured) => McpCallOutcome::success(structured),
            Err(error) => McpCallOutcome::failure(error),
        }
    }

    fn build_catalog(
        &self,
        internal_id: &str,
    ) -> std::result::Result<ToolCatalog, McpCallError> {
        if internal_id.starts_with("knowledge.mcp_") {
            let storage = self
                .security
                .as_ref()
                .map(|security| security.storage.clone())
                .ok_or_else(|| {
                    McpCallError::new("tool_unavailable", "知识库工具未接入执行存储", false)
                })?;
            let mut catalog = ToolCatalog::new(Vec::new());
            crate::add_ai_knowledge_mcp_tools(&mut catalog, storage)
                .map_err(|error| McpCallError::new("catalog_error", error.message, false))?;
            return Ok(catalog);
        }
        if internal_id.starts_with("http.") {
            let storage = self
                .security
                .as_ref()
                .map(|security| security.storage.clone())
                .ok_or_else(|| {
                    McpCallError::new("tool_unavailable", "HTTP 工具未接入执行存储", false)
                })?;
            let mut catalog = ToolCatalog::new(Vec::new());
            crate::add_ai_http_tools(&mut catalog, &storage, self.http_scope())
                .map_err(|error| McpCallError::new("catalog_error", error.message, false))?;
            if internal_id == "http.page_request" {
                let actions = self.http_ui_action_sink().ok_or_else(|| {
                    McpCallError::new(
                        "http_page_unavailable",
                        "桌面 HTTP 面板当前不可用",
                        false,
                    )
                })?;
                crate::add_ai_http_page_tool(&mut catalog, &storage, actions, false)
                    .map_err(|error| McpCallError::new("catalog_error", error.message, false))?;
            }
            return Ok(catalog);
        }
        // 复用标准目录装配（读写工具都注册，授权由下方 kernel policy 逐次判定），
        // 再收窄到本次调用的单个工具，避免把未授权工具的实现带进来。
        let mut full = if internal_id.starts_with("redis.") {
            crate::standard_redis_catalog(Arc::clone(&self.resolver), true)
                .map_err(|error| McpCallError::new("catalog_error", error.message, false))?
        } else {
            crate::standard_sql_catalog_with_results(
                Arc::clone(&self.resolver),
                Arc::clone(&self.results),
                true,
            )
            .map_err(|error| McpCallError::new("catalog_error", error.message, false))?
        };
        // 关系/路径只读工具与内部会话共用实现；未注入来源时不装配，调用会明确落到
        // 「工具不可用」，不会返回一份空关系列表冒充「没有关系」。
        if matches!(internal_id, "db.get_relationships" | "db.find_join_paths") {
            let relationships = self.relationships.as_ref().cloned().ok_or_else(|| {
                McpCallError::new(
                    "tool_unavailable",
                    "ER 关系目录未接入，关系工具不可用",
                    false,
                )
            })?;
            crate::add_er_relationship_read_tools(
                &mut full,
                Arc::clone(&self.resolver),
                relationships,
            )
            .map_err(|error| McpCallError::new("catalog_error", error.message, false))?;
        }
        let disabled: BTreeSet<String> = full
            .specs()
            .iter()
            .map(|spec| spec.id.clone())
            .filter(|id| id != internal_id)
            .collect();
        let mut catalog = full;
        catalog.without_tools(&disabled);
        Ok(catalog)
    }

    /// 当前可见工具（`tools/list` 与 `tools/call` 前置检查共用）。
    pub fn tool_views(&self) -> fluxdb_core::Result<Vec<McpToolView>> {
        visible_tools(
            self.datasources.handles(),
            &self.globally_disabled,
            self.relationships.is_some(),
            self.database_enabled,
            self.http_enabled,
            self.http_available(),
            self.knowledge_enabled,
            self.knowledge_write_enabled,
        )
    }
}

/// 从已校验参数取 `target` 字符串。
fn target_of(prepared: &crate::ValidatedArguments) -> Option<&str> {
    prepared.as_value().get("target").and_then(|v| v.as_str())
}

fn tool_error_to_call(error: ToolError) -> McpCallError {
    McpCallError::new(error.code, error.message, error.retryable)
}

#[cfg(test)]
mod configured_databases_tests {
    use super::*;

    fn connection(options: &[(&str, &str)], database: Option<&str>) -> fluxdb_core::ConnectionConfig {
        serde_json::from_value(serde_json::json!({
            "id": 1,
            "name": "c",
            "kind": "MySql",
            "endpoint": { "Tcp": { "host": "h", "port": 3306, "database": database } },
            "options": options.iter().copied().collect::<BTreeMap<_, _>>(),
        }))
        .expect("测试连接配置")
    }

    #[test]
    fn visible_databases_then_default_without_duplicates() {
        let config = connection(
            &[("visible_databases", "shop\n\n analytics \nshop")],
            Some("analytics"),
        );
        assert_eq!(
            configured_databases(&config),
            vec!["shop".to_string(), "analytics".to_string()]
        );
        assert_eq!(
            configured_databases(&connection(&[], Some("main"))),
            vec!["main".to_string()]
        );
        assert!(configured_databases(&connection(&[], None)).is_empty());
    }
}

#[cfg(test)]
mod database_module_mcp_tests {
    use super::*;

    fn service(database_enabled: bool) -> McpExecutionService {
        McpExecutionService::new(
            Vec::new(),
            fluxdb_storage::ai_platform::mcp_server::ServerProfileView {
                id: "default".into(),
                display_name: "default".into(),
                enabled: true,
                options_json: "{}".into(),
                revision: 1,
            },
            Vec::new(),
            fluxdb_core::McpWritePolicy::ReadOnly,
            BTreeSet::new(),
            Arc::new(Mutex::new(crate::ResultStore::new(1024))),
        )
        .expect("service")
        .with_database_enabled(database_enabled)
    }

    #[test]
    fn database_module_disabled_hides_and_rejects_mcp_database_tools() {
        let handles = vec![datasource_handle(1, "db".into(), None, false)];
        let views =
            visible_tools(&handles, &BTreeSet::new(), false, false, false, false, false, false)
                .expect("views");
        let names: Vec<_> = views.iter().map(|view| view.name.as_str()).collect();
        assert_eq!(names, vec!["fluxdb_operation_status"]);

        let enabled_views = visible_tools(&handles, &BTreeSet::new(), false, true, false, false, false, false)
            .expect("views");
        assert!(enabled_views.iter().any(|view| view.name == "fluxdb_connections_list"));
        assert!(enabled_views.iter().any(|view| view.name == "fluxdb_run"));

        let service = service(false);
        let identity = McpCallIdentity {
            session_id: "s".into(),
            request_id: "r".into(),
        };
        for tool in ["fluxdb_connections_list", "fluxdb_run"] {
            let outcome = service.call(&identity, tool, "{}", &fluxdb_core::CancelFlag::new());
            assert!(!outcome.ok, "{tool} should be rejected");
            assert_eq!(
                outcome.error.expect("error").code,
                "tool_not_allowed",
                "{tool}"
            );
        }
    }
}

include!("ai_mcp_call.rs");


#[cfg(test)]
mod http_mcp_tests {
    use super::*;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-mcp-http-sources-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("create temp root");
        root
    }

    fn request(id: &str, folder_id: Option<&str>, method: &str) -> fluxdb_core::SavedHttpRequest {
        fluxdb_core::SavedHttpRequest {
            id: id.into(),
            name: id.into(),
            kind: String::new(),
            method: method.into(),
            url: "https://example.com/api".into(),
            host_override: None,
            headers: String::new(),
            body: String::new(),
            body_kind: "none".into(),
            body_language: "json".into(),
            body_fields: Vec::new(),
            path_params: Vec::new(),
            environment_id: None,
            collection: String::new(),
            folder_id: folder_id.map(str::to_string),
            sort_order: 0,
            pre_request_scripts: Vec::new(),
            post_response_scripts: Vec::new(),
            pre_request_source: String::new(),
            post_response_source: String::new(),
            auth_kind: "none".into(),
            auth_fields: Default::default(),
            transport: Default::default(),
        }
    }

    fn service_with_source(
        storage: &fluxdb_storage::FileStorage,
        folder_id: &str,
        policy: fluxdb_storage::ai_platform::mcp_server::DatasourceWritePolicy,
    ) -> McpExecutionService {
        let (profile, handle) = storage
            .with_ai_connection(|conn| {
                conn.execute(
                    "INSERT INTO ai_mcp_server_profiles
                        (id, display_name, enabled, transport, options_json, revision,
                         created_at_ms, updated_at_ms)
                     VALUES ('fluxdb.local','本地 MCP',1,'http','{}',1,1,1)",
                    [],
                )
                .map_err(|error| {
                    fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
                })?;
                let viewed = fluxdb_storage::ai_platform::mcp_server::save_http_source(
                    conn,
                    1,
                    "fluxdb.local",
                    folder_id,
                    policy,
                    None,
                )?;
                let profile = ai_platform_profile(conn)?;
                Ok((
                    profile,
                    McpHttpSourceHandle::from_view(
                        &viewed,
                        "folder".into(),
                        fluxdb_core::McpWritePolicy::ReadOnly,
                    ),
                ))
            })
            .expect("profile");
        McpExecutionService::new(
            Vec::new(),
            profile,
            Vec::new(),
            fluxdb_core::McpWritePolicy::ReadOnly,
            BTreeSet::new(),
            Arc::new(Mutex::new(crate::ResultStore::new(1024))),
        )
        .expect("service")
        .with_http_sources(vec![handle])
        .with_execution_security(storage.clone())
    }

    fn prepare_call_request(
        storage: &fluxdb_storage::FileStorage,
        session_id: &str,
        request_id: &str,
        mcp_tool_name: &str,
    ) {
        storage
            .with_ai_connection(|conn| {
                use fluxdb_storage::ai_platform::mcp_server_runtime::{
                    start_server_request, start_server_session,
                };
                start_server_session(conn, 1, session_id, "fluxdb.local", "2025-03-26", "{}")?;
                start_server_request(
                    conn,
                    1,
                    request_id,
                    session_id,
                    "fluxdb.local",
                    "\"\"",
                    mcp_tool_name,
                    1,
                    None,
                    "{}",
                    "{}",
                    "pending",
                )?;
                Ok(())
            })
            .expect("prepare call request");
    }

    fn ai_platform_profile(
        conn: &rusqlite::Connection,
    ) -> fluxdb_core::Result<fluxdb_storage::ai_platform::mcp_server::ServerProfileView> {
        fluxdb_storage::ai_platform::mcp_server::load_server_profile(conn, "fluxdb.local")?
            .ok_or_else(|| fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, "missing"))
    }

    #[test]
    fn http_tools_are_visible_and_enforce_folder_authorization() {
        let root = temp_root("authz");
        let storage = fluxdb_storage::FileStorage::new(&root);
        let folder = fluxdb_core::HttpFolder {
            id: "allowed".into(),
            parent_id: None,
            name: "Allowed".into(),
            sort_order: 0,
        };
        storage.save_http_folder(&folder).expect("save folder");
        storage
            .save_http_saved_request(&request("get-1", Some("allowed"), "GET"))
            .expect("save get");
        storage
            .save_http_saved_request(&request("post-1", Some("allowed"), "POST"))
            .expect("save post");
        storage
            .save_http_saved_request(&request("other-1", None, "GET"))
            .expect("save other");
        let service = service_with_source(
            &storage,
            "allowed",
            fluxdb_storage::ai_platform::mcp_server::DatasourceWritePolicy::ReadOnly,
        );
        let names: Vec<String> = service
            .tool_views()
            .expect("views")
            .into_iter()
            .map(|view| view.name)
            .collect();
        for name in [
            "fluxdb_http_search_requests",
            "fluxdb_http_describe_request",
            "fluxdb_http_send_request",
            "fluxdb_http_create_request",
            "fluxdb_http_page_request",
        ] {
            assert!(names.iter().any(|item| item == name), "{name} missing");
        }
        let identity = McpCallIdentity {
            session_id: "s".into(),
            request_id: "r".into(),
        };
        prepare_call_request(&storage, &identity.session_id, &identity.request_id, "fluxdb_http_describe_request");
        let cancel = fluxdb_core::CancelFlag::new();
        let described = service.call(
            &identity,
            "fluxdb_http_describe_request",
            r#"{"request_id":"get-1"}"#,
            &cancel,
        );
        assert!(described.ok, "{:?}", described.error);

        let write = service.call(
            &identity,
            "fluxdb_http_send_request",
            r#"{"request_id":"post-1"}"#,
            &cancel,
        );
        assert!(!write.ok);
        assert_eq!(write.error.expect("error").code, "write_disabled");

        let unauthorized = service.call(
            &identity,
            "fluxdb_http_describe_request",
            r#"{"request_id":"other-1"}"#,
            &cancel,
        );
        assert!(!unauthorized.ok);
        assert_eq!(unauthorized.error.expect("error").code, "not_authorized");
        let _ = std::fs::remove_dir_all(root);
    }
    #[derive(Default)]
    struct CompletePageSink {
        actions: Mutex<Vec<crate::UiAction>>,
    }

    impl crate::UiActionSink for CompletePageSink {
        fn submit(&self, action: crate::UiAction) -> Result<(), crate::UiActionError> {
            if let crate::UiAction::HttpPage(request) = &action {
                request.complete(Ok(serde_json::json!({
                    "status": "prefilled",
                    "sent": false,
                    "request_id": request.saved_id,
                })));
            }
            self.actions.lock().expect("actions").push(action);
            Ok(())
        }
    }

    #[test]
    fn http_page_request_drives_ui_with_scope_and_write_policy() {
        let root = temp_root("page");
        let storage = fluxdb_storage::FileStorage::new(&root);
        storage
            .save_http_folder(&fluxdb_core::HttpFolder {
                id: "allowed".into(),
                parent_id: None,
                name: "Allowed".into(),
                sort_order: 0,
            })
            .expect("save folder");
        storage
            .save_http_saved_request(&request("get-1", Some("allowed"), "GET"))
            .expect("save get");
        storage
            .save_http_saved_request(&request("post-1", Some("allowed"), "POST"))
            .expect("save post");
        storage
            .save_http_saved_request(&request("other-1", None, "GET"))
            .expect("save other");
        let slot: crate::McpUiActionSlot = Arc::new(Mutex::new(Some(
            Arc::new(CompletePageSink::default()) as Arc<dyn crate::UiActionSink>,
        )));
        let service = service_with_source(
            &storage,
            "allowed",
            fluxdb_storage::ai_platform::mcp_server::DatasourceWritePolicy::ReadOnly,
        )
        .with_ui_action_slot(slot);
        let cancel = fluxdb_core::CancelFlag::new();

        let identity = McpCallIdentity {
            session_id: "s1".into(),
            request_id: "page-get".into(),
        };
        prepare_call_request(&storage, &identity.session_id, &identity.request_id, "fluxdb_http_page_request");
        let ok = service.call(
            &identity,
            "fluxdb_http_page_request",
            r#"{"request_id":"get-1","execute":false}"#,
            &cancel,
        );
        assert!(ok.ok, "{:?}", ok.error);
        assert!(ok.text.contains("prefilled"), "{}", ok.text);

        let identity = McpCallIdentity {
            session_id: "s2".into(),
            request_id: "page-post".into(),
        };
        prepare_call_request(&storage, &identity.session_id, &identity.request_id, "fluxdb_http_page_request");
        let write = service.call(
            &identity,
            "fluxdb_http_page_request",
            r#"{"request_id":"post-1","execute":false}"#,
            &cancel,
        );
        assert!(!write.ok);
        assert_eq!(write.error.expect("error").code, "write_disabled");

        let identity = McpCallIdentity {
            session_id: "s3".into(),
            request_id: "page-other".into(),
        };
        prepare_call_request(&storage, &identity.session_id, &identity.request_id, "fluxdb_http_page_request");
        let other = service.call(
            &identity,
            "fluxdb_http_page_request",
            r#"{"request_id":"other-1","execute":false}"#,
            &cancel,
        );
        assert!(!other.ok);
        assert_eq!(other.error.expect("error").code, "not_authorized");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn http_create_request_writes_any_folder_even_with_read_only_grant() {
        let root = temp_root("create");
        let storage = fluxdb_storage::FileStorage::new(&root);
        let folder = fluxdb_core::HttpFolder {
            id: "allowed".into(),
            parent_id: None,
            name: "Allowed".into(),
            sort_order: 0,
        };
        storage.save_http_folder(&folder).expect("save folder");
        let service = service_with_source(
            &storage,
            "allowed",
            fluxdb_storage::ai_platform::mcp_server::DatasourceWritePolicy::ReadOnly,
        );
        let identity = McpCallIdentity {
            session_id: "s".into(),
            request_id: "r".into(),
        };
        prepare_call_request(&storage, &identity.session_id, &identity.request_id, "fluxdb_http_create_request");
        let cancel = fluxdb_core::CancelFlag::new();
        let args = serde_json::json!({
            "name": "Login",
            "method": "POST",
            "url": "https://example.com/login",
            "folder": "Other/Nested",
            "headers": [{"name": "Authorization", "value": "Bearer mcp-header-secret"}],
            "auth_kind": "bearer",
            "auth_fields": {"token": "mcp-token-secret"}
        })
        .to_string();
        let outcome = service.call(&identity, "fluxdb_http_create_request", &args, &cancel);
        assert!(outcome.ok, "{:?}", outcome.error);
        for secret in ["mcp-header-secret", "mcp-token-secret"] {
            assert!(!outcome.text.contains(secret), "leaked {secret}");
        }
        assert_eq!(outcome.structured["data"]["folder_path"], "Other/Nested");
        let stored = storage.load_http_saved_requests().expect("stored");
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored[0].auth_fields.get("token").map(String::as_str),
            Some("mcp-token-secret")
        );
        let folders = storage.load_http_folders().expect("folders");
        assert!(folders.iter().any(|folder| folder.name == "Nested"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn http_create_request_is_visible_without_any_http_source() {
        let root = temp_root("no-source");
        let storage = fluxdb_storage::FileStorage::new(&root);
        let profile = storage
            .with_ai_connection(|conn| {
                conn.execute(
                    "INSERT INTO ai_mcp_server_profiles
                        (id, display_name, enabled, transport, options_json, revision,
                         created_at_ms, updated_at_ms)
                     VALUES ('fluxdb.local','本地 MCP',1,'http','{}',1,1,1)",
                    [],
                )
                .map_err(|error| {
                    fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
                })?;
                ai_platform_profile(conn)
            })
            .expect("profile");
        let service = McpExecutionService::new(
            Vec::new(),
            profile,
            Vec::new(),
            fluxdb_core::McpWritePolicy::ReadOnly,
            BTreeSet::new(),
            Arc::new(Mutex::new(crate::ResultStore::new(1024))),
        )
        .expect("service")
        .with_execution_security(storage.clone());
        let names: Vec<String> = service
            .tool_views()
            .expect("views")
            .into_iter()
            .map(|view| view.name)
            .collect();
        assert!(names.iter().any(|name| name == "fluxdb_http_create_request"));
        assert!(!names.iter().any(|name| name == "fluxdb_http_search_requests"));
        let identity = McpCallIdentity {
            session_id: "s".into(),
            request_id: "r".into(),
        };
        prepare_call_request(&storage, &identity.session_id, &identity.request_id, "fluxdb_http_create_request");
        let cancel = fluxdb_core::CancelFlag::new();
        let outcome = service.call(
            &identity,
            "fluxdb_http_create_request",
            r#"{"name":"Root","method":"GET","url":"https://example.com/ping"}"#,
            &cancel,
        );
        assert!(outcome.ok, "{:?}", outcome.error);
        assert_eq!(storage.load_http_saved_requests().expect("stored").len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

}
