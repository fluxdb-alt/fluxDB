use fluxdb_core::DatabaseKind;
use sqlparser::dialect::{Dialect, SQLiteDialect};

use super::{NamespaceScope, SqlPolicy};

pub static DUCKDB: DuckDbPolicy = DuckDbPolicy;

pub struct DuckDbPolicy;

impl SqlPolicy for DuckDbPolicy {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::DuckDb
    }

    fn label(&self) -> &'static str {
        "duckdb"
    }

    fn parser_dialect(&self) -> &'static dyn Dialect {
        // sqlparser 暂无 DuckDB 方言；SQLite 语法近似，未知语法会按需授权。
        &SQLiteDialect {}
    }

    fn function_denylist(&self) -> &'static [&'static str] {
        &[
            "load_extension",
            "install",
            "getenv",
            "which_secret",
            "duckdb_secrets",
            "duckdb_settings",
            "readfile",
            "read_csv",
            "read_csv_auto",
            "read_parquet",
            "parquet_scan",
            "csv_scan",
            "json_scan",
            "read_json",
            "read_json_auto",
            "read_json_objects",
            "read_json_objects_auto",
            "read_ndjson",
            "read_ndjson_auto",
            "read_ndjson_objects",
            "read_text",
            "read_blob",
            "read_xlsx",
            "glob",
        ]
    }

    fn relation_denylist(&self) -> &'static [&'static str] {
        &[
            "duckdb_secrets",
            "duckdb_settings",
            "duckdb_extensions",
            "sqlite_master",
            "sqlite_schema",
        ]
    }

    fn namespace_scope(&self) -> NamespaceScope {
        NamespaceScope::AttachedDatabase
    }
}
