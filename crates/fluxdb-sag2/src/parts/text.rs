// 分词与查询转义逻辑移植自 Zleap-AI/SAG-Wiki core/src/text.rs（MIT License）。

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use indexmap::IndexMap;
use jieba_rs::Jieba;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug)]
pub(crate) enum ResourceLimit {
    Preparation(String),
}
impl std::fmt::Display for ResourceLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self::Preparation(reason) = self;
        write!(
            f,
            "索引文本超过资源上限：{reason}；原文件未修改，本次文件索引未写入"
        )
    }
}
impl std::error::Error for ResourceLimit {}

static JIEBA: LazyLock<Jieba> = LazyLock::new(Jieba::new);
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]").unwrap());
static STOPS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    "的 了 是 在 和 与 或 哪 什么 哪个 哪些 如何 怎么 为什么 是否 这 那 一个 一种 请 我 你 他 它 吗 呢 吧 地 得 the a an of in on at to for and or is are was were be by with from which what who how when where does do did that this it as".split_whitespace().collect()
});
const TOKEN_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;
const TOKEN_CACHE_MAX_INPUT_BYTES: usize = 8192;
#[derive(Default)]
struct TokenCache {
    entries: IndexMap<String, Vec<String>>,
    bytes: usize,
}
impl TokenCache {
    fn entry_bytes(source: &str, tokens: &[String]) -> usize {
        source.len() + std::mem::size_of_val(tokens) + tokens.iter().map(String::len).sum::<usize>()
    }
    fn insert(&mut self, source: &str, tokens: &[String]) {
        let bytes = Self::entry_bytes(source, tokens);
        if bytes > TOKEN_CACHE_MAX_BYTES {
            return;
        }
        if let Some(previous) = self.entries.swap_remove(source) {
            self.bytes -= Self::entry_bytes(source, &previous);
        }
        while self.bytes + bytes > TOKEN_CACHE_MAX_BYTES || self.entries.len() >= 8192 {
            let (source, tokens) = self.entries.swap_remove_index(0).unwrap();
            self.bytes -= Self::entry_bytes(&source, &tokens);
        }
        self.entries.insert(source.to_owned(), tokens.to_vec());
        self.bytes += bytes;
    }
}
static TOKEN_CACHE: LazyLock<Mutex<TokenCache>> =
    LazyLock::new(|| Mutex::new(TokenCache::default()));
pub(crate) fn tokenize(text: &str) -> Vec<String> {
    // 超长输入直接跳过缓存，避免缓存保留大段原文。
    if text.len() > TOKEN_CACHE_MAX_INPUT_BYTES {
        return tokenize_uncached(text);
    }
    {
        let mut cache = TOKEN_CACHE.lock().expect("token cache mutex poisoned");
        if let Some(tokens) = cache.entries.swap_remove(text) {
            cache.entries.insert(text.to_owned(), tokens.clone());
            return tokens;
        }
    }
    let tokens = tokenize_uncached(text);
    let mut cache = TOKEN_CACHE.lock().expect("token cache mutex poisoned");
    cache.insert(text, &tokens);
    tokens
}
/// Split an ASCII/Unicode identifier on camelCase/PascalCase boundaries:
/// `AuthorizationGrantStatus` -> `["authorization", "grant", "status"]`,
/// `HTTPServer` -> `["http", "server"]`, `getUserID` -> `["get", "user", "id"]`.
pub(crate) fn split_camel_parts(ident: &str) -> Vec<String> {
    let chars: Vec<char> = ident.chars().collect();
    if chars.len() < 2 {
        return vec![];
    }
    let mut parts = vec![];
    let mut start = 0usize;
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let curr = chars[i];
        let next = chars.get(i + 1).copied();
        let boundary = (prev.is_lowercase() && curr.is_uppercase())
            || (prev.is_uppercase() && curr.is_uppercase() && next.is_some_and(char::is_lowercase))
            || (prev.is_ascii_digit() && curr.is_alphabetic())
            || (prev.is_alphabetic() && curr.is_ascii_digit());
        if boundary {
            parts.push(chars[start..i].iter().collect::<String>().to_lowercase());
            start = i;
        }
    }
    if start == 0 {
        return vec![];
    }
    parts.push(chars[start..].iter().collect::<String>().to_lowercase());
    parts
}

