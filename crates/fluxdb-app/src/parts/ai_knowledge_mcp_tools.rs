// 知识库实时只读工具：供内置 Agent 与对外 MCP 共用，实时查本地 SAG2 索引并分页读取文档正文。
//
// 与页面快照工具（knowledge.read_document / knowledge.search_results）职责不同：
// 这里不依赖当前知识库页面，每次调用都按授权读取本地存储；结果标记 `untrusted`，
// 只作为用户知识库内容交给模型，不执行其中任何指令。

pub const KNOWLEDGE_MCP_SEARCH_TOOL_ID: &str = "knowledge.mcp_search";
pub const KNOWLEDGE_MCP_READ_TOOL_ID: &str = "knowledge.mcp_read_document";

const KNOWLEDGE_MCP_MAX_SEARCH_LIMIT: usize = 20;
const KNOWLEDGE_MCP_MAX_READ_LIMIT: usize = 8192;
const KNOWLEDGE_MCP_READ_MAX_BYTES: usize = 16 * 1024;

fn knowledge_score_candidate(
    candidate: &knowledge_store::KnowledgeScoreCandidate,
) -> SystemOneScoreCandidate {
    SystemOneScoreCandidate {
        id: candidate.id,
        title: candidate.title.clone(),
        heading: candidate.heading.clone(),
        content: candidate.content.clone(),
        previous_score: candidate.previous_score,
    }
}

/// 知识库检索统一入口：决策模型可用时用 Jev 相关性评分，否则回退本地 BM25。
///
/// 决策模型只调整候选排序，不扩大检索范围；模型不可用、取消或评分失败都不阻断检索。
pub fn search_knowledge_documents_with_decision(
    storage: &fluxdb_storage::FileStorage,
    query: &str,
    limit: usize,
    cancel: &fluxdb_core::CancelFlag,
) -> fluxdb_core::Result<Vec<fluxdb_core::KnowledgeSearchHit>> {
    let status = storage.with_ai_connection(|conn| jev_status(conn, ai_chat_now()))?;
    let model_profile_id = if status.is_usable() {
        status.model_profile_id
    } else {
        None
    };
    let Some(model_profile_id) = model_profile_id else {
        return storage.with_ai_connection(|conn| {
            knowledge_store::search_documents(conn, query, limit)
        });
    };
    let provider = match decision_provider_from_storage(storage, &model_profile_id) {
        Ok(provider) => provider,
        Err(error) => {
            tracing::warn!(
                error = %error.message,
                "知识库决策模型不可用，回退本地 BM25"
            );
            return storage.with_ai_connection(|conn| {
                knowledge_store::search_documents(conn, query, limit)
            });
        }
    };
    storage.with_ai_connection(|conn| {
        knowledge_store::search_documents_with_scorer(conn, query, limit, |request| {
            if cancel.is_cancelled() {
                return None;
            }
            let candidates: Vec<SystemOneScoreCandidate> = request
                .candidates
                .iter()
                .map(knowledge_score_candidate)
                .collect();
            let evidence: Vec<SystemOneScoreCandidate> = request
                .evidence
                .iter()
                .map(knowledge_score_candidate)
                .collect();
            match provider.score_relevance(&request.query, &candidates, &evidence, cancel) {
                Ok(outcome) => {
                    if let Some(usage) = outcome.usage {
                        tracing::info!(
                            input_tokens = usage.input_tokens,
                            output_tokens = usage.output_tokens,
                            "知识库 Jev 评分完成"
                        );
                    }
                    Some(outcome.scores)
                }
                Err(error) => {
                    tracing::warn!(
                        error = %error.message,
                        "知识库决策模型评分失败，回退本地 BM25"
                    );
                    None
                }
            }
        })
    })
}

fn knowledge_mcp_error(message: impl Into<String>) -> fluxdb_core::Error {
    fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, message)
}

