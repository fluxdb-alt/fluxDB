// SAG2 v10 检索扩展循环（名称短语、句子拆分、扩展词、交错合并与多跳召回）
// 移植自 Zleap-AI/SAG-Wiki core/src/retrieval.rs（MIT License），
// 去掉 Jev 决策模型评分，改以本地 FTS5 BM25 分数作为候选分数。

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use anyhow::Result;
use fancy_regex::Regex;
use indexmap::IndexMap;
use rusqlite::Connection;

use crate::store;
use crate::text::{quote, search_terms, tokenize};
use crate::types::{Candidate, SagHit, ScoreCandidate, ScoreFn, ScoreRequest};

#[derive(Clone, Debug)]
pub(crate) struct Term {
    pub term: String,
    pub score: f64,
    pub kind: String,
}

static NAMES: LazyLock<Regex> = LazyLock::new(|| {
    let word = r"(?:\p{Lu}\.|\p{Lu}[\p{L}\p{M}]*(?:[-’']\p{Lu}[\p{L}\p{M}]*)*)";
    Regex::new(&format!(
        r"(?<![\p{{L}}\p{{N}}]){word}(?:[ \t]+{word})+(?![\p{{L}}\p{{N}}])"
    ))
    .unwrap()
});
static SENTENCES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?<!\b[A-Z])[.!?]\s+|[。！？]+\s*|\n+").unwrap());

pub(crate) fn name_phrases(s: &str) -> Result<Vec<(usize, usize, String)>> {
    NAMES
        .find_iter(s)
        .map(|r| {
            let m = r?;
            Ok((m.start(), m.end(), tokenize(m.as_str()).join(" ")))
        })
        .collect()
}

fn sentences(text: &str) -> Result<Vec<&str>> {
    let mut out = vec![];
    let mut end = 0;
    for m in SENTENCES.find_iter(text) {
        let m = m?;
        out.push(&text[end..m.start()]);
        end = m.end()
    }
    out.push(&text[end..]);
    Ok(out)
}

fn expansion_terms(
    conn: &Connection,
    query: &str,
    seeds: &[Candidate],
    limit: usize,
) -> Result<Vec<Term>> {
    let query_words = tokenize(query);
    let query_set: HashSet<_> = query_words.iter().cloned().collect();
    let max_score = seeds.iter().map(|s| s.score).fold(0., f64::max);
    let mut passages = vec![];
    let mut vocabulary: HashSet<String> = query_set.clone();
    for seed in seeds {
        let mut parts = vec![];
        for sentence in sentences(&seed.content)? {
            let names = name_phrases(sentence)?;
            let mut ungrouped = String::new();
            let mut end = 0;
            for (start, stop, _) in &names {
                ungrouped.push_str(&sentence[end..*start]);
                ungrouped.push(' ');
                end = *stop;
            }
            ungrouped.push_str(&sentence[end..]);
            let mut words = tokenize(&ungrouped);
            words.extend(names.iter().map(|(_, _, term)| term.clone()));
            vocabulary.extend(words.iter().cloned());
            parts.push((sentence.to_owned(), words, names));
        }
        passages.push((seed, parts));
    }
    let vocabulary: Vec<_> = vocabulary.into_iter().collect();
    let total = store::chunk_count(conn)? as f64;
    let frequencies: HashMap<_, _> = store::frequencies(conn, &vocabulary)?
        .into_iter()
        .map(|(term, count)| (term, count as f64))
        .collect();
    let idf = |term: &str| {
        let df = frequencies.get(term).copied().unwrap_or(0.);
        (1. + (total - df + 0.5) / (df + 0.5)).ln()
    };
    let mut ranked: HashMap<String, Term> = HashMap::new();
    for (seed, parts) in passages {
        let weight = 0.5
            + 0.5
                * if max_score > 0. {
                    seed.score / max_score
                } else {
                    0.
                };
        let mut counts: IndexMap<String, usize> = IndexMap::new();
        let mut contexts: HashMap<String, f64> = HashMap::new();
        let mut name_terms = HashSet::new();
        for (sentence, words, names) in &parts {
            let mut unique = HashSet::new();
            let mut context = 0.;
            for word in tokenize(sentence) {
                if unique.insert(word.clone()) && query_set.contains(&word) {
                    context += idf(&word)
                }
            }
            for word in words {
                *counts.entry(word.clone()).or_default() += 1;
                let old = contexts.entry(word.clone()).or_default();
                *old = old.max(context);
            }
            name_terms.extend(names.iter().map(|(_, _, term)| term.clone()));
        }
        for (term, tf) in counts {
            if tokenize(&term).iter().all(|w| query_set.contains(w))
                || frequencies.get(&term).copied().unwrap_or(0.) == 0.
            {
                continue;
            }
            let score = (1. + (tf as f64).ln())
                * idf(&term)
                * (1. + contexts.get(&term).copied().unwrap_or(0.))
                * weight;
            if !ranked.contains_key(&term) || score > ranked[&term].score {
                ranked.insert(
                    term.clone(),
                    Term {
                        kind: if name_terms.contains(&term) {
                            "name_phrase"
                        } else {
                            "word"
                        }
                        .into(),
                        term,
                        score,
                    },
                );
            }
        }
    }
    let mut terms: Vec<Term> = ranked.into_values().collect();
    terms.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.term.cmp(&b.term))
    });
    terms.truncate(limit);
    Ok(terms)
}

