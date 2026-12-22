//! OceanBase MySQL 兼容登录流程的连接器集成测试。
//!
//! 用 `TcpListener` 自建最小 MySQL 经典协议服务端（不连接真实数据库）：探测连接只读取
//! 握手包，真实连接完成认证、记录 COM_QUERY 与预处理 SQL，并按需回 OK/ERR、响应
//! COM_PING/COM_QUIT。测试验证兼容开关开启时的登录 SQL、默认 collation、失败路径和非法值
//! 拒绝；开关关闭时 SQLx 原有合并 `SET` 保持不变。模拟服务端测试之外，已用真实
//! OceanBase 4.2.1.10 实测通过。

use fluxdb_connectors::connector_for;
use fluxdb_core::{
    ConnectionConfig, ConnectionId, DatabaseKind, Endpoint, ErrorKind, MysqlAdvancedOptions,
    MysqlBasicOptions, MysqlConnectionProfile, MysqlTlsOptions, SecretRef,
};
use std::collections::BTreeMap;

mod common;

use common::mysql_mock::MockMySqlServer;

/// SQLx 0.8.6 `ConnectOptions::connect` 在默认选项（utf8mb4、+00:00）下发送的合并 SET。
const SQLX_MERGED_SESSION_SET: &str = "SET sql_mode=(SELECT CONCAT(@@sql_mode, ',PIPES_AS_CONCAT,NO_ENGINE_SUBSTITUTION')),time_zone='+00:00',NAMES utf8mb4 COLLATE utf8mb4_unicode_ci;";
const DEFAULT_SET_NAMES: &str = "SET NAMES utf8mb4 COLLATE utf8mb4_unicode_ci";
const DEFAULT_TIME_ZONE: &str = "SET time_zone = '+00:00'";

/// SQLx 0.8.6 `CharSet::default_collation()` 的全量对照表，独立于生产实现列出。
const SQLX_CHARSET_DEFAULT_COLLATIONS: [(&str, &str); 41] = [
    ("armscii8", "armscii8_general_ci"),
    ("ascii", "ascii_general_ci"),
    ("big5", "big5_chinese_ci"),
    ("binary", "binary"),
    ("cp1250", "cp1250_general_ci"),
    ("cp1251", "cp1251_general_ci"),
    ("cp1256", "cp1256_general_ci"),
    ("cp1257", "cp1257_general_ci"),
    ("cp850", "cp850_general_ci"),
    ("cp852", "cp852_general_ci"),
    ("cp866", "cp866_general_ci"),
    ("cp932", "cp932_japanese_ci"),
    ("dec8", "dec8_swedish_ci"),
    ("eucjpms", "eucjpms_japanese_ci"),
    ("euckr", "euckr_korean_ci"),
    ("gb18030", "gb18030_chinese_ci"),
    ("gb2312", "gb2312_chinese_ci"),
    ("gbk", "gbk_chinese_ci"),
    ("geostd8", "geostd8_general_ci"),
    ("greek", "greek_general_ci"),
    ("hebrew", "hebrew_general_ci"),
    ("hp8", "hp8_english_ci"),
    ("keybcs2", "keybcs2_general_ci"),
    ("koi8r", "koi8r_general_ci"),
    ("koi8u", "koi8u_general_ci"),
    ("latin1", "latin1_swedish_ci"),
    ("latin2", "latin2_general_ci"),
    ("latin5", "latin5_turkish_ci"),
    ("latin7", "latin7_general_ci"),
    ("macce", "macce_general_ci"),
    ("macroman", "macroman_general_ci"),
    ("sjis", "sjis_japanese_ci"),
    ("swe7", "swe7_swedish_ci"),
    ("tis620", "tis620_thai_ci"),
    ("ucs2", "ucs2_general_ci"),
    ("ujis", "ujis_japanese_ci"),
    ("utf16", "utf16_general_ci"),
    ("utf16le", "utf16le_general_ci"),
    ("utf32", "utf32_general_ci"),
    ("utf8", "utf8_unicode_ci"),
    ("utf8mb4", "utf8mb4_unicode_ci"),
];

fn flat_config(port: u16, options: &[(&str, &str)]) -> ConnectionConfig {
    ConnectionConfig {
        id: ConnectionId(1),
        name: "OceanBase compat mock".into(),
        kind: DatabaseKind::MySql,
        endpoint: Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port,
            database: None,
        },
        options: options
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect::<BTreeMap<_, _>>(),
        redis_profile: None,
        mysql_profile: None,
        postgres_profile: None,
        dameng_profile: None,
        sqlserver_profile: None,
        mongo_profile: None,
        oracle_profile: None,
    }
}

