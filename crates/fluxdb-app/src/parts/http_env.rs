// HTTP 环境变量：`{{name}}` 替换与 `.env` 行解析。
//
// 放在 app 层而不是界面层：发送链路与设置页共用同一套规则，且这里是
// 「用户输入 → 实际发出的请求」的唯一边界，必须有可回归的单测。

/// 模板里出现、但当前环境没有定义的变量名（按首次出现顺序，去重）。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HttpEnvResolveError {
    pub missing: Vec<String>,
}

/// 模板解析后的分段：界面据此给变量值着色、悬停显示来源。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HttpTemplateSegment {
    /// 变量名；`None` 表示字面量。
    pub name: Option<String>,
    /// 展示文本：字面量原样，变量为解析后的值（缺失时保留 `{{name}}`）。
    pub text: String,
    /// 变量未定义（或循环引用）。
    pub missing: bool,
}

/// 把模板中的 `{{name}}` 替换成环境变量值。
///
/// - 变量名两侧空白会被忽略；空名 `{{}}` 原样保留。
/// - 变量值里继续出现的 `{{...}}` 会递归展开，与 Postman 的嵌套变量一致。
/// - 循环引用按缺失处理并保留原样，不会死循环。
/// - 有未定义变量时整体失败并返回缺失名单；调用方不应发送半成品请求。
pub fn resolve_http_env_template(
    template: &str,
    vars: &BTreeMap<String, String>,
) -> Result<String, HttpEnvResolveError> {
    let mut missing = Vec::new();
    let mut segments = Vec::new();
    push_template_segments(template, vars, &mut Vec::new(), &mut missing, &mut segments);
    if missing.is_empty() {
        Ok(segments.into_iter().map(|segment| segment.text).collect())
    } else {
        Err(HttpEnvResolveError { missing })
    }
}

/// 解析成展示分段：不失败，缺失变量保留原样并标记 `missing`。
///
/// 界面用它给变量值着色并提供悬停提示；发送链路用
/// [`resolve_http_env_template_lossy`] 按字面量继续发送。
pub fn resolve_http_env_template_segments(
    template: &str,
    vars: &BTreeMap<String, String>,
) -> Vec<HttpTemplateSegment> {
    let mut missing = Vec::new();
    let mut segments = Vec::new();
    push_template_segments(template, vars, &mut Vec::new(), &mut missing, &mut segments);
    segments
}

/// 宽松解析：未定义变量保留 `{{name}}` 原样，发送链路直接按字面量使用。
pub fn resolve_http_env_template_lossy(
    template: &str,
    vars: &BTreeMap<String, String>,
) -> String {
    resolve_http_env_template_segments(template, vars)
        .into_iter()
        .map(|segment| segment.text)
        .collect()
}

fn push_literal(segments: &mut Vec<HttpTemplateSegment>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = segments.last_mut()
        && last.name.is_none()
    {
        last.text.push_str(text);
        return;
    }
    segments.push(HttpTemplateSegment {
        name: None,
        text: text.to_string(),
        missing: false,
    });
}

fn record_missing(missing: &mut Vec<String>, name: &str) {
    if !missing.iter().any(|existing| existing == name) {
        missing.push(name.to_string());
    }
}

fn push_template_segments(
    template: &str,
    vars: &BTreeMap<String, String>,
    stack: &mut Vec<String>,
    missing: &mut Vec<String>,
    segments: &mut Vec<HttpTemplateSegment>,
) {
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            break;
        };
        push_literal(segments, &rest[..start]);
        let name = after_start[..end].trim();
        if name.is_empty() {
            push_literal(segments, "{{}}");
        } else if stack.iter().any(|seen| seen == name) {
            record_missing(missing, name);
            segments.push(HttpTemplateSegment {
                name: Some(name.to_string()),
                text: format!("{{{{{name}}}}}"),
                missing: true,
            });
        } else if let Some(value) = vars.get(name) {
            stack.push(name.to_string());
            let mut inner = Vec::new();
            push_template_segments(value, vars, stack, missing, &mut inner);
            stack.pop();
            // 嵌套变量统一挂到最外层变量名下：界面显示最终值，悬停仍能看出是哪个变量。
            let text: String = inner.iter().map(|segment| segment.text.as_str()).collect();
            segments.push(HttpTemplateSegment {
                name: Some(name.to_string()),
                text,
                missing: inner.iter().any(|segment| segment.missing),
            });
        } else {
            record_missing(missing, name);
            // 缺失位置保留原样，便于界面定位。
            segments.push(HttpTemplateSegment {
                name: Some(name.to_string()),
                text: format!("{{{{{name}}}}}"),
                missing: true,
            });
        }
        rest = &after_start[end + 2..];
    }
    push_literal(segments, rest);
}

/// 按当前环境组装发送与脚本共用的变量表。
///
/// 前置 URL 以 `baseUrl` 作为内置变量注入，模板 `{{baseUrl}}` 与脚本
/// `pm.environment.get("baseUrl")` 都能直接读取；显式变量同名时覆盖它。
pub fn http_environment_variables(
    env: &fluxdb_core::HttpEnvironment,
) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    let base_url = env.base_url.trim();
    if !base_url.is_empty() {
        vars.insert("baseUrl".to_string(), base_url.to_string());
    }
    for var in &env.variables {
        if !var.name.trim().is_empty() {
            vars.insert(var.name.clone(), var.value.clone());
        }
    }
    vars
}

