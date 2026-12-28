// 设置 - API 环境（HTTP 环境变量）。
//
// 变量用「变量名 / 值」表格编辑，实时写进设置草稿。

/// 环境管理侧栏分组。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HttpEnvSidebarSection {
    GlobalParams,
    Network,
    Cookies,
    Environments,
}

/// 全局参数表格行；文本以输入框为准，保存时统一回写。
struct HttpGlobalParamRow {
    key: usize,
    kind: HttpGlobalParamKind,
    enabled: bool,
    name_input: Entity<InputState>,
    value_input: Entity<InputState>,
    description_input: Entity<InputState>,
}

/// 环境变量表格行。
///
/// `key` 稳定标识，行增删后仍能定位；`last_name` 用于改名时同步设置草稿里的变量。
struct HttpEnvVarRow {
    key: usize,
    last_name: String,
    name_input: Entity<InputState>,
    value_input: Entity<InputState>,
}

fn http_env_sidebar_item(
    target: HttpEnvSidebarSection,
    badge: &'static str,
    label: SharedString,
    selected: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Stateful<Div> {
    let badge_bg = hsla(
        258. / 360.,
        0.55,
        0.62,
        if colors.is_dark { 0.22 } else { 0.14 },
    );
    let badge_fg = hsla(
        258. / 360.,
        0.62,
        if colors.is_dark { 0.78 } else { 0.45 },
        1.,
    );
    let selector = match target {
        HttpEnvSidebarSection::GlobalParams => "http-env-sidebar:global-params",
        HttpEnvSidebarSection::Network => "http-env-sidebar:network",
        HttpEnvSidebarSection::Cookies => "http-env-sidebar:cookies",
        HttpEnvSidebarSection::Environments => "http-env-sidebar:environments",
    };
    let surface_key = agent_surface::register_surface_button(
        selector,
        label.clone(),
        true,
        move |this, _, cx| {
            this.http_env_sidebar = target;
            // 离开 Cookies 分区即取消清空确认，避免稍后误触直接清空。
            if target != HttpEnvSidebarSection::Cookies {
                this.http_cookies_clear_armed = false;
            }
            cx.notify();
        },
        cx,
    );
    div()
        .id(SharedString::from(selector))
        .debug_selector(move || selector.to_string())
        .h(px(34.))
        .px_2()
        .rounded(colors.radius)
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .when(selected, |this| this.bg(colors.tree_selected))
        .when(!selected, |this| {
            this.hover(move |style| style.bg(colors.hover))
        })
        .child(
            div()
                .size(px(20.))
                .flex_none()
                .rounded_full()
                .border_1()
                .border_color(badge_fg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui_text_size(10.5))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(badge_fg)
                .bg(badge_bg)
                .child(badge),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(13.))
                .text_color(if selected { colors.text } else { colors.muted })
                .child(label),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                this.run_surface_handler(
                    &surface_key,
                    &serde_json::Value::Null,
                    window,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
}

fn settings_http_environments_panel(
    draft: &Settings,
    selected: Option<String>,
    active_env: Option<&str>,
    rows: &[HttpEnvVarRow],
    inputs: (Entity<InputState>, Entity<InputState>),
    sidebar_section: HttpEnvSidebarSection,
    param_tab: HttpGlobalParamKind,
    param_rows: &[HttpGlobalParamRow],
    network_inputs: HttpNetworkInputs,
    cookies: &[fluxdb_core::HttpCookie],
    cookie_filter_input: &Entity<InputState>,
    cookies_clear_armed: bool,
    colors: UiColors,
    window: &mut Window,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let selected = selected.filter(|id| draft.http_environments.iter().any(|env| &env.id == id));

    // 环境名首字徽标：与顶部环境选择器同款，扫一眼能区分环境。
    let badge_bg = hsla(
        258. / 360.,
        0.55,
        0.62,
        if colors.is_dark { 0.22 } else { 0.14 },
    );
    let badge_fg = hsla(
        258. / 360.,
        0.62,
        if colors.is_dark { 0.78 } else { 0.45 },
        1.,
    );

    let mut list = div()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scrollbar()
        .px_2()
        .flex()
        .flex_col()
        .gap_0p5();
    for env in &draft.http_environments {
        let id = env.id.clone();
        let selected_here = selected.as_deref() == Some(env.id.as_str());
        let is_active = active_env == Some(env.id.as_str());
        let badge = env.name.chars().next().unwrap_or('?').to_string();
        list = list.child(
            div()
                .id(SharedString::from(format!("http-env-item-{id}")))
                // 无头端到端用例按环境 id 点击列表行。
                .debug_selector({
                    let selector = format!("http-env-item:{id}");
                    move || selector.clone()
                })
                .h(px(34.))
                .px_2()
                .rounded(colors.radius)
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .when(selected_here, |this| this.bg(colors.tree_selected))
                .when(!selected_here, |this| {
                    this.hover(move |style| style.bg(colors.hover))
                })
                .child(
                    div()
                        .size(px(20.))
                        .flex_none()
                        .rounded(colors.radius * 0.5)
                        .bg(badge_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(ui_text_size(11.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(badge_fg)
                        .child(badge),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(13.))
                        .text_color(if selected_here {
                            colors.text
                        } else {
                            colors.muted
                        })
                        .child(env.name.clone()),
                )
                .when(is_active, |this| {
                    this.child(app_icon(AppIcon::Check, 13., colors.info))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.http_env_sidebar = HttpEnvSidebarSection::Environments;
                        if this.http_env_select(id.clone(), window, cx).is_ok() {
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }),
                ),
        );
    }

    let sidebar = div()
        .w(px(220.))
        .flex_none()
        .h_full()
        .border_r_1()
        .border_color(colors.border)
        .bg(colors.panel_alt)
        .flex()
        .flex_col()
        .child(
            div()
                .px_4()
                .pt_3()
                .pb_1()
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.muted)
                .child(tr("app.http.env.general")),
        )
        .child(
            div()
                .px_2()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(http_env_sidebar_item(
                    HttpEnvSidebarSection::GlobalParams,
                    "P",
                    tr("app.http.env.global_params"),
                    sidebar_section == HttpEnvSidebarSection::GlobalParams,
                    colors,
                    cx,
                ))
                .child(http_env_sidebar_item(
                    HttpEnvSidebarSection::Network,
                    "N",
                    tr("app.http.env.network"),
                    sidebar_section == HttpEnvSidebarSection::Network,
                    colors,
                    cx,
                ))
                .child(http_env_sidebar_item(
                    HttpEnvSidebarSection::Cookies,
                    "C",
                    tr("app.http.cookies"),
                    sidebar_section == HttpEnvSidebarSection::Cookies,
                    colors,
                    cx,
                )),
        )
        .child(
            div()
                .px_4()
                .pt_3()
                .pb_2()
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(colors.muted)
                .child(tr("app.http.env.label")),
        )
        .child(list)
        .child(
            div()
                .p_2()
                .border_t_1()
                .border_color(colors.border_soft)
                .child(
                    div()
                        .id("http-env-add")
                        .debug_selector(|| "http-env-add".into())
                        .h(px(32.))
                        .px_2()
                        .rounded(colors.radius)
                        .flex()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .child(app_icon(AppIcon::Plus, 13., colors.muted))
                        .child(
                            div()
                                .text_size(ui_text_size(12.5))
                                .text_color(colors.muted)
                                .child(tr("app.http.env.add")),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.http_env_add(window, cx);
                                cx.stop_propagation();
                            }),
                        ),
                ),
        );

    let editor = match sidebar_section {
        HttpEnvSidebarSection::GlobalParams => {
            http_global_params_form(param_tab, param_rows, colors, cx)
        }
        HttpEnvSidebarSection::Network => {
            http_network_settings_form(&draft.http_network, &network_inputs, colors, window, cx)
        }
        HttpEnvSidebarSection::Cookies => http_cookies_settings_form(
            cookies,
            cookie_filter_input,
            cookies_clear_armed,
            colors,
            cx,
        ),
        HttpEnvSidebarSection::Environments => {
            match selected.as_ref().and_then(|id| {
                draft
                    .http_environments
                    .iter()
                    .find(|env| &env.id == id)
                    .cloned()
            }) {
                Some(env) => http_env_editor_form(env, rows, inputs, colors, cx),
                None => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(ui_text_size(13.))
                    .text_color(colors.muted)
                    .child(tr("app.http.env.empty")),
            }
        }
    };

    div()
        .flex()
        .flex_1()
        .min_h(px(520.))
        .child(sidebar)
        .child(div().flex_1().min_w(px(0.)).flex().flex_col().child(editor))
}

fn http_network_setting_row(
    label: SharedString,
    help: SharedString,
    control: impl IntoElement,
    colors: UiColors,
) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_6()
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .text_color(colors.text)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(help),
                ),
        )
        .child(div().flex_none().child(control))
}