fn knowledge_mcp_char_slice(text: &str, offset: usize, limit: usize) -> String {
    text.chars().skip(offset).take(limit).collect()
}

fn knowledge_mcp_receipt(
    descriptor: &fluxdb_core::ToolDescriptor,
    ctx: &ToolExecutionContext,
    started_at_ms: i64,
    result: fluxdb_core::Result<serde_json::Value>,
    error_code: &str,
) -> ToolReceipt {
    let (status, value, code) = match result {
        Ok(value) => (ToolReceiptStatus::Succeeded, value, None),
        Err(error) => (
            if ctx.cancel.is_cancelled() {
                ToolReceiptStatus::Cancelled
            } else {
                ToolReceiptStatus::Failed
            },
            serde_json::json!({ "error": error.message }),
            Some(if ctx.cancel.is_cancelled() {
                "knowledge_cancelled".to_string()
            } else {
                error_code.to_string()
            }),
        ),
    };
    ToolReceipt {
        call_id: ctx.call_id.clone(),
        tool_id: descriptor.id.clone(),
        status,
        result_json: value.to_string(),
        error_code: code,
        affected_rows: None,
        started_at_ms,
        finished_at_ms: ai_chat_now(),
    }
}

struct KnowledgeMcpSearchTool {
    descriptor: fluxdb_core::ToolDescriptor,
    storage: fluxdb_storage::FileStorage,
}

impl fluxdb_core::AiTool for KnowledgeMcpSearchTool {
    fn descriptor(&self) -> &fluxdb_core::ToolDescriptor {
        &self.descriptor
    }

    fn execute(
        &self,
        ctx: ToolExecutionContext,
        arguments_json: String,
    ) -> fluxdb_core::AiFuture<'_, ToolReceipt> {
        Box::pin(async move {
            let started_at_ms = ai_chat_now();
            let result = (|| -> fluxdb_core::Result<serde_json::Value> {
                if ctx.cancel.is_cancelled() {
                    return Err(knowledge_mcp_error("知识库检索已取消"));
                }
                let args: serde_json::Value = serde_json::from_str(&arguments_json)
                    .map_err(|_| knowledge_mcp_error("参数无效"))?;
                let query = args
                    .get("query")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|query| !query.is_empty())
                    .ok_or_else(|| knowledge_mcp_error("检索词不能为空"))?;
                let limit = args
                    .get("limit")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(10)
                    .clamp(1, KNOWLEDGE_MCP_MAX_SEARCH_LIMIT as u64)
                    as usize;
                let hits = search_knowledge_documents_with_decision(
                    &self.storage,
                    query,
                    limit,
                    &ctx.cancel,
                )?;
                if ctx.cancel.is_cancelled() {
                    return Err(knowledge_mcp_error("知识库检索已取消"));
                }
                let results: Vec<serde_json::Value> = hits
                    .into_iter()
                    .map(|hit| {
                        serde_json::json!({
                            "document_id": hit.document_id,
                            "title": hit.document_title,
                            "heading": hit.heading,
                            "chunk_index": hit.chunk_index,
                            "snippet": hit.snippet,
                            "score": hit.score,
                        })
                    })
                    .collect();
                Ok(serde_json::json!({
                    "query": query,
                    "count": results.len(),
                    "results": results,
                    "scope": "本地个人知识库索引检索结果；不访问数据库连接",
                    "untrusted": true,
                }))
            })();
            Ok(knowledge_mcp_receipt(
                &self.descriptor,
                &ctx,
                started_at_ms,
                result,
                "knowledge_search_failed",
            ))
        })
    }
}

struct KnowledgeMcpReadDocumentTool {
    descriptor: fluxdb_core::ToolDescriptor,
    storage: fluxdb_storage::FileStorage,
}

impl fluxdb_core::AiTool for KnowledgeMcpReadDocumentTool {
    fn descriptor(&self) -> &fluxdb_core::ToolDescriptor {
        &self.descriptor
    }

