// OpenAPI / Swagger / YApi 导入：把服务描述或接口平台数据转换为内部请求模型。
//
// 只读取传输所需字段；服务描述里的示例值用于填充可编辑请求，不在此处发起请求。

fn parse_openapi(
    root: &Value,
    fallback: &str,
    swagger2: bool,
    server_index: usize,
) -> Result<HttpImportBundle, String> {
    let root_name = root
        .pointer("/info/title")
        .and_then(value_text)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string());
    let server_urls = if swagger2 {
        Vec::new()
    } else {
        openapi_server_urls(root)
    };
    let base = if swagger2 {
        swagger_base_url(root)
    } else {
        server_urls
            .get(server_index)
            .or_else(|| server_urls.first())
            .cloned()
            .unwrap_or_default()
    };
    let consumes = root
        .get("consumes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(value_text)
        .collect::<Vec<_>>();
    let mut bundle = HttpImportBundle {
        format: Some(if swagger2 {
            HttpImportFormat::Swagger
        } else {
            HttpImportFormat::OpenApi
        }),
        root_name: root_name.clone(),
        server_urls,
        ..Default::default()
    };
    let Some(paths) = root.get("paths").and_then(Value::as_object) else {
        return Err("OpenAPI 缺少 paths".to_string());
    };
    let mut order = 0i64;
    let mut path_keys: Vec<&String> = paths.keys().collect();
    path_keys.sort();
    for path in path_keys {
        let Some(path_item) = paths.get(path).and_then(Value::as_object) else {
            continue;
        };
        let path_parameters = path_item
            .get("parameters")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for method in ["get", "post", "put", "patch", "delete", "head", "options", "trace"] {
            let Some(operation) = path_item.get(method).and_then(Value::as_object) else {
                continue;
            };
            let name = text_field(operation, &["summary", "operationId"])
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| format!("{} {}", method.to_ascii_uppercase(), path));
            let tag = operation
                .get("tags")
                .and_then(Value::as_array)
                .and_then(|tags| tags.first())
                .and_then(value_text);
            // 默认按 tags 分组；没有 tag 的请求直接落到导入目标文件夹。
            let mut folder_path = Vec::new();
            if let Some(tag) = tag.filter(|tag| !tag.trim().is_empty()) {
                folder_path.push(tag);
            }
            let parameters = operation
                .get("parameters")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .chain(path_parameters.iter())
                .filter_map(Value::as_object)
                .collect::<Vec<_>>();
            let query = parameters
                .iter()
                .filter(|parameter| {
                    parameter.get("in").and_then(value_text).as_deref() == Some("query")
                })
                .filter_map(|parameter| {
                    let name = text_field(parameter, &["name"])?;
                    let value = parameter
                        .get("example")
                        .and_then(value_text)
                        .or_else(|| {
                            parameter
                                .get("schema")
                                .and_then(|schema| schema.get("default"))
                                .and_then(value_text)
                        })
                        .unwrap_or_default();
                    Some((name, value))
                })
                .collect::<Vec<_>>();
            let mut headers = parameters
                .iter()
                .filter(|parameter| {
                    parameter.get("in").and_then(value_text).as_deref() == Some("header")
                })
                .filter_map(|parameter| {
                    let name = text_field(parameter, &["name"])?;
                    let value = parameter
                        .get("example")
                        .and_then(value_text)
                        .or_else(|| {
                            parameter
                                .get("schema")
                                .and_then(|schema| schema.get("default"))
                                .and_then(value_text)
                        })
                        .unwrap_or_default();
                    Some((name, value))
                })
                .collect::<Vec<_>>();
            let mut url = join_openapi_url(&base, path);
            if !query.is_empty() {
                let pairs = query
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>();
                url.push(if url.contains('?') { '&' } else { '?' });
                url.push_str(&pairs.join("&"));
            }
            let (body, body_kind, body_language, body_fields) = if swagger2 {
                swagger_body(operation, &parameters, &consumes)
            } else {
                openapi_body(operation)
            };
            if body_kind == "form_data" && !headers.iter().any(|(key, _)| key.eq_ignore_ascii_case("content-type")) {
                headers.push((
                    "Content-Type".to_string(),
                    "multipart/form-data".to_string(),
                ));
            }
            bundle.requests.push(HttpImportRequest {
                name,
                method: method.to_ascii_uppercase(),
                url,
                headers,
                body,
                body_kind,
                body_language,
                body_fields,
                path_params: Vec::new(),
                folder_path,
                sort_order: order,
            });
            order += 1;
        }
    }
    finish_bundle(bundle)
}

