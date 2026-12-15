#[derive(Clone, Copy, Debug, PartialEq)]
struct AppMessageLayout {
    bottom: f32,
    max_width: f32,
}

fn app_message_layout_for_width(width: f32) -> AppMessageLayout {
    AppMessageLayout {
        bottom: 40.,
        max_width: (width - 96.).clamp(320., 920.),
    }
}

fn app_message_layout(window: &Window) -> AppMessageLayout {
    app_message_layout_for_width(f32::from(window.bounds().size.width))
}

/// `Alert` 非 banner 模式把图标塞进一个固定 `mt(5px)` 的壳里，图标尺寸又跟随字号
/// （`Alert` 用 `text_sm` = 0.875rem）。那个 5px 是按 gpui 的默认行高（φ × 字号 ≈ 22.7px）
/// 对的中线；我们把行高压紧之后，图标就会明显偏下，需要按中线对齐反推一个负 margin 补回去。
const ALERT_ICON_WRAPPER_MARGIN: f32 = 5.;
/// `Alert` 正文与图标的字号相对根字号的比值（`text_sm` = 0.875rem）。
const ALERT_TEXT_SM_RATIO: f32 = 0.875;

/// 提示类型 → Alert 变体 / 内置图标 / 主题语义色，一次收敛，避免三处各写一遍 match。
///
/// 四个语义色应用都没有覆盖，用的是 gpui-component 主题（默认即 shadcn neutral）的取值。
fn app_message_style(kind: AppMessageKind, cx: &App) -> (AlertVariant, IconName, gpui::Hsla) {
    let theme = ComponentTheme::global(cx);
    match kind {
        AppMessageKind::Info => (AlertVariant::Info, IconName::Info, theme.info),
        AppMessageKind::Success => (AlertVariant::Success, IconName::CircleCheck, theme.success),
        AppMessageKind::Warning => (AlertVariant::Warning, IconName::TriangleAlert, theme.warning),
        AppMessageKind::Error => (AlertVariant::Error, IconName::CircleX, theme.danger),
    }
}

/// 按当前行高把 `Alert` 的图标拉回文字中线，原因见 `ALERT_ICON_WRAPPER_MARGIN`。
///
/// 这里写全路径 `gpui_component::Icon`：根作用域里的 `Icon` 已被托盘图标（`tray_icon::Icon`）占用。
fn alert_icon(name: IconName, cx: &App, line_height: f32) -> gpui_component::Icon {
    let font_size = f32::from(ComponentTheme::global(cx).font_size) * ALERT_TEXT_SM_RATIO;
    let offset = ALERT_ICON_WRAPPER_MARGIN + font_size / 2. - line_height / 2.;
    gpui_component::Icon::new(name).mt(px(-offset))
}

/// 告警淡色底：把语义色按 `ALERT_TINT` 比例混进面板底色，得到**不透明**的淡色块。
///
/// 不直接用 `Alert` 自带的底色：它是 `语义色.mix_oklab(transparent_white(), 0.04)`，
/// 而 `mix_oklab` 连 alpha 一起插值，结果 alpha 只有 0.04 —— 那是给「贴在面板上的内联提示」
/// 准备的，浮在内容之上时等于全透明，必须由调用方覆盖。
/// 文字色与描边仍走 `Alert` 的变体色（语义色），即「淡色底 + 同色文字 + 同色描边」。
fn alert_tint(accent: gpui::Hsla, colors: UiColors) -> gpui::Hsla {
    accent.mix_oklab(colors.panel_bg.into(), ALERT_TINT)
}

