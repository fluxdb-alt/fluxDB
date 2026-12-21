// 单元格「View as」只读转换与显示时区。
//
// 所有函数都只产出展示文本，不修改 `CellValue` 或数据库数据；编辑/保存仍走原始值。
// 时区不依赖系统时区数据库，只支持 UTC 与固定偏移（±HH:MM），无时区的日期时间原样返回。

use base64::Engine as _;
use chrono::{DateTime, FixedOffset};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CellViewMode {
    #[default]
    Raw,
    Timestamp,
    JsonPretty,
    JsonMinify,
    XmlPretty,
    XmlMinify,
    Base64Encode,
    Base64Decode,
    UrlEncode,
    UrlDecode,
    RadixHex,
    RadixDec,
    RadixBin,
    RadixOct,
}

impl CellViewMode {
    pub const ALL: [Self; 14] = [
        Self::Raw,
        Self::Timestamp,
        Self::JsonPretty,
        Self::JsonMinify,
        Self::XmlPretty,
        Self::XmlMinify,
        Self::Base64Encode,
        Self::Base64Decode,
        Self::UrlEncode,
        Self::UrlDecode,
        Self::RadixHex,
        Self::RadixDec,
        Self::RadixBin,
        Self::RadixOct,
    ];

    /// 语言包 key 的末段，供桌面端拼出 `app.cell_detail.view_as.*`。
    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Timestamp => "timestamp",
            Self::JsonPretty => "json_pretty",
            Self::JsonMinify => "json_minify",
            Self::XmlPretty => "xml_pretty",
            Self::XmlMinify => "xml_minify",
            Self::Base64Encode => "base64_encode",
            Self::Base64Decode => "base64_decode",
            Self::UrlEncode => "url_encode",
            Self::UrlDecode => "url_decode",
            Self::RadixHex => "radix_hex",
            Self::RadixDec => "radix_dec",
            Self::RadixBin => "radix_bin",
            Self::RadixOct => "radix_oct",
        }
    }
}

/// 对原始文本执行一次只读转换。`timezone` 仅影响时间戳/带时区日期时间的输出。
pub fn apply_cell_view(
    mode: CellViewMode,
    raw: &str,
    timezone: Option<&str>,
) -> Result<String, String> {
    match mode {
        CellViewMode::Raw => Ok(raw.to_string()),
        CellViewMode::Timestamp => format_timestamp(raw, timezone),
        CellViewMode::JsonPretty => {
            let value: serde_json::Value =
                serde_json::from_str(raw).map_err(|error| format!("invalid JSON: {error}"))?;
            serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
        }
        CellViewMode::JsonMinify => {
            let value: serde_json::Value =
                serde_json::from_str(raw).map_err(|error| format!("invalid JSON: {error}"))?;
            serde_json::to_string(&value).map_err(|error| error.to_string())
        }
        CellViewMode::XmlPretty => format_xml(raw, true),
        CellViewMode::XmlMinify => format_xml(raw, false),
        CellViewMode::Base64Encode => {
            Ok(base64::engine::general_purpose::STANDARD.encode(raw.as_bytes()))
        }
        CellViewMode::Base64Decode => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw.trim())
                .map_err(|error| format!("invalid Base64: {error}"))?;
            String::from_utf8(bytes).map_err(|_| "Base64 解码结果不是 UTF-8 文本".to_string())
        }
        CellViewMode::UrlEncode => Ok(url_encode(raw)),
        CellViewMode::UrlDecode => url_decode(raw),
        CellViewMode::RadixHex => convert_radix(raw, 16, "0x"),
        CellViewMode::RadixDec => convert_radix(raw, 10, ""),
        CellViewMode::RadixBin => convert_radix(raw, 2, "0b"),
        CellViewMode::RadixOct => convert_radix(raw, 8, "0o"),
    }
}

