//! SQLite 结构版本迁移（`PRAGMA user_version` 门控）。
//!
//! 约定（与主流桌面/嵌入式做法一致）：
//! - 新库建表后直接打上 [`LATEST_VERSION`]；只有「已存在的旧库」才逐版本升级；
//! - 每一步迁移与版本号在同一事务内提交，失败整体回滚，不留下半迁移状态；
//! - 迁移前用 `VACUUM INTO` 备份一份（保留最近 [`BACKUP_KEEP`] 份），备份失败即中止；
//! - 磁盘版本高于本程序时失败关闭（提示升级应用），不猜测、不兼容；
//! - 业务代码只认最新结构：旧结构的处理只出现在本文件，且发布后不可修改已发布的步骤。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use fluxdb_core::{ACCESS_LEVEL_OPTION, DEFAULT_PROD_ACCESS_LEVEL_ID, Error, ErrorKind, Result};

use crate::sqlite::sqlite_error;

/// 当前代码认识的最新结构版本。新增结构变化时 +1，并在 [`STEPS`] 末尾追加一步。
pub const LATEST_VERSION: i64 = 12;

/// 迁移前备份保留份数。
const BACKUP_KEEP: usize = 3;

/// 一次结构迁移：编号从 1 连续递增，`apply` 必须幂等且只做结构/数据改写。
struct Migration {
    version: i64,
    name: &'static str,
    apply: fn(&Transaction<'_>) -> Result<()>,
}

/// 全部迁移步骤。已发布的步骤不得修改或重排；需要替代时追加新版本。
const STEPS: &[Migration] = &[
    Migration {
        version: 1,
        name: "放宽 ai_mcp_server_profiles.transport 约束",
        apply: relax_mcp_transport_check,
    },
    Migration {
        version: 2,
        name: "MCP Server Profile 传输方式统一为应用内 HTTP",
        apply: unify_mcp_transport_http,
    },
    Migration {
        version: 3,
        name: "新增数据同步执行记录表",
        apply: create_sync_run_tables,
    },
    Migration {
        version: 4,
        name: "新增数据同步失败行明细表",
        apply: create_sync_run_tables,
    },
    Migration {
        version: 5,
        name: "数据同步断点续传字段",
        apply: add_sync_resume_columns,
    },
    Migration {
        version: 6,
        name: "连接只读迁移为访问级别",
        apply: migrate_connections_to_access_levels,
    },
    Migration {
        version: 7,
        name: "新增 MCP HTTP 文件夹数据源表",
        apply: create_mcp_http_source_table,
    },
    Migration {
        version: 8,
        name: "新增个人知识库文档与索引表",
        apply: create_knowledge_tables,
    },
    Migration {
        version: 9,
        name: "知识库文件夹、所属文件夹与收藏字段",
        apply: add_knowledge_folders_and_metadata,
    },
    Migration {
        version: 10,
        name: "知识库文档持久化 Notebook 执行连接",
        apply: add_knowledge_document_connection,
    },
    Migration {
        version: 11,
        name: "知识库文档侧边栏排序字段",
        apply: add_knowledge_document_sort_order,
    },
    Migration {
        version: 12,
        name: "历史账本与检查点解耦模型外键并记录名称快照",
        apply: decouple_history_model_references,
    },
];

/// v8：个人知识库文档与 SAG2 本地索引表。建表语句幂等。
fn create_knowledge_tables(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS knowledge_documents (
            id         TEXT PRIMARY KEY,
            title      TEXT NOT NULL,
            kind       TEXT NOT NULL,
            content    TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )
    .map_err(sqlite_error)?;
    fluxdb_sag2::ensure_schema(tx).map_err(sqlite_error)
}

/// v9：知识库文件夹表与文档的 folder_id / favorite 字段。
fn add_knowledge_folders_and_metadata(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS knowledge_folders (
            id         TEXT PRIMARY KEY,
            name       TEXT NOT NULL,
            parent_id  TEXT,
            sort_order INTEGER NOT NULL DEFAULT 0
        );",
    )
    .map_err(sqlite_error)?;
    add_column_if_missing(tx, "knowledge_documents", "folder_id", "TEXT")?;
    add_column_if_missing(
        tx,
        "knowledge_documents",
        "favorite",
        "INTEGER NOT NULL DEFAULT 0",
    )
}

/// v10：Notebook 文档绑定执行连接；旧文档保持 NULL，由用户重新选择。
fn add_knowledge_document_connection(tx: &Transaction<'_>) -> Result<()> {
    add_column_if_missing(tx, "knowledge_documents", "connection_id", "INTEGER")
}

