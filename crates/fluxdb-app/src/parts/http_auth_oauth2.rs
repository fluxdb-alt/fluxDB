// OAuth 2.0 取 token（client_credentials / password / authorization_code）。
//
// 这是唯一会联网的鉴权类型：在发送线程里同步请求 token 端点，取回后按
// `Authorization: Bearer <token>` 使用。错误消息不回显响应正文，避免把
// 服务端回传的敏感字段带进日志。

pub(crate) fn http_auth_oauth2_access_token(
    fields: &std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    use http_auth_keys as keys;
    let get = |key: &str| fields.get(key).map(String::as_str).unwrap_or("").trim();
    let token_url = get(keys::TOKEN_URL);
    if token_url.is_empty() {
        return Err("OAuth 2.0 需要填写 Token URL".to_string());
    }
    let grant = {
        let value = get(keys::GRANT_TYPE);
        if value.is_empty() {
            "client_credentials"
        } else {
            value
        }
    };
    let mut form: Vec<(String, String)> = vec![("grant_type".to_string(), grant.to_string())];
    let client_id = get(keys::CLIENT_ID);
    if !client_id.is_empty() {
        form.push(("client_id".to_string(), client_id.to_string()));
    }
    let client_secret = get(keys::CLIENT_SECRET);
    if !client_secret.is_empty() {
        form.push(("client_secret".to_string(), client_secret.to_string()));
    }
    let scope = get(keys::SCOPE);
    if !scope.is_empty() {
        form.push(("scope".to_string(), scope.to_string()));
    }
    match grant {
        "client_credentials" => {}
        "password" => {
            form.push(("username".to_string(), get(keys::USERNAME).to_string()));
            form.push(("password".to_string(), get(keys::PASSWORD).to_string()));
        }
        "authorization_code" => {
            let code = get(keys::CODE);
            if code.is_empty() {
                return Err("OAuth 2.0 授权码模式需要填写授权码".to_string());
            }
            form.push(("code".to_string(), code.to_string()));
            let redirect = get(keys::REDIRECT_URI);
            if !redirect.is_empty() {
                form.push(("redirect_uri".to_string(), redirect.to_string()));
            }
        }
        other => {
            return Err(format!(
                "OAuth 2.0 不支持授权类型 {other}（可选 client_credentials / password / authorization_code）"
            ));
        }
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_REQUEST_TIMEOUT))
        .build()
        .into();
    let response = agent
        .post(token_url)
        .send_form(form.iter().map(|(key, value)| (key.as_str(), value.as_str())))
        .map_err(|error| match error {
            ureq::Error::Timeout(_) => "OAuth 2.0 取 token 超时".to_string(),
            ureq::Error::StatusCode(status) => {
                format!("OAuth 2.0 取 token 失败（HTTP {status}）")
            }
            _ => "OAuth 2.0 取 token 失败，请检查 Token URL 与网络".to_string(),
        })?;
    let mut body = String::new();
    {
        use std::io::Read as _;
        response
            .into_body()
            .into_reader()
            .take(1024 * 1024)
            .read_to_string(&mut body)
            .map_err(|_| "OAuth 2.0 token 响应读取失败".to_string())?;
    }
    let value: serde_json::Value = serde_json::from_str(&body)
        .map_err(|_| "OAuth 2.0 token 响应不是合法 JSON".to_string())?;
    value
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "OAuth 2.0 token 响应缺少 access_token".to_string())
}

#[cfg(test)]
mod http_auth_oauth2_tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn requires_token_url() {
        let error = http_auth_oauth2_access_token(&fields(&[])).unwrap_err();
        assert!(error.contains("Token URL"));
    }

    #[test]
    fn rejects_unknown_grant() {
        let error = http_auth_oauth2_access_token(&fields(&[
            (http_auth_keys::TOKEN_URL, "http://127.0.0.1:9/token"),
            (http_auth_keys::GRANT_TYPE, "implicit"),
        ]))
        .unwrap_err();
        assert!(error.contains("授权类型"));
    }
}
