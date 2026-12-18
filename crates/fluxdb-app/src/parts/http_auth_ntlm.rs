// NTLM 鉴权：Type1 / Type3（NTLMv2 应答）。

/// 常见 Type1/Type3 标志位：UNICODE | OEM | REQUEST_TARGET | NTLM |
/// ALWAYS_SIGN | EXTENDED_SESSIONSECURITY。
const HTTP_AUTH_NTLM_FLAGS: u32 = 0xE208_8297;

pub(crate) fn http_auth_ntlm_type1(fields: &std::collections::BTreeMap<String, String>) -> String {
    use http_auth_keys as keys;

    let domain = http_auth_ntlm_utf16le(
        fields
            .get(keys::DOMAIN)
            .map(String::as_str)
            .unwrap_or("")
            .trim(),
    );
    let workstation = http_auth_ntlm_utf16le(
        fields
            .get(keys::WORKSTATION)
            .map(String::as_str)
            .unwrap_or("")
            .trim(),
    );

    let domain_offset = 32usize;
    let workstation_offset = domain_offset + domain.len();

    let mut message = Vec::with_capacity(32 + domain.len() + workstation.len());
    message.extend_from_slice(b"NTLMSSP\0");
    message.extend_from_slice(&1u32.to_le_bytes());
    message.extend_from_slice(&HTTP_AUTH_NTLM_FLAGS.to_le_bytes());
    http_auth_ntlm_push_secbuf(&mut message, domain.len(), domain_offset);
    http_auth_ntlm_push_secbuf(&mut message, workstation.len(), workstation_offset);
    message.extend_from_slice(&domain);
    message.extend_from_slice(&workstation);

    http_auth_b64(&message)
}