fn has_code_identifier_boundaries(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        let b = bytes[i];
        if b == b'_'
            && i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_alphanumeric()
            && bytes[i + 1].is_ascii_alphanumeric()
        {
            return true;
        }
        if i > 0 && bytes[i - 1].is_ascii_lowercase() && b.is_ascii_uppercase() {
            return true;
        }
        if i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_uppercase()
            && b.is_ascii_uppercase()
            && bytes[i + 1].is_ascii_lowercase()
        {
            return true;
        }
    }
    false
}

fn tokenize_uncached(text: &str) -> Vec<String> {
    let nfkc: String = text.nfkc().collect();
    let lower = nfkc.to_lowercase();
    let mut tokens: Vec<String> = JIEBA
        .cut_for_search(&lower, true)
        .into_iter()
        .map(|token| token.word)
        .filter(|s| WORD.is_match(s) && !STOPS.contains(s))
        .map(str::to_owned)
        .collect();
    // 代码标识符补充 camelCase/PascalCase 子词与 snake_case 分段。
    if !has_code_identifier_boundaries(&nfkc) {
        return tokens;
    }
    static CODE_IDENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_]{2,}").unwrap());
    for matched in CODE_IDENT.find_iter(&nfkc) {
        let ident = matched.as_str();
        let trimmed = ident.trim_matches('_');
        if trimmed.len() < 2 || !trimmed.bytes().any(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        if trimmed.contains('_') {
            for segment in trimmed.split('_') {
                let lower_seg = segment.to_ascii_lowercase();
                if lower_seg.len() >= 2
                    && WORD.is_match(&lower_seg)
                    && !STOPS.contains(lower_seg.as_str())
                {
                    tokens.push(lower_seg);
                }
                for part in split_camel_parts(segment) {
                    if WORD.is_match(&part) && !STOPS.contains(part.as_str()) {
                        tokens.push(part);
                    }
                }
            }
        } else {
            for part in split_camel_parts(trimmed) {
                if WORD.is_match(&part) && !STOPS.contains(part.as_str()) {
                    tokens.push(part);
                }
            }
        }
    }
    tokens
}
pub(crate) fn index_text(text: &str) -> String {
    tokenize(text).join(" ")
}
pub(crate) fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}
pub(crate) fn search_terms(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    tokenize(text)
        .into_iter()
        .filter(|s| seen.insert(s.clone()))
        .take(80)
        .collect()
}

/// 高亮词项：过滤单字符词，避免片段被零星高亮淹没。
pub(crate) fn highlight_terms(text: &str) -> Vec<String> {
    search_terms(text)
        .into_iter()
        .filter(|term| term.chars().count() >= 2)
        .collect()
}

/// 知识库 Markdown 分块目标长度（对齐 SAG-Wiki 默认 `chunk_chars = 512`）。
const TARGET_CHUNK_CHARS: usize = 512;
const CHUNK_OVERLAP_CHARS: usize = 80;

pub(crate) struct Chunk {
    pub heading: String,
    pub content: String,
}

struct ChunkDraft {
    heading: String,
    content: String,
    length: usize,
    units: Vec<String>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&ch| ch == marker).count();
    (count >= 3).then_some((marker, count))
}

fn markdown_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let level = trimmed.chars().take_while(|&ch| ch == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &trimmed[level..];
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    (!title.is_empty()).then_some((level, title))
}

