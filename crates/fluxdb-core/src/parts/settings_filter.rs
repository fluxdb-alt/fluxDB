#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Pagination {
    /// 从起始端计算的偏移；`from_end` 为真时改从末尾端计算。
    pub offset: u64,
    pub limit: u64,
    /// 是否从末尾倒推分页（末页/末页往前翻）。
    ///
    /// 只影响表浏览：执行时把排序方向整体翻转并追加主键 DESC，取回的行再翻回
    /// 展示顺序。这样无需先 `COUNT(*)` 就能定位末页，且各连接器复用现有
    /// `load_data`。旧持久化数据没有该字段，按从起始端分页处理。
    #[serde(default)]
    pub from_end: bool,
}

impl Pagination {
    pub const DEFAULT_LIMIT: u64 = 100;
    /// 单页最大行数上限。Redis Key 列表的 Folder / Scan more 需要允许累计超过单批 10000，
    /// 所以这里把上限放宽到一个更大的值，避免分页在中途被硬截断。
    pub const MAX_LIMIT: u64 = 100_000;

    pub fn new(offset: u64, limit: u64) -> Self {
        Self {
            offset,
            limit: limit.clamp(1, Self::MAX_LIMIT),
            from_end: false,
        }
    }

    pub fn from_end(offset: u64, limit: u64) -> Self {
        Self {
            offset,
            limit: limit.clamp(1, Self::MAX_LIMIT),
            from_end: true,
        }
    }
}

impl Default for Pagination {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: Self::DEFAULT_LIMIT,
            from_end: false,
        }
    }
}

/// 「默认分页行数」设置项的可选档位（升序）。数据表页大小只能取这些值。
pub const DATA_TABLE_PAGE_SIZE_CHOICES: [(&str, u64); 3] = [("100", 100), ("500", 500), ("1000", 1000)];

