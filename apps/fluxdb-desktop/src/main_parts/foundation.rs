// ---------------------------------------------------------------
// crate 根作用域共享导入 / 常量 / 工具函数。
// 旧 `sql_editor/model.rs` / `sql_editor/layout.rs` 经 include! 在 crate 根提供了
// 下列 gpui / std 导入、`EDITOR_FONT` 与 `rgba_with_alpha`，被终端、建表、菜单等模块
// 无前缀引用。旧 sql_editor 模块移除后，在此原样重建以保持其余模块可解析。
// ---------------------------------------------------------------
use gpui::{Action, ElementInputHandler, GlobalElementId, LayoutId, TextRun, UTF16Selection, fill};
use std::ops::Range;
// SQL 语句运行相关类型（`SqlStatementRun` / `SqlStatementId` / `SqlStatementStatus`）
// 已从旧 sql_editor/model.rs 迁移到 sql_editor_adapter；此处在 crate 根统一引入，
// 使宿主各模块可如旧版一样无前缀使用。
use sql_editor_adapter::{SqlStatementId, SqlStatementRun, SqlStatementStatus};

/// 查询编辑器等复用的等宽字体名（原定义于旧 sql_editor/layout.rs）。
const EDITOR_FONT: &str = crate::PLATFORM_MONOSPACE_FONT;

/// 界面字号设计基准：设计稿中的 px 字号按 16px = 1rem 换算。
const UI_FONT_BASE_SIZE: f32 = 16.0;

/// 把界面文本的 px 字号换算成 rem。
///
/// 窗口 rem 基准由 `Theme.font_size` 驱动（gpui-component 的 Root 每次渲染同步），
/// 因此界面里所有文字尺寸都必须走这里，才能跟随「界面字号」整体缩放。
/// 代码编辑器/终端等有独立字号的区域不要用本函数。
fn ui_text_size(size: f32) -> gpui::Rems {
    gpui::rems(size / UI_FONT_BASE_SIZE)
}

/// 当前界面字号相对设计基准的缩放比。
///
/// 用于拿不到 `Window`、只能按设计字号估算尺寸的重建路径（如数据页列宽自适应）。
fn ui_font_scale(cx: &gpui::App) -> f32 {
    f32::from(cx.theme().font_size) / UI_FONT_BASE_SIZE
}

/// 代码/编辑器实际使用的字体族：用户选择为空时回退平台等宽字体。
fn code_font_family(settings: &Settings) -> String {
    let family = settings.editor_font_family.trim();
    if family.is_empty() {
        EDITOR_FONT.to_string()
    } else {
        family.to_string()
    }
}

/// 把代码字体、字号、行高与缩进设置同步到单个编辑器。
fn apply_code_editor_settings(
    editor: &mut editor_component::Editor,
    settings: &Settings,
    cx: &mut Context<editor_component::Editor>,
) {
    editor.set_font_name(code_font_family(settings), cx);
    editor.apply_settings(
        settings.editor_font_size.clamp(10, 24) as f32,
        settings.editor_line_height.clamp(13, 28) as f32,
        settings.editor_word_wrap,
        settings.editor_tab_width as usize,
    );
    editor.set_line_numbers(settings.editor_show_line_numbers, cx);
}

/// 字体选择项。`family` 为空表示跟随平台默认，避免把「系统默认」写进持久化值。
#[derive(Clone)]
struct FontChoice {
    family: String,
    label: SharedString,
}

impl FontChoice {
    fn system() -> Self {
        Self {
            family: String::new(),
            label: tr("app.settings.appearance.system_default"),
        }
    }

    fn family(name: String) -> Self {
        Self {
            label: SharedString::from(name.clone()),
            family: name,
        }
    }
}

impl SelectItem for FontChoice {
    type Value = String;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.family
    }
}

/// 构造字体下拉项并定位当前值；当前字体未安装时仍保留为可选项，
/// 避免历史配置在打开设置页时被静默清空。
fn font_choice_options(
    fonts: &[String],
    current: &str,
) -> (Vec<FontChoice>, Option<IndexPath>) {
    let current = current.trim();
    let mut options = Vec::with_capacity(fonts.len() + 2);
    options.push(FontChoice::system());
    let mut matched = current.is_empty().then(|| IndexPath::new(0));
    for font in fonts {
        if !current.is_empty() && font == current {
            matched = Some(IndexPath::new(options.len()));
        }
        options.push(FontChoice::family(font.clone()));
    }
    if !current.is_empty() && matched.is_none() {
        matched = Some(IndexPath::new(options.len()));
        options.push(FontChoice::family(current.to_string()));
    }
    (options, matched)
}

