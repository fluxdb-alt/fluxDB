// HTTP 请求脚本辅助：JS 脚本改写后的请求头回写，以及脚本库管理弹框。
use gpui_component::input::RopeExt as _;

/// 脚本编辑器补全的静态目录：与 `fluxdb-http-script` 暴露的 `pm` API 对应。
const HTTP_SCRIPT_COMPLETIONS: &[(&str, &str)] = &[
    ("pm", "request script API"),
    ("pm.sendRequest", "send a request"),
    ("pm.variables", "current variables"),
    ("pm.variables.get", "read a variable"),
    ("pm.variables.set", "write a variable"),
    ("pm.variables.unset", "delete a variable"),
    ("pm.variables.has", "check a variable"),
    ("pm.variables.toObject", "all variables"),
    ("pm.environment", "environment variables"),
    ("pm.environment.get", "read a variable"),
    ("pm.environment.set", "write a variable"),
    ("pm.environment.unset", "delete a variable"),
    ("pm.environment.has", "check a variable"),
    ("pm.environment.toObject", "all variables"),
    ("pm.request", "current request"),
    ("pm.request.url", "request URL"),
    ("pm.request.method", "request method"),
    ("pm.request.headers", "request headers"),
    ("pm.request.headers.get", "read a header"),
    ("pm.request.headers.has", "check a header"),
    ("pm.request.headers.add", "append a header"),
    ("pm.request.headers.set", "replace a header"),
    ("pm.request.headers.upsert", "set or append a header"),
    ("pm.request.headers.remove", "delete a header"),
    ("pm.request.headers.toObject", "all headers"),
    ("pm.request.body", "request body"),
    ("pm.request.body.raw", "raw body text"),
    ("pm.request.body.update", "replace the body"),
    ("pm.request.body.toString", "body as text"),
    ("pm.request.body.toJSON", "body as JSON"),
    ("pm.request.params", "URL query parameters"),
    ("pm.request.params.get", "read a parameter"),
    ("pm.request.params.has", "check a parameter"),
    ("pm.request.params.add", "append a parameter"),
    ("pm.request.params.set", "replace a parameter"),
    ("pm.request.params.upsert", "set or append a parameter"),
    ("pm.request.params.remove", "delete a parameter"),
    ("pm.request.params.toObject", "all parameters"),
    ("pm.response", "current response"),
    ("pm.response.code", "status code"),
    ("pm.response.status", "status text"),
    ("pm.response.responseTime", "elapsed milliseconds"),
    ("pm.response.headers", "response headers"),
    ("pm.response.headers.get", "read a header"),
    ("pm.response.headers.has", "check a header"),
    ("pm.response.headers.toObject", "all headers"),
    ("pm.response.text", "body as text"),
    ("pm.response.json", "body as JSON"),
    ("console.log", "write a log line"),
    ("console.warn", "write a warning"),
    ("console.error", "write an error"),
    ("require", "load a script library module"),
];

struct HttpScriptCompletionProvider;

/// 光标前的标识符（含 `.`），用于过滤补全并把整个片段替换成完整成员路径。
fn http_script_completion_token(
    text: &gpui_component::input::Rope,
    offset: usize,
) -> (usize, String) {
    if offset > text.len() || !text.is_char_boundary(offset) {
        return (offset, String::new());
    }
    let before = text.slice(..offset).to_string();
    let mut start = offset;
    for ch in before.chars().rev() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '.' | '$') {
            start -= ch.len_utf8();
        } else {
            break;
        }
    }
    (start, text.slice(start..offset).to_string())
}

fn http_script_completion_matches(label: &str, token: &str) -> bool {
    if token.is_empty() {
        return true;
    }
    let label = label.to_ascii_lowercase();
    if label.starts_with(token) || label.contains(&format!(".{token}")) {
        return true;
    }
    let tail = token.rsplit('.').next().unwrap_or_default();
    !tail.is_empty()
        && label
            .rsplit('.')
            .next()
            .is_some_and(|item_tail| item_tail.starts_with(tail))
}