/// 数据表页大小 / 数据页 SQL 面板里 LIMIT 的封顶值 —— 取可选档位里最大的一档。
///
/// 刻意从档位表推导而不是另写一个数：这两处表达的是**同一个产品上限**。
/// 历史上它们各写各的（档位到 1000，面板封顶却是写死的 100），导致「默认分页行数」
/// 选了 500/1000 后，一按刷新（⌘R）就被面板的上限夹回 100。
pub fn data_table_page_size_max() -> u64 {
    DATA_TABLE_PAGE_SIZE_CHOICES
        .iter()
        .map(|(_, value)| *value)
        .max()
        .unwrap_or(Pagination::DEFAULT_LIMIT)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Theme {
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScrollbarMode {
    Scrolling,
    Hover,
    Always,
}

impl Default for ScrollbarMode {
    fn default() -> Self {
        Self::Scrolling
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiDensity {
    Compact,
    Standard,
    Comfortable,
}

/// 查询结果区的停靠位置。SQL 编辑器的查询结果面板与 Redis Workbench 的结果区
/// 共用同一个值，两处始终一致。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResultsPlacement {
    /// 结果区在编辑器下方（上下分栏）。
    Bottom = 0,
    /// 结果区在编辑器右侧（左右分栏）。
    Right = 1,
}

impl ResultsPlacement {
    /// 在两种布局之间翻转（工具栏切换按钮用）。
    pub fn toggled(self) -> Self {
        match self {
            Self::Bottom => Self::Right,
            Self::Right => Self::Bottom,
        }
    }

    /// 设置面板的选择控件只吃 `u64`，这里给出稳定下标（等于上面的判别值）。
    /// `const` 是为了让面板的 `&'static` 选项表能在编译期算出来。
    pub const fn to_index(self) -> u64 {
        self as u64
    }

    /// `to_index` 的逆运算；越界时回退到默认值，避免脏配置让面板无按钮高亮。
    pub fn from_index(index: u64) -> Self {
        match index {
            1 => Self::Right,
            _ => Self::Bottom,
        }
    }
}

impl Default for ResultsPlacement {
    fn default() -> Self {
        Self::Bottom
    }
}

impl Default for UiDensity {
    fn default() -> Self {
        Self::Standard
    }
}

impl Default for LogLevel {
    fn default() -> Self {
        Self::Info
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub theme: Theme,
    /// UI 语言代码；空字符串表示跟随系统。取值由运行时语言包发现结果校验，
    /// 不在核心层维护语言枚举，新增语言包无需修改设置模型。
    #[serde(default)]
    pub locale: String,
    #[serde(default)]
    pub log_level: LogLevel,
    #[serde(default)]
    pub log_path: String,
    #[serde(default = "default_button_radius")]
    pub button_radius: u8,
    #[serde(default = "default_large_radius")]
    pub large_radius: u8,
    #[serde(default = "default_true")]
    pub show_shadows: bool,
    #[serde(default = "default_true")]
    pub focus_ring: bool,
    #[serde(default)]
    pub scrollbar_mode: ScrollbarMode,
    #[serde(default)]
    pub ui_density: UiDensity,
    /// 界面字号（px，设计基准 16）。0 表示旧配置未写入，按 `ui_density` 回退。
    #[serde(default)]
    pub ui_font_size: u32,
    #[serde(default = "default_true")]
    pub show_status_bar: bool,
    #[serde(default)]
    pub reduce_motion: bool,
    /// 系统设置-性能诊断：是否显示 FPS / 帧耗时 / CPU / GPU / 内存 悬浮 HUD。
    #[serde(default)]
    pub performance_diagnostics: bool,
    /// 启动首帧后是否自动检查 GitHub Release 更新。
    #[serde(default)]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub global_font_family: String,
    /// Selected light/dark palette names from the application theme registry.
    #[serde(default = "default_light_theme")]
    pub light_theme: String,
    #[serde(default = "default_dark_theme")]
    pub dark_theme: String,
    /// SQL 查询结果的每页行数（0 表示不限制）。仅作用于查询编辑器执行结果，
    /// 数据表浏览的页大小见 `data_table_page_size`。
    pub page_size: u64,
    /// 新打开数据表时的默认每页加载行数。仅作用于数据表编辑器，与查询结果的
    /// `page_size` 相互独立；取值经 `Pagination::new` 收敛到合法区间。
    #[serde(default = "default_data_table_page_size")]
    pub data_table_page_size: u64,
    pub show_sidebar: bool,
    pub show_inspector: bool,
    #[serde(default = "default_editor_font_size")]
    pub editor_font_size: u32,
    #[serde(default = "default_editor_line_height")]
    pub editor_line_height: u32,
    /// 代码/编辑器字体族；空字符串表示跟随平台等宽字体。
    /// 当前作用于 SQL 查询编辑器与自研代码编辑器。
    #[serde(default)]
    pub editor_font_family: String,
    #[serde(default = "default_editor_tab_width")]
    pub editor_tab_width: u32,
    #[serde(default)]
    pub editor_word_wrap: bool,
    /// 代码编辑器（SQL / Redis / Mongo 工作台）是否绘制行号列。
    #[serde(default = "default_true")]
    pub editor_show_line_numbers: bool,
    /// 数据表格是否显示斑马纹（隔行底色）。
    #[serde(default)]
    pub data_table_striped: bool,
    /// 斑马纹与表格底色的差异程度：0 浅 / 1 中 / 2 深；仅在 `data_table_striped` 开启时可见。
    #[serde(default = "default_data_table_stripe_depth")]
    pub data_table_stripe_depth: u8,
    /// 数据页是否按内容自适应列宽；关闭后使用列默认宽度，用户拖动过的列仍保留拖动值。
    #[serde(default)]
    pub data_table_auto_fit_columns: bool,
    /// 关闭主窗口时是否最小化到系统托盘；false 表示直接退出（未保存内容仍会确认）。
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default = "default_dangerous_sql_confirmation")]
    pub confirm_dangerous_sql: bool,
    /// Redis Workbench 执行破坏性命令（FLUSHDB/FLUSHALL 等）前是否二次确认。
    #[serde(default = "default_dangerous_sql_confirmation")]
    pub confirm_dangerous_redis: bool,
    /// 危险 SQL 操作清单（"哪些语句算危险"）。集合项见 `DangerousSqlAction` 的 key，
    /// 空集合 = 不把任何 SQL 判为危险。仅影响 SQL 侧，Redis 清单不受影响。
    #[serde(default = "default_dangerous_sql_actions")]
    pub dangerous_sql_actions: BTreeSet<String>,
    #[serde(default = "default_completion_index_enabled")]
    pub enable_completion_index: bool,
    /// Redis Workbench 编辑器区（上方）相对分栏可用高度的占比（0-100），用于记住并恢复分栏大小。
    /// 用整数百分比而非 f32，保持 `Settings` 结构体可派生 `Eq`。
    #[serde(default = "default_redis_workbench_editor_ratio")]
    pub redis_workbench_editor_ratio: u8,
    /// MongoDB Workbench 编辑器区（上方）相对分栏可用高度的占比（0-100），
    /// 记住并恢复上下分栏的拖动结果。与 Redis 的分栏比例相互独立。
    #[serde(default = "default_mongo_workbench_editor_ratio")]
    pub mongo_workbench_editor_ratio: u8,
    /// 查询结果区的默认停靠位置（下方 / 右侧）。同时驱动 SQL 编辑器的查询结果面板
    /// 与 Redis Workbench 的结果区；工具栏上的切换按钮只改运行时值，不改这里。
    #[serde(default)]
    pub results_placement: ResultsPlacement,
    /// Redis Workbench 在「右侧」布局下编辑器区的宽度（像素）。
    /// 与 `redis_workbench_editor_ratio` 相互独立：两种布局各自记住自己的分栏大小，
    /// 切换布局不会把另一种布局的尺寸带偏。
    #[serde(default = "default_redis_workbench_editor_width")]
    pub redis_workbench_editor_width: u16,
    /// 用户自定义的应用级快捷键，键为稳定 action id，值为 GPUI keystroke 规范。
    #[serde(default)]
    pub custom_keybindings: BTreeMap<String, String>,
    /// 表级快捷组：一个快捷键绑定一组表，组内单表直接打开、多表弹出选择。
    /// 按键规范与 `custom_keybindings` 相同；组顺序即快捷键动作携带的槽位。
    #[serde(default)]
    pub table_shortcut_groups: Vec<TableShortcutGroup>,
    /// 数据库备份文件的默认保存目录，为空时回退到系统下载目录。
    #[serde(default)]
    pub backup_dir: String,
    /// 兼容旧配置的 mysqldump 单文件路径；非空时优先于统一 MySQL 客户端目录。
    #[serde(default)]
    pub mysqldump_path: String,
    /// MySQL 客户端安装根或 bin 目录；留空时自动发现，旧 mysqldump_path 优先。
    #[serde(default)]
    pub mysql_client_dir: String,
    /// Windows 官方 ZIP 下载源（支持 {version} / {platform}），留空使用内置源。
    #[serde(default)]
    pub mysql_client_download_source: String,
    /// 原生备份工具 sqlite3 的路径；为空时从系统 PATH 查找。
    #[serde(default)]
    pub sqlite3_path: String,
    /// 原生备份工具 pg_dump 的路径；为空时从系统 PATH 查找。
    #[serde(default)]
    pub pg_dump_path: String,
    /// PostgreSQL 客户端工具（pg_dump / pg_restore / psql）所在的 bin 目录。
    /// 为空时按「托管下载目录 → 系统标准安装路径 → PATH」顺序自动发现；
    /// 非空时既作为解析工具的首选目录，也作为下载安装的目标目录。
    #[serde(default)]
    pub pg_client_dir: String,
    /// PostgreSQL 客户端工具的下载源 URL 模板，为空时使用内置 EnterpriseDB 官方源。
    /// 支持占位符 `{version}`（如 `17.6-1`）与 `{platform}`（`windows-x64` / `osx`）。
    #[serde(default)]
    pub pg_client_download_source: String,
    /// 应用内 MCP HTTP 端点监听端口；默认 47821。修改后需重启端点生效（保存设置时自动重启）。
    #[serde(default = "default_mcp_http_port")]
    pub mcp_http_port: u16,
    /// 连接访问级别定义（名称、颜色与写权限）。
    #[serde(default = "default_access_levels")]
    pub access_levels: Vec<AccessLevel>,
    /// 在新建连接列表中隐藏的数据库类型；只影响选择入口，不限制已有连接。
    #[serde(default)]
    pub disabled_database_kinds: Vec<DatabaseKind>,
}

/// 表级快捷组。
///
/// `keys` 存 GPUI keystroke 规范（如 `cmd-shift-1`）。`targets` 保持用户可见顺序：
/// 选择器按 1–9 编号直选，顺序即渲染顺序。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TableShortcutGroup {
    /// 稳定 id，供 UI 与持久化区分同名组；新建组时生成。
    #[serde(default)]
    pub id: String,
    /// 可选组名；为空时界面回落到快捷键文本。
    #[serde(default)]
    pub name: String,
    pub keys: String,
    #[serde(default)]
    pub targets: Vec<TableShortcutTarget>,
}

/// 表级快捷组中的一张表。
///
/// `connection_id` 是稳定主键；`connection_name` 只是展示快照，连接被删后仍能提示
/// 用户该绑定原本指向哪里，不参与匹配。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TableShortcutTarget {
    pub connection_id: ConnectionId,
    #[serde(default)]
    pub connection_name: String,
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            locale: String::new(),
            log_level: LogLevel::default(),
            log_path: String::new(),
            button_radius: default_button_radius(),
            large_radius: default_large_radius(),
            show_shadows: true,
            focus_ring: true,
            scrollbar_mode: ScrollbarMode::default(),
            ui_density: UiDensity::default(),
            ui_font_size: default_ui_font_size(),
            show_status_bar: true,
            reduce_motion: false,
            performance_diagnostics: false,
            auto_check_updates: false,
            global_font_family: String::new(),
            light_theme: default_light_theme(),
            dark_theme: default_dark_theme(),
            page_size: Pagination::DEFAULT_LIMIT,
            data_table_page_size: default_data_table_page_size(),
            show_sidebar: true,
            show_inspector: true,
            editor_font_size: default_editor_font_size(),
            editor_line_height: default_editor_line_height(),
            editor_font_family: String::new(),
            editor_tab_width: default_editor_tab_width(),
            editor_word_wrap: false,
            editor_show_line_numbers: true,
            data_table_striped: false,
            data_table_stripe_depth: default_data_table_stripe_depth(),
            data_table_auto_fit_columns: false,
            close_to_tray: true,
            confirm_dangerous_sql: default_dangerous_sql_confirmation(),
            confirm_dangerous_redis: default_dangerous_sql_confirmation(),
            dangerous_sql_actions: default_dangerous_sql_actions(),
            enable_completion_index: default_completion_index_enabled(),
            redis_workbench_editor_ratio: default_redis_workbench_editor_ratio(),
            mongo_workbench_editor_ratio: default_mongo_workbench_editor_ratio(),
            results_placement: ResultsPlacement::default(),
            redis_workbench_editor_width: default_redis_workbench_editor_width(),
            custom_keybindings: BTreeMap::new(),
            table_shortcut_groups: Vec::new(),
            backup_dir: default_backup_dir(),
            mysqldump_path: String::new(),
            mysql_client_dir: String::new(),
            mysql_client_download_source: String::new(),
            sqlite3_path: String::new(),
            pg_dump_path: String::new(),
            pg_client_dir: String::new(),
            pg_client_download_source: String::new(),
            mcp_http_port: default_mcp_http_port(),
            access_levels: default_access_levels(),
            disabled_database_kinds: Vec::new(),
        }
    }
}