/// 给 RGBA 颜色覆写 alpha 通道（原定义于旧 sql_editor/layout.rs，被菜单/弹窗等复用）。
fn rgba_with_alpha(mut color: gpui::Rgba, alpha: f32) -> gpui::Rgba {
    color.a = alpha;
    color
}

/// 顶部栏 GitHub 按钮打开的项目地址。改仓库时只改这一处。
const GITHUB_REPOSITORY_URL: &str = "https://github.com/fluxdb-alt/fluxDB";
const DEFAULT_CONNECTION_COLOR: &str = "#202124";
const CONNECTION_COLOR_OPTION: &str = "color";
const VISIBLE_DATABASES_OPTION: &str = "visible_databases";
const CONNECTION_BROWSER_DEFAULT_WIDTH: f32 = 250.;
const CONNECTION_BROWSER_MIN_WIDTH: f32 = 180.;
const CONNECTION_BROWSER_MAX_WIDTH: f32 = 600.;
const DATA_FILTER_PANEL_MIN_HEIGHT: f32 = 126.;
const DATA_FILTER_PANEL_MAX_HEIGHT: f32 = 420.;
/// 编辑器展开筛选时，筛选+排序+应用区最多占数据内容区的 35%。
const DATA_FILTER_PANEL_MAX_DATA_RATIO: f32 = 0.35;
const TABLE_INFO_MIN_WIDTH: f32 = 260.;
const TABLE_INFO_MAX_WIDTH: f32 = 800.;
const CELL_DETAIL_DRAWER_DEFAULT_HEIGHT: f32 = 220.;
/// 预留字段信息、值标题、编辑区和保存操作，避免压缩到内容与按钮不可见。
const CELL_DETAIL_DRAWER_MIN_HEIGHT: f32 = 220.;
const CELL_DETAIL_DRAWER_MAX_HEIGHT: f32 = 360.;
const SQL_HIGHLIGHT_LANGUAGE: &str = "sql";
const MYSQL_DDL_HIGHLIGHT_LANGUAGE: &str = "mysql-ddl";
const JSON_HIGHLIGHT_LANGUAGE: &str = "json";
const XML_HIGHLIGHT_LANGUAGE: &str = "xml";
/// 底部提示（`app_message_overlay`）的自动消失时长。
const APP_MESSAGE_DURATION: Duration = Duration::from_millis(3000);
/// 底部提示的行高。gpui-component 的默认行高对 14px 小字号偏松，提示条会显得很占地方。
const APP_MESSAGE_LINE_HEIGHT: f32 = 18.;
/// 页面级错误块（`page_error_alert`）的行高：要承载整段原始报文，比提示条略松一点。
const PAGE_ERROR_LINE_HEIGHT: f32 = 20.;
/// 告警淡色底的混色比例：变体色占多少，其余为面板底色。
/// 太大文字会被底色吃掉，太小则看不出是一块提示，0.12~0.16 是常见区间。
const ALERT_TINT: f32 = 0.14;
const TREE_ARROW_COL_WIDTH: f32 = 18.;
const TREE_ICON_COL_WIDTH: f32 = 22.;
const CONNECTION_COLOR_PALETTE: &[(&str, u32)] = &[
    ("#202124", 0x202124),
    ("#12c95b", 0x12c95b),
    ("#fbbc04", 0xfbbc04),
    ("#ff7a00", 0xff7a00),
    ("#ff3b45", 0xff3b45),
    ("#3478f6", 0x3478f6),
    ("#a142f4", 0xa142f4),
];
#[derive(Clone, Copy, PartialEq)]
struct UiColors {
    is_dark: bool,
    app_bg: gpui::Rgba,
    content_bg: gpui::Rgba,
    sidebar_bg: gpui::Rgba,
    panel_bg: gpui::Rgba,
    panel_alt: gpui::Rgba,
    border: gpui::Rgba,
    border_soft: gpui::Rgba,
    text: gpui::Rgba,
    muted: gpui::Rgba,
    tree_bg: gpui::Rgba,
    tree_selected: gpui::Rgba,
    hover: gpui::Rgba,
    input_bg: gpui::Rgba,
    status_bg: gpui::Rgba,
    /// ER 画布底色（与内容面板区分）：浅色略灰、暗色较深，表卡片在其上方略亮。
    canvas_bg: gpui::Rgba,
    // 圆角风格：跟随 gpui-component theme.radius / radius_lg，按钮/输入框/面板共用。
    radius: gpui::Pixels,
    radius_lg: gpui::Pixels,
    success: gpui::Rgba,
    warning: gpui::Rgba,
    danger: gpui::Rgba,
    info: gpui::Rgba,
}

