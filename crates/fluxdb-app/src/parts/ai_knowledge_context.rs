// 知识库页面 AI 上下文：首条消息只放非敏感元数据，正文与检索片段经本轮只读工具按需读取。
//
// 授权快照在用户发送时捕获并登记，装配工具目录时取走一次；不落盘、不重新查库。
// 模型只能看到发送时当前选中的知识库文档草稿与当前检索结果，不能越出授权快照。

/// 发送时捕获的知识库文档快照。
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeDocumentGrant {
    pub id: Option<String>,
    pub title: String,
    pub kind: String,
    /// Markdown 原文，或按单元格拼接后的 Notebook 文本。
    pub content: String,
}

/// 发送时捕获的单条知识库检索结果。
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeSearchGrantHit {
    pub document_id: String,
    pub document_title: String,
    pub heading: String,
    pub snippet: String,
    pub score: f64,
}

/// 知识库页本轮授权：只包含发送时的当前草稿与检索结果快照。
#[derive(Clone, Debug)]
pub struct KnowledgePageGrant {
    pub reference_id: String,
    pub document: Option<KnowledgeDocumentGrant>,
    pub search_query: String,
    pub search_results: Vec<KnowledgeSearchGrantHit>,
}

/// 从当前知识库状态构造发送时授权快照；没有可读内容时返回 None。
pub fn knowledge_page_grant_from_state(
    reference_id: String,
    state: &KnowledgeState,
) -> Option<KnowledgePageGrant> {
    let has_document = state.document.is_some()
        || state.selected_id.is_some()
        || !state.draft_title.trim().is_empty()
        || !state.draft_content.is_empty()
        || !state.cells.is_empty();
    let document = has_document.then(|| KnowledgeDocumentGrant {
        id: state
            .selected_id
            .clone()
            .or_else(|| state.document.as_ref().map(|document| document.id.clone())),
        title: {
            let title = state.draft_title.trim();
            if title.is_empty() {
                "未命名文档".to_string()
            } else {
                title.chars().take(512).collect()
            }
        },
        kind: state.document_kind().as_str().to_string(),
        content: knowledge_document_text(state),
    });
    let search_results = state
        .search_results
        .iter()
        .take(50)
        .map(|hit| KnowledgeSearchGrantHit {
            document_id: hit.document_id.chars().take(128).collect(),
            document_title: hit.document_title.chars().take(512).collect(),
            heading: hit.heading.chars().take(256).collect(),
            snippet: hit.snippet.chars().take(1024).collect(),
            score: hit.score,
        })
        .collect::<Vec<_>>();
    if document.is_none() && search_results.is_empty() {
        return None;
    }
    Some(KnowledgePageGrant {
        reference_id,
        document,
        search_query: state.search_query.chars().take(512).collect(),
        search_results,
    })
}

