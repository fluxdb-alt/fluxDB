// JWT Bearer / ASAP 令牌生成（HS256/384/512 与 RS256）。

/// 去掉 PEM 头尾与空白后按标准 Base64 解码 PKCS#8 私钥。
fn http_auth_jwt_pem_decode(pem: &str) -> Result<Vec<u8>, String> {
    use base64::Engine as _;
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    base64::prelude::BASE64_STANDARD
        .decode(body.as_bytes())
        .map_err(|_| "JWT 私钥不是合法的 PKCS#8 PEM".to_string())
}

fn http_auth_jwt_hmac(alg: &str, secret: &str, input: &[u8]) -> Result<Vec<u8>, String> {
    use hmac::Mac as _;
    let invalid = || "JWT secret 不能为空".to_string();
    match alg {
        "HS256" => {
            let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())
                .map_err(|_| invalid())?;
            mac.update(input);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        "HS384" => {
            let mut mac = hmac::Hmac::<sha2::Sha384>::new_from_slice(secret.as_bytes())
                .map_err(|_| invalid())?;
            mac.update(input);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        "HS512" => {
            let mut mac = hmac::Hmac::<sha2::Sha512>::new_from_slice(secret.as_bytes())
                .map_err(|_| invalid())?;
            mac.update(input);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        _ => Err("不支持的 JWT 算法".to_string()),
    }
}

fn http_auth_jwt_rsa_sign(alg: &str, private_key: &str, input: &[u8]) -> Result<Vec<u8>, String> {
    use ring::signature::{RsaEncoding, RsaKeyPair};
    let padding: &'static dyn RsaEncoding = match alg {
        "RS256" => &ring::signature::RSA_PKCS1_SHA256,
        "RS384" => &ring::signature::RSA_PKCS1_SHA384,
        "RS512" => &ring::signature::RSA_PKCS1_SHA512,
        _ => return Err("不支持的 JWT 算法".to_string()),
    };
    let der = http_auth_jwt_pem_decode(private_key)?;
    let key = RsaKeyPair::from_pkcs8(&der)
        .map_err(|_| "JWT 私钥不是合法的 PKCS#8 PEM".to_string())?;
    let rng = ring::rand::SystemRandom::new();
    let mut signature = vec![0u8; key.public().modulus_len()];
    key.sign(padding, &rng, input, &mut signature)
        .map_err(|_| "JWT 签名失败".to_string())?;
    Ok(signature)
}

fn http_auth_jwt_assemble(
    alg: &str,
    header: serde_json::Value,
    payload: serde_json::Value,
    fields: &std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    use http_auth_keys as keys;
    let header = serde_json::to_string(&header).map_err(|_| "JWT header 序列化失败".to_string())?;
    let payload =
        serde_json::to_string(&payload).map_err(|_| "JWT payload 序列化失败".to_string())?;
    let signing_input = format!(
        "{}.{}",
        http_auth_b64url(header.as_bytes()),
        http_auth_b64url(payload.as_bytes())
    );
    let signature = match alg {
        "HS256" | "HS384" | "HS512" => {
            let secret = fields.get(keys::SECRET).map(String::as_str).unwrap_or("");
            if secret.is_empty() {
                return Err("JWT secret 不能为空".to_string());
            }
            http_auth_jwt_hmac(alg, secret, signing_input.as_bytes())?
        }
        "RS256" | "RS384" | "RS512" => {
            let private_key = fields
                .get(keys::PRIVATE_KEY)
                .map(String::as_str)
                .unwrap_or("");
            if private_key.trim().is_empty() {
                return Err("JWT 私钥不能为空".to_string());
            }
            http_auth_jwt_rsa_sign(alg, private_key, signing_input.as_bytes())?
        }
        _ => return Err(format!("不支持的 JWT 算法: {alg}")),
    };
    Ok(format!("{signing_input}.{}", http_auth_b64url(&signature)))
}

pub(crate) fn http_auth_jwt_bearer(
    fields: &std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    use http_auth_keys as keys;
    let alg = fields
        .get(keys::ALGORITHM)
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("HS256")
        .to_string();
    let header = serde_json::json!({ "alg": alg, "typ": "JWT" });

    let raw_payload = fields.get(keys::PAYLOAD).map(String::as_str).unwrap_or("");
    let mut payload: serde_json::Value = if raw_payload.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(raw_payload).map_err(|_| "JWT payload 不是合法 JSON".to_string())?
    };
    let object = payload
        .as_object_mut()
        .ok_or_else(|| "JWT payload 不是合法 JSON 对象".to_string())?;
    let (now, _, _) = http_auth_now_utc();
    object
        .entry("iat")
        .or_insert_with(|| serde_json::json!(now));

    http_auth_jwt_assemble(&alg, header, payload, fields)
}