fn ui_colors_from_theme(mode: ThemeMode, cx: &App) -> UiColors {
    let theme = ComponentTheme::global(cx);
    let mut colors = ui_colors(mode);
    // 主题注册表是唯一配色来源；旧版自定义颜色字段仅保留反序列化兼容。
    colors.app_bg = theme.title_bar.into();
    colors.content_bg = theme.background.into();
    colors.sidebar_bg = theme.sidebar.into();
    colors.panel_bg = theme.background.into();
    colors.panel_alt = theme.list_head.into();
    colors.border = theme.border.into();
    colors.border_soft = theme.border.into();
    colors.text = theme.foreground.into();
    colors.muted = theme.muted_foreground.into();
    colors.tree_bg = theme.sidebar.into();
    colors.tree_selected = theme.list_active.into();
    colors.hover = theme.list_hover.into();
    colors.input_bg = theme.background.into();
    colors.status_bg = theme.tab_bar.into();
    // 圆角风格设置注入：按钮/输入框/面板等表面统一跟随主题半径。
    colors.radius = theme.radius;
    colors.radius_lg = theme.radius_lg;
    colors
}

/// 表格斑马纹行底色，统一取自主题 token `table_even`。
fn table_row_stripe_bg(cx: &App) -> gpui::Hsla {
    // 斑马纹底色统一取主题 token；关闭斑马纹时该 token 等于表格底色，隔行不可见。
    // 数据页、查询结果与 Redis 详情表都走这里，保证同一个个性化开关全局一致。
    cx.theme().tokens.table_even.color
}

fn apply_component_theme_colors(mode: ThemeMode, cx: &mut App) {
    let colors = ui_colors_from_theme(mode, cx);
    let accent_hsla = ComponentTheme::global(cx).primary;
    let component_colors = &mut ComponentTheme::global_mut(cx).colors;

    component_colors.background = colors.panel_bg.into();
    component_colors.foreground = colors.text.into();
    component_colors.border = colors.border.into();
    component_colors.input = colors.border.into();
    component_colors.ring = accent_hsla;
    component_colors.caret = accent_hsla;

    component_colors.muted = colors.panel_alt.into();
    component_colors.muted_foreground = colors.muted.into();
    component_colors.popover = colors.panel_bg.into();
    component_colors.popover_foreground = colors.text.into();

    // `primary` / `accent` 与它们的前景色沿用主题文件里成对的取值，这里不改。
    // 组件的悬停底色取 `tokens.accent`、悬停文字取 `accent_foreground`；只改一半就会
    // 不成对——ghost 按钮（「添加条件」「条件构建」）在浅色主题下因此变成白字落近白底，
    // 悬停直接看不见。`primary_foreground` 同理不能写死白色：暗色默认主题的 `primary`
    // 本身接近白色，会被涂成白底白字。

    component_colors.list = colors.panel_bg.into();
    component_colors.list_head = colors.panel_alt.into();
    component_colors.list_hover = colors.hover.into();
    component_colors.list_active = colors.tree_selected.into();
    component_colors.list_active_border = accent_hsla;

    component_colors.sidebar = colors.sidebar_bg.into();
    component_colors.sidebar_border = colors.border.into();
    component_colors.sidebar_foreground = colors.text.into();
    component_colors.sidebar_accent = colors.tree_selected.into();
    component_colors.sidebar_accent_foreground = colors.text.into();
    component_colors.sidebar_primary = accent_hsla;
    component_colors.sidebar_primary_foreground = rgb(0xffffff).into();

    component_colors.table = colors.panel_bg.into();
    component_colors.table_head = colors.panel_alt.into();
    component_colors.table_head_foreground = colors.muted.into();
    component_colors.table_hover = colors.hover.into();
    component_colors.table_active = colors.tree_selected.into();
    component_colors.table_active_border = accent_hsla;
    component_colors.table_row_border = colors.border_soft.into();

    component_colors.tab = colors.panel_bg.into();
    component_colors.tab_active = colors.panel_bg.into();
    component_colors.tab_active_foreground = colors.text.into();
    component_colors.tab_bar = colors.panel_alt.into();
    component_colors.tab_bar_segmented = colors.panel_alt.into();
    component_colors.tab_foreground = colors.muted.into();

    // 让 code_editor（当前仅 JSON）的 token 配色对齐 JsonEditorTheme：
    // string 红 / number 绿 / boolean 蓝 / key 紫 / 标点中性，避免编辑态出现 string 变绿的错位。
    apply_json_highlight_theme(mode, cx);
}