fn knowledge_document_text(state: &KnowledgeState) -> String {
    match state.document_kind() {
        KnowledgeDocumentKind::Markdown => state.draft_content.to_string(),
        KnowledgeDocumentKind::Notebook => state
            .cells
            .iter()
            .enumerate()
            .map(|(index, cell)| {
                format!(
                    "[Cell {} · {}]\n{}",
                    index + 1,
                    cell.kind.as_str(),
                    cell.source
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

fn knowledge_page_registry() -> &'static Mutex<HashMap<String, KnowledgePageGrant>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, KnowledgePageGrant>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn take_knowledge_page_grant(turn_id: &str) -> Option<KnowledgePageGrant> {
    knowledge_page_registry().lock().ok()?.remove(turn_id)
}

/// 页面快照工具失败：错误码用于 UI/诊断，message 给模型说明修正方式。
type KnowledgeToolError = (&'static str, String);

fn knowledge_error(code: &'static str, message: impl Into<String>) -> KnowledgeToolError {
    (code, message.into())
}

/// 页面快照工具只接受当前页面 id（授权令牌），不是文档 id。
fn knowledge_reference_schema(reference_id: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "string",
        "description": format!(
            "当前页面上下文中的 id（本页为 {reference_id}，形如 page:<tab_id>），不是文档 document_id"
        )
    })
}

fn char_slice(text: &str, offset: usize, limit: usize) -> String {
    text.chars().skip(offset).take(limit).collect()
}

struct KnowledgeReadDocumentTool {
    descriptor: fluxdb_core::ToolDescriptor,
    grant: KnowledgePageGrant,
    session_id: String,
    turn_id: String,
}

impl fluxdb_core::AiTool for KnowledgeReadDocumentTool {
    fn descriptor(&self) -> &fluxdb_core::ToolDescriptor {
        &self.descriptor
    }
    fn execute(
        &self,
        ctx: ToolExecutionContext,
        arguments: String,
    ) -> fluxdb_core::AiFuture<'_, ToolReceipt> {
        Box::pin(async move {
            let now = now_ms();
            let result = (|| -> Result<serde_json::Value, KnowledgeToolError> {
                if ctx.cancel.is_cancelled() {
                    return Err(knowledge_error("cancelled", "文档读取已取消"));
                }
                if ctx.session_id != self.session_id || ctx.turn_id != self.turn_id {
                    return Err(knowledge_error(
                        "knowledge_snapshot_mismatch",
                        "知识库快照不属于本轮任务",
                    ));
                }
                let args: serde_json::Value = serde_json::from_str(&arguments).map_err(|_| {
                    knowledge_error("knowledge_invalid_arguments", "参数无效")
                })?;
                if args["reference_id"].as_str() != Some(self.grant.reference_id.as_str()) {
                    return Err(knowledge_error(
                        "knowledge_invalid_reference",
                        "reference_id 必须是当前页面上下文中的 id（形如 page:<tab_id>），不是文档 document_id",
                    ));
                }
                let document = self.grant.document.as_ref().ok_or_else(|| {
                    knowledge_error("knowledge_unavailable", "当前页面没有可读知识库文档")
                })?;
                let offset = usize::try_from(args["offset"].as_u64().unwrap_or(0)).map_err(|_| {
                    knowledge_error("knowledge_invalid_arguments", "偏移超限")
                })?;
                let total_chars = document.content.chars().count();
                if offset > total_chars {
                    return Err(knowledge_error(
                        "knowledge_invalid_arguments",
                        "偏移超出文档长度",
                    ));
                }
                let limit = args["limit"].as_u64().unwrap_or(4096).clamp(1, 8192) as usize;
                let mut take = limit;
                loop {
                    let content = char_slice(&document.content, offset, take);
                    let returned_chars = content.chars().count();
                    let next = offset + returned_chars;
                    let value = serde_json::json!({
                        "reference_id": self.grant.reference_id,
                        "document_id": document.id,
                        "title": document.title,
                        "kind": document.kind,
                        "content": content,
                        "offset": offset,
                        "next_offset": next,
                        "has_more": next < total_chars,
                        "total_chars": total_chars,
                        "truncated": next < total_chars,
                        "scope": "发送时知识库当前文档草稿快照，不重新读取数据库；仅限当前页面授权文档",
                        "untrusted": true,
                    });
                    // 序列化转义后的真实体积受 16 KiB 预算约束；超限时缩小本次读取字符数。
                    if value.to_string().len() <= 16 * 1024 || take <= 1 {
                        return Ok(value);
                    }
                    take = (take / 2).max(1);
                }
            })();
            let (status, value, code) = match result {
                Ok(value) => (ToolReceiptStatus::Succeeded, value, None),
                Err((code, message)) => (
                    if ctx.cancel.is_cancelled() {
                        ToolReceiptStatus::Cancelled
                    } else {
                        ToolReceiptStatus::Failed
                    },
                    serde_json::json!({"error": message}),
                    Some(code.to_string()),
                ),
            };
            Ok(ToolReceipt {
                call_id: ctx.call_id,
                tool_id: self.descriptor.id.clone(),
                status,
                result_json: value.to_string(),
                error_code: code,
                affected_rows: None,
                started_at_ms: now,
                finished_at_ms: now_ms(),
            })
        })
    }
}

struct KnowledgeSearchResultsTool {
    descriptor: fluxdb_core::ToolDescriptor,
    grant: KnowledgePageGrant,
    session_id: String,
    turn_id: String,
}

impl fluxdb_core::AiTool for KnowledgeSearchResultsTool {
    fn descriptor(&self) -> &fluxdb_core::ToolDescriptor {
        &self.descriptor
    }
    fn execute(
        &self,
        ctx: ToolExecutionContext,
        arguments: String,
    ) -> fluxdb_core::AiFuture<'_, ToolReceipt> {
        Box::pin(async move {
            let now = now_ms();
            let result = (|| -> Result<serde_json::Value, KnowledgeToolError> {
                if ctx.cancel.is_cancelled() {
                    return Err(knowledge_error("cancelled", "检索结果读取已取消"));
                }
                if ctx.session_id != self.session_id || ctx.turn_id != self.turn_id {
                    return Err(knowledge_error(
                        "knowledge_snapshot_mismatch",
                        "知识库快照不属于本轮任务",
                    ));
                }
                let args: serde_json::Value = serde_json::from_str(&arguments).map_err(|_| {
                    knowledge_error("knowledge_invalid_arguments", "参数无效")
                })?;
                if args["reference_id"].as_str() != Some(self.grant.reference_id.as_str()) {
                    return Err(knowledge_error(
                        "knowledge_invalid_reference",
                        "reference_id 必须是当前页面上下文中的 id（形如 page:<tab_id>），不是文档 document_id",
                    ));
                }
                let offset = usize::try_from(args["offset"].as_u64().unwrap_or(0)).map_err(|_| {
                    knowledge_error("knowledge_invalid_arguments", "偏移超限")
                })?;
                if offset > self.grant.search_results.len() {
                    return Err(knowledge_error(
                        "knowledge_invalid_arguments",
                        "偏移超出已加载检索结果",
                    ));
                }
                let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 20) as usize;
                let mut results = Vec::new();
                let mut bytes = 0usize;
                for hit in self
                    .grant
                    .search_results
                    .iter()
                    .skip(offset)
                    .take(limit)
                {
                    let entry = serde_json::json!({
                        "document_id": hit.document_id,
                        "document_title": hit.document_title,
                        "heading": hit.heading,
                        "snippet": hit.snippet.chars().take(1024).collect::<String>(),
                        "score": hit.score,
                    });
                    let size = entry.to_string().len();
                    if size > 16 * 1024 && results.is_empty() {
                        return Err(knowledge_error(
                            "knowledge_output_too_large",
                            "单条检索结果超过输出预算",
                        ));
                    }
                    if bytes + size > 16 * 1024 {
                        break;
                    }
                    bytes += size;
                    results.push(entry);
                }
                let next = offset + results.len();
                Ok(serde_json::json!({
                    "reference_id": self.grant.reference_id,
                    "query": self.grant.search_query,
                    "results": results,
                    "next_offset": next,
                    "has_more": next < self.grant.search_results.len(),
                    "total_results": self.grant.search_results.len(),
                    "scope": "发送时知识库当前检索结果快照，不重新检索；仅限当前页面授权结果",
                    "untrusted": true,
                }))
            })();
            let (status, value, code) = match result {
                Ok(value) => (ToolReceiptStatus::Succeeded, value, None),
                Err((code, message)) => (
                    if ctx.cancel.is_cancelled() {
                        ToolReceiptStatus::Cancelled
                    } else {
                        ToolReceiptStatus::Failed
                    },
                    serde_json::json!({"error": message}),
                    Some(code.to_string()),
                ),
            };
            Ok(ToolReceipt {
                call_id: ctx.call_id,
                tool_id: self.descriptor.id.clone(),
                status,
                result_json: value.to_string(),
                error_code: code,
                affected_rows: None,
                started_at_ms: now,
                finished_at_ms: now_ms(),
            })
        })
    }
}