/// 底部提示浮层：挂在窗口最上层、贴底居中；3s 后由 `NavicatMain::show_message` 的计时任务清掉。
/// 视觉承载统一交给 gpui-component 的 `Alert`（图标与配色随变体走）。
fn app_message_overlay(message: &AppMessage, window: &Window, cx: &App, colors: UiColors) -> Stateful<Div> {
    let layout = app_message_layout(window);
    let (variant, icon_name, accent) = app_message_style(message.kind, cx);
    // 同一条提示只存在一个实例；id 随消息自增，避免复用上一条的交互态。
    let id = ("app-message", message.id);
    let alert = Alert::new(id, message.text.clone())
        .with_variant(variant)
        .icon(alert_icon(icon_name, cx, APP_MESSAGE_LINE_HEIGHT))
        .bg(alert_tint(accent, colors))
        .line_height(ui_text_size(APP_MESSAGE_LINE_HEIGHT));

    div()
        .id("app-message-overlay")
        .debug_selector(|| "app-message-overlay".into())
        .role(gpui::Role::Status)
        .aria_label(message.text.clone())
        .absolute()
        .bottom(px(layout.bottom))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .max_w(px(layout.max_width))
                .min_w(px(0.))
                .shadow(vec![box_shadow(
                    px(0.),
                    px(4.),
                    px(12.),
                    px(0.),
                    hsla(0., 0., 0., if colors.is_dark { 0.18 } else { 0.12 }),
                )])
                .child(alert),
        )
}

/// 页面级错误块：常驻的 gpui-component `Alert`（不参与自动消失），顶部对齐放在内容区，
/// 承载错误标题、原始报文与可选细节；`actions` 是调用方自备的操作区（重试 / 复制错误等）。
///
/// `Alert` 是整行块级布局且没有 actions 槽，所以操作区作为它的兄弟节点纵向排在下方；
/// 整块限宽，避免长报文在宽窗口里横向铺满、把布局撑变形。
fn page_error_alert(
    id: gpui::ElementId,
    title: &str,
    message: &str,
    detail: Option<&str>,
    actions: Option<gpui::AnyElement>,
    cx: &App,
    colors: UiColors,
) -> Div {
    let title = localize_backend_error_text(title);
    let message = localize_backend_error_text(message);
    let (variant, icon_name, accent) = app_message_style(AppMessageKind::Error, cx);
    let mut column = div()
        .max_w(px(880.))
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap_3()
        .child(
            Alert::new(id, message)
                .with_variant(variant)
                .icon(alert_icon(icon_name, cx, PAGE_ERROR_LINE_HEIGHT))
                .title(title)
                .bg(alert_tint(accent, colors))
                .line_height(ui_text_size(PAGE_ERROR_LINE_HEIGHT)),
        );

    if let Some(detail) = detail.map(str::trim).filter(|detail| !detail.is_empty()) {
        column = column.child(
            div()
                .text_size(ui_text_size(12.))
                .text_color(colors.muted)
                .child(detail.to_string()),
        );
    }
    if let Some(actions) = actions {
        column = column.child(div().flex().items_center().gap_2().child(actions));
    }
    column
}

fn app_event_message(event: &AppEvent) -> Option<(String, AppMessageKind)> {
    match event {
        AppEvent::Failed(error) => Some((
            format!(
                "{}{}{}",
                localize_backend_error_text(&error.title),
                tr("app.common.message_separator"),
                localize_backend_error_text(&error.message)
            ),
            AppMessageKind::Error,
        )),
        _ => None,
    }
}

fn cell_value_label(value: &CellValue) -> String {
    match value {
        CellValue::Null => "NULL".to_string(),
        CellValue::Bool(value) => value.to_string(),
        CellValue::I64(value) => value.to_string(),
        CellValue::F64(value) => value.to_string(),
        CellValue::Text(value) => value.clone(),
        // 预览必须带标记，否则用户会当成完整值。
        CellValue::TruncatedText { .. } | CellValue::LargeValue(_) => value.display_label(),
        CellValue::Bytes(value) => format!("(BLOB) {} bytes", value.len()),
        CellValue::BinarySummary(_) => value.display_label(),
        CellValue::Json(value) => value.clone(),
    }
}

fn data_cell_edit_text(value: &CellValue) -> String {
    match value {
        CellValue::Null => String::new(),
        _ => cell_value_label(value),
    }
}