fn apply_button_radius(radius: u8, cx: &mut App) {
    let radius = f32::from(radius.clamp(0, 24));
    ComponentTheme::global_mut(cx).radius = px(radius);
    ComponentTheme::sync_base(cx);
}

fn apply_global_theme_settings(settings: &Settings, cx: &mut App) {
    use gpui_component::scroll::ScrollbarMode as ComponentScrollbarMode;
    use std::time::Duration;

    let theme = ComponentTheme::global_mut(cx);
    theme.radius_lg = px(f32::from(settings.large_radius.clamp(0, 32)));
    theme.shadow = settings.show_shadows;
    theme.focus_ring = settings.focus_ring;
    theme.scrollbar_mode = match settings.scrollbar_mode {
        // Windows 用户习惯常驻滚动条（类比 Navicat 默认展示）。
        // 默认的 Scrolling（自动隐藏）在 Windows 下会导致数据表等没有左右滚动条，
        // 因此在 Windows 上将默认的 Scrolling 映射为 Always；Hover/Always 尊重用户显式选择。
        ScrollbarMode::Scrolling => {
            #[cfg(target_os = "windows")]
            {
                ComponentScrollbarMode::Always
            }
            #[cfg(not(target_os = "windows"))]
            {
                ComponentScrollbarMode::Scrolling
            }
        }
        ScrollbarMode::Hover => ComponentScrollbarMode::Hover,
        ScrollbarMode::Always => ComponentScrollbarMode::Always,
    };
    theme.font_family = if settings.global_font_family.trim().is_empty() {
        ".SystemUIFont".into()
    } else {
        settings.global_font_family.trim().into()
    };
    theme.font_size = px(settings.effective_ui_font_size() as f32);
    // 斑马纹底色跟随主题：以表格底色为底叠加前景色，避免写死颜色在明暗主题下失真。
    // 0/1/2 三档分别对应约 4% / 7% / 10% 的叠加比例。
    // 关闭斑马纹时令该 token 等于表格底色，隔行行与普通行同色；表格行仍由
    // `table_row_stripe_bg` 无条件取此 token 绘制，因此无需改各表渲染逻辑。
    let table_bg = theme.tokens.table.color;
    theme.tokens.table_even = if settings.data_table_striped {
        let stripe_overlay = match settings.data_table_stripe_depth {
            0 => 0.04,
            2 => 0.10,
            _ => 0.07,
        };
        table_bg
            .blend(theme.colors.foreground.opacity(stripe_overlay))
            .into()
    } else {
        table_bg.into()
    };
    // 供 gpui-component 内部的代码编辑器/等宽控件使用；自研编辑器另行注入。
    theme.mono_font_family = code_font_family(settings).into();
    if settings.reduce_motion {
        theme.motion.duration_fast = Duration::ZERO;
        theme.motion.duration_normal = Duration::ZERO;
        theme.motion.duration_slow = Duration::ZERO;
    } else {
        let defaults = gpui_component::MotionTokens::default();
        theme.motion.duration_fast = defaults.duration_fast;
        theme.motion.duration_normal = defaults.duration_normal;
        theme.motion.duration_slow = defaults.duration_slow;
    }
    ComponentTheme::sync_base(cx);
}

const JSON_HIGHLIGHT_THEME_NAME: &str = "gdb-json-highlight";