pub(crate) fn interleave(lists: Vec<Vec<Candidate>>, limit: usize) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    let mut result = vec![];
    for rank in 0..limit {
        for list in &lists {
            if let Some(c) = list.get(rank)
                && seen.insert(c.id)
            {
                let mut c = c.clone();
                c.order = result.len();
                result.push(c);
                if result.len() == limit {
                    return result;
                }
            }
        }
    }
    result
}

fn rank(mut candidates: Vec<Candidate>) -> Vec<Candidate> {
    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.order.cmp(&b.order))
            .then(a.id.cmp(&b.id))
    });
    candidates
}

pub(crate) struct Retrieval {
    pub(crate) candidate_k: usize,
    pub(crate) seed_k: usize,
    pub(crate) expansion_term_limit: usize,
    pub(crate) max_hops: usize,
    pub(crate) top_k: usize,
}

impl Default for Retrieval {
    fn default() -> Self {
        Self {
            candidate_k: 50,
            seed_k: 10,
            expansion_term_limit: 20,
            max_hops: 1,
            top_k: 10,
        }
    }
}

pub(crate) fn search(
    conn: &Connection,
    query: &str,
    limit: usize,
    scorer: Option<&mut ScoreFn<'_>>,
) -> Result<Vec<SagHit>> {
    let options = Retrieval {
        candidate_k: limit.max(50),
        top_k: limit,
        ..Retrieval::default()
    };
    search_with_options(conn, query, &options, scorer)
}