fn openapi_server_urls(root: &Value) -> Vec<String> {
    root.get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|server| server.get("url").and_then(value_text))
        .filter(|url| !url.trim().is_empty())
        .collect()
}

fn swagger_base_url(root: &Value) -> String {
    let scheme = root
        .get("schemes")
        .and_then(Value::as_array)
        .and_then(|schemes| schemes.first())
        .and_then(value_text)
        .unwrap_or_else(|| "https".to_string());
    let host = root
        .get("host")
        .and_then(value_text)
        .unwrap_or_default();
    let base_path = root
        .get("basePath")
        .and_then(value_text)
        .unwrap_or_default();
    if host.is_empty() {
        base_path
    } else {
        let base_path = base_path.trim_end_matches('/');
        format!("{scheme}://{host}{base_path}")
    }
}

fn join_openapi_url(base: &str, path: &str) -> String {
    if base.is_empty() {
        return path.to_string();
    }
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

fn openapi_body(operation: &Map<String, Value>) -> (String, String, String, Vec<fluxdb_core::HttpBodyField>) {
    let Some(content) = operation
        .get("requestBody")
        .and_then(|body| body.get("content"))
        .and_then(Value::as_object)
    else {
        return (String::new(), "none".to_string(), String::new(), Vec::new());
    };
    let content_type = ["application/json", "application/x-www-form-urlencoded", "multipart/form-data", "application/xml", "text/plain"]
        .iter()
        .find(|candidate| content.contains_key(**candidate))
        .copied()
        .or_else(|| content.keys().next().map(String::as_str))
        .unwrap_or("application/json");
    let media = &content[content_type];
    if content_type.contains("x-www-form-urlencoded") || content_type.contains("multipart/form-data") {
        let fields = media
            .get("schema")
            .and_then(|schema| schema.get("properties"))
            .and_then(Value::as_object)
            .map(|properties| {
                properties
                    .iter()
                    .map(|(name, schema)| fluxdb_core::HttpBodyField {
                        name: name.clone(),
                        value: schema_example(schema, 0)
                            .and_then(|value| value_text(&value))
                            .unwrap_or_default(),
                        enabled: true,
                        is_file: false,
                        description: String::new(),
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let kind = if content_type.contains("multipart/form-data") {
            "form_data"
        } else {
            "urlencoded"
        };
        return (String::new(), kind.to_string(), String::new(), fields);
    }
    let sample = media
        .get("example")
        .cloned()
        .or_else(|| media.get("schema").and_then(|schema| schema_example(schema, 0)))
        .unwrap_or(Value::Null);
    let body = if sample.is_null() {
        String::new()
    } else {
        serde_json::to_string(&sample).unwrap_or_default()
    };
    (
        body,
        "raw".to_string(),
        decode_body_language(content_type),
        Vec::new(),
    )
}

fn swagger_body(
    operation: &Map<String, Value>,
    parameters: &[&Map<String, Value>],
    consumes: &[String],
) -> (String, String, String, Vec<fluxdb_core::HttpBodyField>) {
    let consumes = operation
        .get("consumes")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(value_text).collect::<Vec<_>>())
        .filter(|values| !values.is_empty())
        .unwrap_or_else(|| consumes.to_vec());
    let content_type = consumes
        .first()
        .cloned()
        .unwrap_or_else(|| "application/json".to_string());
    if let Some(parameter) = parameters.iter().find(|parameter| {
        parameter.get("in").and_then(value_text).as_deref() == Some("body")
    }) {
        let sample = parameter
            .get("schema")
            .and_then(|schema| schema_example(schema, 0))
            .unwrap_or(Value::Null);
        let body = if sample.is_null() {
            String::new()
        } else {
            serde_json::to_string(&sample).unwrap_or_default()
        };
        return (
            body,
            "raw".to_string(),
            decode_body_language(&content_type),
            Vec::new(),
        );
    }
    let fields = parameters
        .iter()
        .filter(|parameter| {
            parameter.get("in").and_then(value_text).as_deref() == Some("formData")
        })
        .filter_map(|parameter| {
            let name = text_field(parameter, &["name"])?;
            Some(fluxdb_core::HttpBodyField {
                name,
                value: parameter
                    .get("default")
                    .and_then(value_text)
                    .unwrap_or_default(),
                enabled: true,
                is_file: false,
                description: String::new(),
            })
        })
        .collect::<Vec<_>>();
    if fields.is_empty() {
        (String::new(), "none".to_string(), String::new(), Vec::new())
    } else {
        let kind = if content_type.contains("multipart/form-data") {
            "form_data"
        } else {
            "urlencoded"
        };
        (String::new(), kind.to_string(), String::new(), fields)
    }
}

fn schema_example(schema: &Value, depth: usize) -> Option<Value> {
    if depth > 6 {
        return None;
    }
    if let Some(example) = schema.get("example").or_else(|| schema.get("default")) {
        return Some(example.clone());
    }
    if let Some(value) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|values| values.first())
    {
        return Some(value.clone());
    }
    for key in ["allOf", "oneOf", "anyOf"] {
        if let Some(first) = schema
            .get(key)
            .and_then(Value::as_array)
            .and_then(|values| values.first())
            && let Some(example) = schema_example(first, depth + 1)
        {
            return Some(example);
        }
    }
    let kind = schema
        .get("type")
        .and_then(value_text)
        .unwrap_or_else(|| {
            if schema.get("properties").is_some() {
                "object".to_string()
            } else {
                String::new()
            }
        });
    match kind.as_str() {
        "object" => {
            let mut object = Map::new();
            if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
                for (name, property) in properties {
                    object.insert(
                        name.clone(),
                        schema_example(property, depth + 1).unwrap_or(Value::Null),
                    );
                }
            }
            Some(Value::Object(object))
        }
        "array" => Some(Value::Array(vec![
            schema
                .get("items")
                .and_then(|items| schema_example(items, depth + 1))
                .unwrap_or(Value::Null),
        ])),
        "integer" | "number" => Some(Value::from(0)),
        "boolean" => Some(Value::Bool(false)),
        "string" => Some(Value::String(String::new())),
        _ => None,
    }
}

/// 沿 parent_id 上溯生成完整分类路径；深度上限防脏数据成环。
fn yapi_category_path(
    id: &str,
    entries: &std::collections::BTreeMap<String, (String, Option<String>)>,
) -> Vec<String> {
    let mut path = Vec::new();
    let mut current = Some(id);
    for _ in 0..32 {
        let Some((name, parent)) = current.and_then(|id| entries.get(id)) else {
            break;
        };
        path.push(name.clone());
        current = parent.as_deref();
    }
    path.reverse();
    path
}

fn parse_yapi(root: &Value, fallback: &str) -> Result<HttpImportBundle, String> {
    let (interfaces, categories, project_name, base_path) = if root.is_array() {
        (
            root.as_array().cloned().unwrap_or_default(),
            Vec::new(),
            String::new(),
            String::new(),
        )
    } else {
        let object = root.as_object().ok_or("YApi 根节点不是对象")?;
        let interfaces = object
            .get("interfaces")
            .or_else(|| object.get("apis"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let categories = object
            .get("cats")
            .or_else(|| object.get("categories"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let project_name = object
            .get("project")
            .and_then(|project| project.get("name"))
            .or_else(|| object.get("name"))
            .and_then(value_text)
            .unwrap_or_default();
        let base_path = object
            .get("basepath")
            .or_else(|| object.get("basePath"))
            .or_else(|| {
                object
                    .get("project")
                    .and_then(|project| project.get("basepath"))
            })
            .and_then(value_text)
            .unwrap_or_default();
        (interfaces, categories, project_name, base_path)
    };
    let root_name = if project_name.trim().is_empty() {
        fallback.to_string()
    } else {
        project_name
    };
    let mut category_entries: std::collections::BTreeMap<String, (String, Option<String>)> =
        std::collections::BTreeMap::new();
    for category in &categories {
        let Some(object) = category.as_object() else {
            continue;
        };
        let Some(id) = text_field(object, &["_id", "id"]) else {
            continue;
        };
        let name = text_field(object, &["name"]).unwrap_or_else(|| "Folder".to_string());
        let parent = text_field(object, &["parent_id", "parentId"]);
        category_entries.insert(id, (name, parent));
    }
    let category_path = |id: &str| yapi_category_path(id, &category_entries);
    let mut bundle = HttpImportBundle {
        format: Some(HttpImportFormat::YApi),
        root_name: root_name.clone(),
        ..Default::default()
    };
    for (index, interface) in interfaces.iter().enumerate() {
        let Some(object) = interface.as_object() else {
            continue;
        };
        let path_value = text_field(object, &["path", "url"]).unwrap_or_default();
        let method = text_field(object, &["method"]).unwrap_or_else(|| "GET".to_string());
        let name = text_field(object, &["title", "name"])
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| path_value.clone());
        let url = if base_path.is_empty() || path_value.starts_with("http") {
            path_value
        } else {
            join_openapi_url(&base_path, &path_value)
        };
        if url.trim().is_empty() {
            continue;
        }
        let headers = yapi_pairs(object.get("req_headers"));
        let mut query = yapi_pairs(object.get("req_query"));
        if !query.is_empty() {
            let pairs = query
                .drain(..)
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>();
            let mut url = url;
            url.push(if url.contains('?') { '&' } else { '?' });
            url.push_str(&pairs.join("&"));
            bundle.requests.push(HttpImportRequest {
                name,
                method: method.to_ascii_uppercase(),
                url,
                headers,
                body: String::new(),
                body_kind: "none".to_string(),
                body_language: String::new(),
                body_fields: Vec::new(),
                path_params: Vec::new(),
                folder_path: vec![root_name.clone()],
                sort_order: index as i64,
            });
            continue;
        }
        let body_type = text_field(object, &["req_body_type"]).unwrap_or_default();
        let body_fields = yapi_pairs(object.get("req_body_form"));
        let body_text = text_field(object, &["req_body_other"]).unwrap_or_default();
        let (body, body_kind, body_language, fields) =
            if !body_fields.is_empty() || body_type.contains("form") {
                let kind = if body_type.contains("form-data") {
                    "form_data"
                } else {
                    "urlencoded"
                };
                let fields = body_fields
                    .into_iter()
                    .map(|(name, value)| fluxdb_core::HttpBodyField {
                        name,
                        value,
                        enabled: true,
                        is_file: false,
                        description: String::new(),
                    })
                    .collect();
                (String::new(), kind.to_string(), String::new(), fields)
            } else if !body_text.trim().is_empty() {
                let language = guess_language(&body_text, &body_type);
                (body_text, "raw".to_string(), language, Vec::new())
            } else {
                (String::new(), "none".to_string(), String::new(), Vec::new())
            };
        let folder = text_field(object, &["catid", "catId"])
            .map(|id| category_path(&id))
            .unwrap_or_default();
        let mut folder_path = vec![root_name.clone()];
        folder_path.extend(folder);
        bundle.requests.push(HttpImportRequest {
            name,
            method: method.to_ascii_uppercase(),
            url,
            headers,
            body,
            body_kind,
            body_language,
            body_fields: fields,
            path_params: Vec::new(),
            folder_path,
            sort_order: index as i64,
        });
    }
    finish_bundle(bundle)
}

fn yapi_pairs(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(value) = value else {
        return Vec::new();
    };
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let object = item.as_object()?;
                let name = text_field(object, &["name", "key"])?;
                Some((
                    name,
                    text_field(object, &["value"]).unwrap_or_default(),
                ))
            })
            .collect(),
        Value::String(text) => text
            .lines()
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
            .collect(),
        _ => Vec::new(),
    }
}