impl Settings {
    /// 数据库类型是否在新建连接列表中可选。
    pub fn database_kind_enabled(&self, kind: DatabaseKind) -> bool {
        !self.disabled_database_kinds.contains(&kind)
    }

    /// 设置数据库类型的新建连接入口开关；只改配置，不影响已保存连接。
    pub fn set_database_kind_enabled(&mut self, kind: DatabaseKind, enabled: bool) {
        if enabled {
            self.disabled_database_kinds.retain(|disabled| *disabled != kind);
        } else if !self.disabled_database_kinds.contains(&kind) {
            self.disabled_database_kinds.push(kind);
        }
    }

    /// 界面字号（px）。新配置直接使用；旧配置没有该字段（0）时按 `ui_density`
    /// 回退，保持升级前外观。返回值收敛到 12..=18，脏配置不会撑破布局。
    pub fn effective_ui_font_size(&self) -> u32 {
        match self.ui_font_size {
            0 => match self.ui_density {
                UiDensity::Compact => 15,
                UiDensity::Standard => 16,
                UiDensity::Comfortable => 17,
            },
            size => size.clamp(12, 18),
        }
    }
}

/// 可配置危险 SQL 操作的预置项。`key` 为持久化到 `Settings.dangerous_sql_actions`
/// 集合的稳定标识（小写下划线）；`title`/`description` 用于设置面板勾选清单展示。
pub struct DangerousSqlAction {
    pub key: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// 默认是否勾选（即该项默认算不算危险）。
    pub default_checked: bool,
}