/// 覆盖全局 `HighlightTheme` 的 JSON token 色，使编辑态高亮与查看态 `JsonEditorTheme` 一致。
///
/// 默认 Zed 主题把 string 染成绿色、number 染成蓝色，与 Redis JSON 值展示明显不符；
/// 当前应用内 `InputState::code_editor` 只有 JSON 与 XML/HTML（请求体），
/// 因此全局覆盖不会影响其它语言。
///
/// capture 名必须与 grammar 的 `highlights.scm` 对齐：JSON key 是 `@property`，
/// XML/HTML 标签是 `@tag`、属性名是 `@attribute`，标点/括号是 `@punctuation`，
/// `null` 是 `@constant.builtin`（回退到 `constant`）。
fn apply_json_highlight_theme(mode: ThemeMode, cx: &mut App) {
    use gpui_component::highlighter::HighlightTheme;
    let (appearance, syntax) = match mode {
        ThemeMode::Dark => (
            "dark",
            r##"{"property":{"color":"#bb9aff"},"tag":{"color":"#bb9aff"},"attribute":{"color":"#79c0ff"},"string":{"color":"#ff7b9c"},"number":{"color":"#7ee787"},"boolean":{"color":"#79c0ff"},"constant":{"color":"#79c0ff"},"string.special":{"color":"#bb9aff"},"comment":{"color":"#8b949e"},"punctuation":{"color":"#8b949e"},"string.escape":{"color":"#8b949e"}}"##,
        ),
        ThemeMode::Light => (
            "light",
            r##"{"property":{"color":"#7d5bb0"},"tag":{"color":"#7d5bb0"},"attribute":{"color":"#0969da"},"string":{"color":"#c7377e"},"number":{"color":"#1a7f37"},"boolean":{"color":"#0969da"},"constant":{"color":"#0969da"},"string.special":{"color":"#7d5bb0"},"comment":{"color":"#57606a"},"punctuation":{"color":"#57606a"},"string.escape":{"color":"#57606a"}}"##,
        ),
    };
    let json = format!(
        r#"{{"name":"{}","appearance":"{}","style":{{"syntax":{}}}}}"#,
        JSON_HIGHLIGHT_THEME_NAME, appearance, syntax
    );
    if let Ok(theme) = serde_json::from_str::<HighlightTheme>(&json) {
        ComponentTheme::global_mut(cx).highlight_theme = std::sync::Arc::new(theme);
    }
}

/// 主题注册表重载（文件监听、切换主题）会经 `Theme::change` 把 `highlight_theme`
/// 重置回主题文件里的值，把上面注入的 JSON 配色冲掉；观察 Theme 变化并在被重置时补回。
///
/// 写入 `highlight_theme` 自身也会触发一次观察，按 name 判断避免自激循环。
pub(crate) fn watch_json_highlight_theme(cx: &mut App) {
    cx.observe_global::<ComponentTheme>(|cx| {
        if ComponentTheme::global(cx).highlight_theme.name == JSON_HIGHLIGHT_THEME_NAME {
            return;
        }
        let mode = ComponentTheme::global(cx).mode;
        apply_json_highlight_theme(mode, cx);
        cx.refresh_windows();
    })
    .detach();
}

fn parse_theme_hex_color(hex: &str) -> Option<gpui::Rgba> {
    parse_hex_rgb(hex).map(rgb)
}

fn normalize_theme_hex_color(hex: &str) -> Option<String> {
    let value = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    if value.len() != 6 || !value.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", value.to_ascii_uppercase()))
}

fn parse_hex_rgb(hex: &str) -> Option<u32> {
    let hex = normalize_theme_hex_color(hex)?;
    u32::from_str_radix(&hex[1..], 16).ok()
}