pub(crate) fn http_auth_ntlm_type3(
    fields: &std::collections::BTreeMap<String, String>,
    challenge: &str,
) -> Result<String, String> {
    use http_auth_keys as keys;

    let trimmed = challenge.trim();
    let encoded = match trimmed.split_once(' ') {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("NTLM") => rest.trim(),
        _ => trimmed,
    };
    let data = http_auth_ntlm_b64_decode(encoded)?;
    if data.len() < 48 || &data[0..8] != b"NTLMSSP\0" {
        return Err("NTLM 挑战格式无效".to_string());
    }
    if u32::from_le_bytes([data[8], data[9], data[10], data[11]]) != 2 {
        return Err("NTLM 挑战不是 Type 2".to_string());
    }

    let server_challenge: [u8; 8] = data[24..32]
        .try_into()
        .map_err(|_| "NTLM 挑战格式无效".to_string())?;

    let (target_info_len, target_info_offset) =
        http_auth_ntlm_read_secbuf(&data, 40).ok_or_else(|| "NTLM 挑战格式无效".to_string())?;
    let target_info: &[u8] = if target_info_len == 0 {
        &[]
    } else {
        data.get(target_info_offset..target_info_offset + target_info_len)
            .ok_or_else(|| "NTLM 挑战格式无效".to_string())?
    };

    let username = fields.get(keys::USERNAME).map(String::as_str).unwrap_or("");
    let password = fields.get(keys::PASSWORD).map(String::as_str).unwrap_or("");
    let domain = fields
        .get(keys::DOMAIN)
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    let workstation = fields
        .get(keys::WORKSTATION)
        .map(String::as_str)
        .unwrap_or("")
        .trim();

    // NT hash = MD4(UTF-16LE(password))。
    let nt_hash = http_auth_ntlm_md4(&http_auth_ntlm_utf16le(password));
    // NTLMv2 hash = HMAC-MD5(NT hash, UTF-16LE(uppercase(username) + domain))。
    let v2_hash = http_auth_ntlm_hmac_md5(
        &nt_hash,
        &http_auth_ntlm_utf16le(&format!("{}{}", username.to_uppercase(), domain)),
    );

    let now = time::OffsetDateTime::now_utc();
    let unix_nanos = now.unix_timestamp_nanos();
    // FILETIME：自 1601-01-01 起的 100ns 数。
    let filetime = ((unix_nanos + 11_644_473_600_000_000_000i128) / 100) as u64;
    let client_challenge = (unix_nanos as u64).to_le_bytes();

    let mut blob = Vec::with_capacity(32 + target_info.len());
    blob.extend_from_slice(&[0x01, 0x01, 0x00, 0x00]);
    blob.extend_from_slice(&[0u8; 4]);
    blob.extend_from_slice(&filetime.to_le_bytes());
    blob.extend_from_slice(&client_challenge);
    blob.extend_from_slice(&[0u8; 4]);
    blob.extend_from_slice(target_info);
    blob.extend_from_slice(&[0u8; 4]);

    let mut nt_input = Vec::with_capacity(8 + blob.len());
    nt_input.extend_from_slice(&server_challenge);
    nt_input.extend_from_slice(&blob);
    let nt_response = http_auth_ntlm_hmac_md5(&v2_hash, &nt_input);

    let mut lm_input = Vec::with_capacity(16);
    lm_input.extend_from_slice(&server_challenge);
    lm_input.extend_from_slice(&client_challenge);
    let mut lm_response = Vec::with_capacity(24);
    lm_response.extend_from_slice(&http_auth_ntlm_hmac_md5(&v2_hash, &lm_input));
    lm_response.extend_from_slice(&client_challenge);

    let domain_bytes = http_auth_ntlm_utf16le(domain);
    let username_bytes = http_auth_ntlm_utf16le(username);
    let workstation_bytes = http_auth_ntlm_utf16le(workstation);

    let lm_offset = 64usize;
    let nt_offset = lm_offset + lm_response.len();
    let domain_offset = nt_offset + nt_response.len();
    let username_offset = domain_offset + domain_bytes.len();
    let workstation_offset = username_offset + username_bytes.len();
    let session_offset = workstation_offset + workstation_bytes.len();

    let mut message = Vec::with_capacity(session_offset);
    message.extend_from_slice(b"NTLMSSP\0");
    message.extend_from_slice(&3u32.to_le_bytes());
    http_auth_ntlm_push_secbuf(&mut message, lm_response.len(), lm_offset);
    http_auth_ntlm_push_secbuf(&mut message, nt_response.len(), nt_offset);
    http_auth_ntlm_push_secbuf(&mut message, domain_bytes.len(), domain_offset);
    http_auth_ntlm_push_secbuf(&mut message, username_bytes.len(), username_offset);
    http_auth_ntlm_push_secbuf(&mut message, workstation_bytes.len(), workstation_offset);
    http_auth_ntlm_push_secbuf(&mut message, 0, session_offset);
    message.extend_from_slice(&HTTP_AUTH_NTLM_FLAGS.to_le_bytes());
    message.extend_from_slice(&lm_response);
    message.extend_from_slice(&nt_response);
    message.extend_from_slice(&domain_bytes);
    message.extend_from_slice(&username_bytes);
    message.extend_from_slice(&workstation_bytes);

    Ok(http_auth_b64(&message))
}