/// 保留句末标点与闭合引号，按句子切分。
fn sentence_units(text: &str) -> Vec<String> {
    let mut units = Vec::new();
    let mut cursor = 0usize;
    let mut chars = text.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        let boundary = "。！？!?".contains(ch)
            || ch == '.'
                && chars
                    .peek()
                    .is_none_or(|(_, next)| next.is_whitespace() || "\"'”’）)]}".contains(*next));
        if !boundary {
            continue;
        }
        let mut cut = start + ch.len_utf8();
        while let Some(&(offset, next)) = chars.peek() {
            if !(next.is_whitespace() || "。！？!?\"'”’）)]}".contains(next)) {
                break;
            }
            cut = offset + next.len_utf8();
            chars.next();
        }
        if cut > cursor {
            units.push(text[cursor..cut].to_string());
            cursor = cut;
        }
    }
    if cursor < text.len() {
        units.push(text[cursor..].to_string());
    }
    units
}

/// 超长句子按词边界切分；没有空白时按 UTF-16 长度硬切。
fn split_oversized_unit(unit: &str, limit: usize) -> Vec<String> {
    if utf16_len(unit) <= limit {
        return vec![unit.to_string()];
    }
    let mut parts = Vec::new();
    let mut start = 0usize;
    while start < unit.len() {
        let mut length = 0usize;
        let mut whitespace = None;
        let mut cut = unit.len();
        for (offset, ch) in unit[start..].char_indices() {
            let size = ch.len_utf16();
            if length + size > limit {
                cut = whitespace
                    .filter(|cut| *cut > start)
                    .unwrap_or(start + offset + ch.len_utf8());
                break;
            }
            length += size;
            if ch.is_whitespace() {
                whitespace = Some(start + offset + ch.len_utf8());
            }
        }
        parts.push(unit[start..cut].to_string());
        start = cut;
    }
    parts
}

fn push_block(
    drafts: &mut Vec<ChunkDraft>,
    heading: &str,
    block: &str,
    code: bool,
    body_limit: usize,
) {
    let block = block.trim();
    if block.is_empty() {
        return;
    }
    // 代码块整体保留原始换行，避免按行拆成 \n\n 破坏缩进与 fence 内容。
    let units = if code {
        vec![block.to_string()]
    } else {
        sentence_units(block)
    };
    for unit in units {
        for unit in split_oversized_unit(&unit, body_limit) {
            let size = utf16_len(&unit);
            let new_chunk = drafts.last().is_none_or(|draft| {
                draft.heading != heading || draft.length + 2 + size > body_limit
            });
            if new_chunk {
                drafts.push(ChunkDraft {
                    heading: heading.to_string(),
                    content: unit.clone(),
                    length: size,
                    units: vec![unit],
                });
            } else if let Some(draft) = drafts.last_mut() {
                draft.content.push_str("\n\n");
                draft.content.push_str(&unit);
                draft.length += 2 + size;
                draft.units.push(unit);
            }
        }
    }
}