pub(crate) fn http_auth_asap_token(
    fields: &std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    use http_auth_keys as keys;
    let field = |key: &str| fields.get(key).map(String::as_str).map(str::trim).unwrap_or("");
    let issuer = field(keys::ISSUER);
    let audience = field(keys::AUDIENCE);
    let key_id = field(keys::KEY_ID);
    let private_key = fields
        .get(keys::PRIVATE_KEY)
        .map(String::as_str)
        .unwrap_or("");
    if issuer.is_empty() {
        return Err("ASAP issuer 不能为空".to_string());
    }
    if audience.is_empty() {
        return Err("ASAP audience 不能为空".to_string());
    }
    if key_id.is_empty() {
        return Err("ASAP key_id 不能为空".to_string());
    }
    if private_key.trim().is_empty() {
        return Err("ASAP 私钥不能为空".to_string());
    }

    let (now, _, _) = http_auth_now_utc();
    let header = serde_json::json!({ "alg": "RS256", "kid": key_id });
    let claims = serde_json::json!({
        "iss": issuer,
        "aud": audience,
        "iat": now,
        "exp": now + 60,
    });

    // 复用组装逻辑：先把私钥塞进临时字段，避免重复实现签名分支。
    let mut sign_fields = std::collections::BTreeMap::new();
    sign_fields.insert(keys::PRIVATE_KEY.to_string(), private_key.to_string());
    http_auth_jwt_assemble("RS256", header, claims, &sign_fields)
}

#[cfg(test)]
mod http_auth_jwt_tests {
    use super::*;
    use http_auth_keys as keys;