/// 解析 `.env` 风格的行：`NAME=VALUE`。
///
/// 空行与 `#` 开头的行跳过；`NAME` 去空白，`VALUE` 原样保留（不 trim，避免吞掉
/// 前后有意空格）。缺少 `=` 或变量名为空时返回带行号的错误，便于界面提示。
pub fn parse_http_env_lines(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            return Err(format!("第 {} 行缺少 `=`", index + 1));
        };
        let name = name.trim();
        if name.is_empty() {
            return Err(format!("第 {} 行变量名为空", index + 1));
        }
        out.push((name.to_string(), value.to_string()));
    }
    Ok(out)
}

/// 把变量表渲染成 `.env` 文本，按 name 排序，便于界面回填且输出稳定。
pub fn format_http_env_lines(vars: &BTreeMap<String, String>) -> String {
    vars.iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod http_env_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn vars(items: &[(&str, &str)]) -> BTreeMap<String, String> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn resolves_named_placeholders_once() {
        let map = vars(&[("base", "https://example.com"), ("id", "42")]);
        let text = "{{ base }}/users/{{id}}?next={{base}}";
        assert_eq!(
            resolve_http_env_template(text, &map).expect("must resolve"),
            "https://example.com/users/42?next=https://example.com"
        );
    }

    #[test]
    fn missing_variables_are_reported_without_leaking_values() {
        let map = vars(&[("token", "secret-value")]);
        let error = resolve_http_env_template("{{token}}/{{nope}}", &map).expect_err("must fail");
        assert_eq!(error.missing, vec!["nope".to_string()]);
        assert!(!format!("{error:?}").contains("secret-value"));
    }

    #[test]
    fn resolves_nested_variables() {
        let map = vars(&[
            ("host", "example.com"),
            ("base", "https://{{host}}/api"),
            ("id", "42"),
        ]);
        assert_eq!(
            resolve_http_env_template("{{base}}/users/{{id}}", &map).expect("must resolve"),
            "https://example.com/api/users/42"
        );
    }

    #[test]
    fn cyclic_variables_are_reported_without_hanging() {
        let map = vars(&[("a", "{{b}}"), ("b", "{{a}}")]);
        let error = resolve_http_env_template("{{a}}", &map).expect_err("must fail");
        assert!(error.missing.contains(&"a".to_string()));
    }

    #[test]
    fn no_variables_leaves_text_untouched() {
        let text = "https://example.com/a?b={c}";
        assert_eq!(
            resolve_http_env_template(text, &BTreeMap::new()).unwrap(),
            text
        );
    }

    #[test]
    fn segments_mark_resolved_and_missing_variables() {
        let map = vars(&[("id", "42")]);
        assert_eq!(
            resolve_http_env_template_segments("/u/{{id}}/{{nope}}", &map),
            vec![
                HttpTemplateSegment {
                    name: None,
                    text: "/u/".to_string(),
                    missing: false,
                },
                HttpTemplateSegment {
                    name: Some("id".to_string()),
                    text: "42".to_string(),
                    missing: false,
                },
                HttpTemplateSegment {
                    name: None,
                    text: "/".to_string(),
                    missing: false,
                },
                HttpTemplateSegment {
                    name: Some("nope".to_string()),
                    text: "{{nope}}".to_string(),
                    missing: true,
                },
            ]
        );
    }

    #[test]
    fn lossy_resolution_keeps_missing_placeholders_literal() {
        let map = vars(&[("id", "42")]);
        assert_eq!(
            resolve_http_env_template_lossy("/u/{{id}}/{{nope}}", &map),
            "/u/42/{{nope}}"
        );
    }

    #[test]
    fn nested_segment_keeps_outer_name_with_resolved_text() {
        let map = vars(&[("host", "example.com"), ("base", "https://{{host}}")]);
        let segments = resolve_http_env_template_segments("{{base}}/x", &map);
        assert_eq!(segments[0].name.as_deref(), Some("base"));
        assert_eq!(segments[0].text, "https://example.com");
        assert!(!segments[0].missing);
    }

    #[test]
    fn environment_variables_include_base_url_and_keep_explicit_override() {
        let env = fluxdb_core::HttpEnvironment {
            base_url: " https://api.example.com ".into(),
            variables: vec![
                fluxdb_core::HttpEnvironmentVariable {
                    name: "token".into(),
                    value: "t-1".into(),
                },
                fluxdb_core::HttpEnvironmentVariable {
                    name: "baseUrl".into(),
                    value: "https://override.example.com".into(),
                },
            ],
            ..Default::default()
        };
        let resolved = http_environment_variables(&env);
        assert_eq!(
            resolved.get("baseUrl").map(String::as_str),
            Some("https://override.example.com")
        );
        assert_eq!(resolved.get("token").map(String::as_str), Some("t-1"));

        let only_base = fluxdb_core::HttpEnvironment {
            base_url: "https://api.example.com".into(),
            ..Default::default()
        };
        assert_eq!(
            http_environment_variables(&only_base)
                .get("baseUrl")
                .map(String::as_str),
            Some("https://api.example.com")
        );
    }

    #[test]
    fn parses_env_lines_and_reports_line_numbers() {
        let parsed = parse_http_env_lines("# comment\n\nbaseUrl=http://localhost:8080\nname=a=b\n")
            .expect("must parse");
        assert_eq!(
            parsed,
            vec![
                ("baseUrl".to_string(), "http://localhost:8080".to_string()),
                ("name".to_string(), "a=b".to_string()),
            ]
        );
        let error = parse_http_env_lines("ok=1\nbroken line").expect_err("must fail");
        assert!(error.contains("第 2 行"));
        assert!(!error.contains("broken line"));
    }

    #[test]
    fn formats_stably_sorted() {
        let map = vars(&[("b", "2"), ("a", "1")]);
        assert_eq!(format_http_env_lines(&map), "a=1\nb=2");
    }
}
