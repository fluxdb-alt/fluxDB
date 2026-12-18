// Digest 鉴权：按服务器 401 挑战计算 Authorization。

pub(crate) fn http_auth_digest_response(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
    challenge: &str,
) -> Result<String, String> {
    let cnonce = format!("{:x}", time::OffsetDateTime::now_utc().unix_timestamp_nanos());
    http_auth_digest_response_with_cnonce(fields, request, challenge, &cnonce)
}

/// 指定 cnonce 的版本，便于用 RFC 2617 固定向量做测试。
fn http_auth_digest_response_with_cnonce(
    fields: &std::collections::BTreeMap<String, String>,
    request: &HttpAuthRequest<'_>,
    challenge: &str,
    cnonce: &str,
) -> Result<String, String> {
    use http_auth_keys as keys;

    let challenge = challenge.trim();
    let params_input = match challenge.split_once(' ') {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("Digest") => rest.trim_start(),
        _ => challenge,
    };
    let params = http_auth_digest_parse_params(params_input);
    let realm = params.get("realm").cloned().unwrap_or_default();
    let nonce = params
        .get("nonce")
        .cloned()
        .ok_or_else(|| "Digest 挑战缺少 nonce".to_string())?;
    let opaque = params.get("opaque").cloned();
    let algorithm = params
        .get("algorithm")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "MD5".to_string());

    let lower = algorithm.to_ascii_lowercase();
    let (base_algorithm, session) = if lower == "md5" {
        ("MD5", false)
    } else if lower == "md5-sess" {
        ("MD5", true)
    } else if lower == "sha-256" {
        ("SHA-256", false)
    } else if lower == "sha-256-sess" {
        ("SHA-256", true)
    } else {
        return Err("不支持的 Digest 算法".to_string());
    };

    // qop 只接受 auth；服务器给出 auth,auth-int 时仍可用 auth。
    let qop = params
        .get("qop")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let mut use_qop = false;
    if let Some(qop_value) = &qop {
        let mut has_auth = false;
        let mut has_auth_int = false;
        for item in qop_value.split(',') {
            match item.trim().to_ascii_lowercase().as_str() {
                "auth" => has_auth = true,
                "auth-int" => has_auth_int = true,
                _ => {}
            }
        }
        if has_auth {
            use_qop = true;
        } else if has_auth_int {
            return Err("Digest 不支持 auth-int".to_string());
        } else {
            return Err("Digest 不支持的 qop".to_string());
        }
    }

    let username = fields.get(keys::USERNAME).map(String::as_str).unwrap_or("");
    let password = fields.get(keys::PASSWORD).map(String::as_str).unwrap_or("");

    let parsed =
        url::Url::parse(request.url).map_err(|_| "Digest 的 URL 无效".to_string())?;
    let uri = match parsed.query() {
        Some(query) if !query.is_empty() => format!("{}?{query}", parsed.path()),
        _ => parsed.path().to_string(),
    };

    let ha1_initial = http_auth_digest_hash(
        base_algorithm,
        format!("{username}:{realm}:{password}").as_bytes(),
    );
    let ha1 = if session {
        http_auth_digest_hash(
            base_algorithm,
            format!("{ha1_initial}:{nonce}:{cnonce}").as_bytes(),
        )
    } else {
        ha1_initial
    };
    let ha2 = http_auth_digest_hash(
        base_algorithm,
        format!("{}:{uri}", request.method).as_bytes(),
    );

    let nc = "00000001";
    let response = if use_qop {
        http_auth_digest_hash(
            base_algorithm,
            format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}").as_bytes(),
        )
    } else {
        http_auth_digest_hash(base_algorithm, format!("{ha1}:{nonce}:{ha2}").as_bytes())
    };

    let mut parts = vec![
        format!("username=\"{}\"", http_auth_digest_quote(username)),
        format!("realm=\"{}\"", http_auth_digest_quote(&realm)),
        format!("nonce=\"{}\"", http_auth_digest_quote(&nonce)),
        format!("uri=\"{}\"", http_auth_digest_quote(&uri)),
        format!("response=\"{response}\""),
    ];
    if use_qop {
        parts.push("qop=auth".to_string());
        parts.push(format!("nc={nc}"));
        parts.push(format!("cnonce=\"{}\"", http_auth_digest_quote(cnonce)));
    }
    parts.push(format!("algorithm={algorithm}"));
    if let Some(opaque) = opaque {
        parts.push(format!("opaque=\"{}\"", http_auth_digest_quote(&opaque)));
    }

    Ok(format!("Digest {}", parts.join(", ")))
}