    fn fields(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn hs256_signature(secret: &str, signing_input: &str) -> String {
        use hmac::Mac as _;
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(signing_input.as_bytes());
        http_auth_b64url(&mac.finalize().into_bytes())
    }

    fn rsa_sign_parts(private_key: &str, parts: &[&str]) -> String {
        let der = http_auth_jwt_pem_decode(private_key).unwrap();
        let key = ring::signature::RsaKeyPair::from_pkcs8(&der).unwrap();
        let rng = ring::rand::SystemRandom::new();
        let mut signature = vec![0u8; key.public().modulus_len()];
        key.sign(
            &ring::signature::RSA_PKCS1_SHA256,
            &rng,
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
            &mut signature,
        )
        .unwrap();
        http_auth_b64url(&signature)
    }

    fn decode_json(part: &str) -> serde_json::Value {
        serde_json::from_slice(&http_auth_b64url_decode(part).unwrap()).unwrap()
    }

    #[test]
    fn hs256_token_has_three_parts_and_valid_signature() {
        let f = fields(&[
            (keys::ALGORITHM, "HS256"),
            (keys::SECRET, "s3cret"),
            (keys::PAYLOAD, r#"{"sub":"alice"}"#),
        ]);
        let token = http_auth_jwt_bearer(&f).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(
            hs256_signature("s3cret", &format!("{}.{}", parts[0], parts[1])),
            parts[2]
        );

        let header = decode_json(parts[0]);
        assert_eq!(header["alg"], "HS256");
        assert_eq!(header["typ"], "JWT");

        let payload = decode_json(parts[1]);
        assert_eq!(payload["sub"], "alice");
        assert!(payload["iat"].as_i64().is_some());
    }

    #[test]
    fn payload_defaults_to_object_and_keeps_existing_iat() {
        let f = fields(&[
            (keys::ALGORITHM, "HS256"),
            (keys::SECRET, "s3cret"),
            (keys::PAYLOAD, ""),
        ]);
        let token = http_auth_jwt_bearer(&f).unwrap();
        let payload = decode_json(token.split('.').nth(1).unwrap());
        assert!(payload.is_object());
        assert!(payload["iat"].as_i64().is_some());

        let f = fields(&[
            (keys::ALGORITHM, "HS256"),
            (keys::SECRET, "s3cret"),
            (keys::PAYLOAD, r#"{"iat":42}"#),
        ]);
        let token = http_auth_jwt_bearer(&f).unwrap();
        let payload = decode_json(token.split('.').nth(1).unwrap());
        assert_eq!(payload["iat"], 42);
    }

    #[test]
    fn non_object_payload_and_bad_algorithm_error() {
        let f = fields(&[
            (keys::ALGORITHM, "HS256"),
            (keys::SECRET, "s3cret"),
            (keys::PAYLOAD, "[]"),
        ]);
        assert!(http_auth_jwt_bearer(&f).unwrap_err().contains("对象"));

        let f = fields(&[
            (keys::ALGORITHM, "none"),
            (keys::SECRET, "s3cret"),
        ]);
        assert!(http_auth_jwt_bearer(&f).unwrap_err().contains("算法"));
    }

    #[test]
    fn rs256_requires_private_key() {
        let f = fields(&[(keys::ALGORITHM, "RS256")]);
        assert!(http_auth_jwt_bearer(&f).unwrap_err().contains("私钥"));
    }

    // 仅测试用密钥，非任何真实环境凭据。
    const TEST_RSA_PKCS8_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQCWD2o+azcjPmUR
d+Nus8xCC6LgEQACqTy1nhVdus0hi8Evd4tAx2JF7ck64mS70+y7t9ChnrgqUceM
5iB+HELqWJ7c27cU28l/wKAi/l89CDbI2qCRLW0QsakOlZY/ngd3KOcsJfV9pZvt
0UO5GlvsizJFZvwI0qmZgSaGArdRx9s3axRaqB9e9wC+tM0I1nIWV770IIhRiaIU
cNUY4FvAf0DMPHq6unfrcyB/pIN94EXZPAn+MUIKvkJkJvBozNyYYI6HgYlgkWQr
g9c37XbtvTcug9r69oxSi/gMuCNUeUZEyZomfk6zem3mjbMhTOpr3CZf1LeSBwMl
gw8g6oBRAgMBAAECggEAZBCHcnQgYnoa/1kI6isvS+NiizQK47ti5mEyMjx8yZ/e
BP8cduf+Gk+EXqXVMoMRW+QpVXz3phC+lrBmfnHuFUNfPDuvjFM7vNsAbhVeAN7X
WXygke7OydEOwNDzThzdMZKvBPuTBmRG5IElPevb3JK9xRX1fxSrT9eVjsuE3xz3
Gil+7FK3htE9HSZnKMGXEho+mEMcaNkmZuSoD1Dp4lUwU4calEi5sWNzi6d/4Cx+
jCLyN3Nfk9tsC86p6oCEC0lR13HhKVoqWqzLORNUxCDUm5sAXwjRGtwEy8M5R8dP
py/wBaqrZhLMQXpTMzUkqj8YOZoQf2TqVc1Lr5USoQKBgQDHpBhMA2wLHXXl4vPN
3xp7enH0dq0A9ppyoQ8Lqrql6/NWmtIvu6yxaBhHKf7/bfZYcpWtEICUqWvw2RWK
IXOD3Ba5SiPSYY+6ift9NY3UelTcrxC3turkBEBnwKQUn63otwj6kw9KgYdVSZBm
qheeD1l3nL5pxRL0PTTwGRtwLQKBgQDAbCd8lolqWHxuRaGwxzNh8Ds3xW8wosET
oyoGtB6agH3jIs8eI/NeTRq8MOxjD5hku8d4M0irvpWgN//Z2+zVH1M17Mx7uxgu
k3GQrPB6EeZvBW7TlkhqD+oFSqMfpCqVFVE8KKESReZ59RyTXzNgrhOgbf6FOxWg
FZaq+zLDNQKBgQCvOO5+YQ6GXvAoul6EVgoXUGwORc8opkj+zS+4bLvvfz2PyMks
TguPli6g31JJfIkYLlICmRZR5LWxqcdG+n85v4VOUa1JLIoLDqplxgha8pfjLeB9
bpWRVc31glZBJ7lrJKND0qk8Gp3elHeiNC4Qc6Zx3mgdy3QMXGBHT7IObQKBgEQ8
1o/3LooZER9l8B4ptk4QDGAN0w2TWhclsLyp2YR+9qW67WpJ439YppeAXgQPPsLS
WL2GqknFj3g/A6t1s3os3qxr6mQiiEPUI9zjh3Ayst5CNfgw/kMmm53+xvRsmnE+
Gw3TdrNtOHudceHNTAIIGYu2FiGXP2cC4OiHpovVAoGBAKPvTLzcrRNQYbKjP8Th
Up3Rxie//QLZLUmM1qcyY1aLTRMfTpYPXQy+CIpE2wG0M4udWIg5a9maopgvFWeB
gD6sckbouJ2cahsNnHG+gREjBY9QGEtYv6b3Ts7wTQVYfS+Y9arng6oGv4FYmNS6
9mPzN1F8eg+skWO/y6n/ELL+
-----END PRIVATE KEY-----";

    #[test]
    fn rs256_signature_matches_recomputation() {
        let f = fields(&[
            (keys::ALGORITHM, "RS256"),
            (keys::PRIVATE_KEY, TEST_RSA_PKCS8_PEM),
            (keys::PAYLOAD, r#"{"sub":"bob"}"#),
        ]);
        let token = http_auth_jwt_bearer(&f).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(decode_json(parts[0])["alg"], "RS256");
        assert_eq!(rsa_sign_parts(TEST_RSA_PKCS8_PEM, &parts), parts[2]);
    }

    #[test]
    fn asap_token_claims_and_signature() {
        let f = fields(&[
            (keys::ISSUER, "issuer-a"),
            (keys::AUDIENCE, "audience-a"),
            (keys::KEY_ID, "kid-1"),
            (keys::PRIVATE_KEY, TEST_RSA_PKCS8_PEM),
        ]);
        let token = http_auth_asap_token(&f).unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header = decode_json(parts[0]);
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["kid"], "kid-1");

        let claims = decode_json(parts[1]);
        assert_eq!(claims["iss"], "issuer-a");
        assert_eq!(claims["aud"], "audience-a");
        assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 60);
        assert_eq!(rsa_sign_parts(TEST_RSA_PKCS8_PEM, &parts), parts[2]);
    }

    #[test]
    fn asap_requires_all_fields() {
        let f = fields(&[(keys::ISSUER, "issuer-a")]);
        assert!(http_auth_asap_token(&f).unwrap_err().contains("audience"));
        let f = fields(&[
            (keys::ISSUER, "issuer-a"),
            (keys::AUDIENCE, "audience-a"),
        ]);
        assert!(http_auth_asap_token(&f).unwrap_err().contains("key_id"));
    }
}