/// 全局网络配置：所有勾选「使用全局网络配置」的请求共用。
fn http_network_settings_form(
    settings: &fluxdb_core::HttpTransportSettings,
    inputs: &HttpNetworkInputs,
    colors: UiColors,
    window: &mut Window,
    cx: &mut Context<NavicatMain>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .px_6()
        .pt_4()
        .pb_4()
        .gap_4()
        .child(
            div()
                .text_size(ui_text_size(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(tr("app.http.env.network")),
        )
        .child(
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(tr("app.http.env.network_help")),
        )
        .child(http_network_settings_rows(settings, inputs, colors, window, cx))
}

fn http_network_settings_rows(
    settings: &fluxdb_core::HttpTransportSettings,
    inputs: &HttpNetworkInputs,
    colors: UiColors,
    window: &mut Window,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let timeout_expected = (settings.timeout_ms / 1000).to_string();
    agent_surface::sync_surface_input_value(
        &inputs.timeout,
        &timeout_expected,
        None,
        window,
        cx,
    );
    let timeout_for_set = inputs.timeout.clone();
    let timeout_field = agent_surface::surface_input(
        "global-network-timeout-input",
        tr("app.http.settings_timeout"),
        inputs.timeout.clone(),
        true,
        8,
        move |this, text, window, cx| {
            let Ok(seconds) = text.trim().parse::<u64>() else {
                timeout_for_set.update(cx, |input, cx| {
                    input.set_value(timeout_expected.clone(), window, cx)
                });
                return;
            };
            this.settings_editor_draft.http_network.timeout_ms = seconds.min(86_400) * 1000;
            this.sync_settings_tab_dirty();
            cx.notify();
        },
        cx,
    )
    .small()
    .w(px(120.));
    agent_surface::sync_surface_input_value(
        &inputs.proxy,
        &settings.proxy_url,
        None,
        window,
        cx,
    );
    let proxy_field = agent_surface::surface_input_with_marks(
        "global-network-proxy-input",
        tr("app.http.settings_proxy"),
        inputs.proxy.clone(),
        true,
        agent_surface::SemanticMarks::secret(),
        2048,
        |this, text, _window, cx| {
            this.settings_editor_draft.http_network.proxy_url = text.trim().to_string();
            this.sync_settings_tab_dirty();
            cx.notify();
        },
        cx,
    )
    .small()
    .w(px(320.));
    agent_surface::sync_surface_input_value(
        &inputs.cert,
        &settings.client_cert_path,
        None,
        window,
        cx,
    );
    let cert_field = agent_surface::surface_input(
        "global-network-client-cert-input",
        tr("app.http.settings_client_cert"),
        inputs.cert.clone(),
        true,
        2048,
        |this, text, _window, cx| {
            this.settings_editor_draft.http_network.client_cert_path = text.trim().to_string();
            this.sync_settings_tab_dirty();
            cx.notify();
        },
        cx,
    )
    .small()
    .w(px(320.));
    agent_surface::sync_surface_input_value(
        &inputs.key,
        &settings.client_key_path,
        None,
        window,
        cx,
    );
    let key_field = agent_surface::surface_input(
        "global-network-client-key-input",
        tr("app.http.settings_client_key"),
        inputs.key.clone(),
        true,
        2048,
        |this, text, _window, cx| {
            this.settings_editor_draft.http_network.client_key_path = text.trim().to_string();
            this.sync_settings_tab_dirty();
            cx.notify();
        },
        cx,
    )
    .small()
    .w(px(320.));
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(http_network_setting_row(
            tr("app.http.settings_timeout"),
            tr("app.http.settings_timeout_help"),
            timeout_field,
            colors,
        ))
        .child(http_network_setting_row(
            tr("app.http.settings_proxy"),
            tr("app.http.settings_proxy_help"),
            proxy_field,
            colors,
        ))
        .child(http_network_setting_row(
            tr("app.http.settings_client_cert"),
            tr("app.http.settings_client_cert_help"),
            cert_field,
            colors,
        ))
        .child(http_network_setting_row(
            tr("app.http.settings_client_key"),
            tr("app.http.settings_client_key_help"),
            key_field,
            colors,
        ))
        .child(http_network_setting_row(
            tr("app.http.settings_follow_redirects"),
            tr("app.http.settings_follow_redirects_help"),
            agent_surface::surface_switch(
                "global-network-follow-redirects",
                tr("app.http.settings_follow_redirects"),
                settings.follow_redirects,
                true,
                |this, checked, _, cx| {
                    this.settings_editor_draft.http_network.follow_redirects = checked;
                    this.sync_settings_tab_dirty();
                    cx.notify();
                },
                cx,
            )
            .small()
            .color(colors.success),
            colors,
        ))
        .child(http_network_setting_row(
            tr("app.http.settings_verify_tls"),
            tr("app.http.settings_verify_tls_help"),
            agent_surface::surface_switch(
                "global-network-verify-tls",
                tr("app.http.settings_verify_tls"),
                settings.verify_tls,
                true,
                |this, checked, _, cx| {
                    this.settings_editor_draft.http_network.verify_tls = checked;
                    this.sync_settings_tab_dirty();
                    cx.notify();
                },
                cx,
            )
            .small()
            .color(colors.success),
            colors,
        ))
        .child(http_network_setting_row(
            tr("app.http.settings_cookie_jar"),
            tr("app.http.settings_cookie_jar_help"),
            agent_surface::surface_switch(
                "global-network-cookie-jar",
                tr("app.http.settings_cookie_jar"),
                settings.use_cookie_jar,
                true,
                |this, checked, _, cx| {
                    this.settings_editor_draft.http_network.use_cookie_jar = checked;
                    this.sync_settings_tab_dirty();
                    cx.notify();
                },
                cx,
            )
            .small()
            .color(colors.success),
            colors,
        ))
}

/// Cookie jar 管理：全局共享，对所有启用 Cookie jar 的请求生效。
fn http_cookies_settings_form(
    cookies: &[fluxdb_core::HttpCookie],
    filter_input: &Entity<InputState>,
    clear_armed: bool,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let filter = filter_input.read(cx).value().trim().to_ascii_lowercase();
    let visible: Vec<&fluxdb_core::HttpCookie> = cookies
        .iter()
        .filter(|cookie| {
            filter.is_empty()
                || cookie.domain.to_ascii_lowercase().contains(&filter)
                || cookie.name.to_ascii_lowercase().contains(&filter)
        })
        .collect();
    let count_label = tr("app.http.cookie_count")
        .replace("%{count}", &cookies.len().to_string());
    let visible_is_empty = visible.is_empty();
    let expiry = |cookie: &fluxdb_core::HttpCookie| -> String {
        if cookie.expires_at_ms == 0 {
            return tr("app.http.cookie_session").to_string();
        }
        i64::try_from(cookie.expires_at_ms)
            .ok()
            .and_then(chrono::DateTime::from_timestamp_millis)
            .map(|dt| {
                dt.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    };
    let header_cell = |label: SharedString, width: f32| {
        div()
            .when(width > 0., |this| this.w(px(width)).flex_none())
            .when(width <= 0., |this| this.flex_1().min_w(px(0.)))
            .h_full()
            .px_3()
            .flex()
            .items_center()
            .border_r_1()
            .border_color(colors.border_soft)
            .child(label)
    };

    let mut rows = div().flex().flex_col();
    for cookie in visible.iter().copied() {
        let cookie_id = cookie.id.clone();
        let edit_cookie = cookie.clone();
        let delete_id = cookie.id.clone();
        let cell = |content: Div, width: f32| {
            content
                .when(width > 0., |this| this.w(px(width)).flex_none())
                .when(width <= 0., |this| this.flex_1().min_w(px(0.)))
                .h_full()
                .px_3()
                .flex()
                .items_center()
                .border_r_1()
                .border_color(colors.border_soft)
        };
        rows = rows.child(
            div()
                .id(SharedString::from(format!("http-cookie-row-{cookie_id}")))
                .debug_selector({
                    let selector = format!("http-cookie-row:{cookie_id}");
                    move || selector.clone()
                })
                .h(px(36.))
                .flex()
                .items_center()
                .border_t_1()
                .border_color(colors.border_soft)
                .bg(colors.input_bg)
                .hover(move |style| style.bg(colors.hover))
                .child(cell(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(12.))
                        .child(cookie.domain.clone()),
                    160.,
                ))
                .child(cell(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(cookie.path.clone()),
                    70.,
                ))
                .child(cell(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(12.))
                        .child(cookie.name.clone()),
                    110.,
                ))
                .child(cell(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        // 值可能含会话凭据，默认只显示掩码；编辑弹框内才展开。
                        .child("••••••"),
                    0.,
                ))
                .child(cell(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(11.5))
                        .text_color(colors.muted)
                        .child(expiry(cookie)),
                    120.,
                ))
                .child(cell(
                    div().when(cookie.secure, |this| {
                        this.child(app_icon(AppIcon::Check, 13., colors.success))
                    }),
                    56.,
                ))
                .child(
                    div()
                        .w(px(64.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap_1()
                        .child(
                            div()
                                .debug_selector({
                                    let selector = format!("http-cookie-edit:{cookie_id}");
                                    move || selector.clone()
                                })
                                .size(px(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .rounded(colors.radius)
                                .hover(move |style| style.bg(colors.hover))
                                .child(app_icon(AppIcon::Edit, 13., colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        this.http_cookie_edit_open(
                                            Some(edit_cookie.clone()),
                                            window,
                                            cx,
                                        );
                                        cx.stop_propagation();
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector({
                                    let selector = format!("http-cookie-delete:{delete_id}");
                                    move || selector.clone()
                                })
                                .size(px(24.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .rounded(colors.radius)
                                .hover(move |style| style.bg(colors.hover))
                                .child(app_icon(AppIcon::Trash, 13., colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.delete_http_cookie(&delete_id, cx);
                                        cx.stop_propagation();
                                    }),
                                ),
                        ),
                ),
        );
    }

    let table = div()
        .flex_1()
        .w_full()
        .min_w(px(0.))
        .min_h(px(200.))
        .rounded(colors.radius)
        .border_1()
        .border_color(colors.border)
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(32.))
                .flex_none()
                .flex()
                .items_center()
                .bg(colors.panel_alt)
                .border_b_1()
                .border_color(colors.border_soft)
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(header_cell(tr("app.http.cookie_domain"), 160.))
                .child(header_cell(tr("app.http.cookie_path"), 70.))
                .child(header_cell(tr("app.http.cookie_name"), 110.))
                .child(header_cell(tr("app.http.cookie_value"), 0.))
                .child(header_cell(tr("app.http.cookie_expires"), 120.))
                .child(header_cell(tr("app.http.cookie_secure"), 56.))
                .child(header_cell(tr("app.http.cookie_actions"), 64.)),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scrollbar()
                .flex()
                .flex_col()
                .child(rows)
                .when(visible_is_empty, |this| {
                    this.child(
                        div()
                            .p_4()
                            .text_size(ui_text_size(12.))
                            .text_color(colors.muted)
                            .child(if cookies.is_empty() {
                                tr("app.http.cookies_jar_empty")
                            } else {
                                tr("app.http.cookie_no_match")
                            }),
                    )
                }),
        );

    div()
        .debug_selector(|| "http-cookies-settings".into())
        .flex()
        .flex_col()
        .flex_1()
        .w_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .px_6()
        .pt_4()
        .pb_4()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(ui_text_size(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(tr("app.http.cookies")),
                )
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(count_label),
                ),
        )
        .child(
            div()
                .text_size(ui_text_size(11.))
                .text_color(colors.muted)
                .child(tr("app.http.cookie_jar_help")),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "http-cookies-filter".into())
                        .w(px(260.))
                        .child(Input::new(filter_input).small()),
                )
                .child(div().flex_1())
                .child(
                    agent_surface::surface_button(
                        "http-cookie-add",
                        tr("app.http.cookie_add"),
                        |this, window, cx| {
                            this.http_cookie_edit_open(None, window, cx);
                            cx.stop_propagation();
                        },
                        cx,
                    )
                    .debug_selector(|| "http-cookie-add".into())
                    .small()
                    .primary(),
                )
                .when(!cookies.is_empty(), |this| {
                    this.child(
                        Button::new("http-cookie-clear")
                            .debug_selector(|| {
                                if clear_armed {
                                    "http-cookie-clear-confirm".to_string()
                                } else {
                                    "http-cookie-clear".to_string()
                                }
                            })
                            .label(if clear_armed {
                                tr("app.http.cookie_clear_confirm")
                            } else {
                                tr("app.http.cookie_clear")
                            })
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.arm_or_clear_http_cookies(cx);
                                cx.stop_propagation();
                            })),
                    )
                }),
        )
        .child(table)
}

