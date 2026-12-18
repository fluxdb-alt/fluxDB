// OAuth 1.0 签名（HMAC-SHA1 / HMAC-SHA256 / PLAINTEXT）。

pub(crate) fn http_auth_oauth1_authorization(
    fields: &std::collections::BTreeMap<String, String>,
    method: &str,
    url: &str,
) -> Result<String, String> {
    let now = time::OffsetDateTime::now_utc();
    let timestamp = now.unix_timestamp().to_string();
    let nonce = format!("{:x}", now.unix_timestamp_nanos());
    http_auth_oauth1_authorization_at(fields, method, url, &timestamp, &nonce)
}

/// 取字段值；空串回退到默认值（`HttpAuthConfig::get_or` 的裸 map 版本）。
fn http_auth_oauth1_get_or(
    fields: &std::collections::BTreeMap<String, String>,
    key: &str,
    default: &str,
) -> String {
    match fields.get(key).map(String::as_str) {
        Some(value) if !value.trim().is_empty() => value.to_string(),
        _ => default.to_string(),
    }
}

/// 指定 timestamp/nonce 的版本，便于用固定输入做测试。
fn http_auth_oauth1_authorization_at(
    fields: &std::collections::BTreeMap<String, String>,
    method: &str,
    url: &str,
    timestamp: &str,
    nonce: &str,
) -> Result<String, String> {
    use http_auth_keys as keys;

    let consumer_key = http_auth_oauth1_get_or(fields, keys::CONSUMER_KEY, "");
    let consumer_secret = http_auth_oauth1_get_or(fields, keys::CONSUMER_SECRET, "");
    let token = http_auth_oauth1_get_or(fields, keys::TOKEN, "");
    let token_secret = http_auth_oauth1_get_or(fields, keys::TOKEN_SECRET, "");
    let realm = fields
        .get(keys::REALM)
        .map(String::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let signature_method = match http_auth_oauth1_get_or(fields, keys::SIGNATURE_METHOD, "HMAC-SHA1")
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "HMAC-SHA1" => "HMAC-SHA1",
        "HMAC-SHA256" => "HMAC-SHA256",
        "PLAINTEXT" => "PLAINTEXT",
        _ => return Err("不支持的 OAuth 1.0 签名方法".to_string()),
    };

    let parsed = url::Url::parse(url).map_err(|_| "OAuth 1.0 的 URL 无效".to_string())?;

    let mut params: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    params.push(("oauth_consumer_key".to_string(), consumer_key.clone()));
    if !token.is_empty() {
        params.push(("oauth_token".to_string(), token.clone()));
    }
    params.push((
        "oauth_signature_method".to_string(),
        signature_method.to_string(),
    ));
    params.push(("oauth_timestamp".to_string(), timestamp.to_string()));
    params.push(("oauth_nonce".to_string(), nonce.to_string()));
    params.push(("oauth_version".to_string(), "1.0".to_string()));

    let mut encoded: Vec<(String, String)> = params
        .iter()
        .map(|(key, value)| (http_auth_percent(key), http_auth_percent(value)))
        .collect();
    encoded.sort();
    let normalized = encoded
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");

    let mut base_url = parsed;
    base_url.set_query(None);
    base_url.set_fragment(None);
    let base_url = base_url.to_string();

    let base_string = format!(
        "{}&{}&{}",
        method.to_ascii_uppercase(),
        http_auth_percent(&base_url),
        http_auth_percent(&normalized)
    );
    let signing_key = format!(
        "{}&{}",
        http_auth_percent(&consumer_secret),
        http_auth_percent(&token_secret)
    );

    let signature = match signature_method {
        "HMAC-SHA1" => {
            use hmac::{Hmac, Mac as _};
            let mut mac = Hmac::<sha1::Sha1>::new_from_slice(signing_key.as_bytes())
                .map_err(|_| "OAuth 1.0 签名密钥无效".to_string())?;
            mac.update(base_string.as_bytes());
            http_auth_b64(&mac.finalize().into_bytes())
        }
        "HMAC-SHA256" => {
            use hmac::{Hmac, Mac as _};
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(signing_key.as_bytes())
                .map_err(|_| "OAuth 1.0 签名密钥无效".to_string())?;
            mac.update(base_string.as_bytes());
            http_auth_b64(&mac.finalize().into_bytes())
        }
        _ => signing_key.clone(),
    };

    let mut parts = Vec::new();
    if !realm.is_empty() {
        parts.push(format!(
            "realm=\"{}\"",
            realm.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    parts.push(format!(
        "oauth_consumer_key=\"{}\"",
        http_auth_percent(&consumer_key)
    ));
    if !token.is_empty() {
        parts.push(format!("oauth_token=\"{}\"", http_auth_percent(&token)));
    }
    parts.push(format!(
        "oauth_signature_method=\"{}\"",
        http_auth_percent(signature_method)
    ));
    parts.push(format!(
        "oauth_timestamp=\"{}\"",
        http_auth_percent(timestamp)
    ));
    parts.push(format!("oauth_nonce=\"{}\"", http_auth_percent(nonce)));
    parts.push("oauth_version=\"1.0\"".to_string());
    parts.push(format!(
        "oauth_signature=\"{}\"",
        http_auth_percent(&signature)
    ));

    Ok(format!("OAuth {}", parts.join(", ")))
}

#[cfg(test)]
mod http_auth_oauth1_tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn hmac_sha1_matches_oauth_core_example() {
        // OAuth Core 1.0 第 5 节示例（photos.example.net）。
        let fields = fields(&[
            (http_auth_keys::CONSUMER_KEY, "dpf43f3p2l4k3l03"),
            (http_auth_keys::CONSUMER_SECRET, "kd94hf93k423kf44"),
            (http_auth_keys::TOKEN, "nnch734d00sl2jdk"),
            (http_auth_keys::TOKEN_SECRET, "pfkkdhi9sl3r4s00"),
            (http_auth_keys::SIGNATURE_METHOD, "HMAC-SHA1"),
        ]);
        let header = http_auth_oauth1_authorization_at(
            &fields,
            "GET",
            "http://photos.example.net/photos?file=vacation.jpg&size=original",
            "1191242096",
            "kllo9940pd9333jh",
        )
        .expect("oauth1 header");
        assert!(header.starts_with("OAuth "));
        assert!(header.contains(
            "oauth_signature=\"tR3%2BTy81lMeYAr%2FFid0kMTYa%2FWM%3D\""
        ));
    }

    #[test]
    fn plaintext_signature_is_signing_key() {
        let fields = fields(&[
            (http_auth_keys::CONSUMER_KEY, "ck"),
            (http_auth_keys::CONSUMER_SECRET, "cs"),
            (http_auth_keys::TOKEN, "tok"),
            (http_auth_keys::TOKEN_SECRET, "ts"),
            (http_auth_keys::SIGNATURE_METHOD, "plaintext"),
        ]);
        let header = http_auth_oauth1_authorization_at(
            &fields,
            "GET",
            "https://example.com/a?x=1",
            "137131201",
            "abc",
        )
        .expect("oauth1 header");
        assert!(header.contains("oauth_signature_method=\"PLAINTEXT\""));
        assert!(header.contains("oauth_signature=\"cs%26ts\""));
    }

    #[test]
    fn realm_only_when_present_and_token_optional() {
        let fields = fields(&[
            (http_auth_keys::CONSUMER_KEY, "ck"),
            (http_auth_keys::CONSUMER_SECRET, "cs"),
            (http_auth_keys::SIGNATURE_METHOD, "PLAINTEXT"),
        ]);
        let header = http_auth_oauth1_authorization_at(
            &fields,
            "GET",
            "https://example.com/",
            "1",
            "n",
        )
        .expect("oauth1 header");
        assert!(!header.contains("realm="));
        assert!(!header.contains("oauth_token="));
        assert!(header.contains("oauth_consumer_key=\"ck\""));
    }

    #[test]
    fn unknown_signature_method_is_rejected() {
        let fields = fields(&[
            (http_auth_keys::CONSUMER_KEY, "ck"),
            (http_auth_keys::SIGNATURE_METHOD, "RSA-SHA1"),
        ]);
        let error = http_auth_oauth1_authorization_at(
            &fields,
            "GET",
            "https://example.com/",
            "1",
            "n",
        )
        .expect_err("unsupported method");
        assert!(error.contains("签名方法"));
    }
}