impl gpui_component::input::CompletionProvider for HttpScriptCompletionProvider {
    fn completions(
        &self,
        text: &gpui_component::input::Rope,
        offset: usize,
        _trigger: lsp_types::CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<lsp_types::CompletionResponse>> {
        let (start, token) = http_script_completion_token(text, offset);
        // 单字符先不弹，避免每敲一个字母都盖住脚本。
        if token.chars().count() < 2 {
            return Task::ready(Ok(lsp_types::CompletionResponse::Array(Vec::new())));
        }
        let token = token.to_ascii_lowercase();
        let range = lsp_types::Range {
            start: text.offset_to_position(start),
            end: text.offset_to_position(offset),
        };
        let items = HTTP_SCRIPT_COMPLETIONS
            .iter()
            .filter(|(label, _)| http_script_completion_matches(label, &token))
            .map(|(label, detail)| lsp_types::CompletionItem {
                label: (*label).to_string(),
                kind: Some(lsp_types::CompletionItemKind::FUNCTION),
                detail: Some((*detail).to_string()),
                text_edit: Some(lsp_types::CompletionTextEdit::Edit(lsp_types::TextEdit {
                    range,
                    new_text: (*label).to_string(),
                })),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(lsp_types::CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text
            .chars()
            .last()
            .is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '$'))
    }
}

/// 创建带 `pm` API 补全的脚本编辑器；调用方再补 placeholder 等差异配置。
pub(crate) fn new_http_script_editor_state(
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> EditorState {
    let mut state = EditorState::new(window, cx)
        .language("javascript")
        .searchable(false);
    state.lsp_mut().completion_provider = Some(Rc::new(HttpScriptCompletionProvider));
    state
}

/// 旧记录只存内联源码，没有对应的顺序条目；有源码时补到首位，
/// 与历史行为「自定义脚本先执行」一致。
pub(crate) fn normalize_http_script_selections(
    selections: &mut Vec<fluxdb_core::HttpScriptSelection>,
    source: &str,
) {
    if source.trim().is_empty()
        || selections
            .iter()
            .any(|selection| selection.script_id.is_empty())
    {
        return;
    }
    selections.insert(
        0,
        fluxdb_core::HttpScriptSelection {
            script_id: String::new(),
            enabled: true,
        },
    );
}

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
        let mut transport = transport.clone();
        transport.timeout_ms = if transport.timeout_ms == 0 {
            10_000
        } else {
            transport.timeout_ms.min(10_000)
        };
        let response = fluxdb_app::execute_http_request(
            method,
            &request.url,
            &headers,
            request.body.as_bytes(),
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
        // 工作区恢复时不会立刻创建脚本编辑器；首次创建必须带上已保存请求里的源码，
        // 否则界面显示空脚本，下一次保存还会把已落盘的脚本覆盖成空串。
        let restored_source = {
            let map = if is_post {
                &self.http_post_script_inputs
            } else {
                &self.http_pre_script_inputs
            };
            (!map.contains_key(&tab_id))
                .then(|| self.http_linked_saved_request(tab_id))
                .flatten()
                .map(|saved| {
                    if is_post {
                        saved.post_response_source.clone()
                    } else {
                        saved.pre_request_source.clone()
                    }
                })
        };
        let map = if is_post {
            &mut self.http_post_script_inputs
        } else {
            &mut self.http_pre_script_inputs
        };
        let editor = map
            .entry(tab_id)
            .or_insert_with(|| {
                let restored_source = restored_source.unwrap_or_default();
                cx.new(|cx| {
                    new_http_script_editor_state(window, cx)
                        .placeholder(tr(if is_post {
                            "app.http.script_inline_post_placeholder"
                        } else {
                            "app.http.script_inline_pre_placeholder"
                        }))
                        .default_value(restored_source)
                })
            })
            .clone();
        if !self
            .http_script_input_subscriptions
            .contains_key(&(tab_id, is_post))
        {
            let subscription = cx.subscribe_in(
                &editor,
                window,
                move |this: &mut NavicatMain, _editor, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.http_mark_dirty(tab_id, cx);
                    }
                },
            );
            self.http_script_input_subscriptions
                .insert((tab_id, is_post), subscription);
        }
        editor
    }