fn http_auth_ntlm_utf16le(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn http_auth_ntlm_push_secbuf(message: &mut Vec<u8>, len: usize, offset: usize) {
    let len = len as u16;
    message.extend_from_slice(&len.to_le_bytes());
    message.extend_from_slice(&len.to_le_bytes());
    message.extend_from_slice(&(offset as u32).to_le_bytes());
}

fn http_auth_ntlm_read_secbuf(data: &[u8], at: usize) -> Option<(usize, usize)> {
    let len = u16::from_le_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize;
    let offset = u32::from_le_bytes([
        *data.get(at + 4)?,
        *data.get(at + 5)?,
        *data.get(at + 6)?,
        *data.get(at + 7)?,
    ]) as usize;
    Some((len, offset))
}

fn http_auth_ntlm_b64_decode(value: &str) -> Result<Vec<u8>, String> {
    use base64::prelude::BASE64_STANDARD;
    use base64::Engine as _;
    BASE64_STANDARD
        .decode(value.trim())
        .map_err(|_| "NTLM 挑战不是合法的 Base64".to_string())
}

fn http_auth_ntlm_hmac_md5(key: &[u8], data: &[u8]) -> [u8; 16] {
    use hmac::{Hmac, Mac as _};
    let mut mac = Hmac::<md5::Md5>::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    mac.update(data);
    let digest = mac.finalize().into_bytes();
    let mut output = [0u8; 16];
    output.copy_from_slice(&digest);
    output
}

/// RFC 1320 MD4；没有可用的 md4 crate，手写实现。
fn http_auth_ntlm_md4(input: &[u8]) -> [u8; 16] {
    let mut data = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_le_bytes());

    let mut a: u32 = 0x6745_2301;
    let mut b: u32 = 0xefcd_ab89;
    let mut c: u32 = 0x98ba_dcfe;
    let mut d: u32 = 0x1032_5476;

    fn f(x: u32, y: u32, z: u32) -> u32 {
        (x & y) | (!x & z)
    }
    fn g(x: u32, y: u32, z: u32) -> u32 {
        (x & y) | (x & z) | (y & z)
    }
    fn h(x: u32, y: u32, z: u32) -> u32 {
        x ^ y ^ z
    }
    fn round1(a: u32, b: u32, c: u32, d: u32, word: u32, shift: u32) -> u32 {
        a.wrapping_add(f(b, c, d))
            .wrapping_add(word)
            .rotate_left(shift)
    }
    fn round2(a: u32, b: u32, c: u32, d: u32, word: u32, shift: u32) -> u32 {
        a.wrapping_add(g(b, c, d))
            .wrapping_add(word)
            .wrapping_add(0x5a82_7999)
            .rotate_left(shift)
    }
    fn round3(a: u32, b: u32, c: u32, d: u32, word: u32, shift: u32) -> u32 {
        a.wrapping_add(h(b, c, d))
            .wrapping_add(word)
            .wrapping_add(0x6ed9_eba1)
            .rotate_left(shift)
    }

    for chunk in data.chunks_exact(64) {
        let mut words = [0u32; 16];
        for (index, word) in words.iter_mut().enumerate() {
            let start = index * 4;
            *word = u32::from_le_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }

        let (aa, bb, cc, dd) = (a, b, c, d);

        a = round1(a, b, c, d, words[0], 3);
        d = round1(d, a, b, c, words[1], 7);
        c = round1(c, d, a, b, words[2], 11);
        b = round1(b, c, d, a, words[3], 19);
        a = round1(a, b, c, d, words[4], 3);
        d = round1(d, a, b, c, words[5], 7);
        c = round1(c, d, a, b, words[6], 11);
        b = round1(b, c, d, a, words[7], 19);
        a = round1(a, b, c, d, words[8], 3);
        d = round1(d, a, b, c, words[9], 7);
        c = round1(c, d, a, b, words[10], 11);
        b = round1(b, c, d, a, words[11], 19);
        a = round1(a, b, c, d, words[12], 3);
        d = round1(d, a, b, c, words[13], 7);
        c = round1(c, d, a, b, words[14], 11);
        b = round1(b, c, d, a, words[15], 19);

        a = round2(a, b, c, d, words[0], 3);
        d = round2(d, a, b, c, words[4], 5);
        c = round2(c, d, a, b, words[8], 9);
        b = round2(b, c, d, a, words[12], 13);
        a = round2(a, b, c, d, words[1], 3);
        d = round2(d, a, b, c, words[5], 5);
        c = round2(c, d, a, b, words[9], 9);
        b = round2(b, c, d, a, words[13], 13);
        a = round2(a, b, c, d, words[2], 3);
        d = round2(d, a, b, c, words[6], 5);
        c = round2(c, d, a, b, words[10], 9);
        b = round2(b, c, d, a, words[14], 13);
        a = round2(a, b, c, d, words[3], 3);
        d = round2(d, a, b, c, words[7], 5);
        c = round2(c, d, a, b, words[11], 9);
        b = round2(b, c, d, a, words[15], 13);

        a = round3(a, b, c, d, words[0], 3);
        d = round3(d, a, b, c, words[8], 9);
        c = round3(c, d, a, b, words[4], 11);
        b = round3(b, c, d, a, words[12], 15);
        a = round3(a, b, c, d, words[2], 3);
        d = round3(d, a, b, c, words[10], 9);
        c = round3(c, d, a, b, words[6], 11);
        b = round3(b, c, d, a, words[14], 15);
        a = round3(a, b, c, d, words[1], 3);
        d = round3(d, a, b, c, words[9], 9);
        c = round3(c, d, a, b, words[5], 11);
        b = round3(b, c, d, a, words[13], 15);
        a = round3(a, b, c, d, words[3], 3);
        d = round3(d, a, b, c, words[11], 9);
        c = round3(c, d, a, b, words[7], 11);
        b = round3(b, c, d, a, words[15], 15);

        a = a.wrapping_add(aa);
        b = b.wrapping_add(bb);
        c = c.wrapping_add(cc);
        d = d.wrapping_add(dd);
    }

    let mut output = [0u8; 16];
    output[0..4].copy_from_slice(&a.to_le_bytes());
    output[4..8].copy_from_slice(&b.to_le_bytes());
    output[8..12].copy_from_slice(&c.to_le_bytes());
    output[12..16].copy_from_slice(&d.to_le_bytes());
    output
}

