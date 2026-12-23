// SAG2 v10 核心（词表、标题修复、词项解析与 DPP 多样性重排）
// 移植自 Zleap-AI/SAG-Wiki core/src/sag2_v10.rs（MIT License）。

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use fancy_regex::Regex;
use indexmap::IndexMap;
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

use crate::retrieval::Term;
use crate::text;
use crate::text::tokenize;
use crate::types::Candidate;

pub const VERSION: u8 = 10;

fn folded(text: &str) -> String {
    let mut latin = false;
    let mut result = String::new();
    for c in text.nfkd() {
        if canonical_combining_class(c) != 0 {
            if !latin {
                result.push(c);
            }
        } else {
            result.push(c);
            // NFKD decomposes accented Latin letters to their Latin base.
            latin = c.is_ascii_alphabetic()
                || matches!(c as u32, 0x00c0..=0x024f | 0x1e00..=0x1eff | 0xab30..=0xab6f);
        }
    }
    result.nfkc().collect()
}

static WORDS: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"[\p{L}\p{N}]+").unwrap());

fn words(text: &str) -> Vec<String> {
    // Match the reference's letter/number tokens; combining marks split words.
    let folded: String = text.case_fold().collect();
    WORDS
        .find_iter(&folded)
        .map(|matched| matched.as_str().to_owned())
        .collect()
}

#[cfg(test)]
pub(crate) fn vocabulary(content: &str) -> HashSet<String> {
    let mut vocabulary = VocabularyBuilder::new(usize::MAX);
    vocabulary.extend(content).expect("unlimited vocabulary");
    vocabulary.finish()
}

/// Deduplicate while reading case-folded characters. Repeated words never create
/// an all-occurrences Vec, and the bounded index path rejects excessive unique terms.
pub(crate) struct VocabularyBuilder {
    terms: HashSet<String>,
    bytes: usize,
    limit: usize,
}
impl VocabularyBuilder {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            terms: HashSet::new(),
            bytes: 0,
            limit,
        }
    }
    fn record(&mut self, term: &str) -> Result<(), text::ResourceLimit> {
        if !self.terms.contains(term) {
            let cost = 64usize.saturating_add(term.len().saturating_mul(2));
            self.bytes = self
                .bytes
                .checked_add(cost)
                .filter(|total| *total <= self.limit)
                .ok_or_else(|| {
                    text::ResourceLimit::Preparation("唯一词表超过单文件准备预算".into())
                })?;
            self.terms.insert(term.to_owned());
        }
        Ok(())
    }

    pub(crate) fn extend(&mut self, content: &str) -> Result<(), text::ResourceLimit> {
        static LETTER_NUMBER: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}]$").unwrap());
        let mut word = String::new();
        let mut encoded = [0; 4];
        // Folding can create separators or turn a combining mark into a letter.
        for ch in content.case_fold().chain(std::iter::once(' ')) {
            if ch.is_ascii_alphanumeric()
                || !ch.is_ascii() && LETTER_NUMBER.is_match(ch.encode_utf8(&mut encoded))
            {
                if word.len() + ch.len_utf8() > self.limit {
                    return Err(text::ResourceLimit::Preparation(
                        "单个词超过词表预算".into(),
                    ));
                }
                word.push(ch);
            } else if !word.is_empty() {
                self.record(&word)?;
                word.clear();
            }
        }
        // Identifier boundaries require the original casing. Add their terms separately.
        for matched in WORDS.find_iter(content) {
            let raw = matched.as_str();
            if !raw
                .chars()
                .any(|ch| ch.is_uppercase() || ch.is_ascii_digit())
            {
                continue;
            }
            if raw.len() > self.limit {
                return Err(text::ResourceLimit::Preparation(
                    "单个词超过词表预算".into(),
                ));
            }
            for part in text::split_camel_parts(raw) {
                for term in words(&part) {
                    self.record(&term)?;
                }
            }
        }
        Ok(())
    }
    pub(crate) fn finish(self) -> HashSet<String> {
        self.terms
    }
}

pub(crate) struct Corpus {
    index: TitleIndex,
    idf: HashMap<String, f64>,
}

/// Query repair and expansion need only file names, never body frequencies.
struct TitleIndex {
    aliases: HashMap<String, String>,
    names: Option<Regex>,
    titles: HashSet<String>,
}

impl TitleIndex {
    fn terms(title: &str) -> String {
        let terms = tokenize(title);
        if terms.len() >= 2 {
            terms.join(" ")
        } else {
            String::new()
        }
    }

