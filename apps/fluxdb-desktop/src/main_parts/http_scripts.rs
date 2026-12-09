// HTTP 请求脚本辅助：JS 脚本改写后的请求头回写，以及脚本库管理弹框。
/// 请求头文本 → 名值对；跳过空行与 `#` 注释行。
pub(crate) fn parse_http_header_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (name, value) = line.split_once(':')?;
            let name = name.trim();
            if name.is_empty() {
                return None;
            }
            Some((name.to_string(), value.trim().to_string()))
        })
        .collect()
}

/// JS 脚本执行后写回请求头文本：脚本改过的行就地替换，删掉的移除，新增的追加；
/// 注释与其他行保持原样。
pub(crate) fn apply_http_js_headers(
    headers: &str,
    before: &[(String, String)],
    after: &[(String, String)],
) -> String {
    let before_names: std::collections::BTreeSet<String> = before
        .iter()
        .map(|(name, _)| name.to_ascii_lowercase())
        .collect();
    let mut lines: Vec<String> = Vec::new();
    let mut applied = std::collections::BTreeSet::new();
    for line in headers.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            lines.push(line.to_string());
            continue;
        }
        let Some((name, _)) = line.split_once(':') else {
            lines.push(line.to_string());
            continue;
        };
        let name = name.trim();
        let lower = name.to_ascii_lowercase();
        if !before_names.contains(&lower) {
            lines.push(line.to_string());
            continue;
        }
        // 找不到说明脚本移除了这个请求头。
        if let Some((_, value)) = after
            .iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
        {
            lines.push(format!("{name}: {value}"));
            applied.insert(lower);
        }
    }
    for (name, value) in after {
        let lower = name.to_ascii_lowercase();
        if !applied.contains(&lower) && !before_names.contains(&lower) {
            lines.push(format!("{name}: {value}"));
        }
    }
    lines.join("\n")
}

/// 脚本内 `pm.sendRequest` 的宿主执行器：复用普通请求链路，单次超时封顶 10 秒。
pub(crate) fn http_script_http_executor(
    transport: fluxdb_core::HttpTransportSettings,
) -> fluxdb_http_script::ScriptHttpExecutor {
    std::sync::Arc::new(move |request| {
        let method = HttpMethod::parse(&request.method)
            .ok_or_else(|| format!("unsupported method: {}", request.method))?;
        let headers = request
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut transport = transport;
        transport.timeout_ms = if transport.timeout_ms == 0 {
            10_000
        } else {
            transport.timeout_ms.min(10_000)
        };
        let response = fluxdb_app::execute_http_request(
            method,
            &request.url,
            &headers,
            &request.body,
            HTTP_USER_AGENT,
            &[],
            None,
            transport,
        )
        .map_err(|error| error.message)?;
        Ok(fluxdb_http_script::ScriptHttpResponse {
            code: response.status,
            status: response.reason,
            headers: response.headers,
            body: response.body,
            elapsed_ms: response.elapsed_ms,
        })
    })
}

impl NavicatMain {
    /// 请求内联脚本编辑器：首次渲染时创建，值随标签页保留到关闭。
    pub(crate) fn http_script_editor(
        &mut self,
        tab_id: TabId,
        is_post: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<gpui_component::input::EditorState> {
        let map = if is_post {
            &mut self.http_post_script_inputs
        } else {
            &mut self.http_pre_script_inputs
        };
        map.entry(tab_id)
            .or_insert_with(|| {
                cx.new(|cx| {
                    gpui_component::input::EditorState::new(window, cx)
                        .language("javascript")
                        .searchable(false)
                        .placeholder(tr(if is_post {
                            "app.http.script_inline_post_placeholder"
                        } else {
                            "app.http.script_inline_pre_placeholder"
                        }))
                })
            })
            .clone()
    }

    /// 读取内联脚本源码；编辑器尚未创建时返回空串。
    pub(crate) fn http_script_source(&self, tab_id: TabId, is_post: bool, cx: &App) -> String {
        let map = if is_post {
            &self.http_post_script_inputs
        } else {
            &self.http_pre_script_inputs
        };
        map.get(&tab_id)
            .map(|editor| editor.read(cx).value().to_string())
            .unwrap_or_default()
    }

    /// 脚本库模块表：`require("名称")` 可解析的全部源码。
    fn http_script_libraries(&self) -> std::collections::BTreeMap<String, String> {
        self.http_scripts
            .iter()
            .map(|script| (script.name.clone(), script.source.clone()))
            .collect()
    }

    /// 打开「脚本库」弹框：默认选中第一段脚本，没有则进入新建态。
    fn http_script_library_open_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.http_script_library_open = true;
        let first = self.http_scripts.first().map(|script| script.id.clone());
        self.http_script_library_select(first, window, cx);
        cx.notify();
    }