fn profile_config(
    port: u16,
    advanced: MysqlAdvancedOptions,
    charset: &str,
    collation: &str,
) -> ConnectionConfig {
    let config = ConnectionConfig {
        id: ConnectionId(1),
        name: "OceanBase compat profile mock".into(),
        kind: DatabaseKind::MySql,
        endpoint: Endpoint::Tcp {
            host: "127.0.0.1".into(),
            port,
            database: None,
        },
        options: BTreeMap::new(),
        redis_profile: None,
        mysql_profile: Some(MysqlConnectionProfile {
            basic: MysqlBasicOptions {
                host: "127.0.0.1".into(),
                port,
                username: "root".into(),
                password: SecretRef::inline("fluxdb-test-password"),
                ..MysqlBasicOptions::default()
            },
            tls: MysqlTlsOptions {
                charset: charset.into(),
                collation: collation.into(),
                ..MysqlTlsOptions::default()
            },
            advanced,
            ..MysqlConnectionProfile::default()
        }),
        postgres_profile: None,
        dameng_profile: None,
        sqlserver_profile: None,
        mongo_profile: None,
        oracle_profile: None,
    };
    config.mysql_resolved()
}

fn check_connection(config: &ConnectionConfig) -> fluxdb_core::Result<()> {
    connector_for(config)
        .expect("MySQL connector should be available")
        .test_connection(config)
}

#[test]
fn compat_enabled_sets_default_charset_and_timezone_before_timeout_and_init_sql() {
    let server = MockMySqlServer::start(&[]);
    let config = flat_config(
        server.port(),
        &[
            ("oceanbase_compat", "true"),
            ("query_timeout_secs", "5"),
            ("init_sql", "SET @fluxdb_oceanbase_probe = 1"),
        ],
    );

    check_connection(&config).expect("OceanBase compatible connection should succeed");

    let queries = server.queries();
    assert_eq!(
        queries,
        vec![
            DEFAULT_SET_NAMES.to_string(),
            DEFAULT_TIME_ZONE.to_string(),
            "SET SESSION max_execution_time = 5000".to_string(),
            "SET @fluxdb_oceanbase_probe = 1".to_string(),
        ],
        "charset/timezone must be separate and precede timeout and init SQL"
    );
    assert!(
        queries.iter().all(|sql| !sql.contains("sql_mode=(SELECT")),
        "compatible login must not send SQLx's sql_mode subquery: {queries:?}"
    );
    assert!(
        queries
            .iter()
            .all(|sql| !sql.contains("PIPES_AS_CONCAT") && !sql.contains("NO_ENGINE_SUBSTITUTION")),
        "compatible login must not append SQLx sql_mode flags: {queries:?}"
    );
    assert_eq!(server.ping_count(), 1);
    server.assert_no_protocol_errors();
}

#[test]
fn compat_enabled_uses_explicit_charset_collation_and_timezone_from_profile() {
    let server = MockMySqlServer::start(&[]);
    let advanced = MysqlAdvancedOptions {
        oceanbase_compat: true,
        timezone: "Asia/Shanghai".into(),
        ..MysqlAdvancedOptions::default()
    };
    let config = profile_config(server.port(), advanced, "latin1", "latin1_general_ci");

    check_connection(&config).expect("OceanBase compatible profile connection should succeed");

    assert_eq!(
        server.queries(),
        vec![
            "SET NAMES latin1 COLLATE latin1_general_ci".to_string(),
            "SET time_zone = 'Asia/Shanghai'".to_string(),
        ],
        "configured charset, collation and timezone must be used verbatim"
    );
    assert_eq!(server.ping_count(), 1);
    server.assert_no_protocol_errors();
}

#[test]
fn compat_disabled_keeps_sqlx_merged_session_set() {
    let server = MockMySqlServer::start(&[]);

    // 旧连接：options 里没有 oceanbase_compat 键。
    let legacy = flat_config(server.port(), &[]);
    check_connection(&legacy).expect("legacy flat config should connect");
    assert_eq!(
        server.take_queries(),
        vec![SQLX_MERGED_SESSION_SET.to_string()],
        "switch absent must keep SQLx's exact merged SET"
    );

    let profile_defaults = profile_config(
        server.port(),
        MysqlAdvancedOptions::default(),
        "utf8mb4",
        "",
    );
    check_connection(&profile_defaults).expect("default profile should connect");
    assert_eq!(
        server.take_queries(),
        vec![SQLX_MERGED_SESSION_SET.to_string()],
        "switch default false must keep SQLx's exact merged SET"
    );

    assert_eq!(server.ping_count(), 2);
    server.assert_no_protocol_errors();
}

#[test]
fn compat_switch_accepts_truthy_values_and_ignores_other_values() {
    let server = MockMySqlServer::start(&[]);

    for raw in ["true", "TRUE", "1", " yes ", "Y"] {
        let config = flat_config(server.port(), &[("oceanbase_compat", raw)]);
        check_connection(&config).unwrap_or_else(|error| panic!("raw={raw:?}: {error}"));
        assert_eq!(
            server.take_queries(),
            vec![DEFAULT_SET_NAMES.to_string(), DEFAULT_TIME_ZONE.to_string()],
            "truthy switch must enable split session setup: raw={raw:?}"
        );
    }

    for raw in ["false", "0", "no", "off", ""] {
        let config = flat_config(server.port(), &[("oceanbase_compat", raw)]);
        check_connection(&config).unwrap_or_else(|error| panic!("raw={raw:?}: {error}"));
        assert_eq!(
            server.take_queries(),
            vec![SQLX_MERGED_SESSION_SET.to_string()],
            "non-truthy switch must keep SQLx merged session setup: raw={raw:?}"
        );
    }

    assert_eq!(server.ping_count(), 10);
    server.assert_no_protocol_errors();
}