/// v11：文档与文件夹共用同一父级排序序列；旧文档按原更新时间倒序排在文件夹之后。
fn add_knowledge_document_sort_order(tx: &Transaction<'_>) -> Result<()> {
    add_column_if_missing(
        tx,
        "knowledge_documents",
        "sort_order",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    tx.execute_batch(
        "UPDATE knowledge_documents
            SET sort_order = COALESCE((
                    SELECT MAX(folder.sort_order) + 1
                      FROM knowledge_folders AS folder
                     WHERE folder.parent_id IS knowledge_documents.folder_id
                ), 0)
                + (
                    SELECT COUNT(*)
                      FROM knowledge_documents AS other
                     WHERE other.folder_id IS knowledge_documents.folder_id
                       AND (
                           other.updated_at > knowledge_documents.updated_at
                           OR (
                               other.updated_at = knowledge_documents.updated_at
                               AND other.id < knowledge_documents.id
                           )
                       )
                )",
    )
    .map_err(sqlite_error)
}

/// v12：历史账本/检查点不再因模型删除而阻塞，改为保存名称快照；会话选择随模型删除清空。
///
/// SQLite 不能修改外键动作，只能重建表；旧行按当前模型名回填快照。
fn decouple_history_model_references(tx: &Transaction<'_>) -> Result<()> {
    if let Some(sql) = table_sql(tx, "ai_usage_ledger")?
        && !sql.contains("model_display_name")
    {
        tx.execute_batch(
            r##"
            CREATE TABLE ai_usage_ledger_migrating (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                request_id TEXT NOT NULL,
                attempt INTEGER NOT NULL CHECK (attempt >= 1),
                model_profile_id TEXT REFERENCES ai_model_profiles(id) ON DELETE SET NULL,
                model_display_name TEXT NOT NULL DEFAULT '',
                budget_policy_id TEXT REFERENCES ai_budget_policies(id) ON DELETE RESTRICT,
                purpose TEXT NOT NULL CHECK (purpose IN ('main','decision','compaction','artifact','title')),
                input_tokens INTEGER CHECK (input_tokens >= 0),
                output_tokens INTEGER CHECK (output_tokens >= 0),
                cached_input_tokens INTEGER CHECK (cached_input_tokens >= 0),
                total_tokens INTEGER CHECK (total_tokens >= 0),
                measurement TEXT NOT NULL CHECK (measurement IN ('pending','actual','unknown')),
                updated_at_ms INTEGER NOT NULL,
                title TEXT,
                created_at_ms INTEGER NOT NULL,
                FOREIGN KEY(session_id, turn_id) REFERENCES ai_turns(session_id, id) ON DELETE RESTRICT,
                UNIQUE(request_id, attempt),
                CHECK (measurement <> 'actual' OR
                  (input_tokens IS NOT NULL AND output_tokens IS NOT NULL AND cached_input_tokens IS NOT NULL
                   AND total_tokens IS NOT NULL AND cached_input_tokens <= input_tokens
                   AND total_tokens = input_tokens + output_tokens))
            );
            INSERT INTO ai_usage_ledger_migrating
                (id, session_id, turn_id, request_id, attempt, model_profile_id, model_display_name,
                 budget_policy_id, purpose, input_tokens, output_tokens, cached_input_tokens,
                 total_tokens, measurement, updated_at_ms, title, created_at_ms)
            SELECT l.id, l.session_id, l.turn_id, l.request_id, l.attempt, l.model_profile_id,
                   COALESCE((SELECT m.display_name FROM ai_model_profiles m WHERE m.id=l.model_profile_id), ''),
                   l.budget_policy_id, l.purpose, l.input_tokens, l.output_tokens,
                   l.cached_input_tokens, l.total_tokens, l.measurement, l.updated_at_ms,
                   l.title, l.created_at_ms
              FROM ai_usage_ledger l;
            DROP TABLE ai_usage_ledger;
            ALTER TABLE ai_usage_ledger_migrating RENAME TO ai_usage_ledger;
            CREATE INDEX IF NOT EXISTS ai_usage_policy_status
                ON ai_usage_ledger(budget_policy_id, measurement);
            CREATE INDEX IF NOT EXISTS ai_usage_session
                ON ai_usage_ledger(session_id, created_at_ms);
            "##,
        )
        .map_err(sqlite_error)?;
    }
    if let Some(sql) = table_sql(tx, "ai_context_checkpoints")?
        && !sql.contains("model_display_name")
    {
        tx.execute_batch(
            r##"
            CREATE TABLE ai_context_checkpoints_migrating (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                turn_id TEXT NOT NULL,
                generation INTEGER NOT NULL CHECK (generation >= 1),
                first_message_seq INTEGER NOT NULL CHECK (first_message_seq >= 1),
                last_message_seq INTEGER NOT NULL CHECK (last_message_seq >= first_message_seq),
                summary_text TEXT NOT NULL,
                protected_items_json TEXT NOT NULL CHECK (json_valid(protected_items_json)),
                source_hash TEXT NOT NULL,
                model_profile_id TEXT REFERENCES ai_model_profiles(id) ON DELETE SET NULL,
                model_display_name TEXT NOT NULL DEFAULT '',
                created_at_ms INTEGER NOT NULL,
                FOREIGN KEY(session_id, turn_id) REFERENCES ai_turns(session_id, id) ON DELETE RESTRICT,
                UNIQUE(turn_id, generation)
            );
            INSERT INTO ai_context_checkpoints_migrating
                (id, session_id, turn_id, generation, first_message_seq, last_message_seq,
                 summary_text, protected_items_json, source_hash, model_profile_id,
                 model_display_name, created_at_ms)
            SELECT c.id, c.session_id, c.turn_id, c.generation, c.first_message_seq,
                   c.last_message_seq, c.summary_text, c.protected_items_json, c.source_hash,
                   c.model_profile_id,
                   COALESCE((SELECT m.display_name FROM ai_model_profiles m WHERE m.id=c.model_profile_id), ''),
                   c.created_at_ms
              FROM ai_context_checkpoints c;
            DROP TABLE ai_context_checkpoints;
            ALTER TABLE ai_context_checkpoints_migrating RENAME TO ai_context_checkpoints;
            "##,
        )
        .map_err(sqlite_error)?;
    }
    if let Some(sql) = table_sql(tx, "ai_session_model_selections")?
        && !sql.contains("ON DELETE SET NULL")
    {
        tx.execute_batch(
            r##"
            CREATE TABLE ai_session_model_selections_migrating (
                scope_id TEXT PRIMARY KEY,
                session_id TEXT REFERENCES ai_sessions(id) ON DELETE CASCADE,
                model_profile_id TEXT REFERENCES ai_model_profiles(id) ON DELETE SET NULL,
                revision INTEGER NOT NULL CHECK (revision >= 1),
                CHECK ((session_id IS NULL AND scope_id='draft') OR scope_id=session_id)
            );
            INSERT INTO ai_session_model_selections_migrating
                (scope_id, session_id, model_profile_id, revision)
            SELECT scope_id, session_id, model_profile_id, revision
              FROM ai_session_model_selections;
            DROP TABLE ai_session_model_selections;
            ALTER TABLE ai_session_model_selections_migrating RENAME TO ai_session_model_selections;
            "##,
        )
        .map_err(sqlite_error)?;
    }
    Ok(())
}

/// v3/v4：数据同步执行账本（`sync_runs` / `sync_run_tables` / `sync_run_chunks` /
/// `sync_run_samples` / `sync_run_failures`）。建表语句幂等，旧库补齐空表即可。
fn create_sync_run_tables(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(crate::sync_run_store::CREATE_SQL)
        .map_err(sqlite_error)
}

/// v5：续传所需的签名与块游标值。新库的 `CREATE_SQL` 已含这些列，
/// 这里用列存在性检查兼容「从旧版本升级」路径。
fn add_sync_resume_columns(tx: &Transaction<'_>) -> Result<()> {
    add_column_if_missing(tx, "sync_runs", "signature", "TEXT NOT NULL DEFAULT ''")?;
    add_column_if_missing(tx, "sync_run_chunks", "key_to_value", "TEXT")?;
    Ok(())
}

/// v6：清理历史 `connections.read_only` 与 `options["read_only"]`。
///
/// 历史只读连接绑定到「生产」；其余连接不自动绑定访问级别，保持默认完全访问。
/// 同时剥离旧 `read_only` 选项并移除旧列，避免运行时继续读取遗留口径。
/// SQLite 通过重建表移除列，兼容旧版 SQLite。
fn migrate_connections_to_access_levels(tx: &Transaction<'_>) -> Result<()> {
    let has_read_only = table_has_column(tx, "connections", "read_only")?;
    let mut stmt = if has_read_only {
        tx.prepare("SELECT id, read_only, extra_json FROM connections ORDER BY id")
            .map_err(sqlite_error)?
    } else {
        tx.prepare("SELECT id, 0, extra_json FROM connections ORDER BY id")
            .map_err(sqlite_error)?
    };
    let rows: Vec<(i64, bool, String)> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)? != 0,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sqlite_error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sqlite_error)?;
    drop(stmt);

    for (id, legacy_read_only, extra_json) in rows {
        let mut extra: serde_json::Value = serde_json::from_str(&extra_json).map_err(|error| {
            Error::new(
                ErrorKind::Internal,
                format!("连接 {id} 的类型专属参数无法解析，迁移中止: {error}"),
            )
        })?;
        let object = extra.as_object_mut().ok_or_else(|| {
            Error::new(
                ErrorKind::Internal,
                format!("连接 {id} 的 extra_json 不是对象，迁移中止"),
            )
        })?;
        let options = object
            .entry("options".to_string())
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
        let options_map = options.as_object_mut().ok_or_else(|| {
            Error::new(
                ErrorKind::Internal,
                format!("连接 {id} 的 options 不是对象，迁移中止"),
            )
        })?;
        let option_read_only = options_map
            .get("read_only")
            .and_then(serde_json::Value::as_str)
            == Some("true");
        options_map.remove("read_only");
        if !options_map.contains_key(ACCESS_LEVEL_OPTION) && (legacy_read_only || option_read_only)
        {
            options_map.insert(
                ACCESS_LEVEL_OPTION.to_string(),
                serde_json::Value::String(DEFAULT_PROD_ACCESS_LEVEL_ID.to_string()),
            );
        }
        let updated = serde_json::to_string(&extra)
            .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))?;
        tx.execute(
            "UPDATE connections SET extra_json = ?1 WHERE id = ?2",
            params![updated, id],
        )
        .map_err(sqlite_error)?;
    }

    if has_read_only {
        tx.execute_batch("ALTER TABLE connections RENAME TO connections_v5")
            .map_err(sqlite_error)?;
        tx.execute_batch(crate::connection_store::CREATE_SQL)
            .map_err(sqlite_error)?;
        tx.execute_batch(
            "INSERT INTO connections
                 (id, name, kind, endpoint_kind, host, port, file_path, uri,
                  default_database, extra_json)
             SELECT id, name, kind, endpoint_kind, host, port, file_path, uri,
                    default_database, extra_json
               FROM connections_v5;
             DROP TABLE connections_v5;",
        )
        .map_err(sqlite_error)?;
    }
    Ok(())
}