/// 把 `UTC` / `±HH:MM`（兼容 `UTC+8`、`GMT+08:00`、`+0800`）解析为固定偏移。
pub fn parse_timezone_offset(timezone: &str) -> Result<FixedOffset, String> {
    let raw = timezone.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("off") {
        return Err("timezone is disabled".to_string());
    }
    if raw.eq_ignore_ascii_case("UTC") || raw.eq_ignore_ascii_case("GMT") || raw == "Z" {
        return FixedOffset::east_opt(0).ok_or_else(|| "invalid timezone".to_string());
    }
    let rest = ["UTC", "GMT"]
        .iter()
        .find_map(|prefix| {
            raw.get(..prefix.len())
                .filter(|head| head.eq_ignore_ascii_case(prefix))
                .map(|_| raw[prefix.len()..].trim())
        })
        .unwrap_or(raw);
    let (sign, digits) = match rest.as_bytes().first() {
        Some(b'+') => (1i32, rest[1..].trim()),
        Some(b'-') => (-1i32, rest[1..].trim()),
        _ => return Err(format!("unsupported timezone: {raw}")),
    };
    let (hours, minutes) = match digits.split_once(':') {
        Some((hours, minutes)) => (hours, Some(minutes)),
        None if digits.len() == 4 => (&digits[..2], Some(&digits[2..])),
        None => (digits, None),
    };
    let parse_part = |text: &str| -> Option<i32> {
        (text.len() <= 2 && !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<i32>().ok())
            .flatten()
    };
    let hours = parse_part(hours).ok_or_else(|| format!("unsupported timezone: {raw}"))?;
    let minutes = match minutes {
        Some(minutes) => parse_part(minutes).ok_or_else(|| format!("unsupported timezone: {raw}"))?,
        None => 0,
    };
    if hours > 23 || minutes > 59 {
        return Err(format!("unsupported timezone: {raw}"));
    }
    FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))
        .ok_or_else(|| format!("unsupported timezone: {raw}"))
}

/// 将带时区的日期时间文本转换到目标时区；无时区或无法解析时返回原文本。
pub fn apply_display_timezone(raw: &str, timezone: Option<&str>) -> String {
    let Some(timezone) = timezone.filter(|value| !value.trim().is_empty()) else {
        return raw.to_string();
    };
    let Ok(target) = parse_timezone_offset(timezone) else {
        return raw.to_string();
    };
    let Some(datetime) = parse_offset_datetime(raw) else {
        return raw.to_string();
    };
    format_offset_datetime(datetime.with_timezone(&target))
}

/// 按十进制数字位数识别 Unix 时间戳并格式化；支持 10/13/16/19 位。
fn format_timestamp(raw: &str, timezone: Option<&str>) -> Result<String, String> {
    let trimmed = raw.trim();
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("timestamp must contain digits only: {raw}"));
    }
    let mut value = digits
        .parse::<i64>()
        .map_err(|error| format!("invalid timestamp: {error}"))?;
    if negative {
        value = -value;
    }
    let datetime = match digits.len() {
        10 => DateTime::from_timestamp(value, 0),
        13 => DateTime::from_timestamp_millis(value),
        16 => DateTime::from_timestamp_micros(value),
        19 => {
            let seconds = value.div_euclid(1_000_000_000);
            let nanos = value.rem_euclid(1_000_000_000) as u32;
            DateTime::from_timestamp(seconds, nanos)
        }
        length => {
            return Err(format!(
                "unsupported timestamp digit length: {length} (expected 10, 13, 16 or 19)"
            ));
        }
    }
    .ok_or_else(|| "timestamp is out of range".to_string())?;
    let target = match timezone {
        Some(timezone)
            if !timezone.trim().is_empty()
                && !timezone.eq_ignore_ascii_case("none")
                && !timezone.eq_ignore_ascii_case("off") =>
        {
            parse_timezone_offset(timezone)?
        }
        _ => parse_timezone_offset("UTC")?,
    };
    Ok(format_offset_datetime(datetime.with_timezone(&target)))
}