#[test]
fn compat_default_collation_matches_sqlx_for_every_supported_charset() {
    let server = MockMySqlServer::start(&[]);

    for (charset, collation) in SQLX_CHARSET_DEFAULT_COLLATIONS {
        let config = flat_config(
            server.port(),
            &[("oceanbase_compat", "true"), ("charset", charset)],
        );
        check_connection(&config).unwrap_or_else(|error| panic!("charset {charset}: {error}"));
        assert_eq!(
            server.take_queries(),
            vec![
                format!("SET NAMES {charset} COLLATE {collation}"),
                DEFAULT_TIME_ZONE.to_string(),
            ],
            "charset {charset} must use SQLx's default collation"
        );
    }

    assert_eq!(
        server.ping_count(),
        SQLX_CHARSET_DEFAULT_COLLATIONS.len(),
        "every charset case should finish ping"
    );
    server.assert_no_protocol_errors();
}

#[test]
fn compat_set_names_failure_returns_connection_error_without_continuing() {
    let server = MockMySqlServer::start(&["SET NAMES"]);
    let config = flat_config(
        server.port(),
        &[
            ("oceanbase_compat", "true"),
            ("query_timeout_secs", "5"),
            ("init_sql", "SET @fluxdb_oceanbase_probe = 1"),
        ],
    );

    let error =
        check_connection(&config).expect_err("SET NAMES failure must fail the connection test");
    assert_eq!(error.kind, ErrorKind::Connection, "{error}");
    assert!(
        error.message.contains("SET NAMES"),
        "error must identify the failed SET NAMES statement: {error}"
    );
    assert_eq!(
        server.queries(),
        vec![DEFAULT_SET_NAMES.to_string()],
        "timezone, timeout and init SQL must not run after SET NAMES fails"
    );
    assert_eq!(
        server.ping_count(),
        0,
        "ping must not run after session setup fails"
    );
    server.assert_no_protocol_errors();
}

#[test]
fn compat_time_zone_failure_returns_connection_error_without_continuing() {
    let server = MockMySqlServer::start(&["SET time_zone"]);
    let config = flat_config(
        server.port(),
        &[
            ("oceanbase_compat", "true"),
            ("query_timeout_secs", "5"),
            ("init_sql", "SET @fluxdb_oceanbase_probe = 1"),
        ],
    );

    let error =
        check_connection(&config).expect_err("SET time_zone failure must fail the connection test");
    assert_eq!(error.kind, ErrorKind::Connection, "{error}");
    assert!(
        error.message.contains("SET time_zone"),
        "error must identify the failed SET time_zone statement: {error}"
    );
    assert_eq!(
        server.queries(),
        vec![DEFAULT_SET_NAMES.to_string(), DEFAULT_TIME_ZONE.to_string()],
        "timeout and init SQL must not run after SET time_zone fails"
    );
    assert_eq!(
        server.ping_count(),
        0,
        "ping must not run after session setup fails"
    );
    server.assert_no_protocol_errors();
}

#[test]
fn compat_rejects_unsafe_charset_collation_and_timezone() {
    let server = MockMySqlServer::start(&[]);
    let cases: Vec<(&str, String)> = vec![
        ("charset", "utf8mb4; DROP TABLE users".into()),
        ("charset", "utf8mb4 collate utf8mb4_bin".into()),
        ("charset", "utf8mb5".into()),
        ("collation", "utf8mb4_bin; DROP TABLE users".into()),
        ("collation", "utf8mb4-bin".into()),
        ("timezone", "+08:00'; DROP TABLE users; --".into()),
        ("timezone", "Asia/Shang hai".into()),
        ("timezone", "+08:00\\".into()),
        ("timezone", "x".repeat(65)),
    ];

    for (key, value) in cases {
        let config = flat_config(
            server.port(),
            &[("oceanbase_compat", "true"), (key, value.as_str())],
        );
        let error = check_connection(&config).unwrap_err();
        assert_eq!(
            error.kind,
            ErrorKind::Connection,
            "{key}={value:?}: {error}"
        );
        assert!(
            error.message.contains("OceanBase 兼容模式"),
            "invalid value must be rejected by connector validation: {key}={value:?}: {error}"
        );
    }

    assert!(
        server.queries().is_empty(),
        "invalid session values must be rejected before any SQL is sent"
    );
    server.assert_no_protocol_errors();
}