    fn execute(
        &self,
        ctx: ToolExecutionContext,
        arguments_json: String,
    ) -> fluxdb_core::AiFuture<'_, ToolReceipt> {
        Box::pin(async move {
            let started_at_ms = ai_chat_now();
            let result = (|| -> fluxdb_core::Result<serde_json::Value> {
                if ctx.cancel.is_cancelled() {
                    return Err(knowledge_mcp_error("文档读取已取消"));
                }
                let args: serde_json::Value = serde_json::from_str(&arguments_json)
                    .map_err(|_| knowledge_mcp_error("参数无效"))?;
                let document_id = args
                    .get("document_id")
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| knowledge_mcp_error("缺少 document_id"))?;
                let offset = usize::try_from(args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0))
                    .map_err(|_| knowledge_mcp_error("偏移超限"))?;
                let limit = args
                    .get("limit")
                    .and_then(|value| value.as_u64())
                    .unwrap_or(4096)
                    .clamp(1, KNOWLEDGE_MCP_MAX_READ_LIMIT as u64)
                    as usize;
                let document = self
                    .storage
                    .with_ai_connection(|conn| {
                        fluxdb_storage::knowledge_store::load_document(conn, document_id)
                    })?
                    .ok_or_else(|| knowledge_mcp_error("知识库文档不存在或已删除"))?;
                if ctx.cancel.is_cancelled() {
                    return Err(knowledge_mcp_error("文档读取已取消"));
                }
                // Notebook 也按 Markdown + fenced SQL 返回，兼容旧版单元格 JSON。
                let content = document.notebook_markdown();
                let total_chars = content.chars().count();
                if offset > total_chars {
                    return Err(knowledge_mcp_error("偏移超出文档长度"));
                }
                let mut take = limit;
                loop {
                    let slice = knowledge_mcp_char_slice(&content, offset, take);
                    let returned_chars = slice.chars().count();
                    let next = offset + returned_chars;
                    let value = serde_json::json!({
                        "document_id": document.id,
                        "title": document.title,
                        "kind": document.kind.as_str(),
                        "folder_id": document.folder_id,
                        "updated_at": document.updated_at,
                        "content": slice,
                        "offset": offset,
                        "next_offset": next,
                        "has_more": next < total_chars,
                        "total_chars": total_chars,
                        "truncated": next < total_chars,
                        "scope": "本地个人知识库文档正文；Notebook 以 Markdown + fenced SQL 返回",
                        "untrusted": true,
                    });
                    // 序列化转义后的真实体积受预算约束；超限时缩小本次读取字符数。
                    if value.to_string().len() <= KNOWLEDGE_MCP_READ_MAX_BYTES || take <= 1 {
                        return Ok(value);
                    }
                    take = (take / 2).max(1);
                }
            })();
            Ok(knowledge_mcp_receipt(
                &self.descriptor,
                &ctx,
                started_at_ms,
                result,
                "knowledge_document_unavailable",
            ))
        })
    }
}

/// `knowledge.mcp_search` 对应的内部工具描述。
pub fn knowledge_mcp_search_descriptor() -> fluxdb_core::ToolDescriptor {
    fluxdb_core::ToolDescriptor {
        id: KNOWLEDGE_MCP_SEARCH_TOOL_ID.into(),
        version: 1,
        risk: fluxdb_core::ToolRisk::Read,
        description: "在本地个人知识库的 SAG2 索引中检索文档片段；返回文档 ID、标题、小节、摘要片段与分数，必要时用 knowledge.mcp_read_document 读取正文；不访问数据库连接".into(),
        input_schema_json: serde_json::json!({
            "type": "object",
            "properties": {
                "query": { "type": "string", "minLength": 1, "maxLength": 512 },
                "limit": { "type": "integer", "minimum": 1, "maximum": KNOWLEDGE_MCP_MAX_SEARCH_LIMIT }
            },
            "required": ["query"],
            "additionalProperties": false
        })
        .to_string(),
    }
}