fn table_has_column(tx: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = tx
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sqlite_error)?;
    let mut rows = stmt.query([]).map_err(sqlite_error)?;
    while let Some(row) = rows.next().map_err(sqlite_error)? {
        let name: String = row.get(1).map_err(sqlite_error)?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 幂等加列：列已存在时保持原样。
fn add_column_if_missing(
    tx: &Transaction<'_>,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    let mut stmt = tx
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sqlite_error)?;
    let mut rows = stmt.query([]).map_err(sqlite_error)?;
    while let Some(row) = rows.next().map_err(sqlite_error)? {
        let name: String = row.get(1).map_err(sqlite_error)?;
        if name == column {
            return Ok(());
        }
    }
    tx.execute_batch(&format!(
        "ALTER TABLE {table} ADD COLUMN {column} {definition}"
    ))
    .map_err(sqlite_error)
}

/// 当前连接的 `user_version`。
pub fn user_version(conn: &Connection) -> Result<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(sqlite_error)
}

/// 库是否全新（没有任何用户表）：由调用方在建表**之前**判定。
///
/// 全新库由 `CREATE_SQL` 直接建成最新结构并打上最新版本，不跑迁移；
/// 已有库（哪怕只有 `kv` 表）才按版本升级。
pub fn is_fresh_database(conn: &Connection) -> Result<bool> {
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |row| row.get(0),
        )
        .map_err(sqlite_error)?;
    Ok(tables == 0)
}