fn http_env_editor_form(
    env: HttpEnvironment,
    rows: &[HttpEnvVarRow],
    inputs: (Entity<InputState>, Entity<InputState>),
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    // 输入框实体必须由渲染期参数传入：渲染中再读自身实体（cx.entity().read）
    // 会触发 GPUI 双重租借 panic。
    let (name_input, base_input) = inputs;

    let id = env.id.clone();
    let env_id = env.id.clone();
    let add_id = "http-env-add-var";

    let mut table_rows = div().flex().flex_col();
    for (index, row) in rows.iter().enumerate() {
        let row_key = row.key;
        let name_input = row.name_input.clone();
        let value_input = row.value_input.clone();
        let env_for_delete = env_id.clone();
        table_rows = table_rows.child(
            div()
                .id(SharedString::from(format!(
                    "http-env-row-{}-{}",
                    env_id, row_key
                )))
                .debug_selector({
                    let selector = format!("http-env-row:{env_id}:{row_key}");
                    move || selector.clone()
                })
                .h(px(36.))
                .flex()
                .items_center()
                .border_t_1()
                .border_color(colors.border_soft)
                .bg(colors.input_bg)
                .hover(move |style| style.bg(colors.hover))
                .child(
                    div()
                        .w(px(220.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .debug_selector({
                                    let selector = format!("http-env-var-name:{env_id}:{index}");
                                    move || selector.clone()
                                })
                                .child(
                                    Input::new(&name_input)
                                        .h(px(30.))
                                        .border_0()
                                        .bg(gpui::transparent_black()),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .flex()
                        .items_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .debug_selector({
                                    let selector = format!("http-env-var-value:{env_id}:{index}");
                                    move || selector.clone()
                                })
                                .child(
                                    Input::new(&value_input)
                                        .h(px(30.))
                                        .border_0()
                                        .bg(gpui::transparent_black()),
                                ),
                        ),
                )
                .child(
                    div()
                        .w(px(40.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .child(app_icon(AppIcon::Trash, 13., colors.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.http_env_row_delete(env_for_delete.clone(), row_key, cx);
                                cx.stop_propagation();
                            }),
                        ),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .px_6()
        .pt_4()
        .pb_4()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(Input::new(&name_input).h(px(36.))),
                )
                .child(
                    query_toolbar_icon_button(
                        tr("app.http.env.delete"),
                        AppIcon::Trash,
                        true,
                        false,
                        gpui::rgb(0xff5c5c),
                        colors,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.http_env_delete(id.clone(), window, cx);
                            cx.stop_propagation();
                        }),
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(tr("app.http.env.base_url")),
                )
                .child(Input::new(&base_input).h(px(32.))),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(200.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .overflow_hidden()
                .flex()
                .flex_col()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .h(px(32.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .bg(colors.panel_alt)
                        .border_b_1()
                        .border_color(colors.border_soft)
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(
                            div()
                                .w(px(220.))
                                .flex_none()
                                .h_full()
                                .px_3()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(tr("app.http.env.var_name")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .px_3()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(tr("app.http.env.var_value")),
                        )
                        .child(div().w(px(40.)).flex_none()),
                )
                // 行区不撑满：添加行紧跟在最后一行下面，与 Params 表格一致。
                .child(table_rows)
                .child(
                    div()
                        .id(SharedString::from(format!("http-env-add-row-{add_id}")))
                        .debug_selector(move || add_id.to_string())
                        .h(px(34.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(colors.border_soft)
                        .bg(colors.panel_alt)
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.http_env_add_row(env_id.clone(), window, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .w(px(220.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .px_3()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(tr("app.http.env.add_var")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .border_r_1()
                                .border_color(colors.border_soft),
                        )
                        .child(div().w(px(40.)).flex_none().h_full()),
                ),
        )
}

fn http_global_params_form(
    tab: HttpGlobalParamKind,
    rows: &[HttpGlobalParamRow],
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let tab_kinds = [
        HttpGlobalParamKind::Header,
        HttpGlobalParamKind::Cookie,
        HttpGlobalParamKind::Query,
        HttpGlobalParamKind::Body,
    ];
    let tab_labels: Vec<SharedString> = ["Header", "Cookie", "Query", "Body"]
        .into_iter()
        .map(SharedString::from)
        .collect();
    let selected_index = tab_kinds
        .iter()
        .position(|kind| *kind == tab)
        .unwrap_or(0);
    let tab_keys = agent_surface::register_surface_tabs(
        "http-global-param-tabs",
        &tab_labels,
        selected_index,
        true,
        move |this, index, _, cx| {
            let Some(kind) = tab_kinds.get(index).copied() else {
                return;
            };
            this.http_global_param_tab = kind;
            cx.notify();
        },
        cx,
    );
    let tab_button = |kind: HttpGlobalParamKind, label: &'static str, key: String| {
        let selected = tab == kind;
        div()
            .id(SharedString::from(format!(
                "http-global-param-tab-{}",
                kind.as_str()
            )))
            .debug_selector(move || format!("http-global-param-tab:{}", kind.as_str()))
            .h(px(32.))
            .px_3()
            .flex()
            .items_center()
            .cursor_pointer()
            .border_b_2()
            .text_size(ui_text_size(12.5))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .when(selected, |this| {
                this.border_color(colors.info).text_color(colors.text)
            })
            .when(!selected, |this| {
                this.border_color(gpui::transparent_black())
                    .text_color(colors.muted)
                    .hover(move |style| style.text_color(colors.text))
            })
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.run_surface_handler(
                        &key,
                        &serde_json::Value::Null,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }),
            )
    };

    let mut table_rows = div().flex().flex_col();
    for (index, row) in rows.iter().enumerate().filter(|(_, row)| row.kind == tab) {
        let row_key = row.key;
        let enabled = row.enabled;
        let name_input = row.name_input.clone();
        let value_input = row.value_input.clone();
        let description_input = row.description_input.clone();
        table_rows = table_rows.child(
            div()
                .id(SharedString::from(format!(
                    "http-global-param-row-{row_key}"
                )))
                .debug_selector({
                    let selector = format!("http-global-param-row:{row_key}");
                    move || selector.clone()
                })
                .h(px(36.))
                .flex()
                .items_center()
                .border_t_1()
                .border_color(colors.border_soft)
                .bg(colors.input_bg)
                .hover(move |style| style.bg(colors.hover))
                .child(
                    div()
                        .w(px(200.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .debug_selector({
                                    let selector = format!("http-global-param-name:{index}");
                                    move || selector.clone()
                                })
                                .child(
                                    Input::new(&name_input)
                                        .h(px(30.))
                                        .border_0()
                                        .bg(gpui::transparent_black()),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .h_full()
                        .flex()
                        .items_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .debug_selector({
                                    let selector = format!("http-global-param-value:{index}");
                                    move || selector.clone()
                                })
                                .child(
                                    Input::new(&value_input)
                                        .h(px(30.))
                                        .border_0()
                                        .bg(gpui::transparent_black()),
                                ),
                        ),
                )
                .child(
                    div()
                        .w(px(72.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(
                            Checkbox::new(SharedString::from(format!(
                                "http-global-param-enabled-{row_key}"
                            )))
                            .checked(enabled)
                            .on_click(cx.listener(
                                move |this, checked, _, cx| {
                                    this.http_global_param_toggle(row_key, *checked, cx);
                                },
                            )),
                        ),
                )
                .child(
                    div()
                        .w(px(180.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .border_r_1()
                        .border_color(colors.border_soft)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .debug_selector({
                                    let selector = format!("http-global-param-desc:{index}");
                                    move || selector.clone()
                                })
                                .child(
                                    Input::new(&description_input)
                                        .h(px(30.))
                                        .border_0()
                                        .bg(gpui::transparent_black()),
                                ),
                        ),
                )
                .child(
                    div()
                        .w(px(40.))
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .child(app_icon(AppIcon::Trash, 13., colors.muted))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.http_global_param_delete(row_key, cx);
                                cx.stop_propagation();
                            }),
                        ),
                ),
        );
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .px_6()
        .pt_4()
        .pb_4()
        .gap_3()
        .child(
            div()
                .text_size(ui_text_size(15.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(tr("app.http.env.global_params")),
        )
        .child(
            div()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(colors.border)
                .child(tab_button(
                    HttpGlobalParamKind::Header,
                    "Header",
                    tab_keys[0].to_string(),
                ))
                .child(tab_button(
                    HttpGlobalParamKind::Cookie,
                    "Cookie",
                    tab_keys[1].to_string(),
                ))
                .child(tab_button(
                    HttpGlobalParamKind::Query,
                    "Query",
                    tab_keys[2].to_string(),
                ))
                .child(tab_button(
                    HttpGlobalParamKind::Body,
                    "Body",
                    tab_keys[3].to_string(),
                )),
        )
        .child(
            div()
                .flex_1()
                .min_h(px(200.))
                .rounded(colors.radius)
                .border_1()
                .border_color(colors.border)
                .overflow_hidden()
                .flex()
                .flex_col()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .h(px(32.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .bg(colors.panel_alt)
                        .border_b_1()
                        .border_color(colors.border_soft)
                        .text_size(ui_text_size(11.))
                        .text_color(colors.muted)
                        .child(
                            div()
                                .w(px(200.))
                                .flex_none()
                                .h_full()
                                .px_3()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(tr("app.http.env.param_name")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .px_3()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(tr("app.http.env.var_value")),
                        )
                        .child(
                            div()
                                .w(px(72.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(tr("app.http.env.param_enabled")),
                        )
                        .child(
                            div()
                                .w(px(180.))
                                .flex_none()
                                .h_full()
                                .px_3()
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .child(tr("app.http.env.param_description")),
                        )
                        .child(div().w(px(40.)).flex_none()),
                )
                .child(table_rows)
                .child(
                    div()
                        .id("http-global-param-add")
                        .debug_selector(|| "http-global-param-add".into())
                        .h(px(34.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(colors.border_soft)
                        .bg(colors.panel_alt)
                        .cursor_pointer()
                        .hover(move |style| style.bg(colors.hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.http_global_param_add(window, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .w(px(200.))
                                .flex_none()
                                .h_full()
                                .flex()
                                .items_center()
                                .px_3()
                                .border_r_1()
                                .border_color(colors.border_soft)
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted)
                                .child(tr("app.http.env.add_param")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .h_full()
                                .border_r_1()
                                .border_color(colors.border_soft),
                        )
                        .child(div().w(px(72.)).flex_none().h_full())
                        .child(div().w(px(180.)).flex_none().h_full())
                        .child(div().w(px(40.)).flex_none().h_full()),
                ),
        )
}

impl NavicatMain {
    /// 切换当前生效环境：同时更新运行时状态并写盘，重启后保持选中。
    ///
    /// 只持久化环境 id；变量内容仍留在 Settings 的环境列表里，这里不碰。
    fn set_http_active_environment(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_active_environment = id.clone();
        let mut settings = self.controller.state().settings.clone();
        settings.http_active_environment_id = id;
        let _ = self.controller.dispatch(AppCommand::SaveSettings(settings));
        let _ = self
            .storage
            .save_settings(&self.controller.state().settings);
        self.sync_http_host_inputs_to_active_env(window, cx);
        cx.notify();
    }

    /// 按内存列表重建全局参数表格。
    fn http_globals_load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.http_global_param_rows.clear();
        self._http_global_param_subscriptions.clear();
        for param in self.http_global_params.clone() {
            self.push_global_param_row(param, window, cx);
        }
        self.http_globals_loaded = true;
        self.http_globals_dirty = false;
        cx.notify();
    }

    fn http_globals_ensure_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.http_globals_loaded {
            self.http_globals_load(window, cx);
        }
    }

    fn push_global_param_row(
        &mut self,
        param: HttpGlobalParam,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_global_param_seq += 1;
        let key = self.http_global_param_seq;
        let name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("app.http.env.param_name")));
        name_input.update(cx, |input, cx| {
            input.set_value(param.name.clone(), window, cx)
        });
        let value_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.env.var_value_placeholder"))
        });
        value_input.update(cx, |input, cx| {
            input.set_value(param.value.clone(), window, cx)
        });
        let description_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.env.param_description"))
        });
        description_input.update(cx, |input, cx| {
            input.set_value(param.description.clone(), window, cx)
        });

        let mut subscriptions = Vec::new();
        for input in [&name_input, &value_input, &description_input] {
            subscriptions.push(cx.subscribe(
                input,
                |this: &mut NavicatMain, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.http_globals_dirty = true;
                        cx.notify();
                    }
                },
            ));
        }
        self._http_global_param_subscriptions.extend(subscriptions);
        self.http_global_param_rows.push(HttpGlobalParamRow {
            key,
            kind: param.kind,
            enabled: param.enabled,
            name_input,
            value_input,
            description_input,
        });
    }

    fn http_global_param_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.http_global_param_tab;
        self.push_global_param_row(
            HttpGlobalParam {
                kind,
                ..HttpGlobalParam::default()
            },
            window,
            cx,
        );
        self.http_globals_dirty = true;
        cx.notify();
    }

    fn http_global_param_delete(&mut self, row_key: usize, cx: &mut Context<Self>) {
        self.http_global_param_rows.retain(|row| row.key != row_key);
        self.http_globals_dirty = true;
        cx.notify();
    }

    fn http_global_param_toggle(&mut self, row_key: usize, enabled: bool, cx: &mut Context<Self>) {
        if let Some(row) = self
            .http_global_param_rows
            .iter_mut()
            .find(|row| row.key == row_key)
        {
            row.enabled = enabled;
            self.http_globals_dirty = true;
            cx.notify();
        }
    }

    /// 把全局参数写回加密存储；空名字行跳过。
    fn http_globals_persist(&mut self, cx: &mut Context<Self>) {
        if !self.http_globals_loaded {
            return;
        }
        let mut params = Vec::new();
        for row in &self.http_global_param_rows {
            let name = row.name_input.read(cx).value().trim().to_string();
            if name.is_empty() {
                continue;
            }
            params.push(HttpGlobalParam {
                kind: row.kind,
                name,
                value: row.value_input.read(cx).value().to_string(),
                enabled: row.enabled,
                description: row.description_input.read(cx).value().to_string(),
            });
        }
        if let Err(error) = self.storage.save_http_global_params(&params) {
            tracing::warn!(%error, "保存 HTTP 全局参数失败");
            self.show_message(tr("app.http.env.save_failed"), AppMessageKind::Warning, cx);
            return;
        }
        self.http_global_params = params;
        self.http_globals_dirty = false;
    }

    fn http_network_inputs(&self) -> HttpNetworkInputs {
        HttpNetworkInputs {
            timeout: self.http_network_timeout_input.clone(),
            proxy: self.http_network_proxy_input.clone(),
            cert: self.http_network_cert_input.clone(),
            key: self.http_network_key_input.clone(),
        }
    }

    /// 用当前草稿回填全局网络输入框；取消编辑或外部设置变更后保持同步。
    fn http_network_load_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let network = self.settings_editor_draft.http_network.clone();
        self.http_network_timeout_input.update(cx, |input, cx| {
            input.set_value((network.timeout_ms / 1000).to_string(), window, cx)
        });
        self.http_network_proxy_input.update(cx, |input, cx| {
            input.set_value(network.proxy_url.clone(), window, cx)
        });
        self.http_network_cert_input.update(cx, |input, cx| {
            input.set_value(network.client_cert_path.clone(), window, cx)
        });
        self.http_network_key_input.update(cx, |input, cx| {
            input.set_value(network.client_key_path.clone(), window, cx)
        });
    }

    /// 进入「API 环境」分区：未选环境时优先当前激活环境，否则选第一个。
    fn http_env_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.http_network_load_inputs(window, cx);
        self.http_globals_ensure_loaded(window, cx);
        let selected = self
            .http_env_selected
            .clone()
            .filter(|id| {
                self.settings_editor_draft
                    .http_environments
                    .iter()
                    .any(|env| &env.id == id)
            })
            .or_else(|| {
                self.http_active_environment
                    .clone()
                    .filter(|id| {
                        self.settings_editor_draft
                            .http_environments
                            .iter()
                            .any(|env| &env.id == id)
                    })
            })
            .or_else(|| {
                self.settings_editor_draft
                    .http_environments
                    .first()
                    .map(|env| env.id.clone())
            });
        if let Some(id) = selected {
            let _ = self.http_env_load(&id, window, cx);
        } else {
            self.http_env_selected = None;
            cx.notify();
        }
    }

    /// 切换环境：回填目标环境。
    fn http_env_select(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ()> {
        if self.http_env_selected.as_deref() == Some(id.as_str()) {
            return Ok(());
        }
        self.http_env_load(&id, window, cx)
    }

    fn http_env_load(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), ()> {
        let Some(env) = self
            .settings_editor_draft
            .http_environments
            .iter()
            .find(|env| env.id == id)
            .cloned()
        else {
            return Err(());
        };
        self.http_env_selected = Some(id.to_string());
        self.http_env_name_input.update(cx, |input, cx| {
            input.set_value(env.name.clone(), window, cx)
        });
        self.http_env_base_input.update(cx, |input, cx| {
            input.set_value(env.base_url.clone(), window, cx)
        });

        // 重建变量表格行：行实体绑定当前环境，切换环境时整体替换。
        self.http_env_rows.remove(id);
        self._http_env_row_subscriptions.remove(id);
        let mut rows = Vec::new();
        let mut subscriptions = Vec::new();
        for var in env.variables {
            self.http_env_row_seq += 1;
            let key = self.http_env_row_seq;
            let initial_value = var.value.clone();
            let name_input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("app.http.env.var_name_placeholder"))
            });
            name_input.update(cx, |input, cx| {
                input.set_value(var.name.clone(), window, cx)
            });
            let value_input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(tr("app.http.env.var_value_placeholder"))
            });
            value_input.update(cx, |input, cx| input.set_value(initial_value, window, cx));

            let env_id_name = id.to_string();
            subscriptions.push(cx.subscribe(
                &name_input,
                move |this: &mut NavicatMain, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.http_env_row_name_changed(env_id_name.clone(), key, value, cx);
                    }
                },
            ));
            let env_id_value = id.to_string();
            subscriptions.push(cx.subscribe(
                &value_input,
                move |this: &mut NavicatMain, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.http_env_row_value_changed(env_id_value.clone(), key, value, cx);
                    }
                },
            ));

            rows.push(HttpEnvVarRow {
                key,
                last_name: var.name,
                name_input,
                value_input,
            });
        }
        self.http_env_rows.insert(id.to_string(), rows);
        self._http_env_row_subscriptions
            .insert(id.to_string(), subscriptions);
        cx.notify();
        Ok(())
    }

    /// 行 key → (设置草稿里的变量下标, 行下标)。
    fn http_env_row_location(&self, env_id: &str, row_key: usize) -> Option<(usize, usize)> {
        let rows = self.http_env_rows.get(env_id)?;
        let row_index = rows.iter().position(|row| row.key == row_key)?;
        let name = rows[row_index].last_name.clone();
        let env = self
            .settings_editor_draft
            .http_environments
            .iter()
            .find(|env| env.id == env_id)?;
        let variable_index = env.variables.iter().position(|var| var.name == name)?;
        Some((variable_index, row_index))
    }

    fn http_env_row_name_changed(
        &mut self,
        env_id: String,
        row_key: usize,
        new_name: String,
        cx: &mut Context<Self>,
    ) {
        let Some((variable_index, row_index)) = self.http_env_row_location(&env_id, row_key) else {
            return;
        };
        if let Some(rows) = self.http_env_rows.get_mut(&env_id) {
            rows[row_index].last_name = new_name.clone();
        }
        if let Some(env) = self
            .settings_editor_draft
            .http_environments
            .iter_mut()
            .find(|env| env.id == env_id)
            && let Some(var) = env.variables.get_mut(variable_index)
        {
            var.name = new_name;
        }
        cx.notify();
    }

    fn http_env_row_value_changed(
        &mut self,
        env_id: String,
        row_key: usize,
        new_value: String,
        cx: &mut Context<Self>,
    ) {
        let Some((variable_index, _)) = self.http_env_row_location(&env_id, row_key) else {
            return;
        };
        if let Some(env) = self
            .settings_editor_draft
            .http_environments
            .iter_mut()
            .find(|env| env.id == env_id)
            && let Some(var) = env.variables.get_mut(variable_index)
        {
            var.value = new_value;
        }
        cx.notify();
    }

    /// 追加一行空变量。
    fn http_env_add_row(&mut self, env_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(env) = self
            .settings_editor_draft
            .http_environments
            .iter_mut()
            .find(|env| env.id == env_id)
        else {
            return;
        };
        env.variables.push(HttpEnvironmentVariable {
            name: String::new(),
            value: String::new(),
        });

        self.http_env_row_seq += 1;
        let key = self.http_env_row_seq;
        let name_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.env.var_name_placeholder"))
        });
        let value_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("app.http.env.var_value_placeholder"))
        });
        let env_id_name = env_id.clone();
        let name_subscription = cx.subscribe(
            &name_input,
            move |this: &mut NavicatMain, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().to_string();
                    this.http_env_row_name_changed(env_id_name.clone(), key, value, cx);
                }
            },
        );
        let env_id_value = env_id.clone();
        let value_subscription = cx.subscribe(
            &value_input,
            move |this: &mut NavicatMain, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().to_string();
                    this.http_env_row_value_changed(env_id_value.clone(), key, value, cx);
                }
            },
        );
        self.http_env_rows
            .entry(env_id.clone())
            .or_default()
            .push(HttpEnvVarRow {
                key,
                last_name: String::new(),
                name_input,
                value_input,
            });
        self._http_env_row_subscriptions
            .entry(env_id)
            .or_default()
            .extend([name_subscription, value_subscription]);
        cx.notify();
    }

    fn http_env_row_delete(&mut self, env_id: String, row_key: usize, cx: &mut Context<Self>) {
        let Some((variable_index, row_index)) = self.http_env_row_location(&env_id, row_key) else {
            return;
        };
        if let Some(rows) = self.http_env_rows.get_mut(&env_id) {
            rows.remove(row_index);
        }
        if let Some(env) = self
            .settings_editor_draft
            .http_environments
            .iter_mut()
            .find(|env| env.id == env_id)
            && variable_index < env.variables.len()
        {
            env.variables.remove(variable_index);
        }
        cx.notify();
    }

    fn http_env_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let base = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        let mut id = format!("env-{base}");
        let mut suffix = 1;
        while self
            .settings_editor_draft
            .http_environments
            .iter()
            .any(|env| env.id == id)
        {
            id = format!("env-{base}-{suffix}");
            suffix += 1;
        }
        self.settings_editor_draft
            .http_environments
            .push(HttpEnvironment {
                id: id.clone(),
                name: tr("app.http.env.new_name").to_string(),
                base_url: String::new(),
                variables: Vec::new(),
            });
        let _ = self.http_env_load(&id, window, cx);
    }

    fn http_env_delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_editor_draft
            .http_environments
            .retain(|env| env.id != id);
        self.http_env_rows.remove(&id);
        self._http_env_row_subscriptions.remove(&id);
        if self.http_active_environment.as_deref() == Some(id.as_str()) {
            self.set_http_active_environment(None, window, cx);
        }
        if self.http_env_selected.as_deref() == Some(id.as_str()) {
            self.http_env_selected = None;
        }
        self.http_env_enter(window, cx);
        cx.notify();
    }

    /// 保存前把表格行回写成设置草稿（跳过空变量名）。
    ///
    /// 行编辑已实时同步；这里兜底处理「先填值后填名」以及删除后的顺序变化。
    fn http_env_commit_rows(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.http_env_selected.clone() else {
            return;
        };
        let Some(rows) = self.http_env_rows.get(&id) else {
            return;
        };
        let variables: Vec<HttpEnvironmentVariable> = rows
            .iter()
            .filter_map(|row| {
                let name = row.name_input.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return None;
                }
                Some(HttpEnvironmentVariable {
                    name,
                    value: row.value_input.read(cx).value().to_string(),
                })
            })
            .collect();
        if let Some(env) = self
            .settings_editor_draft
            .http_environments
            .iter_mut()
            .find(|env| env.id == id)
        {
            env.variables = variables;
        }
    }

    /// 发送时使用的变量表：普通变量取设置，前置 URL 作为内置 `baseUrl` 注入。
    fn http_env_values_for_send(&mut self, id: &str) -> BTreeMap<String, String> {
        self.controller
            .state()
            .settings
            .http_environments
            .iter()
            .find(|env| env.id == id)
            .map(fluxdb_app::http_environment_variables)
            .unwrap_or_default()
    }

    /// 打开「环境管理」弹框。
    ///
    /// 环境定义以已保存设置为准，避免把设置页里其它分区的未保存草稿一起覆盖；
    /// 其它分区草稿保持原样。
    fn http_env_manager_open_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.controller.state().settings.clone();
        self.settings_editor_draft.http_environments = saved.http_environments.clone();
        self.settings_editor_draft.http_network = saved.http_network;
        self.http_env_selected = None;
        self.http_env_sidebar = HttpEnvSidebarSection::Environments;
        self.http_globals_loaded = false;
        self.http_cookies_clear_armed = false;
        self.http_env_manager_open = true;
        self.http_env_enter(window, cx);
        cx.notify();
    }

    /// 取消：丢弃本次环境编辑，恢复到已保存设置。
    fn http_env_manager_cancel(&mut self, cx: &mut Context<Self>) {
        self.http_env_manager_open = false;
        let saved = self.controller.state().settings.clone();
        self.settings_editor_draft.http_environments = saved.http_environments.clone();
        self.settings_editor_draft.http_network = saved.http_network;
        self.http_env_selected = None;
        self.http_globals_loaded = false;
        self.http_globals_dirty = false;
        self.sync_settings_tab_dirty();
        cx.notify();
    }

    /// 保存：复用设置分区的保存链路（提交表格行 → 写设置），并同步请求 Host。
    fn http_env_manager_save(
        &mut self,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_env_commit_rows(cx);
        if close {
            self.http_env_manager_open = false;
        }
        save_settings_section_from_ui(self, SettingsPanelSection::HttpEnvironments, cx);
        self.sync_http_host_inputs_to_active_env(window, cx);
        cx.notify();
    }

    /// 「环境管理」弹框内容：复用设置页的环境列表 + 编辑器。
    fn http_env_manager_modal(
        &mut self,
        colors: UiColors,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let saved = self.controller.state().settings.clone();
        let dirty = self.http_globals_dirty
            || saved.http_environments != self.settings_editor_draft.http_environments
            || saved.http_network != self.settings_editor_draft.http_network;
        let selected = self.http_env_selected.clone();
        let inputs = (
            self.http_env_name_input.clone(),
            self.http_env_base_input.clone(),
        );
        let rows = selected
            .as_ref()
            .and_then(|id| self.http_env_rows.get(id))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let panel = settings_http_environments_panel(
            &self.settings_editor_draft,
            selected,
            self.http_active_environment.as_deref(),
            rows,
            inputs,
            self.http_env_sidebar,
            self.http_global_param_tab,
            &self.http_global_param_rows,
            self.http_network_inputs(),
            &self.http_cookies,
            &self.http_cookie_filter_input,
            self.http_cookies_clear_armed,
            colors,
            window,
            cx,
        );
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .bg(if colors.is_dark {
                hsla(220. / 360., 0.12, 0.08, 0.54)
            } else {
                hsla(210. / 360., 0.20, 0.20, 0.16)
            })
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(1000.))
                    .h(px(680.))
                    .max_w(px(1120.))
                    .max_h(px(820.))
                    .rounded(colors.radius_lg)
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.panel_bg)
                    .shadow(vec![box_shadow(
                        px(0.),
                        px(18.),
                        px(42.),
                        px(0.),
                        hsla(0., 0., 0., if colors.is_dark { 0.42 } else { 0.18 }),
                    )])
                    .overflow_hidden()
                    .text_color(colors.text)
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(52.))
                            .flex_none()
                            .px_4()
                            .border_b_1()
                            .border_color(colors.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(ui_text_size(15.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(tr("app.http.env.manager_title")),
                            )
                            .child(
                                topbar_icon_button(
                                    AppIcon::Close,
                                    tr("app.common.close"),
                                    true,
                                    colors,
                                )
                                .debug_selector(|| "http-env-manager-cancel".into())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.http_env_manager_cancel(cx);
                                        cx.stop_propagation();
                                    }),
                                ),
                            ),
                    )
                    .child(div().flex_1().min_h(px(0.)).flex().child(panel))
                    .child(
                        div()
                            .h(px(56.))
                            .flex_none()
                            .px_4()
                            .border_t_1()
                            .border_color(colors.border)
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("http-env-manager-save-close")
                                    .debug_selector(|| "http-env-manager-save-close".into())
                                    .label(tr("app.http.env.save_and_close"))
                                    .small()
                                    .disabled(!dirty)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.http_env_manager_save(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("http-env-manager-save")
                                    .debug_selector(|| "http-env-manager-save".into())
                                    .label(tr("app.common.save"))
                                    .small()
                                    .primary()
                                    .disabled(!dirty)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.http_env_manager_save(false, window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

/// 顶部栏环境选择器：选择当前生效环境，并提供「管理环境」入口。
fn http_env_selector(
    state: &AppState,
    active: Option<&str>,
    view: WeakEntity<NavicatMain>,
    colors: UiColors,
) -> Popover {
    let envs = &state.settings.http_environments;
    let active_name = active
        .and_then(|id| envs.iter().find(|env| env.id == id))
        .map(|env| env.name.clone());
    let label = active_name
        .clone()
        .unwrap_or_else(|| tr("app.http.env.none").to_string());
    // 首字徽标：环境名首字符，和参考设计一致；无环境时显示「无」。
    let badge_char = label.chars().next().unwrap_or('?').to_string();
    // 徽标用固定紫色：主题里没有紫色 token，深浅色主题下这个透明度都能保持可读。
    let badge_bg = hsla(
        258. / 360.,
        0.55,
        0.62,
        if colors.is_dark { 0.22 } else { 0.14 },
    );
    let badge_fg = hsla(
        258. / 360.,
        0.62,
        if colors.is_dark { 0.78 } else { 0.45 },
        1.,
    );
    // 触发区只负责环境名与箭头；外框、分隔线与三横线由 http_env_controls 统一包裹，
    // 这样视觉上是一个整体控件，而不是两个悬空按钮。
    let trigger = Button::new("http-env-selector-trigger")
        .debug_selector(|| "http-env-selector-trigger".into())
        .ghost()
        .xsmall()
        .h(px(26.))
        .pl_1()
        .pr_1p5()
        .gap_1()
        .dropdown_caret(true)
        .tooltip(tr("app.http.env.label"))
        .child(
            div()
                .size(px(18.))
                .flex_none()
                .rounded(colors.radius * 0.5)
                .bg(badge_bg)
                .flex()
                .items_center()
                .justify_center()
                .text_size(ui_text_size(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(badge_fg)
                .child(badge_char),
        )
        .child(
            div()
                .max_w(px(96.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(ui_text_size(12.))
                .text_color(colors.text)
                .child(label),
        );

    let items: Vec<(String, Option<String>)> = envs
        .iter()
        .map(|env| (env.name.clone(), Some(env.id.clone())))
        .collect();
    let active_owned = active.map(str::to_string);
    let make_item = {
        let view = view.clone();
        move |(label, target): (String, Option<String>), popover: WeakEntity<PopoverState>| {
            let view = view.clone();
            let active = target == active_owned;
            let fg = colors.text;
            let selector = match &target {
                Some(id) => format!("http-env-option:{id}"),
                None => "http-env-option:none".to_string(),
            };
            // 与环境选择器同款首字徽标，扫一眼能区分环境。
            let badge = label.chars().next().unwrap_or('?').to_string();
            let row_bg = if active {
                colors.tree_selected
            } else {
                colors.panel_bg
            };
            div()
                .debug_selector(move || selector.clone())
                .px_2()
                .py_1p5()
                .rounded(colors.radius * 0.5)
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .bg(row_bg)
                .hover(move |style| style.bg(colors.hover))
                .child(
                    div()
                        .size(px(20.))
                        .flex_none()
                        .rounded(colors.radius * 0.5)
                        .bg(badge_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(ui_text_size(11.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(badge_fg)
                        .child(badge),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(ui_text_size(12.5))
                        .text_color(fg)
                        .child(label),
                )
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.set_http_active_environment(target.clone(), window, cx);
                    });
                    let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                    cx.stop_propagation();
                })
        }
    };

    Popover::new(gpui::ElementId::Name(SharedString::from(
        "http-env-selector",
    )))
    .appearance(false)
    .anchor(Anchor::TopRight)
    .trigger(trigger)
    .content({
        let view = view.clone();
        move |_, _window, cx| {
            let popover = cx.entity().downgrade();
            let mut list = div()
                .flex()
                .flex_col()
                .gap_0p5()
                .max_h(px(320.))
                .overflow_y_scrollbar();
            for item in items.clone() {
                list = list.child(make_item(item, popover.clone()));
            }
            // 管理入口放在列表下方独立分区：紫色图标 + 紫色文字，与参考设计一致。
            // 用 Button 而不是 div：div 上的 click 在 Popover 内容层里不会命中。
            let manage = Button::new("http-env-manage-item")
                .debug_selector(|| "http-env-manage-item".into())
                .ghost()
                .w_full()
                .justify_start()
                .text_color(gpui::rgb(if colors.is_dark { 0xa78bfa } else { 0x7c3aed }))
                .child(app_icon(
                    AppIcon::Settings,
                    15.,
                    gpui::rgb(if colors.is_dark { 0xa78bfa } else { 0x7c3aed }),
                ))
                .child(tr("app.http.env.manage"))
                .on_click({
                    let view = view.clone();
                    let popover = popover.clone();
                    move |_, window, cx| {
                        // 先开弹框再关 popover：dismiss 会切走 current window，
                        // 之后的 update_in 会拿不到窗口上下文。
                        let _ = view.update(cx, |this, cx| {
                            this.http_env_manager_open = true;
                            this.settings_editor_draft.http_environments =
                                this.controller.state().settings.http_environments.clone();
                            this.http_env_selected = None;
                            this.http_env_sidebar = HttpEnvSidebarSection::Environments;
                            this.http_globals_loaded = false;
                            this.http_env_enter(window, cx);
                            cx.notify();
                        });
                        let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                    }
                });
            div()
                .w(px(260.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow_md()
                .p_1()
                .flex()
                .flex_col()
                .gap_1()
                .child(list)
                .child(div().h(px(1.)).bg(colors.border_soft))
                .child(manage)
        }
    })
}

/// API 标签行右端的组合控件：环境选择器 + 分隔线 + 三横线管理入口。
///
/// 三者共用一个圆角外框，视觉上是一个整体；三横线打开「环境管理」弹框。
fn http_env_controls(
    state: &AppState,
    active: Option<&str>,
    view: WeakEntity<NavicatMain>,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let manage_tooltip: SharedString = tr("app.http.env.manager_title");
    let tooltip_for_id = manage_tooltip.clone();
    div()
        .flex()
        .items_center()
        .h(px(26.))
        .mr_1()
        .rounded(colors.radius)
        .border_1()
        .border_color(colors.border)
        .bg(colors.panel_alt)
        .overflow_hidden()
        .child(http_env_selector(state, active, view, colors))
        .child(div().w(px(1.)).h(px(14.)).bg(colors.border))
        .child(
            div()
                .id(tooltip_for_id)
                .debug_selector(|| "http-env-manage".into())
                .w(px(28.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |style| style.bg(colors.hover))
                .tooltip(move |window, cx| Tooltip::new(manage_tooltip.clone()).build(window, cx))
                .child(app_icon(AppIcon::AlignLeft, 16., colors.muted))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.http_env_manager_open_modal(window, cx);
                        cx.stop_propagation();
                    }),
                ),
        )
}