pub(crate) fn search_with_options(
    conn: &Connection,
    query: &str,
    options: &Retrieval,
    mut scorer: Option<&mut ScoreFn<'_>>,
) -> Result<Vec<SagHit>> {
    let query = query.trim();
    if query.is_empty() || options.top_k == 0 || options.candidate_k == 0 {
        return Ok(Vec::new());
    }
    let corpus = store::corpus(conn)?;
    let has_hits = |term: &str| store::has_candidate_match(conn, &quote(term), &[]);
    let repaired = corpus.repair(query, &has_hits)?;
    let query_terms = search_terms(&repaired);
    if query_terms.is_empty() {
        return Ok(Vec::new());
    }
    let expression = query_terms
        .iter()
        .map(|t| quote(t))
        .collect::<Vec<_>>()
        .join(" OR ");
    if options.max_hops > 2 {
        anyhow::bail!("SAG2 V10 最多扩展两轮");
    }

    let mut retained: Vec<Candidate> = vec![];
    let mut frontier = vec![];
    let mut expanded = HashSet::new();
    let mut seen = HashSet::new();
    let mut carried: IndexMap<i64, Candidate> = IndexMap::new();
    let mut protected: IndexMap<i64, Candidate> = IndexMap::new();
    let mut latest: IndexMap<i64, Candidate> = IndexMap::new();

    for hop in 0..=options.max_hops {
        if hop > 0 && frontier.is_empty() {
            break;
        }
        let mut terms = if hop > 0 {
            expansion_terms(conn, query, &frontier, options.expansion_term_limit)?
        } else {
            vec![]
        };
        if hop > 0 && terms.is_empty() {
            break;
        }
        let excluded: Vec<i64> = seen.iter().copied().collect();
        if hop > 0 {
            corpus.resolve_terms(&mut terms, &|expr| {
                store::has_candidate_match(conn, &quote(expr), &excluded)
            })?;
        }
        let mut candidates = if hop == 0 {
            let hits =
                store::candidate_query(conn, &expression, None, &excluded, options.candidate_k)?;
            for c in hits.iter().take(5) {
                protected.insert(c.id, c.clone());
            }
            hits
        } else {
            let ranking = format!(
                "{} OR ({expression})",
                terms
                    .iter()
                    .map(|t| quote(&t.term))
                    .collect::<Vec<_>>()
                    .join(" OR ")
            );
            let required: Vec<_> = terms.iter().map(|t| quote(&t.term)).collect();
            let mut lists = Vec::with_capacity(required.len());
            for term in &required {
                lists.push(store::candidate_query(
                    conn,
                    &ranking,
                    Some(term),
                    &excluded,
                    options.candidate_k,
                )?);
            }
            interleave(lists, options.candidate_k)
        };
        // 本地评分兜底：扩展轮新召回候选降权，避免仅靠扩展词命中的分块
        // 压过原始查询直接命中。决策模型评分成功时以下会用模型分数覆盖。
        if hop > 0 {
            for candidate in &mut candidates {
                candidate.score *= 0.5;
            }
        }
        if candidates.is_empty() {
            break;
        }
        for c in &frontier {
            carried.insert(c.id, c.clone());
        }
        let mut pool = IndexMap::new();
        if hop > 0 {
            pool.extend(protected.iter().map(|(id, c)| (*id, c.clone())));
            pool.extend(carried.iter().map(|(id, c)| (*id, c.clone())));
        }
        pool.extend(candidates.iter().map(|c| (c.id, c.clone())));
        if hop == 2 {
            // 第二轮控制 pool 规模：保留历史候选，最多补入 20 个新候选，
            // evidence 改为上一轮最终保留结果（对齐 SAG-Wiki）。
            let count = pool.len();
            let mut history: IndexMap<i64, Candidate> = pool
                .iter()
                .filter(|(id, _)| latest.contains_key(*id))
                .map(|(id, c)| (*id, c.clone()))
                .collect();
            let incoming: Vec<_> = pool
                .values()
                .filter(|c| !latest.contains_key(&c.id))
                .take(20)
                .cloned()
                .collect();
            let mut previous: Vec<_> = latest.values().cloned().collect();
            previous.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
            history.extend(previous.into_iter().map(|c| (c.id, c)));
            pool = history
                .into_iter()
                .take(count.saturating_sub(incoming.len()))
                .chain(incoming.into_iter().map(|c| (c.id, c)))
                .collect();
        }

        if let Some(score) = scorer.as_deref_mut() {
            let evidence: Vec<Candidate> = if hop == 0 {
                vec![]
            } else if hop == 2 {
                retained.iter().take(10).cloned().collect()
            } else {
                let mut evidence = carried.clone();
                evidence.extend(
                    candidates
                        .iter()
                        .take(options.seed_k)
                        .map(|c| (c.id, c.clone())),
                );
                evidence.into_values().collect()
            };
            let request = ScoreRequest {
                query: query.to_string(),
                candidates: pool
                    .values()
                    .map(|candidate| score_candidate(candidate, None))
                    .collect(),
                evidence: evidence
                    .iter()
                    .map(|candidate| {
                        let previous = (hop == 2).then_some(candidate.score);
                        score_candidate(candidate, previous)
                    })
                    .collect(),
            };
            if let Some(scores) = score(&request) {
                // 有效分数已是该轮最终相关性分，不再叠加 BM25 或扩展降权；
                // 非法/不完整结果保持本地分数。
                let _ = apply_scores(&mut pool, &scores);
            }
        }

        retained = rank(pool.into_values().collect());
        latest.extend(retained.iter().map(|c| (c.id, c.clone())));
        seen.extend(retained.iter().map(|c| c.id));
        frontier = retained
            .iter()
            .filter(|c| !expanded.contains(&c.id))
            .take(options.seed_k)
            .cloned()
            .collect();
        expanded.extend(frontier.iter().map(|c| c.id));
    }

    corpus.diversify(&mut retained);
    retained.truncate(options.top_k.min(options.candidate_k));
    Ok(retained
        .into_iter()
        .map(|c| SagHit {
            document_id: c.document_id,
            document_title: c.title,
            chunk_index: c.chunk_index,
            heading: c.heading,
            content: c.content,
            score: c.score,
        })
        .collect())
}