    /// 选中脚本 / 新建（`None`），把名称与源码回填到编辑控件。
    fn http_script_library_select(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_script_library_delete_armed = None;
        let script = id
            .as_ref()
            .and_then(|id| self.http_scripts.iter().find(|script| &script.id == id))
            .cloned();
        self.http_script_library_selected = script.as_ref().map(|script| script.id.clone());
        let (name, source) = script
            .map(|script| (script.name, script.source))
            .unwrap_or_default();
        self.http_script_name_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.http_script_source_input
            .update(cx, |input, cx| input.set_value(source, window, cx));
        cx.notify();
    }

    /// 保存当前脚本：名称非空且不与他人重复，源码不超过引擎上限。
    fn http_script_library_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .http_script_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let source = self.http_script_source_input.read(cx).value().to_string();
        if name.is_empty() {
            self.show_message(
                tr("app.http.script_library_name_required"),
                AppMessageKind::Error,
                cx,
            );
            return;
        }
        if source.len() > fluxdb_http_script::MAX_SOURCE_BYTES {
            self.show_message(
                tr("app.http.script_library_too_large"),
                AppMessageKind::Error,
                cx,
            );
            return;
        }
        let selected = self.http_script_library_selected.clone();
        if self
            .http_scripts
            .iter()
            .any(|script| script.name == name && Some(&script.id) != selected.as_ref())
        {
            self.show_message(
                tr("app.http.script_library_name_duplicate"),
                AppMessageKind::Error,
                cx,
            );
            return;
        }
        let id = selected.unwrap_or_else(|| {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            format!("http-script-{nanos}")
        });
        let script = fluxdb_core::SavedHttpScript {
            id: id.clone(),
            name,
            source,
        };
        if let Err(error) = self.storage.save_http_script(&script) {
            self.show_message(
                tr("app.http.script_library_save_failed"),
                AppMessageKind::Error,
                cx,
            );
            tracing::warn!(error = %error, "保存 HTTP 脚本库失败");
            return;
        }
        if let Some(existing) = self
            .http_scripts
            .iter_mut()
            .find(|existing| existing.id == id)
        {
            *existing = script;
        } else {
            self.http_scripts.push(script);
        }
        self.http_scripts.sort_by(|a, b| a.name.cmp(&b.name));
        self.http_script_library_selected = Some(id);
        self.http_script_library_delete_armed = None;
        let _ = window;
        cx.notify();
    }

    /// 删除选中脚本：第一次点击进入确认态，第二次才真正删除。
    fn http_script_library_delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.http_script_library_delete_armed.as_deref() != Some(id) {
            self.http_script_library_delete_armed = Some(id.to_string());
            cx.notify();
            return;
        }
        if let Err(error) = self.storage.delete_http_script(id) {
            self.show_message(
                tr("app.http.script_library_delete_failed"),
                AppMessageKind::Error,
                cx,
            );
            tracing::warn!(error = %error, "删除 HTTP 脚本库失败");
            return;
        }
        self.http_scripts.retain(|script| script.id != id);
        let next = self.http_scripts.first().map(|script| script.id.clone());
        self.http_script_library_select(next, window, cx);
    }

    /// 「脚本库」弹框：左侧列表，右侧名称 + JS 源码。
    fn http_script_library_modal(&mut self, colors: UiColors, cx: &mut Context<Self>) -> Div {
        let mut list = div()
            .id("http-script-library-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_1();
        if self.http_scripts.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_4()
                    .text_size(ui_text_size(11.))
                    .text_color(colors.muted)
                    .child(tr("app.http.script_library_empty")),
            );
        }
        for script in &self.http_scripts {
            let id = script.id.clone();
            let selected = self.http_script_library_selected.as_deref() == Some(id.as_str());
            list = list.child(
                div()
                    .id(format!("http-script-library-item:{id}"))
                    .debug_selector({
                        let id = id.clone();
                        move || format!("http-script-library-item:{id}")
                    })
                    .px_2()
                    .py_1p5()
                    .rounded(colors.radius)
                    .cursor_pointer()
                    .text_size(ui_text_size(12.))
                    .when(selected, |this| {
                        this.bg(colors.info)
                            .text_color(colors.panel_bg)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .when(!selected, |this| {
                        this.hover(move |style| style.bg(colors.panel_alt))
                    })
                    .child(script.name.clone())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.http_script_library_select(Some(id.clone()), window, cx);
                    })),
            );
        }
        let selected = self.http_script_library_selected.clone();
        let delete_label = if selected.is_some()
            && self.http_script_library_delete_armed == selected
        {
            tr("app.http.script_library_delete_confirm")
        } else {
            tr("app.common.delete")
        };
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
                    .w(px(880.))
                    .h(px(580.))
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
                                    .child(tr("app.http.script_library_title")),
                            )
                            .child(
                                topbar_icon_button(
                                    AppIcon::Close,
                                    tr("app.common.close"),
                                    true,
                                    colors,
                                )
                                .debug_selector(|| "http-script-library-close".into())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.http_script_library_open = false;
                                        cx.notify();
                                        cx.stop_propagation();
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .flex()
                            .child(
                                div()
                                    .w(px(240.))
                                    .flex_none()
                                    .border_r_1()
                                    .border_color(colors.border)
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div().p_2().flex_none().child(
                                            Button::new("http-script-library-new")
                                                .debug_selector(|| {
                                                    "http-script-library-new".into()
                                                })
                                                .label(tr("app.http.script_library_new"))
                                                .small()
                                                .on_click(cx.listener(
                                                    |this, _, window, cx| {
                                                        this.http_script_library_select(
                                                            None, window, cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                    )
                                    .child(list),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .p_3()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(tr("app.http.script_library_name_label")),
                                    )
                                    .child(Input::new(&self.http_script_name_input).h(px(32.)))
                                    .child(
                                        div()
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(tr("app.http.script_library_source_label")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_h(px(0.))
                                            .rounded(colors.radius)
                                            .border_1()
                                            .border_color(colors.border)
                                            .bg(colors.input_bg)
                                            .p_2()
                                            .font_family(crate::PLATFORM_MONOSPACE_FONT)
                                            .child(
                                                Editor::new(&self.http_script_source_input)
                                                    .h_full(),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h(px(56.))
                            .flex_none()
                            .px_4()
                            .border_t_1()
                            .border_color(colors.border)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                Button::new("http-script-library-delete")
                                    .debug_selector(|| "http-script-library-delete".into())
                                    .label(delete_label)
                                    .small()
                                    .disabled(selected.is_none())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let Some(id) = this.http_script_library_selected.clone()
                                        else {
                                            return;
                                        };
                                        this.http_script_library_delete(&id, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("http-script-library-save")
                                    .debug_selector(|| "http-script-library-save".into())
                                    .label(tr("app.common.save"))
                                    .small()
                                    .primary()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.http_script_library_save(window, cx);
                                    })),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod http_script_tests {
    use super::*;

    #[test]
    fn js_header_writeback_replaces_removes_and_appends() {
        let text = "# keep me\nAccept: */*\nX-Token: old\nX-Drop: 1";
        let before = parse_http_header_lines(text);
        assert_eq!(
            before,
            vec![
                ("Accept".to_string(), "*/*".to_string()),
                ("X-Token".to_string(), "old".to_string()),
                ("X-Drop".to_string(), "1".to_string()),
            ]
        );
        let after = vec![
            ("Accept".to_string(), "*/*".to_string()),
            ("x-token".to_string(), "new".to_string()),
            ("X-Added".to_string(), "2".to_string()),
        ];
        let result = apply_http_js_headers(text, &before, &after);
        assert_eq!(
            result,
            "# keep me\nAccept: */*\nX-Token: new\nX-Added: 2"
        );
    }
}