pub fn add_ai_knowledge_tools(
    catalog: &mut ToolCatalog,
    grant: Option<KnowledgePageGrant>,
    job: &AiConversationJob,
) -> fluxdb_core::Result<()> {
    let Some(grant) = grant else {
        return Ok(());
    };
    let reference_id = grant.reference_id.clone();
    if grant.document.is_some() {
        catalog.add_tool_with_shape(
            Box::new(KnowledgeReadDocumentTool {
                descriptor: fluxdb_core::ToolDescriptor {
                    id: "knowledge.read_document".into(),
                    version: 1,
                    risk: fluxdb_core::ToolRisk::Read,
                    description: "按字符区间读取用户当前知识库页面的发送时文档草稿快照；reference_id 取当前页面上下文中的 id，不是文档 document_id；不重新查库，也不读取未授权文档".into(),
                    input_schema_json: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "reference_id": knowledge_reference_schema(&reference_id),
                            "offset": {"type": "integer", "minimum": 0},
                            "limit": {"type": "integer", "minimum": 1, "maximum": 8192}
                        },
                        "required": ["reference_id"],
                        "additionalProperties": false
                    })
                    .to_string(),
                },
                grant: grant.clone(),
                session_id: job.session_id.clone(),
                turn_id: job.turn_id.clone(),
            }),
            ToolOutputShape::Read,
        )?;
    }
    if !grant.search_results.is_empty() {
        catalog.add_tool_with_shape(
            Box::new(KnowledgeSearchResultsTool {
                descriptor: fluxdb_core::ToolDescriptor {
                    id: "knowledge.search_results".into(),
                    version: 1,
                    risk: fluxdb_core::ToolRisk::Read,
                    description: "按位置读取用户当前知识库页面的发送时检索结果快照；reference_id 取当前页面上下文中的 id，不是文档 document_id；不重新检索，也不读取未授权结果".into(),
                    input_schema_json: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "reference_id": knowledge_reference_schema(&reference_id),
                            "offset": {"type": "integer", "minimum": 0},
                            "limit": {"type": "integer", "minimum": 1, "maximum": 20}
                        },
                        "required": ["reference_id"],
                        "additionalProperties": false
                    })
                    .to_string(),
                },
                grant,
                session_id: job.session_id.clone(),
                turn_id: job.turn_id.clone(),
            }),
            ToolOutputShape::Read,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod knowledge_context_tests {
    use super::*;

    fn sample_state() -> KnowledgeState {
        KnowledgeState {
            selected_id: Some("doc-1".into()),
            draft_title: "部署手册".into(),
            draft_content: "部署".repeat(5000).into(),
            search_query: "部署".into(),
            search_results: vec![fluxdb_core::KnowledgeSearchHit {
                document_id: "doc-1".into(),
                document_title: "部署手册".into(),
                chunk_index: 0,
                heading: "发布".into(),
                snippet: "发布前检查备份".into(),
                score: 0.8,
            }],
            ..Default::default()
        }
    }

    fn job() -> AiConversationJob {
        AiConversationJob {
            session_id: "session".into(),
            turn_id: "knowledge-turn".into(),
            assistant_message_id: "assistant".into(),
            model_profile_id: "model".into(),
        }
    }

    fn ctx(job: &AiConversationJob) -> fluxdb_core::ToolExecutionContext {
        fluxdb_core::ToolExecutionContext {
            automatic_approval: false,
            bounded_write: false,
            session_id: job.session_id.clone(),
            turn_id: job.turn_id.clone(),
            iteration: 1,
            call_id: "call".into(),
            cancel: fluxdb_core::CancelFlag::new(),
            progress: None,
        }
    }

    #[test]
    fn grant_only_exists_when_page_has_readable_content() {
        let mut empty = KnowledgeState::default();
        assert!(knowledge_page_grant_from_state("page:1".into(), &empty).is_none());
        empty.draft_title = "草稿".into();
        assert!(knowledge_page_grant_from_state("page:1".into(), &empty).is_some());
    }

    #[test]
    fn document_tool_is_bounded_paged_and_authorized() {
        let grant = knowledge_page_grant_from_state("page:1".into(), &sample_state())
            .expect("grant");
        let job = job();
        let mut catalog = ToolCatalog::new(Vec::new());
        add_ai_knowledge_tools(&mut catalog, Some(grant), &job).expect("register");
        assert!(catalog.describe("knowledge.read_document").is_some());
        assert!(catalog.describe("knowledge.search_results").is_some());

        let tool = catalog.executable("knowledge.read_document").expect("tool");
        let run = |arguments: String| {
            let future = tool.execute(ctx(&job), arguments);
            crate::ai_executor::block_on(future)
                .expect("run")
                .expect("receipt")
        };

        let wrong = run(
            serde_json::json!({"reference_id": "page:2", "offset": 0, "limit": 10}).to_string(),
        );
        assert_eq!(wrong.status, ToolReceiptStatus::Failed);
        assert_eq!(
            wrong.error_code.as_deref(),
            Some("knowledge_invalid_reference")
        );
        let wrong: serde_json::Value = serde_json::from_str(&wrong.result_json).expect("json");
        assert!(
            wrong["error"]
                .as_str()
                .is_some_and(|message| message.contains("page:<tab_id>"))
        );
        assert!(wrong.get("content").is_none());

        let mut offset = 0u64;
        let mut collected = String::new();
        for _ in 0..5 {
            let receipt = run(
                serde_json::json!({"reference_id": "page:1", "offset": offset, "limit": 8192})
                    .to_string(),
            );
            assert!(receipt.result_json.len() <= 16 * 1024);
            let page: serde_json::Value =
                serde_json::from_str(&receipt.result_json).expect("json");
            assert_eq!(page["kind"], "markdown");
            assert_eq!(page["total_chars"], 10_000);
            collected.push_str(page["content"].as_str().expect("content"));
            offset = page["next_offset"].as_u64().unwrap();
            assert!(offset > 0);
            if page["has_more"] == false {
                break;
            }
        }
        assert_eq!(collected.chars().count(), 10_000);

        let results_tool = catalog
            .executable("knowledge.search_results")
            .expect("results tool");
        let results = crate::ai_executor::block_on(results_tool.execute(
            ctx(&job),
            serde_json::json!({"reference_id": "page:1"}).to_string(),
        ))
        .expect("run")
        .expect("receipt");
        let results: serde_json::Value =
            serde_json::from_str(&results.result_json).expect("json");
        assert_eq!(results["results"][0]["snippet"], "发布前检查备份");
        assert_eq!(results["total_results"], 1);
    }

    #[test]
    fn grant_registry_is_single_use_and_cleared() {
        let grant = knowledge_page_grant_from_state("page:1".into(), &sample_state())
            .expect("grant");
        knowledge_page_registry()
            .lock()
            .expect("registry")
            .insert("turn-reg".into(), grant.clone());
        assert!(take_knowledge_page_grant("turn-reg").is_some());
        assert!(take_knowledge_page_grant("turn-reg").is_none());
        knowledge_page_registry()
            .lock()
            .expect("registry")
            .insert("turn-clear".into(), grant);
        clear_current_page_grants("turn-clear");
        assert!(take_knowledge_page_grant("turn-clear").is_none());
    }
}