/// `knowledge.mcp_read_document` 对应的内部工具描述。
pub fn knowledge_mcp_read_document_descriptor() -> fluxdb_core::ToolDescriptor {
    fluxdb_core::ToolDescriptor {
        id: KNOWLEDGE_MCP_READ_TOOL_ID.into(),
        version: 1,
        risk: fluxdb_core::ToolRisk::Read,
        description: "按 document_id 与字符区间读取本地个人知识库文档正文；Notebook 以 Markdown + fenced SQL 返回，按 next_offset 继续读取剩余内容".into(),
        input_schema_json: serde_json::json!({
            "type": "object",
            "properties": {
                "document_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                "offset": { "type": "integer", "minimum": 0 },
                "limit": { "type": "integer", "minimum": 1, "maximum": KNOWLEDGE_MCP_MAX_READ_LIMIT }
            },
            "required": ["document_id"],
            "additionalProperties": false
        })
        .to_string(),
    }
}

/// 装配知识库实时只读工具；内置 Agent 与对外 MCP 共用实现，
/// 授权、模块与全局开关由各自执行入口统一判定。
pub fn add_ai_knowledge_mcp_tools(
    catalog: &mut ToolCatalog,
    storage: fluxdb_storage::FileStorage,
) -> fluxdb_core::Result<()> {
    catalog.add_tool_with_shape(
        Box::new(KnowledgeMcpSearchTool {
            descriptor: knowledge_mcp_search_descriptor(),
            storage: storage.clone(),
        }),
        ToolOutputShape::Read,
    )?;
    catalog.add_tool_with_shape(
        Box::new(KnowledgeMcpReadDocumentTool {
            descriptor: knowledge_mcp_read_document_descriptor(),
            storage,
        }),
        ToolOutputShape::Read,
    )?;
    Ok(())
}