fn data_cell_edit_text_unchanged(current: &CellValue, input: &str) -> bool {
    // 大文本/JSON 直接按 &str 比较，避免表单每帧为每个字段复制一份完整文本。
    match current {
        CellValue::Null => input.is_empty(),
        CellValue::Text(value) | CellValue::Json(value) => input == value.as_str(),
        _ => data_cell_edit_text(current) == input,
    }
}

/// 单元格长度：文本按字符数算，不经过 `cell_value_label`。
///
/// 那里对 `Text`/`Json` 会整串 `clone()`——详情面板每帧统计一次长度，
/// 8 MB 字段就是每帧 8 MB 复制。这里直接数原字符串，零分配。
fn cell_value_length(value: &CellValue) -> usize {
    match value {
        CellValue::Null => 0,
        CellValue::Bytes(value) => value.len(),
        CellValue::BinarySummary(summary) => summary.byte_length as usize,
        CellValue::Text(text) | CellValue::Json(text) => text.chars().count(),
        CellValue::TruncatedText { total_chars, .. } => *total_chars as usize,
        CellValue::LargeValue(large) => large
            .byte_length
            .map(|length| length as usize)
            .unwrap_or(large.preview.chars().count()),
        _ => cell_value_label(value).chars().count(),
    }
}

fn looks_like_json(value: &str) -> bool {
    let value = value.trim();
    (value.starts_with('{') && value.ends_with('}'))
        || (value.starts_with('[') && value.ends_with(']'))
}

fn format_json_text(value: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(value)
        .ok()
        .and_then(|json| serde_json::to_string_pretty(&json).ok())
}