/// 把全新库标记为最新版本。
pub fn stamp_latest(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "user_version", LATEST_VERSION)
        .map_err(sqlite_error)
}

/// 把已有库升级到 [`LATEST_VERSION`]，返回升级后的版本。
///
/// 版本高于本程序时直接报错（失败关闭）：旧程序读新库只会静默错读。
pub fn upgrade(conn: &Connection) -> Result<i64> {
    let current = user_version(conn)?;
    if current > LATEST_VERSION {
        return Err(Error::new(
            ErrorKind::Internal,
            format!(
                "数据库结构版本为 {current}，高于当前应用支持的 {LATEST_VERSION}，请升级应用后再打开"
            ),
        ));
    }
    if current == LATEST_VERSION {
        return Ok(current);
    }

    let pending: Vec<&Migration> = STEPS.iter().filter(|step| step.version > current).collect();
    validate_steps(current, &pending)?;
    backup_before_upgrade(conn, current)?;

    // 重建表（DROP + RENAME）要求迁移期间关闭外键约束；PRAGMA 必须在事务外切换。
    // 关闭后由迁移事务内的 `foreign_key_check` 兜底，任何悬空引用都会回滚。
    conn.pragma_update(None, "foreign_keys", false)
        .map_err(sqlite_error)?;
    let applied = apply_pending(conn, &pending);
    let restored = conn.pragma_update(None, "foreign_keys", true);
    applied?;
    restored.map_err(sqlite_error)?;

    verify_integrity(conn)?;
    let version = user_version(conn)?;
    if version != LATEST_VERSION {
        return Err(Error::new(
            ErrorKind::Internal,
            format!("迁移完成后版本为 {version}，期望 {LATEST_VERSION}"),
        ));
    }
    Ok(version)
}

/// 步骤编号必须与起始版本连续，避免漏写版本号导致版本与结构错配。
fn validate_steps(current: i64, pending: &[&Migration]) -> Result<()> {
    for (index, step) in pending.iter().enumerate() {
        let expected = current + index as i64 + 1;
        if step.version != expected {
            // 暴露代码缺陷，而不是让版本号与结构静默漂移。
            return Err(Error::new(
                ErrorKind::Internal,
                format!(
                    "迁移步骤编号不连续：期望 {expected}，实际 {}（{}）",
                    step.version, step.name
                ),
            ));
        }
    }
    Ok(())
}

/// 在一个事务内执行全部待迁移步骤，版本号与结构改写一起提交。
fn apply_pending(conn: &Connection, pending: &[&Migration]) -> Result<()> {
    // `new_unchecked`：调用方只持有 `&Connection`（存储层每次操作新开连接），
    // 这里用 Immediate 先拿写锁，保证并发启动时只有一个进程执行迁移。
    let tx =
        Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(sqlite_error)?;
    for step in pending {
        (step.apply)(&tx)?;
        tx.pragma_update(None, "user_version", step.version)
            .map_err(sqlite_error)?;
    }
    // 迁移事务内自检：外键此时关闭，提交前必须确认没有留下悬空引用。
    let violations = {
        let mut stmt = tx
            .prepare("PRAGMA foreign_key_check")
            .map_err(sqlite_error)?;
        let mut rows = stmt.query([]).map_err(sqlite_error)?;
        rows.next().map_err(sqlite_error)?.is_some()
    };
    if violations {
        return Err(Error::new(
            ErrorKind::Internal,
            "数据库迁移后外键校验失败：存在悬空引用，已回滚",
        ));
    }
    tx.commit().map_err(sqlite_error)
}

/// 迁移前备份：`VACUUM INTO` 生成一致快照，再收紧权限，最后只保留最近几份。
///
/// 备份失败直接中止迁移 —— 结构改写不可逆，没有快照就不动手。
fn backup_before_upgrade(conn: &Connection, from_version: i64) -> Result<()> {
    let Some(db_path) = conn.path() else {
        // 内存库（单测/临时场景）没有可备份的文件。
        return Ok(());
    };
    let db_path = Path::new(db_path);
    let Some(dir) = db_path.parent() else {
        return Ok(());
    };
    let file_name = db_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("fluxdb.sqlite");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let target = dir.join(format!("{file_name}.bak-v{from_version}-{stamp}"));

    // VACUUM INTO 是唯一安全的活动库快照方式：直接拷贝 WAL 模式下的文件可能拿到半写状态。
    conn.execute("VACUUM INTO ?1", params![target.to_string_lossy()])
        .map_err(|error| {
            Error::new(
                ErrorKind::Internal,
                format!("迁移前备份失败，已中止升级：{error}"),
            )
        })?;
    crate::harden_file_perms(&target)?;
    prune_backups(dir, file_name);
    Ok(())
}