fn parse_offset_datetime(raw: &str) -> Option<DateTime<FixedOffset>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(datetime) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(datetime);
    }
    // 空格分隔 + `Z` 的写法 RFC3339 不接受，先归一化成 `+00:00`。
    let normalized = trimmed
        .strip_suffix('Z')
        .or_else(|| trimmed.strip_suffix('z'))
        .map(|prefix| format!("{prefix}+00:00"));
    let candidates = [
        trimmed,
        normalized.as_deref().unwrap_or(trimmed),
    ];
    const FORMATS: [&str; 8] = [
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f %:z",
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%:z",
        "%Y-%m-%d %H:%M:%S %:z",
        "%Y-%m-%dT%H:%M:%S%:z",
    ];
    for candidate in candidates {
        for format in FORMATS {
            if let Ok(datetime) = DateTime::parse_from_str(candidate, format) {
                return Some(datetime);
            }
        }
    }
    None
}

fn format_offset_datetime(datetime: DateTime<FixedOffset>) -> String {
    datetime.format("%Y-%m-%d %H:%M:%S%.f %:z").to_string()
}

fn url_encode(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn url_decode(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    return Err("invalid URL encoding: truncated percent escape".to_string());
                }
                let high = hex_value(bytes[index + 1])
                    .ok_or_else(|| "invalid URL encoding: bad percent escape".to_string())?;
                let low = hex_value(bytes[index + 2])
                    .ok_or_else(|| "invalid URL encoding: bad percent escape".to_string())?;
                decoded.push((high << 4) | low);
                index += 3;
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).map_err(|_| "URL 解码结果不是 UTF-8 文本".to_string())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn convert_radix(raw: &str, radix: u32, prefix: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty number".to_string());
    }
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let lower = digits.to_ascii_lowercase();
    let (input_radix, body) = if let Some(body) = lower.strip_prefix("0x") {
        (16, body)
    } else if let Some(body) = lower.strip_prefix("0b") {
        (2, body)
    } else if let Some(body) = lower.strip_prefix("0o") {
        (8, body)
    } else {
        (10, lower.as_str())
    };
    if body.is_empty() {
        return Err(format!("invalid number: {raw}"));
    }
    let value = i128::from_str_radix(body, input_radix)
        .map_err(|error| format!("invalid base-{input_radix} number: {error}"))?;
    let value = if negative { -value } else { value };
    let sign = if value < 0 { "-" } else { "" };
    let magnitude = value.unsigned_abs();
    let formatted = match radix {
        16 => format!("{magnitude:x}"),
        10 => magnitude.to_string(),
        2 => format!("{magnitude:b}"),
        8 => format!("{magnitude:o}"),
        _ => unreachable!(),
    };
    Ok(format!("{sign}{prefix}{formatted}"))
}

fn format_xml(raw: &str, pretty: bool) -> Result<String, String> {
    let document = roxmltree::Document::parse(raw).map_err(|error| format!("invalid XML: {error}"))?;
    let mut output = String::new();
    let root = document.root();
    if pretty {
        for child in root.children() {
            write_xml_node(child, 0, &mut output);
        }
        if output.ends_with('\n') {
            output.pop();
        }
    } else {
        for child in root.children() {
            write_xml_minified(child, &mut output);
        }
    }
    Ok(output)
}

