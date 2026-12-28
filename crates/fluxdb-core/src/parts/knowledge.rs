// 个人知识库领域模型：Markdown 文档、SQL Notebook 与本地检索结果。
//
// 文档正文只保存用户内容；索引与检索在存储层生成，不进入模型上下文或日志。

/// 知识库文档批量导入阶段：先扫描路径得到总数，再按批写入。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KnowledgeImportStage {
    #[default]
    Scanning,
    Importing,
}

/// 背景导入进度；`processed` 包含读取失败的文件，`total` 为扫描得到的 Markdown 总数。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KnowledgeImportProgress {
    pub stage: KnowledgeImportStage,
    pub processed: usize,
    pub total: usize,
    pub failed: usize,
}

/// 导入结束汇总；取消只回滚当前批次，已完成批次仍保留。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KnowledgeImportSummary {
    pub imported: usize,
    pub failed: usize,
    pub canceled: bool,
}

/// 内置 FluxDB 使用手册的固定文档 id；只读、不进用户文档列表。
pub const BUILTIN_USER_GUIDE_ID: &str = "builtin-user-guide";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeDocumentKind {
    #[default]
    Markdown,
    Notebook,
}

impl KnowledgeDocumentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Notebook => "notebook",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "markdown" => Some(Self::Markdown),
            "notebook" => Some(Self::Notebook),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeFolder {
    pub id: String,
    pub name: String,
    /// 上级文件夹；`None` 表示根级。
    #[serde(default)]
    pub parent_id: Option<String>,
    pub sort_order: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeDocument {
    pub id: String,
    pub title: String,
    pub kind: KnowledgeDocumentKind,
    /// Markdown 为原始正文；Notebook 为 `KnowledgeCell` 的 JSON 数组。
    pub content: String,
    /// Unix 毫秒时间戳。
    pub updated_at: i64,
    /// 所属文件夹；`None` 表示根级未分组。
    #[serde(default)]
    pub folder_id: Option<String>,
    /// 收藏标记，仅用于侧边栏筛选。
    #[serde(default)]
    pub favorite: bool,
    /// Notebook 关联的执行连接；Markdown 恒为 `None`。
    #[serde(default)]
    pub connection_id: Option<crate::ConnectionId>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeDocumentSummary {
    pub id: String,
    pub title: String,
    pub kind: KnowledgeDocumentKind,
    pub updated_at: i64,
    #[serde(default)]
    pub folder_id: Option<String>,
    #[serde(default)]
    pub favorite: bool,
    /// 是否参与本地 SAG 检索；旧数据默认参与。
    #[serde(default = "default_sag_enabled")]
    pub sag_enabled: bool,
    /// 同一父级内的排序序号，升序展示。
    #[serde(default)]
    pub sort_order: i64,
}

fn default_sag_enabled() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeCellKind {
    Markdown,
    Sql,
}

impl KnowledgeCellKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Sql => "sql",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "markdown" => Some(Self::Markdown),
            "sql" => Some(Self::Sql),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeCell {
    pub id: String,
    pub kind: KnowledgeCellKind,
    pub source: String,
}

/// Notebook 默认正文：一个空 SQL 代码块。
pub const DEFAULT_NOTEBOOK_MARKDOWN: &str = "```sql\n\n```";

/// Notebook 正文中的 Markdown 片段与 ```sql 代码块。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KnowledgeContentBlock {
    Markdown(String),
    Sql(String),
}

/// 解析 Notebook 正文：识别围栏长度不少于 3 的 ```sql 代码块，其余按 Markdown 保留。
/// 未闭合的 sql 围栏视为延续到正文末尾，便于输入过程中实时渲染。
pub fn parse_knowledge_content_blocks(content: &str) -> Vec<KnowledgeContentBlock> {
    let mut blocks = Vec::new();
    let mut markdown = String::new();
    let mut lines = content.split_inclusive('\n');
    while let Some(line) = lines.next() {
        if let Some((ticks, is_sql)) = knowledge_fence_open(line) {
            if is_sql {
                push_knowledge_markdown_block(&mut blocks, &mut markdown);
                let mut source = String::new();
                for inner in lines.by_ref() {
                    if knowledge_fence_close(inner, ticks) {
                        break;
                    }
                    source.push_str(inner);
                }
                blocks.push(KnowledgeContentBlock::Sql(
                    source.trim_end_matches(['\n', '\r']).to_string(),
                ));
            } else {
                // 其他语言的围栏原样保留在 Markdown 中，避免把围栏内的 ```sql 误识别为执行块。
                markdown.push_str(line);
                for inner in lines.by_ref() {
                    markdown.push_str(inner);
                    if knowledge_fence_close(inner, ticks) {
                        break;
                    }
                }
            }
        } else {
            markdown.push_str(line);
        }
    }
    push_knowledge_markdown_block(&mut blocks, &mut markdown);
    blocks
}

fn push_knowledge_markdown_block(blocks: &mut Vec<KnowledgeContentBlock>, markdown: &mut String) {
    let text = markdown
        .trim_start_matches(['\r', '\n'])
        .trim_end_matches(['\r', '\n']);
    if !text.trim().is_empty() {
        blocks.push(KnowledgeContentBlock::Markdown(text.to_string()));
    }
    markdown.clear();
}

fn knowledge_line_indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn knowledge_fence_open(line: &str) -> Option<(usize, bool)> {
    let line = line.trim_end_matches(['\r', '\n']);
    let indent = knowledge_line_indent(line);
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let ticks = rest.bytes().take_while(|byte| *byte == b'`').count();
    if ticks < 3 {
        return None;
    }
    let info = rest[ticks..].trim();
    if info.contains('`') {
        return None;
    }
    let language = info.split_whitespace().next().unwrap_or("");
    Some((ticks, language.eq_ignore_ascii_case("sql")))
}

fn knowledge_fence_close(line: &str, open_ticks: usize) -> bool {
    let line = line.trim_end_matches(['\r', '\n']);
    let indent = knowledge_line_indent(line);
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let ticks = rest.bytes().take_while(|byte| *byte == b'`').count();
    ticks >= open_ticks && rest[ticks..].trim().is_empty()
}

fn knowledge_cells_to_markdown(cells: &[KnowledgeCell]) -> String {
    let mut out = String::new();
    for cell in cells {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        match cell.kind {
            KnowledgeCellKind::Markdown => {
                out.push_str(cell.source.trim_end_matches(['\n', '\r']));
            }
            KnowledgeCellKind::Sql => {
                let max_run = cell
                    .source
                    .split(|ch| ch != '`')
                    .map(str::len)
                    .max()
                    .unwrap_or(0);
                let fence = "`".repeat((max_run + 1).max(3));
                out.push_str(&fence);
                out.push_str("sql\n");
                out.push_str(cell.source.trim_end_matches(['\n', '\r']));
                out.push('\n');
                out.push_str(&fence);
            }
        }
    }
    out
}

impl KnowledgeDocument {
    /// 解析 Notebook 单元格；支持旧版 JSON 数组与新版 Markdown 中的 SQL 代码块。
    pub fn notebook_cells(&self) -> Result<Vec<KnowledgeCell>> {
        if self.kind != KnowledgeDocumentKind::Notebook {
            return Ok(Vec::new());
        }
        if self.content.trim_start().starts_with('[')
            && let Ok(cells) = serde_json::from_str::<Vec<KnowledgeCell>>(&self.content)
        {
            return Ok(cells);
        }
        Ok(parse_knowledge_content_blocks(&self.content)
            .into_iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                KnowledgeContentBlock::Sql(source) => Some(KnowledgeCell {
                    id: format!("sql-{index}"),
                    kind: KnowledgeCellKind::Sql,
                    source,
                }),
                KnowledgeContentBlock::Markdown(_) => None,
            })
            .collect())
    }

    pub fn encode_notebook_cells(cells: &[KnowledgeCell]) -> Result<String> {
        serde_json::to_string(cells)
            .map_err(|error| Error::new(ErrorKind::Internal, error.to_string()))
    }

    /// Notebook 编辑草稿：旧版 JSON 单元格转换为 Markdown + fenced SQL，其余原样返回。
    pub fn notebook_markdown(&self) -> String {
        if self.kind != KnowledgeDocumentKind::Notebook {
            return self.content.clone();
        }
        if self.content.trim_start().starts_with('[')
            && let Ok(cells) = serde_json::from_str::<Vec<KnowledgeCell>>(&self.content)
        {
            return knowledge_cells_to_markdown(&cells);
        }
        self.content.clone()
    }

    /// 本地检索索引文本：Notebook 不索引旧版 JSON 包装字符。
    pub fn index_text(&self) -> String {
        match self.kind {
            KnowledgeDocumentKind::Markdown => self.content.clone(),
            KnowledgeDocumentKind::Notebook => {
                if self.content.trim_start().starts_with('[')
                    && let Ok(cells) = serde_json::from_str::<Vec<KnowledgeCell>>(&self.content)
                {
                    return cells
                        .into_iter()
                        .map(|cell| cell.source)
                        .collect::<Vec<_>>()
                        .join("\n\n");
                }
                self.content.clone()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeSearchHit {
    pub document_id: String,
    pub document_title: String,
    pub chunk_index: usize,
    pub heading: String,
    pub snippet: String,
    pub score: f64,
}

#[cfg(test)]
mod knowledge_content_block_tests {
    use super::*;

    #[test]
    fn parses_sql_fences_and_preserves_markdown() {
        let content = "# Title\n\n```sql\nSELECT 1;\n```\n\ntext\n\n````sql\nSELECT `a` FROM t;\n````\n";
        assert_eq!(
            parse_knowledge_content_blocks(content),
            vec![
                KnowledgeContentBlock::Markdown("# Title".to_string()),
                KnowledgeContentBlock::Sql("SELECT 1;".to_string()),
                KnowledgeContentBlock::Markdown("text".to_string()),
                KnowledgeContentBlock::Sql("SELECT `a` FROM t;".to_string()),
            ]
        );
    }

    #[test]
    fn migrates_legacy_notebook_cells_without_indexing_json() {
        let cells = vec![
            KnowledgeCell {
                id: "a".into(),
                kind: KnowledgeCellKind::Markdown,
                source: "# Notes".into(),
            },
            KnowledgeCell {
                id: "b".into(),
                kind: KnowledgeCellKind::Sql,
                source: "SELECT 1".into(),
            },
        ];
        let document = KnowledgeDocument {
            id: "doc".into(),
            title: "notebook".into(),
            kind: KnowledgeDocumentKind::Notebook,
            content: KnowledgeDocument::encode_notebook_cells(&cells).expect("encode"),
            updated_at: 0,
            folder_id: None,
            favorite: false,
            connection_id: None,
        };
        assert_eq!(
            document.notebook_markdown(),
            "# Notes\n\n```sql\nSELECT 1\n```"
        );
        assert_eq!(document.index_text(), "# Notes\n\nSELECT 1");
        assert_eq!(document.notebook_cells().expect("cells")[1].source, "SELECT 1");
    }
}

/// 计算检索片段中需要高亮的字节区间：按词项长度优先匹配，跳过重叠，合并相邻或用空格分隔的命中。
pub fn knowledge_highlight_ranges(text: &str, terms: &[String]) -> Vec<(usize, usize)> {
    fn is_word_byte(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || byte == b'_'
    }

    let mut terms = terms
        .iter()
        .map(String::as_str)
        .filter(|term| term.chars().count() >= 2)
        .collect::<Vec<_>>();
    terms.sort_by_key(|term| std::cmp::Reverse(term.len()));
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for term in terms {
        if term.is_ascii() {
            let bytes = text.as_bytes();
            let needle = term.as_bytes();
            let mut index = 0usize;
            while index + needle.len() <= bytes.len() {
                if bytes[index..index + needle.len()].eq_ignore_ascii_case(needle) {
                    let start = index;
                    let end = index + needle.len();
                    let boundary_ok = (start == 0 || !is_word_byte(bytes[start - 1]))
                        && (end == bytes.len() || !is_word_byte(bytes[end]));
                    if boundary_ok
                        && !ranges
                            .iter()
                            .any(|&(used_start, used_end)| start < used_end && end > used_start)
                    {
                        ranges.push((start, end));
                    }
                    index = end;
                } else {
                    index += 1;
                }
            }
        } else {
            for (start, _) in text.match_indices(term) {
                let end = start + term.len();
                if !ranges
                    .iter()
                    .any(|&(used_start, used_end)| start < used_end && end > used_start)
                {
                    ranges.push((start, end));
                }
            }
        }
    }
    ranges.sort_by_key(|&(start, _)| start);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start >= last.1
            && text[last.1..start].chars().all(|ch| ch == ' ')
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    merged
}

#[cfg(test)]
mod knowledge_highlight_tests {
    use super::*;

    #[test]
    fn highlights_terms_case_insensitively_and_merges_spaced_phrase() {
        let text = "出现大量 Lock wait timeout，查看当前会话与锁等待、核对延迟。";
        let terms = vec![
            "lock".to_string(),
            "wait".to_string(),
            "timeout".to_string(),
            "锁等待".to_string(),
            "延迟".to_string(),
        ];
        let ranges = knowledge_highlight_ranges(text, &terms);
        let highlighted = ranges
            .iter()
            .map(|&(start, end)| &text[start..end])
            .collect::<Vec<_>>();
        assert_eq!(highlighted, vec!["Lock wait timeout", "锁等待", "延迟"]);
    }
}