    /// 标签页关联的已保存请求。恢复工作区后输入实体按需创建，
    /// 尚未创建时用记录里的值兜底，避免保存把已落盘的附属字段清空。
    pub(crate) fn http_linked_saved_request(
        &self,
        tab_id: TabId,
    ) -> Option<&fluxdb_core::SavedHttpRequest> {
        let saved_id = self.http_tab_saved_id.get(&tab_id)?;
        self.http_saved_requests
            .iter()
            .find(|request| &request.id == saved_id)
    }

    /// 读取内联脚本源码；编辑器尚未创建时返回空串。
    pub(crate) fn http_script_source(&self, tab_id: TabId, is_post: bool, cx: &App) -> String {
        let map = if is_post {
            &self.http_post_script_inputs
        } else {
            &self.http_pre_script_inputs
        };
        if let Some(editor) = map.get(&tab_id) {
            return editor.read(cx).value().to_string();
        }
        self.http_linked_saved_request(tab_id)
            .map(|saved| {
                if is_post {
                    saved.post_response_source.clone()
                } else {
                    saved.pre_request_source.clone()
                }
            })
            .unwrap_or_default()
    }

    /// 当前阶段按列表顺序展开的脚本源码：内联脚本与脚本库条目共用同一条顺序。
    /// 旧数据没有内联条目时仍按历史行为把它放在最前。
    pub(crate) fn http_script_sources(
        &self,
        tab_id: TabId,
        is_post: bool,
        cx: &App,
    ) -> Vec<String> {
        let inline_source = self.http_script_source(tab_id, is_post, cx);
        let mut sources = Vec::new();
        let mut inline_listed = false;
        for selection in self.http_script_selections(tab_id, is_post) {
            if !selection.enabled {
                continue;
            }
            if selection.script_id.is_empty() {
                inline_listed = true;
                if !inline_source.trim().is_empty() {
                    sources.push(inline_source.clone());
                }
            } else if let Some(script) = self.http_scripts.iter().find(|script| {
                script.id == selection.script_id
                    && script.kind == fluxdb_core::HttpScriptKind::Request
            }) {
                sources.push(script.source.clone());
            }
        }
        if !inline_listed && !inline_source.trim().is_empty() {
            sources.insert(0, inline_source);
        }
        sources
    }

    /// 父级文件夹共享脚本，按最外层到当前文件夹顺序执行。
    pub(crate) fn http_folder_script_sources(&self, tab_id: TabId, is_post: bool) -> Vec<String> {
        self.http_tab_inheritance_chain(tab_id)
            .into_iter()
            .filter_map(|folder_id| self.http_folder_settings.get(&folder_id))
            .map(|settings| {
                if is_post {
                    settings.post_response_source.clone()
                } else {
                    settings.pre_request_source.clone()
                }
            })
            .filter(|source| !source.trim().is_empty())
            .collect()
    }

    /// 脚本库模块表：`require("名称")` 可解析的全部源码。
    /// 只包含请求脚本，导入转换脚本不能作为模块被请求脚本加载。
    fn http_script_libraries(&self) -> std::collections::BTreeMap<String, String> {
        self.http_scripts
            .iter()
            .filter(|script| script.kind == fluxdb_core::HttpScriptKind::Request)
            .map(|script| (script.name.clone(), script.source.clone()))
            .collect()
    }

    fn http_script_library_first_id(&self, kind: fluxdb_core::HttpScriptKind) -> Option<String> {
        self.http_scripts
            .iter()
            .find(|script| script.kind == kind)
            .map(|script| script.id.clone())
    }