fn write_xml_node(node: roxmltree::Node<'_, '_>, depth: usize, output: &mut String) {
    let indent = "  ".repeat(depth);
    match node.node_type() {
        roxmltree::NodeType::Element => {
            let name = node.tag_name().name();
            output.push_str(&indent);
            output.push('<');
            output.push_str(name);
            write_xml_attributes(node, output);
            let element_children: Vec<_> = node.children().filter(|child| child.is_element()).collect();
            let text_children: Vec<_> = node
                .children()
                .filter(|child| child.is_text())
                .filter_map(|child| child.text())
                .filter(|text| !text.trim().is_empty())
                .collect();
            if element_children.is_empty() && text_children.is_empty() {
                output.push_str("/>");
                output.push('\n');
            } else if element_children.is_empty() {
                output.push('>');
                output.push_str(&xml_escape_text(&text_children.join("")));
                output.push_str("</");
                output.push_str(name);
                output.push_str(">\n");
            } else if text_children.is_empty() {
                output.push_str(">\n");
                for child in node.children() {
                    if child.is_element() || child.is_comment() || child.is_pi() {
                        write_xml_node(child, depth + 1, output);
                    }
                }
                output.push_str(&indent);
                output.push_str("</");
                output.push_str(name);
                output.push_str(">\n");
            } else {
                // 混合内容保持内联，避免改写空白语义。
                output.push('>');
                for child in node.children() {
                    write_xml_minified(child, output);
                }
                output.push_str("</");
                output.push_str(name);
                output.push_str(">\n");
            }
        }
        roxmltree::NodeType::Comment => {
            output.push_str(&indent);
            output.push_str("<!--");
            if let Some(text) = node.text() {
                output.push_str(text);
            }
            output.push_str("-->\n");
        }
        roxmltree::NodeType::PI => {
            output.push_str(&indent);
            output.push_str("<?");
            if let Some(pi) = node.pi() {
                output.push_str(pi.target);
                if let Some(value) = pi.value {
                    output.push(' ');
                    output.push_str(value);
                }
            }
            output.push_str("?>\n");
        }
        _ => {}
    }
}

fn write_xml_minified(node: roxmltree::Node<'_, '_>, output: &mut String) {
    match node.node_type() {
        roxmltree::NodeType::Element => {
            let name = node.tag_name().name();
            output.push('<');
            output.push_str(name);
            write_xml_attributes(node, output);
            let has_content = node.children().any(|child| {
                child.is_element()
                    || (child.is_text() && child.text().is_some_and(|text| !text.trim().is_empty()))
                    || child.is_comment()
                    || child.is_pi()
            });
            if !has_content {
                output.push_str("/>");
            } else {
                output.push('>');
                for child in node.children() {
                    write_xml_minified(child, output);
                }
                output.push_str("</");
                output.push_str(name);
                output.push('>');
            }
        }
        roxmltree::NodeType::Text => {
            if let Some(text) = node.text()
                && !text.trim().is_empty()
            {
                output.push_str(&xml_escape_text(text));
            }
        }
        roxmltree::NodeType::Comment => {
            output.push_str("<!--");
            if let Some(text) = node.text() {
                output.push_str(text);
            }
            output.push_str("-->");
        }
        roxmltree::NodeType::PI => {
            output.push_str("<?");
            if let Some(pi) = node.pi() {
                output.push_str(pi.target);
                if let Some(value) = pi.value {
                    output.push(' ');
                    output.push_str(value);
                }
            }
            output.push_str("?>");
        }
        _ => {}
    }
}

fn write_xml_attributes(node: roxmltree::Node<'_, '_>, output: &mut String) {
    for attribute in node.attributes() {
        output.push(' ');
        output.push_str(attribute.name());
        output.push_str("=\"");
        output.push_str(&xml_escape_attribute(attribute.value()));
        output.push('"');
    }
}

fn xml_escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn xml_escape_attribute(text: &str) -> String {
    xml_escape_text(text).replace('"', "&quot;")
}

#[cfg(test)]
mod cell_value_view_tests {
    use super::*;