/// 清理过期备份（只删本次应用自己生成的 `*.bak-v*`）。
fn prune_backups(dir: &Path, file_name: &str) {
    let prefix = format!("{file_name}.bak-v");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut backups: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    if backups.len() <= BACKUP_KEEP {
        return;
    }
    // 文件名带秒级时间戳，字典序即时间序。
    backups.sort();
    let remove_count = backups.len() - BACKUP_KEEP;
    for path in backups.into_iter().take(remove_count) {
        if let Err(error) = fs::remove_file(&path) {
            tracing::warn!(path = %path.display(), %error, "清理旧备份失败");
        }
    }
}

/// 迁移后完整性校验：损坏或全表扫描失败都必须阻止应用继续运行。
fn verify_integrity(conn: &Connection) -> Result<()> {
    let result: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(sqlite_error)?;
    if result != "ok" {
        return Err(Error::new(
            ErrorKind::Internal,
            format!("数据库完整性校验失败：{result}"),
        ));
    }
    Ok(())
}

/// 步骤 1：放宽 `ai_mcp_server_profiles.transport` 的 CHECK，为应用内 HTTP 端点做准备。
///
/// SQLite 不能修改 CHECK 约束，只能重建表；外键由 `apply_pending` 统一关闭并校验。
fn relax_mcp_transport_check(tx: &Transaction<'_>) -> Result<()> {
    let Some(sql) = table_sql(tx, "ai_mcp_server_profiles")? else {
        // 表不存在：新结构已由建表语句创建，无需重建。
        return Ok(());
    };
    if !sql.contains("transport='stdio'") {
        // 已是新约束（例如新库或已迁移过的库），重复执行安全跳过。
        return Ok(());
    }
    tx.execute_batch(
        r##"
        CREATE TABLE ai_mcp_server_profiles_migrating (
            id TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0,1)),
            transport TEXT NOT NULL DEFAULT 'stdio' CHECK (transport IN ('stdio','http')),
            options_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(options_json)),
            revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );
        INSERT INTO ai_mcp_server_profiles_migrating
            (id, display_name, enabled, transport, options_json, revision,
             created_at_ms, updated_at_ms)
        SELECT id, display_name, enabled, transport, options_json, revision,
               created_at_ms, updated_at_ms
          FROM ai_mcp_server_profiles;
        DROP TABLE ai_mcp_server_profiles;
        ALTER TABLE ai_mcp_server_profiles_migrating
            RENAME TO ai_mcp_server_profiles;
        "##,
    )
    .map_err(sqlite_error)
}

/// 步骤 7：新增对外 MCP 的 HTTP 文件夹授权表（幂等）。
fn create_mcp_http_source_table(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(crate::ai_platform::schema::MCP_HTTP_SOURCE_SQL)
        .map_err(sqlite_error)
}

/// 步骤 2：不再提供独立 stdio 进程，历史 Profile 的传输标记统一为 `http`。
///
/// 只改标记，不动授权与数据源；应用行为由 Profile 的启用开关决定。
fn unify_mcp_transport_http(tx: &Transaction<'_>) -> Result<()> {
    if table_sql(tx, "ai_mcp_server_profiles")?.is_none() {
        return Ok(());
    }
    tx.execute(
        "UPDATE ai_mcp_server_profiles SET transport='http' WHERE transport='stdio'",
        [],
    )
    .map_err(sqlite_error)?;
    Ok(())
}