impl DangerousSqlAction {
    /// 所有预置项。前四项默认勾选（保持 `is_dangerous_sql_statement` 现状行为），
    /// `alter_table` 默认关，避免误伤普通 DDL。
    pub const ALL: [DangerousSqlAction; 5] = [
        DangerousSqlAction {
            key: "drop",
            title: "DROP",
            description: "删除表或数据库",
            default_checked: true,
        },
        DangerousSqlAction {
            key: "truncate",
            title: "TRUNCATE",
            description: "清空表数据",
            default_checked: true,
        },
        DangerousSqlAction {
            key: "update_without_where",
            title: "UPDATE 无 WHERE",
            description: "更新语句未带 WHERE 条件",
            default_checked: true,
        },
        DangerousSqlAction {
            key: "delete_without_where",
            title: "DELETE 无 WHERE",
            description: "删除语句未带 WHERE 条件",
            default_checked: true,
        },
        DangerousSqlAction {
            key: "alter_table",
            title: "ALTER TABLE",
            description: "修改表结构",
            default_checked: false,
        },
    ];
}

fn default_ui_font_size() -> u32 {
    16
}

fn default_editor_font_size() -> u32 {
    12
}

/// 数据表默认页大小。默认与 `Pagination::DEFAULT_LIMIT` 对齐，
/// 老配置文件缺该字段时按此值补齐。
fn default_data_table_page_size() -> u64 {
    Pagination::DEFAULT_LIMIT
}