    #[test]
    fn timestamp_units_are_detected_by_digit_length() {
        assert_eq!(
            apply_cell_view(CellViewMode::Timestamp, "1704067200", None).unwrap(),
            "2024-01-01 00:00:00 +00:00"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::Timestamp, "1704067200000", Some("+08:00")).unwrap(),
            "2024-01-01 08:00:00 +08:00"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::Timestamp, "1704067200000000", None).unwrap(),
            "2024-01-01 00:00:00 +00:00"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::Timestamp, "1704067200000000000", None).unwrap(),
            "2024-01-01 00:00:00 +00:00"
        );
        assert!(apply_cell_view(CellViewMode::Timestamp, "123456789", None).is_err());
        assert!(apply_cell_view(CellViewMode::Timestamp, "1704067200.5", None).is_err());
    }

    #[test]
    fn timezone_conversion_keeps_naive_values_unchanged() {
        assert_eq!(
            apply_display_timezone("2024-01-01T00:00:00Z", Some("+08:00")),
            "2024-01-01 08:00:00 +08:00"
        );
        assert_eq!(
            apply_display_timezone("2024-01-01 08:00:00+08:00", Some("UTC")),
            "2024-01-01 00:00:00 +00:00"
        );
        assert_eq!(
            apply_display_timezone("2024-01-01 08:00:00", Some("+08:00")),
            "2024-01-01 08:00:00"
        );
        assert_eq!(
            apply_display_timezone("2024-01-01T00:00:00Z", None),
            "2024-01-01T00:00:00Z"
        );
    }

    #[test]
    fn timezone_parser_accepts_common_offsets() {
        assert_eq!(parse_timezone_offset("UTC").unwrap().local_minus_utc(), 0);
        assert_eq!(parse_timezone_offset("UTC+8").unwrap().local_minus_utc(), 8 * 3600);
        assert_eq!(
            parse_timezone_offset("GMT+05:30").unwrap().local_minus_utc(),
            5 * 3600 + 30 * 60
        );
        assert_eq!(parse_timezone_offset("-0800").unwrap().local_minus_utc(), -8 * 3600);
        assert!(parse_timezone_offset("Asia/Shanghai").is_err());
    }

    #[test]
    fn json_and_xml_pretty_minify() {
        assert_eq!(
            apply_cell_view(CellViewMode::JsonPretty, r#"{"a":1}"#, None).unwrap(),
            "{\n  \"a\": 1\n}"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::JsonMinify, "{\n  \"a\": 1\n}", None).unwrap(),
            r#"{"a":1}"#
        );
        assert_eq!(
            apply_cell_view(CellViewMode::XmlPretty, "<root><a x=\"1\">v</a></root>", None).unwrap(),
            "<root>\n  <a x=\"1\">v</a>\n</root>"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::XmlMinify, "<root>\n  <a>v</a>\n</root>", None).unwrap(),
            "<root><a>v</a></root>"
        );
        assert!(apply_cell_view(CellViewMode::XmlPretty, "<root>", None).is_err());
    }

    #[test]
    fn base64_url_and_radix_roundtrip() {
        let encoded = apply_cell_view(CellViewMode::Base64Encode, "hello 世界", None).unwrap();
        assert_eq!(
            apply_cell_view(CellViewMode::Base64Decode, &encoded, None).unwrap(),
            "hello 世界"
        );
        assert!(apply_cell_view(CellViewMode::Base64Decode, "%%%", None).is_err());
        let url = apply_cell_view(CellViewMode::UrlEncode, "a b+c/汉", None).unwrap();
        assert_eq!(url, "a%20b%2Bc%2F%E6%B1%89");
        assert_eq!(
            apply_cell_view(CellViewMode::UrlDecode, &url, None).unwrap(),
            "a b+c/汉"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::RadixHex, "255", None).unwrap(),
            "0xff"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::RadixDec, "0x10", None).unwrap(),
            "16"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::RadixBin, "0o17", None).unwrap(),
            "0b1111"
        );
        assert_eq!(
            apply_cell_view(CellViewMode::RadixOct, "-8", None).unwrap(),
            "-0o10"
        );
    }
}