    fn new(documents: impl IntoIterator<Item = (String, String)>) -> Result<Self> {
        let mut names: HashMap<String, HashSet<String>> = HashMap::new();
        let mut titles = HashSet::new();
        for (title, terms) in documents {
            let name = title.nfkc().case_fold().collect::<String>();
            names.entry(folded(&name)).or_default().insert(name);
            if !terms.is_empty() {
                titles.insert(terms);
            }
        }
        let aliases: HashMap<_, _> = names
            .into_iter()
            .filter_map(|(alias, values)| {
                if values.len() == 1 && !values.contains(&alias) {
                    Some((alias, values.into_iter().next().unwrap()))
                } else {
                    None
                }
            })
            .collect();
        let mut keys: Vec<_> = aliases.keys().collect();
        keys.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then(a.cmp(b)));
        let pattern = if keys.is_empty() {
            None
        } else {
            Some(Regex::new(&format!(
                r"(?i)(?<![\p{{L}}\p{{N}}])(?:{})(?![\p{{L}}\p{{N}}])",
                keys.into_iter()
                    .map(|s| regex::escape(s))
                    .collect::<Vec<_>>()
                    .join("|")
            ))?)
        };
        Ok(Self {
            aliases,
            names: pattern,
            titles,
        })
    }

    fn repair(&self, text: &str, has_hits: &impl Fn(&str) -> Result<bool>) -> Result<String> {
        let Some(pattern) = &self.names else {
            return Ok(text.to_owned());
        };
        let mut result = String::new();
        let mut end = 0;
        for matched in pattern.find_iter(text) {
            let matched = matched?;
            result.push_str(&text[end..matched.start()]);
            let source = matched.as_str();
            let target = &self.aliases[&source.case_fold().collect::<String>()];
            if !has_hits(&tokenize(source).join(" "))? && has_hits(&tokenize(target).join(" "))? {
                result.push_str(target);
            } else {
                result.push_str(source);
            }
            end = matched.end();
        }
        result.push_str(&text[end..]);
        Ok(result)
    }

    fn resolve_terms(
        &self,
        terms: &mut [Term],
        has_hits: &impl Fn(&str) -> Result<bool>,
    ) -> Result<()> {
        for term in terms {
            if has_hits(&term.term)? {
                continue;
            }
            let repaired = self.repair(&term.term, has_hits)?;
            if repaired != term.term {
                term.term = tokenize(&repaired).join(" ");
            }
            if term.kind == "name_phrase" && !has_hits(&term.term)? {
                let parts: Vec<_> = term.term.split_whitespace().collect();
                let mut matches = vec![];
                for start in 0..parts.len() {
                    for end in start + 2..=parts.len() {
                        let name = parts[start..end].join(" ");
                        if self.titles.contains(&name) {
                            matches.push((end - start, name));
                        }
                    }
                }
                matches.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                if let Some((_, name)) = matches.first()
                    && has_hits(name)?
                {
                    term.term = name.clone();
                }
            }
        }
        Ok(())
    }
}

impl Corpus {
    pub(crate) fn from_vocabulary(documents: Vec<(String, HashSet<String>)>) -> Result<Self> {
        let n = documents.len() as f64;
        let index = TitleIndex::new(
            documents
                .iter()
                .map(|(title, _)| (title.clone(), TitleIndex::terms(title))),
        )?;
        let mut frequencies = HashMap::<String, usize>::new();
        for (_, terms) in documents {
            for word in terms {
                *frequencies.entry(word).or_default() += 1;
            }
        }
        let idf = frequencies
            .into_iter()
            .map(|(term, df)| (term, ((1. + n) / (1. + df as f64)).ln() + 1.))
            .collect();
        Ok(Self { index, idf })
    }

    pub(crate) fn repair(
        &self,
        text: &str,
        has_hits: &impl Fn(&str) -> Result<bool>,
    ) -> Result<String> {
        self.index.repair(text, has_hits)
    }

    pub(crate) fn resolve_terms(
        &self,
        terms: &mut [Term],
        has_hits: &impl Fn(&str) -> Result<bool>,
    ) -> Result<()> {
        self.index.resolve_terms(terms, has_hits)
    }