    /// 打开「脚本库」弹框：切到指定 tab，清空搜索并选中该 tab 第一段脚本。
    fn http_script_library_open_modal(
        &mut self,
        kind: fluxdb_core::HttpScriptKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_script_library_open = true;
        self.http_script_library_kind = kind;
        self.http_script_library_search_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        let first = self.http_script_library_first_id(kind);
        self.http_script_library_select(first, window, cx);
        cx.notify();
    }

    /// 切换脚本库 tab：清空搜索与删除确认，选中该 tab 第一条脚本。
    fn http_script_library_set_kind(
        &mut self,
        kind: fluxdb_core::HttpScriptKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.http_script_library_kind == kind {
            return;
        }
        self.http_script_library_kind = kind;
        self.http_script_library_search_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        let first = self.http_script_library_first_id(kind);
        self.http_script_library_select(first, window, cx);
        cx.notify();
    }

    /// 脚本库搜索关键字（小写）；空串表示不过滤。
    fn http_script_library_query(&self, cx: &App) -> String {
        self.http_script_library_search_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase()
    }

    /// 当前编辑内容与已保存脚本不同；新建态单独判断，不参与此比较。
    fn http_script_library_dirty(&self, cx: &App) -> bool {
        let Some(id) = self.http_script_library_selected.as_deref() else {
            return false;
        };
        let Some(script) = self.http_scripts.iter().find(|script| {
            script.id == id && script.kind == self.http_script_library_kind
        }) else {
            return false;
        };
        let name = self
            .http_script_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let source = self.http_script_source_input.read(cx).value().to_string();
        name != script.name || source != script.source
    }

    /// 名称非空；已有脚本还必须有实际修改，避免重复保存。
    fn http_script_library_can_save(&self, cx: &App) -> bool {
        let name = self.http_script_name_input.read(cx).value();
        if name.trim().is_empty() {
            return false;
        }
        self.http_script_library_new || self.http_script_library_dirty(cx)
    }

