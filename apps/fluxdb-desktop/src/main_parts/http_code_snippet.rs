// 把当前 HTTP 请求导出为可复制的代码片段。
//
// 只处理方法、URL、请求头与请求体，不展开鉴权与脚本结果；cURL 保留
// `--request` 与 `--data-raw` 的原始文本，Python 用 requests 原样发送。

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum HttpCodeSnippetKind {
    Curl,
    CurlWindows,
    Python,
}

impl HttpCodeSnippetKind {
    pub(crate) fn label(self) -> SharedString {
        match self {
            Self::Curl => tr("app.http.code_curl"),
            Self::CurlWindows => tr("app.http.code_curl_windows"),
            Self::Python => tr("app.http.code_python"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpCodeSnippet {
    pub kind: HttpCodeSnippetKind,
    pub code: String,
}

pub(crate) fn http_code_snippets(
    method: HttpMethod,
    url: &str,
    headers: &[(String, String)],
    body: &str,
) -> Vec<HttpCodeSnippet> {
    vec![
        HttpCodeSnippet {
            kind: HttpCodeSnippetKind::Curl,
            code: http_curl_snippet(method, url, headers, body, false),
        },
        HttpCodeSnippet {
            kind: HttpCodeSnippetKind::CurlWindows,
            code: http_curl_snippet(method, url, headers, body, true),
        },
        HttpCodeSnippet {
            kind: HttpCodeSnippetKind::Python,
            code: http_python_snippet(method, url, headers, body),
        },
    ]
}

/// 代码片段的着色类别；渲染层只按类别映射主题色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HttpCodeHighlight {
    Plain,
    /// 命令、HTTP 方法与 Python 关键字。
    Keyword,
    /// cURL 的 `--xxx` 选项。
    Flag,
    /// 单/双引号字符串（含转义）。
    String,
    Number,
}

/// 把片段切成 `(字节长度, 类别)`，相邻同类别已合并。
///
/// 只做轻量词法切分，不追求语法正确：字符串按引号与反斜杠转义闭合，
/// 其余按命令/选项/数字/标识符切段；长度之和必须等于原文，供 `TextRun` 直接使用。
pub(crate) fn http_code_segments(
    kind: HttpCodeSnippetKind,
    code: &str,
) -> Vec<(usize, HttpCodeHighlight)> {
    const KEYWORDS: &[&str] = &[
        "curl", "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "import", "from",
        "as", "def", "return", "None", "True", "False", "print", "requests",
    ];
    let python = kind == HttpCodeSnippetKind::Python;
    let mut segments: Vec<(usize, HttpCodeHighlight)> = Vec::new();
    let mut push = |len: usize, class| {
        if len == 0 {
            return;
        }
        if let Some((last_len, last_class)) = segments.last_mut() {
            if *last_class == class {
                *last_len += len;
                return;
            }
        }
        segments.push((len, class));
    };

    let mut i = 0usize;
    while i < code.len() {
        let ch = code[i..].chars().next().unwrap_or('\0');
        let start = i;
        // 字符串：闭合引号前允许 `\"` 之类的转义。
        if ch == '\'' || ch == '"' {
            i += ch.len_utf8();
            while i < code.len() {
                let current = code[i..].chars().next().unwrap_or('\0');
                i += current.len_utf8();
                if current == '\\' {
                    if let Some(escaped) = code[i..].chars().next() {
                        i += escaped.len_utf8();
                    }
                } else if current == ch {
                    break;
                }
            }
            push(i - start, HttpCodeHighlight::String);
            continue;
        }
        if python && ch == '#' {
            i = code[start..]
                .find('\n')
                .map(|offset| start + offset)
                .unwrap_or(code.len());
            push(i - start, HttpCodeHighlight::Plain);
            continue;
        }
        if ch == '-' && code[start..].starts_with("--") {
            i += 2;
            while i < code.len() {
                let current = code[i..].chars().next().unwrap_or('\0');
                if current.is_ascii_alphanumeric() || current == '-' || current == '_' {
                    i += current.len_utf8();
                } else {
                    break;
                }
            }
            push(i - start, HttpCodeHighlight::Flag);
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            i += ch.len_utf8();
            while i < code.len() {
                let current = code[i..].chars().next().unwrap_or('\0');
                if current.is_ascii_alphanumeric() || current == '_' {
                    i += current.len_utf8();
                } else {
                    break;
                }
            }
            let word = &code[start..i];
            let class = if KEYWORDS.contains(&word) {
                HttpCodeHighlight::Keyword
            } else {
                HttpCodeHighlight::Plain
            };
            push(i - start, class);
            continue;
        }
        if ch.is_ascii_digit() {
            i += ch.len_utf8();
            while i < code.len() {
                let current = code[i..].chars().next().unwrap_or('\0');
                if current.is_ascii_digit() {
                    i += current.len_utf8();
                } else {
                    break;
                }
            }
            push(i - start, HttpCodeHighlight::Number);
            continue;
        }
        i += ch.len_utf8();
        push(i - start, HttpCodeHighlight::Plain);
    }
    segments
}

/// 「代码」分区编辑器使用的语言名；只区分 cURL 与 Python 两套词法。
pub(crate) fn http_code_language(kind: HttpCodeSnippetKind) -> &'static str {
    if kind == HttpCodeSnippetKind::Python {
        "http-code-python"
    } else {
        "http-code-curl"
    }
}

/// 给「代码」分区的只读编辑器装上轻量词法高亮，避免为了选中复制改用纯文本。
pub(crate) fn http_code_highlighter_factory()
-> gpui_component::input::InputHighlighterFactory {
    std::rc::Rc::new(|language: &str| {
        let kind = match language {
            "http-code-python" => HttpCodeSnippetKind::Python,
            "http-code-curl" => HttpCodeSnippetKind::Curl,
            _ => return None,
        };
        Some(Box::new(HttpCodeInputHighlighter {
            kind,
            text: String::new(),
        }) as Box<dyn gpui_component::input::InputHighlighter>)
    })
}

struct HttpCodeInputHighlighter {
    kind: HttpCodeSnippetKind,
    text: String,
}

impl gpui_component::input::InputHighlighter for HttpCodeInputHighlighter {
    fn language(&self) -> SharedString {
        http_code_language(self.kind).into()
    }

    fn update(
        &mut self,
        _edit: Option<gpui_component::input::InputEdit>,
        text: &gpui_component::input::Rope,
        _folding: bool,
        _window: &mut gpui::Window,
        _cx: &mut gpui::Context<gpui_component::input::EditorState>,
    ) {
        self.text = text.to_string();
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn gpui_component::input::HighlightStyleResolver,
    ) -> Vec<(Range<usize>, gpui::HighlightStyle)> {
        let mut styles = Vec::new();
        let mut offset = 0usize;
        for (len, class) in http_code_segments(self.kind, &self.text) {
            let start = offset.max(range.start);
            let end = (offset + len).min(range.end);
            offset += len;
            if start >= end {
                continue;
            }
            let style = match class {
                HttpCodeHighlight::Plain => gpui::HighlightStyle::default(),
                HttpCodeHighlight::Keyword | HttpCodeHighlight::Flag => {
                    resolver.style("keyword").unwrap_or_default()
                }
                HttpCodeHighlight::String => {
                    resolver.style("string").unwrap_or_default()
                }
                HttpCodeHighlight::Number => {
                    resolver.style("number").unwrap_or_default()
                }
            };
            styles.push((start..end, style));
        }
        styles
    }

    fn fold_ranges(&self, _text: &gpui_component::input::Rope) -> Vec<gpui_component::input::FoldRange> {
        Vec::new()
    }
}

fn http_curl_quote(value: &str, windows: bool) -> String {
    if windows {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn http_curl_snippet(
    method: HttpMethod,
    url: &str,
    headers: &[(String, String)],
    body: &str,
    windows: bool,
) -> String {
    let mut code = format!(
        "curl --location --request {} {}",
        method.as_str(),
        http_curl_quote(url, windows)
    );
    let continuation = if windows { " ^" } else { " \\" };
    for (name, value) in headers {
        code.push_str(&format!(
            "{continuation}\n--header {}",
            http_curl_quote(&format!("{name}: {value}"), windows)
        ));
    }
    if !body.is_empty() {
        code.push_str(&format!(
            "{continuation}\n--data-raw {}",
            http_curl_quote(body, windows)
        ));
    }
    code
}

/// Python 字面量直接复用 JSON 字符串转义（两者对引号、反斜杠与控制字符兼容）。
fn http_python_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn http_python_snippet(
    method: HttpMethod,
    url: &str,
    headers: &[(String, String)],
    body: &str,
) -> String {
    let mut code = String::from("import requests\n\n");
    code.push_str(&format!("url = {}\n", http_python_string(url)));
    if !headers.is_empty() {
        code.push_str("headers = {\n");
        for (name, value) in headers {
            code.push_str(&format!(
                "    {}: {},\n",
                http_python_string(name),
                http_python_string(value)
            ));
        }
        code.push_str("}\n");
    }
    if !body.is_empty() {
        code.push_str(&format!("payload = {}\n", http_python_string(body)));
    }
    let mut call = format!(
        "requests.request({}, url",
        http_python_string(method.as_str())
    );
    if !headers.is_empty() {
        call.push_str(", headers=headers");
    }
    if !body.is_empty() {
        call.push_str(", data=payload");
    }
    call.push(')');
    code.push_str(&format!(
        "\nresponse = {call}\nprint(response.status_code)\nprint(response.text)\n"
    ));
    code
}