fn statusbar(
    state: &AppState,
    sql_file_tasks: &[SqlFileExecutionTaskState],
    data_export_tasks: &[TableDataExportTaskState],
    backup_tasks: &[BackupTaskState],
    task_center: &TaskCenterState,
    query_output_tab: Option<QueryOutputTab>,
    data_total_rows: Option<u64>,
    data_estimated_rows: Option<u64>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    div()
        .debug_selector(|| "fluxdb-statusbar".into())
        .h(px(24.))
        .flex_none()
        .bg(colors.status_bg)
        .border_t_1()
        .border_color(colors.border)
        .flex()
        .items_center()
        .text_size(ui_text_size(14.))
        .text_color(colors.text)
        .child(div().w(px(260.)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .justify_center()
                .items_center()
                .child(statusbar_center(
                    state,
                    query_output_tab,
                    data_total_rows,
                    data_estimated_rows,
                    colors,
                )),
        )
        // 统一任务中心入口：运行中任务计数，点击打开任务列表与详情抽屉。
        .child(task_center_statusbar_area(
            task_center,
            backup_tasks,
            data_export_tasks,
            sql_file_tasks,
            colors,
            cx,
        ))
}

fn statusbar_summary(
    state: &AppState,
    query_output_tab: Option<QueryOutputTab>,
    data_total_rows: Option<u64>,
    data_estimated_rows: Option<u64>,
) -> String {
    match (
        statusbar_context(state),
        statusbar_detail(state, query_output_tab, data_total_rows, data_estimated_rows),
    ) {
        (Some(context), Some(detail)) => format!("{context} · {detail}"),
        (Some(context), None) => context,
        (None, Some(detail)) => detail,
        (None, None) => tr("app.statusbar.ready").to_string(),
    }
}

/// 页签专属概要：数据表报本页行数，对象列表报当前列表的对象数。
///
/// 不能像旧实现那样一律显示全连接树的对象总数：那与当前页签无关，
/// 数据表页签下还会把用户想看的行数挤掉。
fn statusbar_detail(
    state: &AppState,
    query_output_tab: Option<QueryOutputTab>,
    data_total_rows: Option<u64>,
    data_estimated_rows: Option<u64>,
) -> Option<String> {
    let tab = state.active_tab()?;
    match &tab.kind {
        TabKind::DataEditor(editor) => Some(data_editor_statusbar_detail(
            editor,
            data_total_rows,
            data_estimated_rows,
        )),
        TabKind::ObjectList(list) => Some(
            tr("app.statusbar.objects").replace("%{count}", &list.objects.len().to_string()),
        ),
        TabKind::QueryEditor(editor) => {
            // 摘要/计划页没有结果行数；只在结果页报当前结果页的行数。
            let QueryOutputTab::Result(result_index) = query_output_tab? else {
                return None;
            };
            let pane = editor.active();
            let page_index = query_result_page_index(pane, result_index)?;
            let page = pane.results.get(page_index)?;
            Some(data_page_statusbar_detail(page, false))
        }
        _ => None,
    }
}

fn data_editor_statusbar_detail(
    editor: &DataEditorState,
    total_rows: Option<u64>,
    estimated_rows: Option<u64>,
) -> String {
    if editor.loading {
        return tr("app.statusbar.loading").to_string();
    }
    if editor.error.is_some() {
        return tr("app.statusbar.load_failed").to_string();
    }
    let Some(page) = editor.page.as_ref() else {
        // 首次加载开始前没有页数据，按空页处理，避免显示上一条页签的残留。
        return tr("app.statusbar.rows").replace("%{count}", "0");
    };
    let rows = data_page_status_rows(page, editor.pagination.from_end);
    // 数据表只报总数：优先精确统计值/正序末页总数，其次整表估算，最后退回本页行数。
    let page_total = match rows {
        PageStatusRows::Total(total) => Some(total),
        _ => None,
    };
    let mut detail = if let Some(total) = total_rows.or(page_total) {
        tr("app.statusbar.total_rows").replace("%{count}", &total.to_string())
    } else if let Some(estimate) = estimated_rows {
        tr("app.statusbar.estimated_rows").replace("%{count}", &estimate.to_string())
    } else {
        tr("app.statusbar.rows").replace("%{count}", &page.rows.len().to_string())
    };
    if page.incomplete.is_some() {
        detail = format!("{detail} · {}", tr("app.statusbar.incomplete"));
    }
    detail
}

/// 本页行数概要。正序且已到结果末尾时总数才可信；倒推页不知道绝对位置，
/// 只报本页行数，不虚构总行数或行号区间。
fn data_page_statusbar_detail(page: &DataPage, from_end: bool) -> String {
    let detail = match data_page_status_rows(page, from_end) {
        PageStatusRows::Total(total) => {
            tr("app.statusbar.total_rows").replace("%{count}", &total.to_string())
        }
        PageStatusRows::Range(start, end) => tr("app.statusbar.rows_range")
            .replace("%{start}", &start.to_string())
            .replace("%{end}", &end.to_string()),
        PageStatusRows::Count(count) => {
            tr("app.statusbar.rows").replace("%{count}", &count.to_string())
        }
    };
    if page.incomplete.is_some() {
        format!("{detail} · {}", tr("app.statusbar.incomplete"))
    } else {
        detail
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PageStatusRows {
    /// 已到正序结果末尾，总行数可信。
    Total(u64),
    /// 正序中间页的绝对行号区间（含首尾）。
    Range(u64, u64),
    /// 倒推页或空页：只知道本页行数。
    Count(usize),
}

fn data_page_status_rows(page: &DataPage, from_end: bool) -> PageStatusRows {
    let row_count = page.rows.len();
    if from_end || page.incomplete.is_some() || row_count == 0 {
        return PageStatusRows::Count(row_count);
    }
    let end = page.offset.saturating_add(row_count as u64);
    if page.has_more {
        PageStatusRows::Range(page.offset.saturating_add(1), end)
    } else {
        PageStatusRows::Total(end)
    }
}

/// 底栏中部概要整体：上下文 + 对象/连接数文本，右侧并列 Redis 连接概览指标
/// （版本 / 内存 / CPU），指标带悬停说明 tooltip。
fn statusbar_center(
    state: &AppState,
    query_output_tab: Option<QueryOutputTab>,
    data_total_rows: Option<u64>,
    data_estimated_rows: Option<u64>,
    colors: UiColors,
) -> impl IntoElement {
    let mut group = div()
        .flex()
        .items_center()
        .gap_3()
        .text_size(ui_text_size(14.))
        .child(statusbar_summary(
            state,
            query_output_tab,
            data_total_rows,
            data_estimated_rows,
        ));
    if let Some(metrics) = statusbar_metrics_element(state, colors) {
        group = group.child(metrics);
    }
    group
}

/// Redis 连接概览指标组（版本 / 内存 / CPU）。
/// 读取当前激活标签页对应连接的 `redis_overview`，概览尚未加载（或非 Redis）时返回 None。
fn statusbar_metrics_element(state: &AppState, colors: UiColors) -> Option<Div> {
    let connection_id = statusbar_active_connection_id(state)?;
    let overview: RedisConnectionOverview = state
        .connections
        .iter()
        .find(|connection| connection.config.id == connection_id)?
        .redis_overview
        .clone();
    if overview.version.is_empty()
        && overview.used_memory_bytes == 0
        && overview.cpu_usage_percent.is_none()
    {
        // 概览尚未加载或该连接非 Redis，跳过指标
        return None;
    }

    let mut row = div()
        .flex()
        .items_center()
        .border_l_1()
        .border_color(colors.border)
        .pl_3();
    if !overview.version.is_empty() {
        row = row.child(statusbar_metric(
            colors,
            tr("app.statusbar.redis.server_version").as_ref(),
            tr("app.statusbar.redis.version").as_ref(),
            &overview.version,
        ));
    }
    if overview.used_memory_bytes > 0 {
        let memory = format_memory_bytes(overview.used_memory_bytes);
        row = row.child(statusbar_metric(colors, tr("app.statusbar.redis.memory_usage").as_ref(), tr("app.statusbar.redis.memory").as_ref(), &memory));
    }
    if let Some(cpu) = overview.cpu_usage_percent {
        let cpu_text = format!("{cpu:.2}%");
        row = row.child(statusbar_metric(
            colors,
            tr("app.statusbar.redis.cpu_usage").as_ref(),
            "CPU",
            &cpu_text,
        ));
    }
    Some(row)
}

/// 单个概览指标悬停提示：hover 高亮背景 + 说明 tooltip。
fn statusbar_metric(
    colors: UiColors,
    tooltip: impl Into<SharedString>,
    label: &str,
    value: &str,
) -> Stateful<Div> {
    let tooltip: SharedString = tooltip.into();
    div()
        .id(gpui::ElementId::Name(tooltip.clone()))
        .h(px(18.))
        .rounded(colors.radius * 0.5)
        .px_1()
        .flex()
        .items_center()
        .text_size(ui_text_size(13.))
        .text_color(colors.text)
        .hover(move |style| style.bg(colors.hover))
        .tooltip({
            let tooltip = tooltip.clone();
            move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .child(format!("{label} {value}"))
}

/// 当前激活标签页对应的连接 ID（与概要上下文一致），用于定位 Redis 概览指标。
fn statusbar_active_connection_id(state: &AppState) -> Option<ConnectionId> {
    let tab = state.active_tab()?;
    match &tab.kind {
        TabKind::DataEditor(editor) => Some(editor.object.connection_id),
        TabKind::ObjectList(list) => list.parent.as_ref().map(|path| path.connection_id),
        TabKind::QueryEditor(editor) => Some(editor.connection_id),
        TabKind::RedisWorkbench(workbench) => Some(workbench.connection_id),
        TabKind::RedisCli(cli) => Some(cli.connection_id),
        TabKind::MongoCli(cli) => Some(cli.connection_id),
        TabKind::MongoWorkbench(workbench) => Some(workbench.connection_id),
        TabKind::RedisPubSub(pubsub) => Some(pubsub.connection_id),
        TabKind::CreateTable(create) => Some(create.connection_id),
        TabKind::UserAdmin(admin) => Some(admin.connection_id),
        TabKind::ServerPanel(panel) => Some(panel.connection_id),
        TabKind::RedisServerPanel(panel) => Some(panel.connection_id),
        TabKind::MongoServerPanel(panel) => Some(panel.connection_id),
        TabKind::BackupList(list) => Some(list.connection_id),
        TabKind::ErDiagram(er) => Some(er.connection_id),
        TabKind::MongoCollection(collection) => Some(collection.object.connection_id),
        TabKind::Settings(_) => None,
        TabKind::AiChat { .. } => None,
        TabKind::HttpRequest(_) | TabKind::WebSocket(_) => None,
    }
}

/// 把字节数格式化为可读容量字符串（B / KB / MB / GB），整数值去掉多余小数位。
fn format_memory_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = UNITS[0];
    for next in UNITS.iter().skip(1) {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    if unit == "B" {
        format!("{value:.0} {unit}")
    } else {
        format!("{value:.1} {unit}").replace(".0 ", " ")
    }
}

fn statusbar_context(state: &AppState) -> Option<String> {
    let tab = state.active_tab()?;
    match &tab.kind {
        TabKind::DataEditor(editor) => object_path_statusbar_context(state, &editor.object, true),
        TabKind::ObjectList(list) => list
            .parent
            .as_ref()
            .and_then(|path| object_path_statusbar_context(state, path, false)),
        TabKind::QueryEditor(editor) => connection_statusbar_context(
            state,
            editor.connection_id,
            editor.database.as_deref(),
            None,
        ),
        TabKind::RedisWorkbench(workbench) => connection_statusbar_context(
            state,
            workbench.connection_id,
            Some(&workbench.database.to_string()),
            Some(tr("app.statusbar.redis.command").as_ref()),
        ),
        TabKind::RedisCli(cli) => connection_statusbar_context(
            state,
            cli.connection_id,
            Some(&cli.database.to_string()),
            Some("Redis CLI"),
        ),
        TabKind::RedisPubSub(pubsub) => connection_statusbar_context(
            state,
            pubsub.connection_id,
            Some(&pubsub.database.to_string()),
            Some("Redis Pub/Sub"),
        ),
        TabKind::MongoCli(cli) => connection_statusbar_context(
            state,
            cli.connection_id,
            Some(&cli.database),
            Some("MongoDB Shell"),
        ),
        TabKind::MongoWorkbench(workbench) => connection_statusbar_context(
            state,
            workbench.connection_id,
            Some(&workbench.database),
            Some(tr("app.statusbar.mongo.workbench").as_ref()),
        ),
        TabKind::CreateTable(create) => {
            let table_kind = if create.is_design() {
                tr("app.statusbar.table.design")
            } else {
                tr("app.statusbar.table.create")
            };
            connection_statusbar_context(
                state,
                create.connection_id,
                create.database.as_deref(),
                Some(table_kind.as_ref()),
            )
        }

        TabKind::UserAdmin(admin) => connection_statusbar_context(
            state,
            admin.connection_id,
            Some(tr("app.user_admin.title").as_ref()),
            None,
        ),
        TabKind::ServerPanel(panel) => connection_statusbar_context(
            state,
            panel.connection_id,
            Some(&panel.database),
            Some(tr("app.server_panel.title").as_ref()),
        ),
        TabKind::RedisServerPanel(panel) => connection_statusbar_context(
            state,
            panel.connection_id,
            Some(&panel.database.to_string()),
            Some(tr("app.redis_server_panel.title").as_ref()),
        ),
        TabKind::MongoServerPanel(panel) => connection_statusbar_context(
            state,
            panel.connection_id,
            Some(&panel.database),
            Some(tr("app.mongo_server_panel.title").as_ref()),
        ),
        TabKind::BackupList(list) => connection_statusbar_context(
            state,
            list.connection_id,
            Some(&list.database),
            Some(tr("app.statusbar.backup_list").as_ref()),
        ),
        TabKind::ErDiagram(er) => connection_statusbar_context(
            state,
            er.connection_id,
            Some(&er.database),
            Some(tr("app.statusbar.er_diagram").as_ref()),
        ),
        TabKind::MongoCollection(collection) => connection_statusbar_context(
            state,
            collection.object.connection_id,
            collection.object.database.as_deref(),
            Some(tr("app.statusbar.mongo.collection").as_ref()),
        ),
        TabKind::Settings(_) => None,
        TabKind::AiChat { .. } => None,
        TabKind::HttpRequest(_) | TabKind::WebSocket(_) => None,
    }
}

fn object_path_statusbar_context(
    state: &AppState,
    path: &ObjectPath,
    include_object: bool,
) -> Option<String> {
    connection_statusbar_context(
        state,
        path.connection_id,
        path.database.as_deref(),
        include_object.then_some(path.name.as_str()),
    )
}

fn connection_statusbar_context(
    state: &AppState,
    connection_id: ConnectionId,
    database: Option<&str>,
    object: Option<&str>,
) -> Option<String> {
    let connection = state
        .connections
        .iter()
        .find(|connection| connection.config.id == connection_id)?;
    let mut parts = vec![connection.config.name.as_str()];
    if let Some(database) = database.filter(|database| !database.is_empty()) {
        parts.push(database);
    }
    if let Some(object) = object.filter(|object| !object.is_empty()) {
        parts.push(object);
    }
    Some(parts.join(" / "))
}

#[cfg(test)]
mod statusbar_rows_tests {
    use super::*;

    fn page(offset: u64, rows: usize, has_more: bool) -> DataPage {
        DataPage {
            columns: Vec::new(),
            rows: (0..rows).map(|_| Row { values: Vec::new() }).collect(),
            offset,
            limit: 200,
            has_more,
            incomplete: None,
        }
    }

    /// 正序中间页报绝对行号区间，末页才把累计值当总行数。
    #[test]
    fn forward_page_reports_range_then_total_at_end() {
        assert_eq!(data_page_status_rows(&page(200, 50, true), false), PageStatusRows::Range(201, 250));
        assert_eq!(data_page_status_rows(&page(200, 50, false), false), PageStatusRows::Total(250));
    }

    /// 倒推页不知道绝对位置，只能报本页行数；截断页同理。
    #[test]
    fn reverse_and_truncated_pages_report_count_only() {
        assert_eq!(data_page_status_rows(&page(0, 50, true), true), PageStatusRows::Count(50));

        let mut truncated = page(200, 50, true);
        truncated.incomplete = Some(fluxdb_core::PageIncomplete {
            reason: "memory budget".into(),
        });
        assert_eq!(data_page_status_rows(&truncated, false), PageStatusRows::Count(50));
    }
}

#[cfg(test)]
mod cell_value_length_tests {
    use super::*;

    /// 大字段长度必须直接给出完整内容的大小，而不是预览的字符数：
    /// 详情面板靠它告诉用户「看到的是片段」。
    #[test]
    fn large_value_reports_full_length_not_preview_length() {
        let value = CellValue::LargeValue(fluxdb_core::LargeCellValue {
            content_id: "opaque-id".into(),
            kind: fluxdb_core::LargeValueKind::Text,
            byte_length: Some(8 * 1024 * 1024),
            preview: "预览".into(),
            preview_truncated: true,
        });
        assert_eq!(cell_value_length(&value), 8 * 1024 * 1024);
    }

    #[test]
    fn text_length_counts_chars_without_building_a_label() {
        assert_eq!(cell_value_length(&CellValue::Text("汉字abc".into())), 5);
        assert_eq!(cell_value_length(&CellValue::Null), 0);
    }
}
