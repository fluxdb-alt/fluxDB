// Postman 风格的 `{{$name}}` 动态变量：每次发送时生成，不写回保存的请求。
//
// 同一个请求内多次引用同名变量必须得到同一个值（例如 URL 与正文里的
// `{{$guid}}`），因此调用方为一次发送持有一个缓存，由本模块填充。

/// 支持的动态变量名；界面补全与变量着色共用这份清单。
pub const HTTP_DYNAMIC_VARIABLE_NAMES: &[&str] = &[
    "$timestamp",
    "$isoTimestamp",
    "$guid",
    "$randomUUID",
    "$randomInt",
    "$randomBoolean",
    "$randomEmail",
    "$randomString",
    "$randomAlphaNumeric",
];

pub fn http_dynamic_variable_names() -> &'static [&'static str] {
    HTTP_DYNAMIC_VARIABLE_NAMES
}

pub fn http_is_dynamic_variable(name: &str) -> bool {
    HTTP_DYNAMIC_VARIABLE_NAMES.contains(&name)
}

/// 替换文本里所有已知的 `{{$name}}`；未知变量保留原样。
///
/// `cache` 由调用方在一次发送内复用，保证同名变量取值一致。
pub fn resolve_http_dynamic_variables(
    template: &str,
    cache: &mut std::collections::BTreeMap<String, String>,
) -> String {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = after[..end].trim();
        if http_is_dynamic_variable(name) {
            let value = cache
                .entry(name.to_string())
                .or_insert_with(|| generate_http_dynamic_value(name));
            output.push_str(value);
        } else {
            output.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &rest[start + 2 + end + 2..];
    }
    output.push_str(rest);
    output
}

fn generate_http_dynamic_value(name: &str) -> String {
    match name {
        "$timestamp" => unix_timestamp().to_string(),
        "$isoTimestamp" => iso_timestamp(),
        "$guid" | "$randomUUID" => uuid::Uuid::new_v4().to_string(),
        "$randomInt" => random_int().to_string(),
        "$randomBoolean" => random_bool().to_string(),
        "$randomEmail" => format!("user{}@example.com", random_hex(8)),
        "$randomString" | "$randomAlphaNumeric" => random_alphanumeric(10),
        _ => String::new(),
    }
}

fn unix_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn iso_timestamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        now.millisecond()
    )
}

fn random_bytes() -> [u8; 16] {
    *uuid::Uuid::new_v4().as_bytes()
}

fn random_int() -> u16 {
    let bytes = random_bytes();
    u16::from_be_bytes([bytes[0], bytes[1]]) % 1001
}

fn random_bool() -> bool {
    random_bytes()[0] & 1 == 0
}

fn random_hex(len: usize) -> String {
    let bytes = random_bytes();
    bytes
        .iter()
        .take(len.div_ceil(2))
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()
        .chars()
        .take(len)
        .collect()
}

fn random_alphanumeric(len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let bytes = random_bytes();
    bytes
        .iter()
        .cycle()
        .take(len)
        .map(|byte| ALPHABET[*byte as usize % ALPHABET.len()] as char)
        .collect()
}

#[cfg(test)]
mod http_dynamic_vars_tests {
    use super::*;

    #[test]
    fn dynamic_variables_repeat_within_one_send_and_ignore_unknown() {
        let mut cache = std::collections::BTreeMap::new();
        let text = resolve_http_dynamic_variables(
            "{{$guid}}/{{$guid}}/{{$unknown}}/{{$randomInt}}",
            &mut cache,
        );
        let parts: Vec<&str> = text.split('/').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], parts[1]);
        assert_eq!(parts[2], "{{$unknown}}");
        parts[3].parse::<u16>().expect("randomInt 是数字");
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn timestamp_and_email_have_expected_shape() {
        let mut cache = std::collections::BTreeMap::new();
        let stamp = resolve_http_dynamic_variables("{{$timestamp}}", &mut cache);
        assert_eq!(stamp.len(), 10);
        assert!(stamp.chars().all(|ch| ch.is_ascii_digit()));
        let iso = resolve_http_dynamic_variables("{{$isoTimestamp}}", &mut cache);
        assert!(iso.ends_with('Z'));
        assert_eq!(iso.len(), 24);
        let email = resolve_http_dynamic_variables("{{$randomEmail}}", &mut cache);
        assert!(email.starts_with("user"));
        assert!(email.ends_with("@example.com"));
    }

    #[test]
    fn unclosed_template_is_preserved() {
        let mut cache = std::collections::BTreeMap::new();
        assert_eq!(
            resolve_http_dynamic_variables("{{$guid", &mut cache),
            "{{$guid"
        );
    }
}