fn score_candidate(candidate: &Candidate, previous_score: Option<f64>) -> ScoreCandidate {
    ScoreCandidate {
        id: candidate.id,
        title: candidate.title.clone(),
        heading: candidate.heading.clone(),
        content: candidate.content.clone(),
        previous_score,
    }
}

/// 只接受完整、有限的 0–1 分数；任一候选缺失或非法就整轮回退本地分数。
fn apply_scores(pool: &mut IndexMap<i64, Candidate>, scores: &[(i64, f64)]) -> bool {
    let mut by_id = HashMap::with_capacity(scores.len());
    for (id, score) in scores {
        if !score.is_finite() || !(0.0..=1.0).contains(score) || by_id.insert(*id, *score).is_some()
        {
            return false;
        }
    }
    if by_id.len() != pool.len() || pool.keys().any(|id| !by_id.contains_key(id)) {
        return false;
    }
    for (id, candidate) in pool.iter_mut() {
        candidate.score = by_id[id];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: i64) -> Candidate {
        Candidate {
            id,
            document_id: format!("doc-{id}"),
            title: String::new(),
            heading: String::new(),
            chunk_index: 0,
            content: String::new(),
            score: 0.,
            order: 0,
        }
    }

    #[test]
    fn tokenizer_matches_frozen_sag2_v10_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/sag2_v10_oracle.json")).unwrap();
        for row in fixture["tokenizer"].as_array().unwrap() {
            let text = row["text"].as_str().unwrap();
            assert_eq!(serde_json::json!(tokenize(text)), row["tokens"], "{text}");
        }
    }

    #[test]
    fn retrieval_rounds_match_frozen_sag2_v10_oracle() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/sag2_v10_oracle.json")).unwrap();
        let corpus = fixture["corpus"].as_array().unwrap();
        let mut title_ids = HashMap::new();
        for (index, doc) in corpus.iter().enumerate() {
            title_ids.insert(doc["title"].as_str().unwrap().to_string(), index as i64 + 1);
        }
        for case in fixture["cases"].as_array().unwrap() {
            let conn = Connection::open_in_memory().unwrap();
            store::ensure_schema(&conn).unwrap();
            for (index, doc) in corpus.iter().enumerate() {
                store::index_document(
                    &conn,
                    &format!("doc-{}", index + 1),
                    doc["title"].as_str().unwrap(),
                    doc["text"].as_str().unwrap(),
                )
                .unwrap();
            }
            let raw_options = &case["options"];
            let options = Retrieval {
                candidate_k: raw_options["candidate_k"].as_u64().unwrap() as usize,
                seed_k: raw_options["seed_k"].as_u64().unwrap() as usize,
                expansion_term_limit: raw_options["expansion_term_limit"].as_u64().unwrap()
                    as usize,
                max_hops: raw_options["max_hops"].as_u64().unwrap() as usize,
                ..Retrieval::default()
            };
            let expected_requests = case["requests"].as_array().unwrap();
            let mut round = 0usize;
            let mut scorer = |request: &ScoreRequest| {
                let expected = &expected_requests[round];
                let expected_ids: HashSet<i64> = expected["questions"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(|key| key.strip_prefix("candidate_").unwrap().parse().unwrap())
                    .collect();
                let actual_ids: HashSet<i64> = request.candidates.iter().map(|c| c.id).collect();
                assert_eq!(actual_ids, expected_ids, "round {round} candidates");
                let state: serde_json::Value =
                    serde_json::from_str(expected["state"].as_str().unwrap()).unwrap();
                let expected_evidence: Vec<_> = state["previously_retrieved_evidence"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["title"].as_str().unwrap())
                    .collect();
                let actual_evidence: Vec<_> =
                    request.evidence.iter().map(|c| c.title.as_str()).collect();
                assert_eq!(actual_evidence, expected_evidence, "round {round} evidence");
                round += 1;
                let titles: Vec<_> = request.evidence.iter().map(|c| c.title.as_str()).collect();
                Some(
                    request
                        .candidates
                        .iter()
                        .map(|c| {
                            let score = match c.title.as_str() {
                                "Anchor" => 0.8,
                                "Multiple" if titles.contains(&"Anchor") => 0.95,
                                "Multiple" => 0.1,
                                "Bridge" if titles.contains(&"Multiple") => 0.99,
                                "Bridge" => 0.05,
                                "High" => 0.7,
                                "Series" => 0.08,
                                _ => 0.01,
                            };
                            (c.id, score)
                        })
                        .collect(),
                )
            };
            let hits = search_with_options(
                &conn,
                case["query"].as_str().unwrap(),
                &options,
                Some(&mut scorer),
            )
            .unwrap();
            assert_eq!(round, expected_requests.len());
            let expected_ids = case["result"]["ranked_ids"].as_array().unwrap();
            let expected_scores = case["result"]["ranked_scores"].as_array().unwrap();
            let actual: Vec<(i64, f64)> = hits
                .iter()
                .map(|hit| (title_ids[&hit.document_title], hit.score))
                .collect();
            for (index, ((id, score), expected_id)) in
                actual.iter().zip(expected_ids.iter()).enumerate()
            {
                let expected_id = expected_id.as_i64().unwrap();
                assert_eq!(*id, expected_id, "rank {index}");
                assert_eq!(
                    *score,
                    expected_scores[index].as_f64().unwrap(),
                    "score rank {index}"
                );
            }
            assert_eq!(actual.len(), expected_ids.len());
        }
    }

    #[test]
    fn sentence_boundaries_preserve_english_initials_and_split_chinese() {
        assert_eq!(
            sentences("台风登陆。救援开始！人员安全吗？仍在核查").unwrap(),
            vec!["台风登陆", "救援开始", "人员安全吗", "仍在核查"]
        );
        assert_eq!(
            sentences("J. R. Smith arrived. Help! Why?\nNext").unwrap(),
            vec!["J. R. Smith arrived", "Help", "Why", "Next"]
        );
    }

    #[test]
    fn interleaves_rank_then_term_and_deduplicates() {
        let result = interleave(
            vec![
                vec![candidate(1), candidate(3), candidate(4)],
                vec![candidate(2), candidate(3), candidate(5)],
            ],
            5,
        );
        assert_eq!(
            result.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
    }
}