fn ui_colors(mode: ThemeMode) -> UiColors {
    if mode == ThemeMode::Dark {
        UiColors {
            is_dark: true,
            app_bg: rgb(0x101214),
            content_bg: rgb(0x121417),
            sidebar_bg: rgb(0x171a1f),
            panel_bg: rgb(0x1b1f25),
            panel_alt: rgb(0x232832),
            border: rgb(0x343a44),
            border_soft: rgb(0x2a3038),
            text: rgb(0xe6e8ec),
            muted: rgb(0x9aa3af),
            tree_bg: rgb(0x171a1f),
            tree_selected: rgb(0x2a313b),
            hover: rgb(0x252b34),
            input_bg: rgb(0x111418),
            status_bg: rgb(0x15181c),
            canvas_bg: rgb(0x0e1013),
            success: rgb(0x6fca9b),
            warning: rgb(0xd9b27b),
            danger: rgb(0xe08179),
            info: rgb(0x8fb2f0),
            radius: px(6.),
            radius_lg: px(8.),
        }
    } else {
        UiColors {
            is_dark: false,
            app_bg: rgb(0xf5f5f5),
            content_bg: rgb(0xf6f7f9),
            sidebar_bg: rgb(0xf2f3f5),
            panel_bg: rgb(0xffffff),
            panel_alt: rgb(0xf4f6f8),
            border: rgb(0xd4d8de),
            border_soft: rgb(0xe5e9ef),
            text: rgb(0x20242a),
            muted: rgb(0x737985),
            tree_bg: rgb(0xf2f3f5),
            tree_selected: rgb(0xd9e1e7),
            hover: rgb(0xe9edf3),
            input_bg: rgb(0xffffff),
            status_bg: rgb(0xf0f0f0),
            canvas_bg: rgb(0xf0f1f4),
            success: rgb(0x1f7a4d),
            warning: rgb(0x9a6a15),
            danger: rgb(0xb53b3b),
            info: rgb(0x3a63b8),
            radius: px(6.),
            radius_lg: px(8.),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AppIcon {
    Activity,
    AlignLeft,
    ArrowDown,
    ArrowUp,
    ArrowUpDown,
    BookOpen,
    Bot,
    Broadcast,
    Check,
    CalendarClock,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    ChevronUp,
    ChevronsDown,
    ChevronsLeft,
    ChevronsRight,
    Circle,
    CircleCheck,
    CircleSlash,
    Clock,
    Close,
    /// 复制到剪贴板（两张纸）。
    Copy,
    /// 复制成一条新记录（两张纸 + 加号）。
    CopyPlus,
    Database,
    Download,
    Edit,
    Eye,
    EyeOff,
    FileSearch,
    FileSql,
    Filter,
    Folder,
    FolderInput,
    FolderUp,
    Github,
    /// 网络概况（地球）。
    Globe,
    GripVertical,
    Home,
    /// HTML5 品牌图标，用于导出格式选择。
    Html5,
    Info,
    Key,
    Link,
    List,
    Layout,
    Loader,
    Maximize,
    Minus,
    /// OpenAPI 品牌图标，用于导出格式选择。
    OpenApi,
    PanelBottom,
    PanelLeftClose,
    PanelLeftOpen,
    PanelRight,
    PanelTop,
    Pin,
    Play,
    Plug,
    Plus,
    /// Postman 品牌图标，用于导出格式选择。
    Postman,
    Query,
    Refresh,
    Redo,
    Schema,
    Search,
    #[allow(dead_code)] // 经典图标资源，供后续“选择”类工具使用，保留。
    Select,
    Settings,
    Save,
    Sparkles,
    Square,
    Star,
    /// Swagger 品牌图标，用于导出格式选择。
    Swagger,
    Table,
    Trash,
    Undo,
    Users,
    Wand,
    Workflow,
    Text,
    TriangleAlert,
    Upload,
    WrapText,
}

fn app_icon_path(icon: AppIcon) -> &'static str {
    match icon {
        AppIcon::Activity => "icons/activity.svg",
        AppIcon::AlignLeft => "icons/align-left.svg",
        AppIcon::ArrowDown => "icons/arrow-down.svg",
        AppIcon::ArrowUp => "icons/arrow-up.svg",
        AppIcon::ArrowUpDown => "icons/arrow-up-down.svg",
        AppIcon::BookOpen => "icons/book-open.svg",
        AppIcon::Bot => "icons/bot.svg",
        AppIcon::Broadcast => "icons/broadcast.svg",
        AppIcon::Check => "icons/check.svg",
        AppIcon::CalendarClock => "icons/calendar-clock.svg",
        AppIcon::ChevronDown => "icons/chevron-down.svg",
        AppIcon::ChevronLeft => "icons/chevron-left.svg",
        AppIcon::ChevronRight => "icons/chevron-right.svg",
        AppIcon::ChevronUp => "icons/chevron-up.svg",
        AppIcon::ChevronsDown => "icons/chevrons-down.svg",
        AppIcon::ChevronsLeft => "icons/chevrons-left.svg",
        AppIcon::ChevronsRight => "icons/chevrons-right.svg",
        AppIcon::Circle => "icons/circle.svg",
        AppIcon::CircleCheck => "icons/circle-check.svg",
        AppIcon::CircleSlash => "icons/circle-slash.svg",
        AppIcon::Clock => "icons/clock.svg",
        AppIcon::Close => "icons/x.svg",
        AppIcon::Copy => "icons/copy.svg",
        AppIcon::CopyPlus => "icons/copy-plus.svg",
        AppIcon::Database => "icons/database.svg",
        AppIcon::Download => "icons/download.svg",
        AppIcon::Edit => "icons/pencil.svg",
        AppIcon::Eye => "icons/eye.svg",
        AppIcon::EyeOff => "icons/eye-off.svg",
        AppIcon::FileSearch => "icons/file-search.svg",
        AppIcon::FileSql => "icons/file-code.svg",
        AppIcon::Filter => "icons/list-filter.svg",
        AppIcon::Folder => "icons/folder.svg",
        AppIcon::FolderInput => "icons/folder-input.svg",
        AppIcon::FolderUp => "icons/folder-up.svg",
        AppIcon::Github => "icons/github.svg",
        AppIcon::Globe => "icons/globe.svg",
        AppIcon::GripVertical => "icons/grip-vertical.svg",
        AppIcon::Home => "icons/home.svg",
        AppIcon::Html5 => "icons/html5.svg",
        AppIcon::Info => "icons/info.svg",
        AppIcon::Key => "icons/key.svg",
        AppIcon::Link => "icons/link.svg",
        AppIcon::List => "icons/list.svg",
        AppIcon::Loader => "icons/loader.svg",
        AppIcon::Layout => "icons/panels-top-left.svg",
        AppIcon::Maximize => "icons/maximize-2.svg",
        AppIcon::Minus => "icons/minus.svg",
        AppIcon::OpenApi => "icons/openapi.svg",
        AppIcon::PanelBottom => "icons/panel-bottom.svg",
        AppIcon::PanelLeftClose => "icons/panel-left-close.svg",
        AppIcon::PanelLeftOpen => "icons/panel-left-open.svg",
        AppIcon::PanelRight => "icons/panel-right.svg",
        AppIcon::PanelTop => "icons/panel-top.svg",
        AppIcon::Pin => "icons/pin.svg",
        AppIcon::Play => "icons/play.svg",
        AppIcon::Plug => "icons/plug.svg",
        AppIcon::Plus => "icons/plus.svg",
        AppIcon::Postman => "icons/postman.svg",
        AppIcon::Query => "icons/terminal-square.svg",
        AppIcon::Refresh => "icons/refresh-cw.svg",
        AppIcon::Redo => "icons/redo-2.svg",
        // 复用树内 schema 图标（与对象树展示的 schema 一致）。
        AppIcon::Schema => "tree/schema.svg",
        AppIcon::Search => "icons/search.svg",
        AppIcon::Select => "icons/text-select.svg",
        AppIcon::Settings => "icons/settings.svg",
        AppIcon::Save => "icons/save.svg",
        AppIcon::Sparkles => "icons/sparkles.svg",
        AppIcon::Square => "icons/square.svg",
        AppIcon::Star => "icons/star.svg",
        AppIcon::Swagger => "icons/swagger.svg",
        AppIcon::Table => "icons/table-2.svg",
        AppIcon::Trash => "icons/trash-2.svg",
        AppIcon::Undo => "icons/undo-2.svg",
        AppIcon::Users => "icons/users.svg",
        AppIcon::Wand => "icons/wand-sparkles.svg",
        AppIcon::Workflow => "icons/workflow.svg",
        AppIcon::Text => "icons/text.svg",
        AppIcon::TriangleAlert => "icons/triangle-alert.svg",
        AppIcon::Upload => "icons/upload.svg",
        AppIcon::WrapText => "icons/wrap-text.svg",
    }
}

fn app_icon(icon: AppIcon, size: f32, color: gpui::Rgba) -> gpui::AnyElement {
    svg()
        .size(px(size))
        .path(app_icon_path(icon))
        .text_color(color)
        .into_any_element()
}

fn app_icon_box(icon: AppIcon, box_size: f32, icon_size: f32, color: gpui::Rgba) -> Div {
    div()
        .size(px(box_size))
        .flex()
        .items_center()
        .justify_center()
        .child(app_icon(icon, icon_size, color))
}

/// ER 关系画布统一低饱和调色板（er-ui-relationship-canvas.md §3.3）：
/// 蓝 / 青绿 / 紫 / 橙 / 玫红，明暗主题各一组，不按表名随机上色。
fn er_palette(is_dark: bool) -> [gpui::Rgba; 5] {
    if is_dark {
        [
            rgb(0x5b7fbf),
            rgb(0x4f9a8b),
            rgb(0x8f6fbf),
            rgb(0xbf8f5b),
            rgb(0xbf5f7f),
        ]
    } else {
        [
            rgb(0x6b8fc0),
            rgb(0x5aa392),
            rgb(0x9a7fc0),
            rgb(0xc09a6b),
            rgb(0xc07a8f),
        ]
    }
}

/// 按连通分量序号稳定取色；负序号（孤立表/关系未就绪）用默认蓝。
/// 就绪后一次性分配，不随 pan/渲染顺序/新字段到达变色。
fn er_component_color(colors: UiColors, component: i32) -> gpui::Rgba {
    let palette = er_palette(colors.is_dark);
    if component < 0 {
        palette[0]
    } else {
        palette[(component as usize) % palette.len()]
    }
}

actions!(
    gdb,
    [
        NewQuery,
        Quit,
        Refresh,
        SaveOrApply,
        CloseCurrentTab,
        OpenInNewWindow,
        ToggleConnectionBrowser,
        ExecuteOrApply,
        SplitQueryPaneColumns,
        SplitQueryPaneRows,
        OpenDataSearch,
        GoToField,
        FieldJumpPrevious,
        FieldJumpNext,
        FieldJumpConfirm,
        FieldJumpCancel,
        OpenQueryHistoryQuickSearch,
        QueryHistoryQuickSearchPrevious,
        QueryHistoryQuickSearchNext,
        QueryHistoryQuickSearchConfirm,
        QuickOpenTable,
        QuickOpenTablePrevious,
        QuickOpenTableNext,
        QuickOpenTableConfirm,
        CommandPalette,
        CommandPalettePrevious,
        CommandPaletteNext,
        CommandPaletteConfirm,
        CommandPaletteNextScope,
        CommandPalettePreviousScope,
        CommandPaletteCancel,
        NextTab,
        PreviousTab,
        OpenTabSwitcher,
        TabSwitcherNext,
        TabSwitcherPrevious,
        TabSwitcherConfirm,
        TabSwitcherCancel,
        TableShortcutPickerNext,
        TableShortcutPickerPrevious,
        TableShortcutPickerConfirm,
        TableShortcutPickerCancel,
        CopyDataSelection,
        CopyDataSelectionWithHeader,
        SelectAllDataCells,
        CopyFooterSqlSelection,
        DeleteConnectionShortcut,
        CancelDeleteConnection,
        CancelDialog,
        OpenNewConnection,
        OpenSettingsMenu,
        OpenQueryHistory,
        ToggleTheme
    ]
);

struct Assets {
    base: PathBuf,
}

impl AssetSource for Assets {
    /// 读取不到资源按 GPUI 约定返回 `Ok(None)`，只有真实读取故障才是错误：
    /// 上层会周期性请求可选资源（如组件库的空图标占位、自带字体探测），
    /// 报错误会让这些探测每次绘制都刷一条 ERROR。是否为普通文件用 `is_file`
    /// 判断而非匹配 `ErrorKind`，因为空路径拼出的是资源目录，各平台对其读取
    /// 的报错并不一致（macOS/Linux 为 IsADirectory，Windows 为 PermissionDenied）。
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        let asset_path = self.base.join(path);
        if !asset_path.is_file() {
            return Ok(None);
        }
        fs::read(&asset_path)
            .map(Cow::Owned)
            .map(Some)
            .map_err(|error| anyhow::anyhow!("读取资源 {} 失败: {}", asset_path.display(), error))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(fs::read_dir(self.base.join(path))?
            .filter_map(|entry| {
                entry
                    .ok()
                    .and_then(|entry| entry.file_name().into_string().ok())
                    .map(SharedString::from)
            })
            .collect())
    }
}