fn default_editor_line_height() -> u32 {
    14
}

fn default_editor_tab_width() -> u32 {
    4
}

/// 斑马纹默认取中间档，避免首次开启时过浅或过重。
fn default_data_table_stripe_depth() -> u8 {
    1
}

fn default_dangerous_sql_confirmation() -> bool {
    true
}

/// 默认危险 SQL 操作清单：保持为现行行为（DROP/TRUNCATE/无 WHERE 的 UPDATE/DELETE），
/// 不含 `alter_table`（用户需手动勾选）。
fn default_dangerous_sql_actions() -> BTreeSet<String> {
    DangerousSqlAction::ALL
        .iter()
        .filter(|a| a.default_checked)
        .map(|a| a.key.to_string())
        .collect()
}

fn default_completion_index_enabled() -> bool {
    true
}

fn default_light_theme() -> String {
    "Default Light".to_string()
}

fn default_dark_theme() -> String {
    "Default Dark".to_string()
}

fn default_redis_workbench_editor_ratio() -> u8 {
    // 结果区默认占分栏 37.5% ⇒ editor 占分栏 ≈ 62.5%。
    63
}

/// MongoDB Workbench 编辑器区默认占比（≈ 旧的固定 160px，按常见窗口高度折算）。
fn default_mongo_workbench_editor_ratio() -> u8 {
    20
}

/// Redis Workbench 右侧布局下编辑器区的默认宽度（像素）。
/// 取固定像素而非占比：宽度基准要减掉连接侧边栏（宽达 180-600px），
/// 按视口宽算占比会整体偏，且拖拽会被百分比量化成十几像素一跳。
/// 与 SQL 查询结果面板的 `QUERY_OUTPUT_DEFAULT_WIDTH` 同一套模型，行为保持一致。
fn default_redis_workbench_editor_width() -> u16 {
    720
}

fn default_button_radius() -> u8 {
    6
}

fn default_large_radius() -> u8 {
    8
}

/// 默认备份目录：安装目录（当前可执行文件所在目录）下的 `backup` 子目录，类比
/// Navicat 默认把备份放到安装路径附近。取不到可执行文件路径时回退为空字符串
/// （沿用旧的未配置行为）。
fn default_backup_dir() -> String {
    std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(std::path::Path::parent)
        .map(|dir| dir.join("backup").to_string_lossy().to_string())
        .unwrap_or_default()
}

fn default_true() -> bool {
    true
}