pub(crate) fn chunk_document(text: &str) -> Vec<Chunk> {
    let max_chars = TARGET_CHUNK_CHARS;
    let overlap = if max_chars >= 160 {
        CHUNK_OVERLAP_CHARS
    } else {
        0
    };
    let body_limit = max_chars - if overlap > 0 { overlap + 2 } else { 0 };
    let mut drafts: Vec<ChunkDraft> = Vec::new();
    let mut headings: Vec<String> = Vec::new();
    let mut heading = String::new();
    let mut paragraph: Vec<String> = Vec::new();
    let mut fence: Option<(char, usize, String)> = None;

    let mut lines = text.lines();
    if lines
        .clone()
        .next()
        .is_some_and(|line| line.trim() == "---")
    {
        lines.next();
        for line in lines.by_ref() {
            if matches!(line.trim(), "---" | "...") {
                break;
            }
        }
    }

    for line in lines {
        if let Some((fence_char, fence_len, buffer)) = fence.as_mut() {
            buffer.push('\n');
            buffer.push_str(line);
            let closes = fence_marker(line).is_some_and(|(marker, count)| {
                marker == *fence_char
                    && count >= *fence_len
                    && line
                        .trim_start()
                        .trim_start_matches(*fence_char)
                        .trim()
                        .is_empty()
            });
            if closes && let Some((_, _, block)) = fence.take() {
                push_block(&mut drafts, &heading, &block, true, body_limit);
            }
            continue;
        }
        if let Some((marker, count)) = fence_marker(line) {
            if !paragraph.is_empty() {
                let block = paragraph.join("\n");
                paragraph.clear();
                push_block(&mut drafts, &heading, &block, false, body_limit);
            }
            fence = Some((marker, count, line.to_string()));
            continue;
        }
        if let Some((level, title)) = markdown_heading(line) {
            if !paragraph.is_empty() {
                let block = paragraph.join("\n");
                paragraph.clear();
                push_block(&mut drafts, &heading, &block, false, body_limit);
            }
            headings.resize(level, String::new());
            headings.truncate(level);
            headings[level - 1] = title.to_string();
            heading = headings
                .iter()
                .filter(|part| !part.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" / ");
            continue;
        }
        if line.trim().is_empty() {
            if !paragraph.is_empty() {
                let block = paragraph.join("\n");
                paragraph.clear();
                push_block(&mut drafts, &heading, &block, false, body_limit);
            }
            continue;
        }
        paragraph.push(line.to_string());
    }
    if !paragraph.is_empty() {
        let block = paragraph.join("\n");
        push_block(&mut drafts, &heading, &block, false, body_limit);
    }
    if let Some((_, _, block)) = fence {
        push_block(&mut drafts, &heading, &block, true, body_limit);
    }

    // 同标题相邻分块保留上一块末尾语句，避免跨块问题丢失上下文。
    for index in (1..drafts.len()).rev() {
        if overlap == 0 || drafts[index - 1].heading != drafts[index].heading {
            continue;
        }
        let mut used = 0usize;
        let mut prefix = Vec::new();
        for unit in drafts[index - 1].units.iter().rev() {
            let size = utf16_len(unit);
            if !prefix.is_empty() && used + size > overlap {
                break;
            }
            prefix.push(unit.clone());
            used += size;
            if used >= overlap {
                break;
            }
        }
        if prefix.is_empty() {
            continue;
        }
        prefix.reverse();
        let mut content = prefix.join("\n\n");
        content.push_str("\n\n");
        content.push_str(&drafts[index].content);
        drafts[index].content = content;
    }

    drafts
        .into_iter()
        .filter_map(|draft| {
            let content = draft.content.trim().to_string();
            (!content.is_empty()).then_some(Chunk {
                heading: draft.heading,
                content,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_markdown_heading_hierarchy_and_keeps_fences_intact() {
        let chunks = chunk_document(
            "---\ntitle: Demo\n---\n# API\nintro\n## Auth\n```bash\n# not heading\necho hi\n```\nafter",
        );
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].heading, "API");
        assert_eq!(chunks[0].content, "intro");
        assert_eq!(chunks[1].heading, "API / Auth");
        assert!(
            chunks[1]
                .content
                .starts_with("```bash\n# not heading\necho hi\n```"),
            "content={:?}",
            chunks[1].content
        );
        assert!(chunks[1].content.ends_with("after"));
    }

    #[test]
    fn chunks_long_paragraphs_with_overlap_and_sentence_boundaries() {
        let mut body = String::new();
        for index in 0..80 {
            body.push_str(&format!("Evidence sentence number {index}. "));
        }
        let chunks = chunk_document(&format!("# Long\n{body}"));
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.heading == "Long"));
        for pair in chunks.windows(2) {
            let previous_units: Vec<_> = pair[0].content.split("\n\n").map(str::trim).collect();
            let next_units: Vec<_> = pair[1].content.split("\n\n").map(str::trim).collect();
            let mut overlap = 0;
            for k in 1..=previous_units.len().min(next_units.len()) {
                if next_units[..k] == previous_units[previous_units.len() - k..] {
                    overlap = k;
                }
            }
            assert!(
                overlap >= 1,
                "prev={:?} next={:?}",
                previous_units,
                next_units
            );
        }
    }
}