/// 解析 `Digest realm="...", nonce="...", qop="auth", algorithm=MD5`。
/// 键统一小写；值支持带引号（含转义）和不带引号。
fn http_auth_digest_parse_params(
    input: &str,
) -> std::collections::BTreeMap<String, String> {
    let mut params = std::collections::BTreeMap::new();
    let bytes = input.as_bytes();
    let mut index = 0;
    let len = bytes.len();
    while index < len {
        while index < len
            && (bytes[index].is_ascii_whitespace() || bytes[index] == b',')
        {
            index += 1;
        }
        if index >= len {
            break;
        }
        let key_start = index;
        while index < len && bytes[index] != b'=' && bytes[index] != b',' {
            index += 1;
        }
        let key = input[key_start..index].trim().to_ascii_lowercase();
        if index >= len || bytes[index] != b'=' {
            continue;
        }
        index += 1;
        while index < len && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let value = if index < len && bytes[index] == b'"' {
            index += 1;
            let mut value = String::new();
            while index < len {
                match bytes[index] {
                    b'\\' if index + 1 < len => {
                        value.push(bytes[index + 1] as char);
                        index += 2;
                    }
                    b'"' => {
                        index += 1;
                        break;
                    }
                    byte => {
                        value.push(byte as char);
                        index += 1;
                    }
                }
            }
            value
        } else {
            let value_start = index;
            while index < len && bytes[index] != b',' {
                index += 1;
            }
            input[value_start..index].trim().to_string()
        };
        if !key.is_empty() {
            params.insert(key, value);
        }
    }
    params
}

fn http_auth_digest_quote(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn http_auth_digest_hash(algorithm: &str, data: &[u8]) -> String {
    let bytes: Vec<u8> = if algorithm.eq_ignore_ascii_case("SHA-256") {
        use sha2::Digest as _;
        let mut hasher = sha2::Sha256::new();
        hasher.update(data);
        hasher.finalize().to_vec()
    } else {
        use md5::Digest as _;
        let mut hasher = md5::Md5::new();
        hasher.update(data);
        hasher.finalize().to_vec()
    };
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod http_auth_digest_tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn matches_rfc2617_md5_example() {
        let fields = fields(&[
            (http_auth_keys::USERNAME, "Mufasa"),
            (http_auth_keys::PASSWORD, "Circle Of Life"),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "http://www.example.com/dir/index.html",
            headers: "",
            body: b"",
        };
        let challenge = "Digest realm=\"testrealm@host.com\", \
            nonce=\"dcd98b7102dd2f0e8b11d0f600bfb0c093\", \
            qop=\"auth\", \
            opaque=\"5ccc069c403ebaf9f0171e9517f40e41\", \
            algorithm=MD5";
        let header =
            http_auth_digest_response_with_cnonce(&fields, &request, challenge, "0a4f113b")
                .expect("digest header");
        assert!(
            header.contains("response=\"6629fae49393a05397450978507c4ef1\""),
            "{header}"
        );
        assert!(header.contains("qop=auth"));
        assert!(header.contains("nc=00000001"));
        assert!(header.contains("opaque=\"5ccc069c403ebaf9f0171e9517f40e41\""));
    }

    #[test]
    fn supports_sha256_and_quoted_challenge() {
        let fields = fields(&[
            (http_auth_keys::USERNAME, "user"),
            (http_auth_keys::PASSWORD, "pass"),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "http://example.com/a/b?x=1&y=2",
            headers: "",
            body: b"",
        };
        let challenge = "Digest realm=\"r\", nonce=\"n\", qop=\"auth\", algorithm=\"SHA-256\"";
        let header =
            http_auth_digest_response_with_cnonce(&fields, &request, challenge, "c")
                .expect("digest header");
        assert!(header.contains("algorithm=SHA-256"));
        assert!(header.contains("uri=\"/a/b?x=1&y=2\""));
        // SHA-256 的 response 是 64 位十六进制。
        let start = header.find("response=\"").expect("response") + 10;
        let end = header[start..].find('"').expect("closing quote") + start;
        assert_eq!(end - start, 64);
    }

    #[test]
    fn rejects_auth_int() {
        let fields = fields(&[
            (http_auth_keys::USERNAME, "user"),
            (http_auth_keys::PASSWORD, "pass"),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "http://example.com/",
            headers: "",
            body: b"",
        };
        let challenge = "Digest realm=\"r\", nonce=\"n\", qop=\"auth-int\"";
        let error =
            http_auth_digest_response_with_cnonce(&fields, &request, challenge, "c")
                .expect_err("auth-int rejected");
        assert!(error.contains("auth-int"));
    }

    #[test]
    fn missing_nonce_is_rejected() {
        let fields = fields(&[
            (http_auth_keys::USERNAME, "user"),
            (http_auth_keys::PASSWORD, "pass"),
        ]);
        let request = HttpAuthRequest {
            method: "GET",
            url: "http://example.com/",
            headers: "",
            body: b"",
        };
        let error =
            http_auth_digest_response_with_cnonce(&fields, &request, "Digest realm=\"r\"", "c")
                .expect_err("missing nonce");
        assert!(error.contains("nonce"));
    }
}