/// 应用内 MCP HTTP 端点默认端口，与 mcp_http_host::DEFAULT_MCP_HTTP_PORT 保持一致。
fn default_mcp_http_port() -> u16 {
    47821
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortDirection {
    Asc,
    Desc,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SortSpec {
    pub field: String,
    pub direction: SortDirection,
}

/// 把「从起始端」的排序翻转成「从末尾端」的等价排序。
///
/// 连接器会给用户排序补主键 ASC 作为稳定 tie breaker；倒推时必须显式把所有
/// 主键列以 DESC 追加进去，否则连接器仍补 ASC，整体顺序就不是原顺序的严格倒序，
/// 末页与相邻页会错位。用户已排序的主键列只翻转方向，不重复追加。
pub fn reversed_sort_specs(sort: &[SortSpec], columns: &[crate::Column]) -> Vec<SortSpec> {
    let mut reversed: Vec<SortSpec> = sort
        .iter()
        .map(|spec| SortSpec {
            field: spec.field.clone(),
            direction: match spec.direction {
                SortDirection::Asc => SortDirection::Desc,
                SortDirection::Desc => SortDirection::Asc,
            },
        })
        .collect();
    for column in columns.iter().filter(|column| column.primary_key) {
        if !reversed.iter().any(|spec| spec.field == column.name) {
            reversed.push(SortSpec {
                field: column.name.clone(),
                direction: SortDirection::Desc,
            });
        }
    }
    reversed
}

#[derive(Clone, Debug, PartialEq)]
pub struct FilterSpec {
    pub field: String,
    pub op: FilterOp,
    pub values: Vec<CellValue>,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilterOp {
    Eq,
    NotEq,
    Contains,
    NotContains,
    StartsWith,
    NotStartsWith,
    EndsWith,
    NotEndsWith,
    GreaterThan,
    GreaterThanOrEqual,
    LessThan,
    LessThanOrEqual,
    Between,
    NotBetween,
    InList,
    NotInList,
    IsNull,
    IsNotNull,
    IsEmpty,
    IsNotEmpty,
    Exists,
    NotExists,
}

#[cfg(test)]
mod reversed_sort_tests {
    use super::*;

    fn column(name: &str, primary_key: bool) -> crate::Column {
        crate::Column {
            name: name.to_string(),
            type_name: None,
            nullable: false,
            primary_key,
            comment: None,
        }
    }

    fn spec(field: &str, direction: SortDirection) -> SortSpec {
        SortSpec {
            field: field.to_string(),
            direction,
        }
    }

    #[test]
    fn flips_user_sort_and_appends_primary_key_desc() {
        let columns = [column("id", true), column("name", false)];
        let reversed = reversed_sort_specs(&[spec("name", SortDirection::Asc)], &columns);
        assert_eq!(
            reversed,
            vec![
                spec("name", SortDirection::Desc),
                spec("id", SortDirection::Desc),
            ]
        );
    }

    #[test]
    fn primary_key_already_sorted_is_only_flipped() {
        let columns = [column("id", true), column("name", false)];
        let reversed = reversed_sort_specs(
            &[
                spec("id", SortDirection::Asc),
                spec("name", SortDirection::Asc),
            ],
            &columns,
        );
        assert_eq!(
            reversed,
            vec![
                spec("id", SortDirection::Desc),
                spec("name", SortDirection::Desc),
            ]
        );
    }
}

#[cfg(test)]
mod ui_font_size_tests {
    use super::*;

    #[test]
    fn legacy_config_falls_back_to_ui_density() {
        let mut settings = Settings {
            ui_font_size: 0,
            ui_density: UiDensity::Compact,
            ..Settings::default()
        };
        assert_eq!(settings.effective_ui_font_size(), 15);
        settings.ui_density = UiDensity::Comfortable;
        assert_eq!(settings.effective_ui_font_size(), 17);
    }

    #[test]
    fn explicit_ui_font_size_is_clamped() {
        let mut settings = Settings {
            ui_font_size: 99,
            ..Settings::default()
        };
        assert_eq!(settings.effective_ui_font_size(), 18);
        settings.ui_font_size = 1;
        assert_eq!(settings.effective_ui_font_size(), 12);
        settings.ui_font_size = 14;
        assert_eq!(settings.effective_ui_font_size(), 14);
    }
}