#[cfg(test)]
mod http_auth_ntlm_tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn type2(server_challenge: [u8; 8], target_info: &[u8]) -> String {
        let mut message = Vec::new();
        message.extend_from_slice(b"NTLMSSP\0");
        message.extend_from_slice(&2u32.to_le_bytes());
        // target name security buffer：空。
        message.extend_from_slice(&[0u8; 8]);
        message.extend_from_slice(&HTTP_AUTH_NTLM_FLAGS.to_le_bytes());
        message.extend_from_slice(&server_challenge);
        message.extend_from_slice(&[0u8; 8]);
        let offset = 48usize;
        message.extend_from_slice(&(target_info.len() as u16).to_le_bytes());
        message.extend_from_slice(&(target_info.len() as u16).to_le_bytes());
        message.extend_from_slice(&(offset as u32).to_le_bytes());
        message.extend_from_slice(target_info);
        http_auth_b64(&message)
    }

    #[test]
    fn md4_matches_rfc1320_vectors() {
        assert_eq!(
            hex(&http_auth_ntlm_md4(b"")),
            "31d6cfe0d16ae931b73c59d7e0c089c0"
        );
        assert_eq!(
            hex(&http_auth_ntlm_md4(b"abc")),
            "a448017aaf21d8525fc10ae87aa6729d"
        );
        // RFC 1320 向量（注意 f96b697d... 是 MD5，不是 MD4）。
        assert_eq!(
            hex(&http_auth_ntlm_md4(b"message digest")),
            "d9130a8164549fe818874806e1c7014b"
        );
    }

    #[test]
    fn type1_has_signature_type_and_flags() {
        let fields = fields(&[
            (http_auth_keys::DOMAIN, "DOMAIN"),
            (http_auth_keys::WORKSTATION, "WS"),
        ]);
        let message = http_auth_ntlm_b64_decode(&http_auth_ntlm_type1(&fields))
            .expect("type1 base64");
        assert_eq!(&message[0..8], b"NTLMSSP\0");
        assert_eq!(u32::from_le_bytes(message[8..12].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(message[12..16].try_into().unwrap()),
            HTTP_AUTH_NTLM_FLAGS
        );
        let (domain_len, domain_offset) = http_auth_ntlm_read_secbuf(&message, 16).unwrap();
        let (ws_len, ws_offset) = http_auth_ntlm_read_secbuf(&message, 24).unwrap();
        assert_eq!(domain_len, "DOMAIN".encode_utf16().count() * 2);
        assert_eq!(ws_len, "WS".encode_utf16().count() * 2);
        assert_eq!(&message[domain_offset..domain_offset + domain_len], b"D\0O\0M\0A\0I\0N\0");
        assert_eq!(&message[ws_offset..ws_offset + ws_len], b"W\0S\0");
    }

    #[test]
    fn type3_builds_ntlmv2_response() {
        let fields = fields(&[
            (http_auth_keys::USERNAME, "User"),
            (http_auth_keys::PASSWORD, "Password"),
            (http_auth_keys::DOMAIN, "Domain"),
            (http_auth_keys::WORKSTATION, "WS"),
        ]);
        let target_info = [0x02u8, 0x00, 0x04, 0x00, b'D', 0, b'o', 0, b'm', 0, 0, 0, 0, 0];
        let challenge = format!("NTLM {}", type2([1, 2, 3, 4, 5, 6, 7, 8], &target_info));

        let message =
            http_auth_ntlm_b64_decode(&http_auth_ntlm_type3(&fields, &challenge).expect("type3"))
                .expect("type3 base64");
        assert_eq!(&message[0..8], b"NTLMSSP\0");
        assert_eq!(u32::from_le_bytes(message[8..12].try_into().unwrap()), 3);

        let (lm_len, lm_offset) = http_auth_ntlm_read_secbuf(&message, 12).unwrap();
        let (nt_len, nt_offset) = http_auth_ntlm_read_secbuf(&message, 20).unwrap();
        let (domain_len, domain_offset) = http_auth_ntlm_read_secbuf(&message, 28).unwrap();
        let (user_len, user_offset) = http_auth_ntlm_read_secbuf(&message, 36).unwrap();
        let (ws_len, ws_offset) = http_auth_ntlm_read_secbuf(&message, 44).unwrap();

        assert_eq!(lm_len, 24);
        assert_eq!(nt_len, 16);
        assert_eq!(domain_len, "Domain".encode_utf16().count() * 2);
        assert_eq!(user_len, "User".encode_utf16().count() * 2);
        assert_eq!(ws_len, "WS".encode_utf16().count() * 2);
        assert_eq!(
            &message[domain_offset..domain_offset + domain_len],
            &http_auth_ntlm_utf16le("Domain")
        );
        assert_eq!(
            &message[user_offset..user_offset + user_len],
            &http_auth_ntlm_utf16le("User")
        );
        assert_eq!(
            &message[ws_offset..ws_offset + ws_len],
            &http_auth_ntlm_utf16le("WS")
        );
        assert!(lm_offset >= 64 && nt_offset >= lm_offset + lm_len);
    }

    #[test]
    fn rejects_bad_challenge() {
        let fields = fields(&[(http_auth_keys::USERNAME, "User")]);
        assert!(http_auth_ntlm_type3(&fields, "NTLM not-base64").is_err());
        assert!(http_auth_ntlm_type3(&fields, "NTLM").is_err());

        let mut type1 = Vec::new();
        type1.extend_from_slice(b"NTLMSSP\0");
        type1.extend_from_slice(&1u32.to_le_bytes());
        type1.extend_from_slice(&[0u8; 40]);
        let challenge = format!("NTLM {}", http_auth_b64(&type1));
        let error = http_auth_ntlm_type3(&fields, &challenge).expect_err("type1 rejected");
        assert!(error.contains("Type 2"));
    }
}