    pub(crate) fn diversify(&self, candidates: &mut [Candidate]) {
        let n = candidates.len().min(10);
        if n == 0 {
            return;
        }
        let vectors: Vec<IndexMap<String, f64>> = candidates[..n]
            .iter()
            .map(|c| {
                let mut counts = IndexMap::<String, usize>::new();
                for term in words(&c.content) {
                    *counts.entry(term).or_default() += 1;
                }
                let mut vector: IndexMap<_, _> = counts
                    .into_iter()
                    .map(|(term, count)| {
                        let idf = self.idf.get(&term).copied().unwrap_or(0.);
                        let weight = (1. + (count as f64).ln()) * idf;
                        (term, weight)
                    })
                    .collect();
                let norm = vector.values().map(|v| v * v).sum::<f64>().sqrt();
                if norm > 0. {
                    for value in vector.values_mut() {
                        *value /= norm;
                    }
                }
                vector
            })
            .collect();
        let mut kernel = vec![vec![0.; n]; n];
        let mut residual: Vec<_> = candidates[..n].iter().map(|c| c.score * c.score).collect();
        for i in 0..n {
            for j in 0..n {
                kernel[i][j] = if i == j {
                    residual[i]
                } else {
                    candidates[i].score
                        * candidates[j].score
                        * vectors[i]
                            .iter()
                            .map(|(term, value)| value * vectors[j].get(term).unwrap_or(&0.))
                            .sum::<f64>()
                };
            }
        }
        let maximum = residual.iter().copied().fold(0., f64::max);
        let tolerance = n as f64 * (f64::from_bits(maximum.to_bits() + 1) - maximum);
        let mut coefficients = vec![Vec::<f64>::new(); n];
        let mut remaining: Vec<usize> = (0..n).collect();
        let mut order = vec![];
        while !remaining.is_empty() {
            let winner = *remaining
                .iter()
                .max_by(|&&a, &&b| residual[a].total_cmp(&residual[b]).then(b.cmp(&a)))
                .unwrap();
            if residual[winner] <= tolerance {
                order.extend(remaining);
                break;
            }
            order.push(winner);
            remaining.retain(|&i| i != winner);
            let denominator = residual[winner].sqrt();
            for &i in &remaining {
                let projection = (kernel[winner][i]
                    - coefficients[winner]
                        .iter()
                        .zip(&coefficients[i])
                        .map(|(a, b)| a * b)
                        .sum::<f64>())
                    / denominator;
                coefficients[i].push(projection);
                residual[i] = (residual[i] - projection * projection).max(0.);
            }
        }
        let first = candidates[..n].to_vec();
        for (position, index) in order.into_iter().enumerate() {
            candidates[position] = first[index].clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: i64, content: &str, score: f64) -> Candidate {
        Candidate {
            id,
            document_id: format!("doc-{id}"),
            title: String::new(),
            heading: String::new(),
            chunk_index: 0,
            content: content.into(),
            score,
            order: 0,
        }
    }

    #[test]
    fn bounded_vocabulary_deduplicates_while_preserving_unicode_word_boundaries() {
        let mut builder = VocabularyBuilder::new(512);
        builder
            .extend(&"Straße İ café Α\u{0345} ".repeat(10_000))
            .unwrap();
        let actual = builder.finish();
        let expected: HashSet<String> = ["strasse", "i", "café", "αι"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(actual, expected);
        let mut builder = VocabularyBuilder::new(100);
        assert!(builder.extend("alpha beta").is_err());
    }

    #[test]
    fn streamed_vocabulary_matches_reference_casefold_token_rules() {
        for source in [
            "שָׁלוֹם",
            "العَرَبِيَّة",
            "café e\u{0301} ① Ⅻ hello_world",
            "İ ſ ẞ Α\u{0345} 日本語 中文 𐐀",
            "alpha\n\nbeta alpha",
        ] {
            let expected: HashSet<_> = words(source).into_iter().collect();
            assert_eq!(vocabulary(source), expected, "{source}");
        }
    }

    #[test]
    fn streamed_vocabulary_adds_identifier_terms_without_losing_full_words() {
        let terms = vocabulary("HTTPServer getUserID İ");
        for term in [
            "httpserver",
            "http",
            "server",
            "getuserid",
            "get",
            "user",
            "id",
            "i",
        ] {
            assert!(terms.contains(term), "missing {term}");
        }
    }

    #[test]
    fn diversity_words_match_python_for_combining_marks() {
        assert_eq!(words("שָׁלוֹם"), vec!["ש", "לו", "ם"]);
        assert_eq!(words("العَرَبِيَّة"), vec!["الع", "ر", "ب", "ي", "ة"]);
        assert_eq!(
            words("café e\u{0301} ① Ⅻ hello_world"),
            vec!["café", "e", "①", "ⅻ", "hello", "world"]
        );
    }

    #[test]
    fn recorded_final_rankings_match_python_v10() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/sag2_v10_dpp.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let corpus = Corpus {
                index: TitleIndex::new(std::iter::empty::<(String, String)>()).unwrap(),
                idf: serde_json::from_value(case["idf"].clone()).unwrap(),
            };
            let mut candidates: Vec<Candidate> = case["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|candidate| Candidate {
                    id: candidate["id"].as_i64().unwrap(),
                    document_id: String::new(),
                    title: String::new(),
                    heading: String::new(),
                    chunk_index: 0,
                    content: candidate["content"].as_str().unwrap().into(),
                    score: candidate["score"].as_f64().unwrap(),
                    order: 0,
                })
                .collect();
            corpus.diversify(&mut candidates);
            assert_eq!(
                serde_json::json!(candidates.iter().map(|c| c.id).collect::<Vec<_>>()),
                case["expected_ids"],
                "question {}",
                case["question_index"]
            );
        }
    }

    #[test]
    fn diversify_prefers_novel_candidates_with_similar_scores() {
        let corpus = Corpus::from_vocabulary(vec![
            (
                "a".into(),
                ["alpha", "beta", "gamma", "delta"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            ),
            (
                "b".into(),
                ["epsilon", "zeta", "eta", "theta"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            ),
        ])
        .unwrap();
        let mut candidates = vec![
            candidate(1, "alpha beta gamma delta", 0.9),
            candidate(2, "alpha beta gamma delta", 0.89),
            candidate(3, "epsilon zeta eta theta", 0.7),
        ];
        corpus.diversify(&mut candidates);
        assert_eq!(candidates[0].id, 1);
        assert_eq!(candidates[1].id, 3);
    }
}