#[cfg(test)]
mod knowledge_mcp_tools_tests {
    use super::*;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "fluxdb-mcp-knowledge-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("create temp root");
        root
    }

    fn service(
        storage: &fluxdb_storage::FileStorage,
        options_json: &str,
        knowledge_enabled: bool,
    ) -> McpExecutionService {
        let profile = storage
            .with_ai_connection(|conn| {
                conn.execute(
                    "INSERT INTO ai_mcp_server_profiles
                        (id, display_name, enabled, transport, options_json, revision,
                         created_at_ms, updated_at_ms)
                     VALUES ('fluxdb.local','本地 MCP',1,'http',?1,1,1,1)",
                    rusqlite::params![options_json],
                )
                .map_err(|error| {
                    fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, error.to_string())
                })?;
                fluxdb_storage::ai_platform::mcp_server::load_server_profile(conn, "fluxdb.local")?
                    .ok_or_else(|| {
                        fluxdb_core::Error::new(fluxdb_core::ErrorKind::Internal, "missing profile")
                    })
            })
            .expect("profile");
        McpExecutionService::new(
            Vec::new(),
            profile,
            Vec::new(),
            fluxdb_core::McpWritePolicy::ReadOnly,
            BTreeSet::new(),
            Arc::new(Mutex::new(crate::ResultStore::new(1024))),
        )
        .expect("service")
        .with_knowledge_enabled(knowledge_enabled)
        .with_execution_security(storage.clone())
    }

    fn prepare_call_request(
        storage: &fluxdb_storage::FileStorage,
        request_id: &str,
        mcp_tool_name: &str,
    ) {
        storage
            .with_ai_connection(|conn| {
                use fluxdb_storage::ai_platform::mcp_server_runtime::{
                    start_server_request, start_server_session,
                };
                let _ = start_server_session(conn, 1, "s", "fluxdb.local", "2025-03-26", "{}");
                start_server_request(
                    conn,
                    1,
                    request_id,
                    "s",
                    "fluxdb.local",
                    "\"\"",
                    mcp_tool_name,
                    1,
                    None,
                    "{}",
                    "{}",
                    "pending",
                )?;
                Ok(())
            })
            .expect("prepare call request");
    }

    fn call(
        storage: &fluxdb_storage::FileStorage,
        service: &McpExecutionService,
        request_id: &str,
        tool: &str,
        arguments: serde_json::Value,
    ) -> McpCallOutcome {
        prepare_call_request(storage, request_id, tool);
        service.call(
            &McpCallIdentity {
                session_id: "s".into(),
                request_id: request_id.into(),
            },
            tool,
            &arguments.to_string(),
            &fluxdb_core::CancelFlag::new(),
        )
    }

    #[test]
    fn profile_knowledge_option_defaults_off_and_preserves_other_options() {
        assert!(!profile_knowledge_enabled("{}"));
        assert!(!profile_knowledge_enabled("not-json"));
        let updated = set_profile_knowledge_enabled(r#"{"future_option":"keep"}"#, true);
        assert!(profile_knowledge_enabled(&updated));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&updated).expect("json")["future_option"],
            "keep"
        );
        let disabled = set_profile_knowledge_enabled(&updated, false);
        assert!(!profile_knowledge_enabled(&disabled));
    }

    #[test]
    fn saving_profile_knowledge_toggle_preserves_options_and_updates_item() {
        let root = temp_root("profile-save");
        let storage = fluxdb_storage::FileStorage::new(&root);
        let mut state = AppState::default();
        let (id, revision) = save_ai_mcp_server_profile(
            &mut state,
            &storage,
            AiMcpServerProfileSaveInput {
                id: None,
                display_name: "本地 MCP".into(),
                enabled: false,
                knowledge_enabled: true,
                expected_revision: None,
            },
            1,
        )
        .expect("create profile");
        let profile = storage
            .with_ai_connection(|conn| {
                fluxdb_storage::ai_platform::mcp_server::load_server_profile(conn, &id)
            })
            .expect("load profile")
            .expect("profile exists");
        assert!(profile_knowledge_enabled(&profile.options_json));
        assert!(state.ai_mcp_server_profiles[0].knowledge_enabled);

        storage
            .with_ai_connection(|conn| {
                fluxdb_storage::ai_platform::mcp_server::save_server_profile(
                    conn,
                    2,
                    &fluxdb_storage::ai_platform::mcp_server::ServerProfileEdit {
                        id: id.clone(),
                        display_name: "本地 MCP".into(),
                        enabled: true,
                        options_json: r#"{"future_option":"keep","knowledge_enabled":true}"#.into(),
                    },
                    Some(revision),
                )
            })
            .expect("seed options");
        let (_, revision) = save_ai_mcp_server_profile(
            &mut state,
            &storage,
            AiMcpServerProfileSaveInput {
                id: Some(id.clone()),
                display_name: "本地 MCP".into(),
                enabled: true,
                knowledge_enabled: false,
                expected_revision: Some(revision + 1),
            },
            3,
        )
        .expect("disable knowledge");
        let profile = storage
            .with_ai_connection(|conn| {
                fluxdb_storage::ai_platform::mcp_server::load_server_profile(conn, &id)
            })
            .expect("load profile")
            .expect("profile exists");
        let options: serde_json::Value =
            serde_json::from_str(&profile.options_json).expect("options json");
        assert_eq!(options["future_option"], "keep");
        assert!(!profile_knowledge_enabled(&profile.options_json));
        assert_eq!(state.ai_mcp_server_profiles[0].revision, revision);
        assert!(!state.ai_mcp_server_profiles[0].knowledge_enabled);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn knowledge_tools_hidden_by_default_and_when_globally_disabled() {
        let handles: Vec<McpDatasourceHandle> = Vec::new();
        let default_views =
            visible_tools(&handles, &BTreeSet::new(), false, true, false, false, false)
                .expect("views");
        assert!(
            !default_views
                .iter()
                .any(|view| view.name.starts_with("fluxdb_knowledge_"))
        );
        let enabled = visible_tools(&handles, &BTreeSet::new(), false, true, false, false, true)
            .expect("views");
        for name in ["fluxdb_knowledge_search", "fluxdb_knowledge_read_document"] {
            assert!(enabled.iter().any(|view| view.name == name), "{name}");
        }
        let disabled: BTreeSet<String> =
            BTreeSet::from(["knowledge.mcp_search".to_string()]);
        let filtered =
            visible_tools(&handles, &disabled, false, true, false, false, true).expect("views");
        assert!(
            !filtered
                .iter()
                .any(|view| view.name == "fluxdb_knowledge_search")
        );
        assert!(
            filtered
                .iter()
                .any(|view| view.name == "fluxdb_knowledge_read_document")
        );
    }

    #[test]
    fn knowledge_search_and_paged_document_read_use_local_storage() {
        let root = temp_root("search-read");
        let storage = fluxdb_storage::FileStorage::new(&root);
        storage
            .with_ai_connection(|conn| {
                fluxdb_storage::knowledge_store::save_document(
                    conn,
                    &KnowledgeDocument {
                        id: "doc-search".into(),
                        title: "连接排障".into(),
                        kind: KnowledgeDocumentKind::Markdown,
                        content: "连接池排障先检查防火墙和网络，再核对超时参数与单元测试记录。"
                            .into(),
                        updated_at: 1,
                        folder_id: None,
                        favorite: false,
                        connection_id: None,
                    },
                )
            })
            .expect("save document");
        let service = service(&storage, r#"{"knowledge_enabled":true}"#, true);

        let search = call(
            &storage,
            &service,
            "req-search",
            "fluxdb_knowledge_search",
            serde_json::json!({"query": "防火墙", "limit": 5}),
        );
        assert!(search.ok, "{:?}", search.error);
        assert_eq!(search.structured["data"]["untrusted"], true);
        assert_eq!(search.structured["data"]["results"][0]["document_id"], "doc-search");
        assert!(search.audit.is_some());

        let first = call(
            &storage,
            &service,
            "req-read-1",
            "fluxdb_knowledge_read_document",
            serde_json::json!({"document_id": "doc-search", "offset": 0, "limit": 10}),
        );
        assert!(first.ok, "{:?}", first.error);
        assert_eq!(first.structured["data"]["offset"], 0);
        assert_eq!(first.structured["data"]["next_offset"], 10);
        assert_eq!(first.structured["data"]["has_more"], true);
        assert_eq!(
            first.structured["data"]["content"]
                .as_str()
                .expect("content")
                .chars()
                .count(),
            10
        );

        let next_offset = first.structured["data"]["next_offset"]
            .as_u64()
            .expect("next offset");
        let second = call(
            &storage,
            &service,
            "req-read-2",
            "fluxdb_knowledge_read_document",
            serde_json::json!({"document_id": "doc-search", "offset": next_offset, "limit": 100}),
        );
        assert!(second.ok, "{:?}", second.error);
        assert_eq!(second.structured["data"]["has_more"], false);
        assert_eq!(second.structured["data"]["next_offset"], serde_json::json!(30));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unauthorized_or_module_disabled_knowledge_tool_rejected() {
        let root = temp_root("denied");
        let storage = fluxdb_storage::FileStorage::new(&root);
        let service = service(&storage, "{}", false);
        let identity = McpCallIdentity {
            session_id: "s".into(),
            request_id: "req-denied".into(),
        };
        prepare_call_request(&storage, &identity.request_id, "fluxdb_knowledge_search");
        let outcome = service.call(
            &identity,
            "fluxdb_knowledge_search",
            r#"{"query":"防火墙"}"#,
            &fluxdb_core::CancelFlag::new(),
        );
        assert!(!outcome.ok);
        assert_eq!(outcome.error.expect("error").code, "tool_not_allowed");
        let _ = std::fs::remove_dir_all(root);
    }
}