    /// 选中已有脚本；`None` 表示清空选择并展示空态。
    fn http_script_library_select(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.http_script_library_delete_confirm = None;
        self.http_script_library_new = false;
        let script = id
            .as_ref()
            .and_then(|id| {
                self.http_scripts.iter().find(|script| {
                    &script.id == id && script.kind == self.http_script_library_kind
                })
            })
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

    /// 进入新建态：清空搜索与编辑内容，避免保存后新脚本被过滤掉。
    fn http_script_library_start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.http_script_library_selected = None;
        self.http_script_library_new = true;
        self.http_script_library_delete_confirm = None;
        self.http_script_library_search_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        self.http_script_name_input.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
            input.focus(window, cx);
        });
        self.http_script_source_input
            .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        cx.notify();
    }

    /// 保存当前脚本：名称非空且不与他人重复，源码不超过引擎上限。
    fn http_script_library_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_new = self.http_script_library_new;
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
        if self.http_scripts.iter().any(|script| {
            script.kind == self.http_script_library_kind
                && script.name == name
                && Some(&script.id) != selected.as_ref()
        }) {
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
            name: name.clone(),
            source,
            kind: self.http_script_library_kind,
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
        self.http_script_library_new = false;
        self.http_script_library_delete_confirm = None;
        self.http_script_name_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
        if was_new {
            self.http_script_library_search_input
                .update(cx, |input, cx| input.set_value(String::new(), window, cx));
        }
        cx.notify();
    }

    /// 行内删除入口：先打开确认弹框，不改变当前选中项。
    fn http_script_library_request_delete(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.http_scripts.iter().any(|script| script.id == id) {
            self.http_script_library_delete_confirm = Some(id.to_string());
            cx.notify();
        }
    }

    fn http_script_library_cancel_delete(&mut self, cx: &mut Context<Self>) {
        self.http_script_library_delete_confirm = None;
        cx.notify();
    }

    /// 确认删除：仅当被删脚本正是当前选中项时才切换到下一项。
    fn http_script_library_delete_confirmed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.http_script_library_delete_confirm.clone() else {
            return;
        };
        if let Err(error) = self.storage.delete_http_script(&id) {
            self.show_message(
                tr("app.http.script_library_delete_failed"),
                AppMessageKind::Error,
                cx,
            );
            tracing::warn!(error = %error, "删除 HTTP 脚本库失败");
            return;
        }
        let was_selected = self.http_script_library_selected.as_deref() == Some(id.as_str());
        self.http_scripts.retain(|script| script.id != id);
        self.http_script_library_delete_confirm = None;
        if was_selected {
            let next = self.http_script_library_first_id(self.http_script_library_kind);
            self.http_script_library_select(next, window, cx);
        } else {
            cx.notify();
        }
    }

    /// 「脚本库」弹框：左侧搜索 + 脚本列表，右侧名称 + JS 源码。
    fn http_script_library_modal(&mut self, colors: UiColors, cx: &mut Context<Self>) -> Div {
        let query = self.http_script_library_query(cx);
        let selected = self.http_script_library_selected.clone();
        let is_new = self.http_script_library_new;
        let editing = selected.is_some() || is_new;
        let dirty = self.http_script_library_dirty(cx);
        let can_save = self.http_script_library_can_save(cx);
        let kind = self.http_script_library_kind;
        let kind_scripts: Vec<&fluxdb_core::SavedHttpScript> = self
            .http_scripts
            .iter()
            .filter(|script| script.kind == kind)
            .collect();
        let script_count = kind_scripts.len();
        let scripts: Vec<(String, String)> = kind_scripts
            .iter()
            .filter(|script| query.is_empty() || script.name.to_lowercase().contains(&query))
            .map(|script| (script.id.clone(), script.name.clone()))
            .collect();
        let delete_target = self
            .http_script_library_delete_confirm
            .as_ref()
            .and_then(|id| self.http_scripts.iter().find(|script| &script.id == id))
            .map(|script| script.name.clone());

        let mut list = div()
            .id("http-script-library-list")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p(px(4.))
            .flex()
            .flex_col()
            .gap(px(2.));
        if scripts.is_empty() {
            let (title, hint) = if kind_scripts.is_empty() {
                let (title_key, hint_key) = if kind == fluxdb_core::HttpScriptKind::Import {
                    (
                        "app.http.script_library_import_empty_title",
                        "app.http.script_library_import_empty_list_hint",
                    )
                } else {
                    (
                        "app.http.script_library_empty_title",
                        "app.http.script_library_empty_list_hint",
                    )
                };
                (tr(title_key), tr(hint_key))
            } else {
                (
                    tr("app.http.script_library_no_match_title"),
                    tr("app.http.script_library_no_match_hint"),
                )
            };
            list = list.child(
                div()
                    .px_4()
                    .py_6()
                    .text_center()
                    .child(
                        div()
                            .text_size(ui_text_size(12.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_size(ui_text_size(11.5))
                            .text_color(colors.muted)
                            .child(hint),
                    ),
            );
        }
        for (id, name) in scripts {
            let row_selected = selected.as_deref() == Some(id.as_str());
            let group = SharedString::from(format!("http-script-library-row:{id}"));
            let click_id = id.clone();
            let delete_id = id.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("http-script-library-item:{id}")))
                    .debug_selector({
                        let id = id.clone();
                        move || format!("http-script-library-item:{id}")
                    })
                    .relative()
                    .h(px(36.))
                    .pl(px(11.))
                    .pr(px(6.))
                    .rounded(colors.radius)
                    .border_1()
                    .border_color(if row_selected {
                        colors.border
                    } else {
                        colors.panel_bg
                    })
                    .bg(if row_selected {
                        colors.tree_selected
                    } else {
                        colors.panel_bg
                    })
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .cursor_pointer()
                    .group(group.clone())
                    .when(!row_selected, |this| {
                        this.hover(move |style| style.bg(colors.hover))
                    })
                    .child(
                        div()
                            .size(px(14.))
                            .flex_none()
                            .child(app_icon(
                                AppIcon::FileSql,
                                14.,
                                if row_selected {
                                    colors.info
                                } else {
                                    colors.muted
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(ui_text_size(12.5))
                            .text_color(colors.text)
                            .when(row_selected, |this| {
                                this.font_weight(gpui::FontWeight::SEMIBOLD)
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!(
                                "http-script-library-delete:{delete_id}"
                            )))
                            .debug_selector({
                                let id = delete_id.clone();
                                move || format!("http-script-library-delete:{id}")
                            })
                            .size(px(24.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .opacity(if row_selected { 1. } else { 0. })
                            .group_hover(group, |style| style.opacity(1.))
                            .hover(move |style| style.bg(colors.hover))
                            .tooltip({
                                let label = tr("app.common.delete");
                                move |window, cx| Tooltip::new(label.clone()).build(window, cx)
                            })
                            .child(app_icon(AppIcon::Trash, 14., colors.muted))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.http_script_library_request_delete(&delete_id, cx);
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                    .when(row_selected, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left(px(0.))
                                .top(px(7.))
                                .bottom(px(7.))
                                .w(px(2.))
                                .rounded_full()
                                .bg(colors.info),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.http_script_library_select(Some(click_id.clone()), window, cx);
                            cx.stop_propagation();
                        }),
                    ),
            );
        }

        let search = div()
            .flex_1()
            .min_w(px(0.))
            .h(px(32.))
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.input_bg)
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .text_color(colors.muted)
            .child(app_icon(AppIcon::Search, 13., colors.muted))
            .child(
                Input::new(&self.http_script_library_search_input)
                    .appearance(false)
                    .focus_bordered(false)
                    .w_full()
                    .h_full()
                    .text_size(ui_text_size(12.)),
            );
        let new_label = tr("app.http.script_library_new");
        let new_button = div()
            .id("http-script-library-new")
            .debug_selector(|| "http-script-library-new".into())
            .size(px(32.))
            .flex_none()
            .rounded(colors.radius)
            .border_1()
            .border_color(colors.border)
            .bg(colors.panel_bg)
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(colors.hover))
            .tooltip({
                let label = new_label.clone();
                move |window, cx| Tooltip::new(label.clone()).build(window, cx)
            })
            .child(app_icon(AppIcon::Plus, 15., colors.text))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.http_script_library_start_new(window, cx);
                }),
            );

        let detail = if editing {
            let badge = if is_new {
                Some((
                    tr("app.http.script_library_new_badge"),
                    colors.info,
                    colors.info.opacity(0.10),
                ))
            } else if dirty {
                Some((
                    tr("app.http.script_library_unsaved"),
                    colors.warning,
                    colors.warning.opacity(0.12),
                ))
            } else {
                None
            };
            div()
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .px(px(18.))
                .pt(px(16.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .mb(px(7.))
                        .text_size(ui_text_size(11.5))
                        .text_color(colors.muted)
                        .child(tr("app.http.script_library_name_label")),
                )
                .child(
                    div()
                        .mb(px(16.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    Input::new(&self.http_script_name_input)
                                        .h(px(34.))
                                        .w_full(),
                                ),
                        )
                        .when_some(badge, |this, (label, color, background)| {
                            this.child(
                                div()
                                    .h(px(22.))
                                    .px_2()
                                    .rounded_full()
                                    .bg(background)
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .text_size(ui_text_size(11.))
                                    .text_color(color)
                                    .child(div().size(px(5.)).rounded_full().bg(color))
                                    .child(label),
                            )
                        }),
                )
                .child(
                    div()
                        .mb(px(7.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(ui_text_size(11.5))
                                .text_color(colors.muted)
                                .child(tr("app.http.script_library_source_label")),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_size(ui_text_size(11.))
                                .text_color(colors.muted.opacity(0.8))
                                .child(tr(if kind == fluxdb_core::HttpScriptKind::Import {
                                    "app.http.script_library_import_source_hint"
                                } else {
                                    "app.http.script_library_source_hint"
                                })),
                        ),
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
                        .child(Editor::new(&self.http_script_source_input).h_full()),
                )
                .child(div().h(px(16.)).flex_none())
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .min_h(px(0.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .pb(px(28.))
                .child(
                    div()
                        .size(px(48.))
                        .rounded(colors.radius_lg)
                        .bg(colors.panel_alt)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(app_icon(AppIcon::FileSql, 22., colors.muted)),
                )
                .child(
                    div()
                        .text_size(ui_text_size(14.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(tr(if kind == fluxdb_core::HttpScriptKind::Import {
                            "app.http.script_library_import_empty_title"
                        } else {
                            "app.http.script_library_empty_title"
                        })),
                )
                .child(
                    div()
                        .max_w(px(360.))
                        .text_center()
                        .text_size(ui_text_size(12.))
                        .text_color(colors.muted)
                        .child(tr(if kind == fluxdb_core::HttpScriptKind::Import {
                            "app.http.script_library_import_empty_desc"
                        } else {
                            "app.http.script_library_empty_desc"
                        })),
                )
                .child(
                    Button::new("http-script-library-empty-new")
                        .debug_selector(|| "http-script-library-empty-new".into())
                        .label(tr("app.http.script_library_new"))
                        .small()
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.http_script_library_start_new(window, cx);
                        })),
                )
        };

        let footer_hint = if selected.is_some() {
            tr("app.http.script_library_footer_edit")
        } else if is_new {
            tr("app.http.script_library_footer_new")
        } else {
            SharedString::from("")
        };

        let mut kind_tabs = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .p(px(3.))
            .rounded(colors.radius)
            .bg(colors.panel_alt);
        for (tab_kind, label_key, selector) in [
            (
                fluxdb_core::HttpScriptKind::Request,
                "app.http.script_library_tab_request",
                "http-script-library-tab:request",
            ),
            (
                fluxdb_core::HttpScriptKind::Import,
                "app.http.script_library_tab_import",
                "http-script-library-tab:import",
            ),
        ] {
            let tab_selected = kind == tab_kind;
            let selector = SharedString::from(selector);
            kind_tabs = kind_tabs.child(
                div()
                    .id(selector.clone())
                    .debug_selector({
                        let selector = selector.clone();
                        move || selector.to_string()
                    })
                    .h(px(26.))
                    .px_3()
                    .rounded(colors.radius)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(ui_text_size(11.5))
                    .text_color(if tab_selected {
                        colors.text
                    } else {
                        colors.muted
                    })
                    .when(tab_selected, |this| {
                        this.bg(colors.panel_bg)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .when(!tab_selected, |this| {
                        this.hover(move |style| style.text_color(colors.text))
                    })
                    .child(tr(label_key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.http_script_library_set_kind(tab_kind, window, cx);
                            cx.stop_propagation();
                        }),
                    ),
            );
        }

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
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    // 删除确认优先关闭，避免 Esc 直接退出整个脚本库。
                    if this.http_script_library_delete_confirm.is_some() {
                        this.http_script_library_cancel_delete(cx);
                    } else {
                        this.http_script_library_open = false;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .relative()
                    .w(px(960.))
                    .h(px(620.))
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
                            .h(px(58.))
                            .flex_none()
                            .px(px(20.))
                            .pr(px(16.))
                            .border_b_1()
                            .border_color(colors.border)
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .text_size(ui_text_size(16.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(tr("app.http.script_library_title")),
                            )
                            .child(kind_tabs)
                            .child(
                                div()
                                    .text_size(ui_text_size(12.))
                                    .text_color(colors.muted)
                                    .child(format!(
                                        "{} {}",
                                        script_count,
                                        tr("app.http.script_library_count_suffix")
                                    )),
                            )
                            .child(div().flex_1())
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
                                        this.http_script_library_delete_confirm = None;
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
                                    .w(px(264.))
                                    .flex_none()
                                    .min_h(px(0.))
                                    .border_r_1()
                                    .border_color(colors.border)
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .p(px(12.))
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(search)
                                            .child(new_button),
                                    )
                                    .child(list),
                            )
                            .child(detail),
                    )
                    .child(
                        div()
                            .h(px(58.))
                            .flex_none()
                            .px(px(18.))
                            .border_t_1()
                            .border_color(colors.border)
                            .bg(colors.panel_bg)
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                div()
                                    .text_size(ui_text_size(11.))
                                    .text_color(colors.muted)
                                    .child(footer_hint),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("http-script-library-cancel")
                                    .debug_selector(|| "http-script-library-cancel".into())
                                    .label(tr("app.common.cancel"))
                                    .small()
                                    .ghost()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.http_script_library_open = false;
                                        this.http_script_library_delete_confirm = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("http-script-library-save")
                                    .debug_selector(|| "http-script-library-save".into())
                                    .label(tr("app.common.save"))
                                    .small()
                                    .primary()
                                    .disabled(!can_save)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.http_script_library_save(window, cx);
                                    })),
                            ),
                    )
                    .when_some(delete_target, |this, name| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .occlude()
                                .bg(if colors.is_dark {
                                    hsla(220. / 360., 0.12, 0.08, 0.42)
                                } else {
                                    hsla(210. / 360., 0.20, 0.20, 0.12)
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.http_script_library_cancel_delete(cx);
                                        cx.stop_propagation();
                                    }),
                                )
                                .child(
                                    div()
                                        .w(px(360.))
                                        .p(px(18.))
                                        .rounded(colors.radius_lg)
                                        .border_1()
                                        .border_color(colors.border)
                                        .bg(colors.panel_bg)
                                        .shadow(vec![box_shadow(
                                            px(0.),
                                            px(16.),
                                            px(36.),
                                            px(0.),
                                            hsla(
                                                0.,
                                                0.,
                                                0.,
                                                if colors.is_dark { 0.42 } else { 0.18 },
                                            ),
                                        )])
                                        .flex()
                                        .flex_col()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .child(
                                            div()
                                                .text_size(ui_text_size(14.))
                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                .child(tr("app.http.script_library_delete_title")),
                                        )
                                        .child(
                                            div()
                                                .mt(px(7.))
                                                .text_size(ui_text_size(12.))
                                                .text_color(colors.muted)
                                                .child(format!(
                                                    "{}{}{}",
                                                    tr("app.http.script_library_delete_prefix"),
                                                    name,
                                                    tr("app.http.script_library_delete_suffix")
                                                )),
                                        )
                                        .child(
                                            div()
                                                .mt(px(16.))
                                                .flex()
                                                .justify_end()
                                                .gap_2()
                                                .child(
                                                    Button::new("http-script-library-delete-cancel")
                                                        .debug_selector(|| {
                                                            "http-script-library-delete-cancel".into()
                                                        })
                                                        .label(tr("app.common.cancel"))
                                                        .small()
                                                        .ghost()
                                                        .on_click(cx.listener(
                                                            |this, _, _, cx| {
                                                                this.http_script_library_cancel_delete(
                                                                    cx,
                                                                );
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    Button::new(
                                                        "http-script-library-delete-confirm",
                                                    )
                                                    .debug_selector(|| {
                                                        "http-script-library-delete-confirm".into()
                                                    })
                                                    .label(tr("app.common.delete"))
                                                    .small()
                                                    .danger()
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.http_script_library_delete_confirmed(
                                                                window, cx,
                                                            );
                                                        },
                                                    )),
                                                ),
                                        ),
                                ),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod http_script_tests {
    use super::*;

    #[test]
    fn script_completion_matches_member_suffix() {
        assert!(http_script_completion_matches(
            "pm.variables.get",
            "pm.var"
        ));
        assert!(http_script_completion_matches(
            "pm.request.headers.get",
            "headers.g"
        ));
        assert!(http_script_completion_matches(
            "pm.response.text",
            "pm.respo"
        ));
        assert!(!http_script_completion_matches("pm.sendRequest", "zzz"));
    }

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