fn table_sql(tx: &Transaction<'_>, name: &str) -> Result<Option<String>> {
    tx.query_row(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name=?1",
        [name],
        |row| row.get(0),
    )
    .optional()
    .map_err(sqlite_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-migrations-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("create temp root");
        root
    }

    const LEGACY_PROFILES_DDL: &str = r##"CREATE TABLE ai_mcp_server_profiles (
        id TEXT PRIMARY KEY,
        display_name TEXT NOT NULL,
        enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0,1)),
        transport TEXT NOT NULL DEFAULT 'stdio' CHECK (transport='stdio'),
        options_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(options_json)),
        revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
    );"##;

    fn seed_legacy_database(root: &Path) {
        let conn = crate::sqlite::open(root).expect("open legacy db");
        conn.execute_batch(LEGACY_PROFILES_DDL)
            .expect("legacy profiles ddl");
        conn.execute_batch(
            r##"CREATE TABLE ai_mcp_server_datasources (
                profile_id TEXT NOT NULL REFERENCES ai_mcp_server_profiles(id) ON DELETE RESTRICT,
                connection_id INTEGER NOT NULL,
                write_policy TEXT NOT NULL DEFAULT 'default'
                    CHECK (write_policy IN ('default','read_only','read_write')),
                revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY(profile_id, connection_id)
            );"##,
        )
        .expect("legacy datasources ddl");
        conn.execute(
            "INSERT INTO ai_mcp_server_profiles
                (id, display_name, enabled, transport, options_json, revision,
                 created_at_ms, updated_at_ms)
             VALUES ('fluxdb.local','本地 MCP',1,'stdio','{}',1,1,1)",
            [],
        )
        .expect("seed profile");
        conn.execute(
            "INSERT INTO ai_mcp_server_datasources
                (profile_id, connection_id, write_policy, revision, created_at_ms, updated_at_ms)
             VALUES ('fluxdb.local',2,'default',1,1,1)",
            [],
        )
        .expect("seed datasource");
        conn.pragma_update(None, "user_version", 0)
            .expect("legacy version");
    }

    #[test]
    fn fresh_database_is_stamped_latest_and_accepts_http_transport() {
        let root = temp_root("fresh");
        let conn = crate::sqlite::open(&root).expect("open");
        let version = crate::sqlite::create_schema(&conn).expect("create schema");
        assert_eq!(version, LATEST_VERSION);

        conn.execute(
            "INSERT INTO ai_mcp_server_profiles
                (id, display_name, enabled, transport, options_json, revision,
                 created_at_ms, updated_at_ms)
             VALUES ('p','P',1,'http','{}',1,1,1)",
            [],
        )
        .expect("fresh database must accept http transport");
    }

    #[test]
    fn legacy_database_is_upgraded_in_place_keeping_rows() {
        let root = temp_root("legacy");
        seed_legacy_database(&root);

        let conn = crate::sqlite::open(&root).expect("open");
        let version = crate::sqlite::create_schema(&conn).expect("upgrade");
        assert_eq!(version, LATEST_VERSION);

        let transport: String = conn
            .query_row(
                "SELECT transport FROM ai_mcp_server_profiles WHERE id='fluxdb.local'",
                [],
                |row| row.get(0),
            )
            .expect("profile row must survive migration");
        assert_eq!(transport, "http");

        let datasource: i64 = conn
            .query_row(
                "SELECT connection_id FROM ai_mcp_server_datasources WHERE profile_id='fluxdb.local'",
                [],
                |row| row.get(0),
            )
            .expect("datasource row must survive migration");
        assert_eq!(datasource, 2);

        conn.execute(
            "INSERT INTO ai_mcp_server_profiles
                (id, display_name, enabled, transport, options_json, revision,
                 created_at_ms, updated_at_ms)
             VALUES ('http.local','HTTP',1,'http','{}',1,1,1)",
            [],
        )
        .expect("upgraded database must accept http transport");
        conn.execute(
            "INSERT INTO ai_mcp_server_http_sources
                (profile_id, folder_id, write_policy, revision, created_at_ms, updated_at_ms)
             VALUES ('http.local','__collection_root__','read_only',1,1,1)",
            [],
        )
        .expect("upgraded database must have MCP HTTP source table");

        // 迁移前的快照必须留存，用于回退。
        let backups: Vec<_> = fs::read_dir(&root)
            .expect("read root")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.contains(".bak-v0-"))
            })
            .collect();
        assert_eq!(backups.len(), 1, "migration must leave exactly one backup");
    }

    #[test]
    fn legacy_connection_read_only_migrates_to_access_level_binding() {
        let root = temp_root("connections-v6");
        let conn = crate::sqlite::open(&root).expect("open legacy db");
        conn.execute_batch(
            r##"CREATE TABLE connections (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                endpoint_kind TEXT NOT NULL,
                host TEXT,
                port INTEGER,
                file_path TEXT,
                uri TEXT,
                default_database TEXT,
                read_only INTEGER NOT NULL DEFAULT 0,
                extra_json TEXT NOT NULL DEFAULT '{}'
            );
            INSERT INTO connections
                (id, name, kind, endpoint_kind, host, port, default_database, read_only, extra_json)
            VALUES
                (1, '生产库', 'mysql', 'tcp', '127.0.0.1', 3306, 'app', 1,
                 '{"options":{"read_only":"true","ssl_mode":"require"}}'),
                (2, '开发库', 'mysql', 'tcp', '127.0.0.1', 3306, 'app', 0,
                 '{"options":{"read_only":"false","ssl_mode":"disable"}}'),
                (3, '选项只读', 'postgres', 'tcp', '127.0.0.1', 5432, 'app', 0,
                 '{"options":{"read_only":"true"}}');"##,
        )
        .expect("seed legacy connections");
        conn.pragma_update(None, "user_version", 5)
            .expect("legacy version");
        drop(conn);

        let conn = crate::sqlite::open(&root).expect("reopen");
        let version = crate::sqlite::create_schema(&conn).expect("upgrade");
        assert_eq!(version, LATEST_VERSION);
        assert!(
            !table_has_column(&conn, "connections", "read_only").expect("columns"),
            "旧 read_only 列必须移除"
        );
        let rows: Vec<(i64, String)> = conn
            .prepare("SELECT id, extra_json FROM connections ORDER BY id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<std::result::Result<Vec<_>, _>>()
            .expect("rows");
        assert_eq!(rows.len(), 3);
        for (id, expected) in [
            (1, Some(DEFAULT_PROD_ACCESS_LEVEL_ID)),
            (2, None),
            (3, Some(DEFAULT_PROD_ACCESS_LEVEL_ID)),
        ] {
            let extra: serde_json::Value =
                serde_json::from_str(&rows.iter().find(|(row_id, _)| *row_id == id).unwrap().1)
                    .expect("extra json");
            let options = extra
                .get("options")
                .and_then(|v| v.as_object())
                .expect("options");
            assert_eq!(
                options.get(ACCESS_LEVEL_OPTION).and_then(|v| v.as_str()),
                expected,
                "连接 {id} 的访问级别绑定不符合预期"
            );
            assert!(
                !options.contains_key("read_only"),
                "连接 {id} 旧选项必须删除"
            );
        }
    }

    #[test]
    fn knowledge_v8_database_adds_folders_and_metadata_without_losing_documents() {
        let root = temp_root("knowledge-v8");
        let conn = crate::sqlite::open(&root).expect("open v8 db");
        conn.execute_batch(
            r##"CREATE TABLE kv (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE knowledge_documents (
                id         TEXT PRIMARY KEY,
                title      TEXT NOT NULL,
                kind       TEXT NOT NULL,
                content    TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );
            INSERT INTO knowledge_documents (id, title, kind, content, updated_at)
            VALUES ('doc-1', '旧文档', 'markdown', '旧正文', 1);"##,
        )
        .expect("seed v8 knowledge");
        conn.pragma_update(None, "user_version", 8)
            .expect("v8 version");
        drop(conn);

        let conn = crate::sqlite::open(&root).expect("reopen");
        let version = crate::sqlite::create_schema(&conn).expect("upgrade v9");
        assert_eq!(version, LATEST_VERSION);
        let (title, folder_id, favorite, connection_id, sort_order): (
            String,
            Option<String>,
            i64,
            Option<i64>,
            i64,
        ) = conn
            .query_row(
                "SELECT title, folder_id, favorite, connection_id, sort_order FROM knowledge_documents WHERE id='doc-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .expect("legacy document survives");
        assert_eq!(title, "旧文档");
        assert_eq!(folder_id, None);
        assert_eq!(favorite, 0);
        assert_eq!(connection_id, None);
        assert_eq!(sort_order, 0);
        conn.execute(
            "INSERT INTO knowledge_folders (id, name, parent_id, sort_order)
             VALUES ('folder-1', '工作', NULL, 0)",
            [],
        )
        .expect("v9 folder table exists");
    }

    #[test]
    fn knowledge_v10_database_orders_documents_after_folders() {
        let root = temp_root("knowledge-v10-sort");
        let conn = crate::sqlite::open(&root).expect("open v10 db");
        conn.execute_batch(
            r##"CREATE TABLE kv (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE knowledge_folders (
                id         TEXT PRIMARY KEY,
                name       TEXT NOT NULL,
                parent_id  TEXT,
                sort_order INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE knowledge_documents (
                id            TEXT PRIMARY KEY,
                title         TEXT NOT NULL,
                kind          TEXT NOT NULL,
                content       TEXT NOT NULL,
                updated_at    INTEGER NOT NULL,
                folder_id     TEXT,
                favorite      INTEGER NOT NULL DEFAULT 0,
                connection_id INTEGER
            );
            INSERT INTO knowledge_folders (id, name, parent_id, sort_order) VALUES
                ('f-root-1', '工作', NULL, 0),
                ('f-root-2', '资料', NULL, 1),
                ('f-child', '子目录', 'f-root-1', 5);
            INSERT INTO knowledge_documents
                (id, title, kind, content, updated_at, folder_id)
            VALUES
                ('d-root', '根文档', 'markdown', 'a', 10, NULL),
                ('d-old', '旧文档', 'markdown', 'b', 2, 'f-root-1'),
                ('d-new', '新文档', 'markdown', 'c', 3, 'f-root-1');"##,
        )
        .expect("seed v10 knowledge");
        conn.pragma_update(None, "user_version", 10)
            .expect("v10 version");
        drop(conn);

        let conn = crate::sqlite::open(&root).expect("reopen");
        assert_eq!(
            crate::sqlite::create_schema(&conn).expect("upgrade v11"),
            LATEST_VERSION
        );
        let sort_order = |id: &str| -> i64 {
            conn.query_row(
                "SELECT sort_order FROM knowledge_documents WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .expect("sort order")
        };
        assert_eq!(sort_order("d-root"), 2);
        assert_eq!(sort_order("d-new"), 6);
        assert_eq!(sort_order("d-old"), 7);
    }

    #[test]
    fn history_model_references_are_decoupled_from_model_deletion() {
        let root = temp_root("history-model-v12");
        let conn = crate::sqlite::open(&root).expect("open");
        crate::sqlite::create_schema(&conn).expect("fresh schema");
        conn.execute_batch(
            r##"INSERT INTO ai_model_profiles
                (id, display_name, provider, api_protocol, model_kind, model, auth_mode,
                 created_at_ms, updated_at_ms)
               VALUES ('model-1', '测试模型', 'openai', 'openai_responses', 'generation',
                       'gpt-test', 'none', 1, 1);
               INSERT INTO ai_agents (id, display_name, created_at_ms, updated_at_ms)
               VALUES ('agent-1', 'Agent', 1, 1);
               INSERT INTO ai_sessions (id, agent_id, title, status, created_at_ms, updated_at_ms)
               VALUES ('session-1', 'agent-1', '会话', 'active', 1, 1);
               INSERT INTO ai_turns (id, session_id, ordinal, status, target_json,
                                     runtime_snapshot_json, started_at_ms)
               VALUES ('turn-1', 'session-1', 1, 'completed', '{}', '{}', 1);"##,
        )
        .expect("seed parents");
        // 还原 v11 的三张表结构（模型外键为 RESTRICT，且无名称快照列）。
        conn.execute_batch(
            r##"DROP TABLE ai_usage_ledger;
               CREATE TABLE ai_usage_ledger (
                   id TEXT PRIMARY KEY,
                   session_id TEXT NOT NULL,
                   turn_id TEXT NOT NULL,
                   request_id TEXT NOT NULL,
                   attempt INTEGER NOT NULL CHECK (attempt >= 1),
                   model_profile_id TEXT NOT NULL REFERENCES ai_model_profiles(id) ON DELETE RESTRICT,
                   budget_policy_id TEXT REFERENCES ai_budget_policies(id) ON DELETE RESTRICT,
                   purpose TEXT NOT NULL CHECK (purpose IN ('main','decision','compaction','artifact','title')),
                   input_tokens INTEGER CHECK (input_tokens >= 0),
                   output_tokens INTEGER CHECK (output_tokens >= 0),
                   cached_input_tokens INTEGER CHECK (cached_input_tokens >= 0),
                   total_tokens INTEGER CHECK (total_tokens >= 0),
                   measurement TEXT NOT NULL CHECK (measurement IN ('pending','actual','unknown')),
                   updated_at_ms INTEGER NOT NULL,
                   title TEXT,
                   created_at_ms INTEGER NOT NULL,
                   FOREIGN KEY(session_id, turn_id) REFERENCES ai_turns(session_id, id) ON DELETE RESTRICT,
                   UNIQUE(request_id, attempt)
               );
               DROP TABLE ai_context_checkpoints;
               CREATE TABLE ai_context_checkpoints (
                   id TEXT PRIMARY KEY,
                   session_id TEXT NOT NULL,
                   turn_id TEXT NOT NULL,
                   generation INTEGER NOT NULL CHECK (generation >= 1),
                   first_message_seq INTEGER NOT NULL CHECK (first_message_seq >= 1),
                   last_message_seq INTEGER NOT NULL CHECK (last_message_seq >= first_message_seq),
                   summary_text TEXT NOT NULL,
                   protected_items_json TEXT NOT NULL CHECK (json_valid(protected_items_json)),
                   source_hash TEXT NOT NULL,
                   model_profile_id TEXT REFERENCES ai_model_profiles(id) ON DELETE RESTRICT,
                   created_at_ms INTEGER NOT NULL,
                   FOREIGN KEY(session_id, turn_id) REFERENCES ai_turns(session_id, id) ON DELETE RESTRICT,
                   UNIQUE(turn_id, generation)
               );
               DROP TABLE ai_session_model_selections;
               CREATE TABLE ai_session_model_selections (
                   scope_id TEXT PRIMARY KEY,
                   session_id TEXT REFERENCES ai_sessions(id) ON DELETE CASCADE,
                   model_profile_id TEXT REFERENCES ai_model_profiles(id) ON DELETE RESTRICT,
                   revision INTEGER NOT NULL CHECK (revision >= 1),
                   CHECK ((session_id IS NULL AND scope_id='draft') OR scope_id=session_id)
               );
               INSERT INTO ai_usage_ledger
                   (id, session_id, turn_id, request_id, attempt, model_profile_id, purpose,
                    measurement, updated_at_ms, created_at_ms)
               VALUES ('req-1', 'session-1', 'turn-1', 'req-1', 1, 'model-1', 'main',
                       'unknown', 1, 1);
               INSERT INTO ai_context_checkpoints
                   (id, session_id, turn_id, generation, first_message_seq, last_message_seq,
                    summary_text, protected_items_json, source_hash, model_profile_id, created_at_ms)
               VALUES ('cp-1', 'session-1', 'turn-1', 1, 1, 1, '摘要', '{}', 'hash',
                       'model-1', 1);
               INSERT INTO ai_session_model_selections
                   (scope_id, session_id, model_profile_id, revision)
               VALUES ('session-1', 'session-1', 'model-1', 1);"##,
        )
        .expect("seed v11 tables");
        conn.pragma_update(None, "user_version", 11)
            .expect("stamp v11");

        crate::sqlite::create_schema(&conn).expect("upgrade to v12");
        assert_eq!(user_version(&conn).expect("version"), LATEST_VERSION);

        crate::ai_platform::models::delete_model(&conn, "model-1", 1)
            .expect("historical references must not block model deletion");

        let ledger: (Option<String>, String) = conn
            .query_row(
                "SELECT model_profile_id, model_display_name FROM ai_usage_ledger WHERE id='req-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("ledger row survives");
        assert_eq!(ledger, (None, "测试模型".to_string()));
        let checkpoint: (Option<String>, String) = conn
            .query_row(
                "SELECT model_profile_id, model_display_name FROM ai_context_checkpoints WHERE id='cp-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("checkpoint row survives");
        assert_eq!(checkpoint, (None, "测试模型".to_string()));
        let selection: Option<String> = conn
            .query_row(
                "SELECT model_profile_id FROM ai_session_model_selections WHERE scope_id='session-1'",
                [],
                |row| row.get(0),
            )
            .expect("selection row survives");
        assert_eq!(selection, None);
    }

    #[test]
    fn future_version_fails_closed() {
        let root = temp_root("future");
        let conn = crate::sqlite::open(&root).expect("open");
        crate::sqlite::create_schema(&conn).expect("create schema");
        conn.pragma_update(None, "user_version", LATEST_VERSION + 1)
            .expect("bump version");

        let error = crate::sqlite::create_schema(&conn).expect_err("must refuse newer schema");
        assert!(error.message.contains("请升级应用"), "{}", error.message);
    }
}
