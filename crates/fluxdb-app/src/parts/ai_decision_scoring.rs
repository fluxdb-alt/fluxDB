// Jev 相关性评分运行时（对齐 SAG-Wiki jev_batches / score_batch / request_with_runtime_status）。
//
// - 并发：固定上限的异步调度 + 共享 tokio 阻塞线程池，不阻塞 UI，不按批次新建线程；
// - 重试：瞬时 HTTP/网络错误指数退避，整轮共用一个可取消的总 deadline；
// - 拆分：服务端以“单批候选过多/上下文超限”拒绝时，把批次对半拆分重试；
// - 计量：汇总每个成功响应的 usage；任一响应缺失时整体视为未知，不伪造零消耗；
// - 取消：等待网络期间轮询取消标志，取消后尽快返回，后台阻塞请求受单次超时与线程池上限约束。

use futures_util::stream;
use std::collections::VecDeque;

const SCORE_CONCURRENCY: usize = 20;
const SCORE_RETRY_COUNT: usize = 3;
const SCORE_RETRY_BASE: Duration = Duration::from_secs(1);
const SCORE_RETRY_MAX: Duration = Duration::from_secs(30);
const SCORE_TOTAL_DEADLINE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug)]
struct ScoringPolicy {
    concurrency: usize,
    retry_count: usize,
    retry_base: Duration,
    retry_max: Duration,
    total_deadline: Duration,
}

impl Default for ScoringPolicy {
    fn default() -> Self {
        Self {
            concurrency: SCORE_CONCURRENCY,
            retry_count: SCORE_RETRY_COUNT,
            retry_base: SCORE_RETRY_BASE,
            retry_max: SCORE_RETRY_MAX,
            total_deadline: SCORE_TOTAL_DEADLINE,
        }
    }
}

/// 一轮 Jev 评分的可观察结果。
#[derive(Clone, Debug, PartialEq)]
pub struct ScoringOutcome {
    pub scores: Vec<(i64, f64)>,
    /// 仅当所有成功响应都回报 usage 时给出合计值；否则为 None（未知）。
    pub usage: Option<Usage>,
}

#[derive(Clone)]
struct ScoringSender {
    model_profile_id: String,
    endpoint: String,
    auth_style: crate::AuthStyle,
    lease: Arc<dyn DecisionCredentialLease>,
    transport: Arc<dyn DecisionTransport>,
}

enum ScoringError {
    Protocol(DecisionProtocolError),
    Core(fluxdb_core::Error),
}

impl ScoringError {
    fn into_core_error(self) -> fluxdb_core::Error {
        match self {
            Self::Protocol(error) => error.to_core_error(),
            Self::Core(error) => error,
        }
    }

    fn is_retryable(&self) -> bool {
        let Self::Protocol(error) = self else {
            return false;
        };
        match error {
            DecisionProtocolError::Timeout | DecisionProtocolError::Network => true,
            DecisionProtocolError::HttpStatus(status)
            | DecisionProtocolError::HttpStatusDetail { status, .. } => {
                matches!(*status, 408 | 429 | 499 | 500 | 502 | 503 | 504 | 529)
            }
            _ => false,
        }
    }

    fn is_batch_limit(&self) -> bool {
        let Self::Protocol(error) = self else {
            return false;
        };
        let (status, detail) = match error {
            DecisionProtocolError::HttpStatus(status) => (*status, None),
            DecisionProtocolError::HttpStatusDetail { status, detail } => {
                (*status, Some(detail.as_str()))
            }
            _ => return false,
        };
        if !matches!(status, 400 | 413 | 422) {
            return false;
        }
        let Some(detail) = detail else {
            return false;
        };
        let detail = detail.to_ascii_lowercase();
        const CONTEXT_PHRASES: &[&str] = &[
            "context_length_exceeded",
            "max_tokens_exceeded",
            "maximum context length",
            "context window",
            "too many tokens",
            "input is too long",
            "input tokens exceed",
        ];
        const BATCH_PHRASES: &[&str] = &[
            "at most",
            "too many",
            "max_questions",
            "batch size",
            "too many items",
        ];
        CONTEXT_PHRASES.iter().any(|phrase| detail.contains(phrase))
            || (detail.contains("question")
                && BATCH_PHRASES.iter().any(|phrase| detail.contains(phrase)))
    }
}

impl ScoringSender {
    fn auth(&self) -> Result<crate::TransportAuth, ScoringError> {
        let lease = self
            .lease
            .lease(&self.model_profile_id)
            .map_err(ScoringError::Core)?;
        Ok(match self.auth_style {
            crate::AuthStyle::Bearer => crate::TransportAuth::Bearer(lease.expose().to_string()),
            crate::AuthStyle::AnthropicApiKey => crate::TransportAuth::Header {
                name: "x-api-key",
                value: lease.expose().to_string(),
            },
        })
    }

    fn call_blocking(
        &self,
        body_json: &str,
        cancel: &fluxdb_core::CancelFlag,
        timeout: Duration,
    ) -> Result<serde_json::Value, ScoringError> {
        if cancel.is_cancelled() {
            return Err(ScoringError::Protocol(DecisionProtocolError::Cancelled));
        }
        let auth = self.auth()?;
        let response = self
            .transport
            .call(&self.endpoint, &auth, body_json, cancel, timeout)
            .map_err(ScoringError::Protocol)?;
        drop(auth);
        if cancel.is_cancelled() {
            return Err(ScoringError::Protocol(DecisionProtocolError::Cancelled));
        }
        Ok(response)
    }
}

fn scoring_runtime() -> fluxdb_core::Result<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    match RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(SCORE_CONCURRENCY)
            .thread_name("fluxdb-jev-score")
            .enable_all()
            .build()
            .map_err(|error| error.to_string())
    }) {
        Ok(runtime) => Ok(runtime),
        Err(error) => Err(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            format!("评分运行时不可用: {error}"),
        )),
    }
}

#[derive(Default)]
struct UsageAccumulator {
    total: Usage,
    requests: usize,
    complete: bool,
}

impl UsageAccumulator {
    fn record(&mut self, usage: Option<Usage>) {
        self.requests += 1;
        match usage {
            Some(usage) => {
                self.total.input_tokens += usage.input_tokens;
                self.total.output_tokens += usage.output_tokens;
                self.total.cached_input_tokens += usage.cached_input_tokens;
            }
            None => self.complete = false,
        }
    }

    fn finish(self) -> Option<Usage> {
        (self.requests > 0 && self.complete).then_some(self.total)
    }
}

impl SystemOneDecisionProvider {
    /// SAG-Wiki 同款 Jev 相关性评分：每个候选一个 `noul` 问题，返回 0–1 分。
    ///
    /// 只发送查询、候选与已有证据摘要；批次有界并发，可重试、可拆分、可取消。
    pub fn score_relevance(
        &self,
        query: &str,
        candidates: &[SystemOneScoreCandidate],
        evidence: &[SystemOneScoreCandidate],
        cancel: &fluxdb_core::CancelFlag,
    ) -> fluxdb_core::Result<ScoringOutcome> {
        self.score_relevance_with_policy(
            query,
            candidates,
            evidence,
            cancel,
            ScoringPolicy::default(),
        )
    }

    fn score_relevance_with_policy(
        &self,
        query: &str,
        candidates: &[SystemOneScoreCandidate],
        evidence: &[SystemOneScoreCandidate],
        cancel: &fluxdb_core::CancelFlag,
        policy: ScoringPolicy,
    ) -> fluxdb_core::Result<ScoringOutcome> {
        if candidates.is_empty() {
            return Ok(ScoringOutcome {
                scores: Vec::new(),
                usage: None,
            });
        }
        if cancel.is_cancelled() {
            return Err(DecisionProtocolError::Cancelled.to_core_error());
        }
        let sender = ScoringSender {
            model_profile_id: self.model_profile_id.clone(),
            endpoint: self.endpoint.clone(),
            auth_style: self.auth_style,
            lease: Arc::clone(&self.lease),
            transport: Arc::clone(&self.transport),
        };
        let batches = build_scoring_batches(&self.model, query, candidates, evidence);
        let request_timeout = self.timeout;
        let deadline = Instant::now() + policy.total_deadline;
        let concurrency = policy.concurrency.max(1).min(batches.len().max(1));
        let runtime = scoring_runtime()?;
        runtime.block_on(async move {
            let cancel = cancel.clone();
            let mut scoring = stream::iter(batches)
                .map(|(body, ids)| {
                    let sender = sender.clone();
                    let cancel = cancel.clone();
                    async move {
                        let mut pending = VecDeque::from([(body, ids)]);
                        let mut scores = Vec::new();
                        let mut usage = UsageAccumulator {
                            complete: true,
                            ..Default::default()
                        };
                        while let Some((body, ids)) = pending.pop_front() {
                            if cancel.is_cancelled() {
                                return Err(ScoringError::Protocol(
                                    DecisionProtocolError::Cancelled,
                                ));
                            }
                            match send_scoring_with_retry(
                                &sender,
                                &body,
                                &cancel,
                                request_timeout,
                                deadline,
                                policy,
                            )
                            .await
                            {
                                Ok(response) => {
                                    usage.record(parse_systemone_usage(response.get("usage")));
                                    let answers = response.get("answers").ok_or_else(|| {
                                        ScoringError::Protocol(DecisionProtocolError::Malformed(
                                            "响应缺少 answers".into(),
                                        ))
                                    })?;
                                    let mut parsed = parse_systemone_scores(answers, &ids)
                                        .map_err(ScoringError::Protocol)?;
                                    scores.append(&mut parsed);
                                }
                                Err(error) => {
                                    if ids.len() > 1
                                        && error.is_batch_limit()
                                        && let Some((left, right)) =
                                            split_scoring_batch(body, ids)
                                    {
                                        tracing::debug!("Jev 评分批次超限，拆分后重试");
                                        pending.push_front(right);
                                        pending.push_front(left);
                                        continue;
                                    }
                                    return Err(error);
                                }
                            }
                        }
                        Ok((scores, usage.finish()))
                    }
                })
                .buffer_unordered(concurrency);
            let mut scored = Vec::new();
            let mut usage = UsageAccumulator {
                complete: true,
                ..Default::default()
            };
            while let Some(result) = scoring.next().await {
                let (batch_scores, batch_usage) =
                    result.map_err(ScoringError::into_core_error)?;
                scored.extend(batch_scores);
                usage.record(batch_usage);
            }
            let mut by_id = std::collections::HashMap::with_capacity(scored.len());
            for (id, score) in scored {
                by_id.insert(id, score);
            }
            let mut scores = Vec::with_capacity(candidates.len());
            for candidate in candidates {
                let score = by_id.get(&candidate.id).copied().ok_or_else(|| {
                    DecisionProtocolError::Malformed("Jev 缺少候选评分".into()).to_core_error()
                })?;
                scores.push((candidate.id, score));
            }
            Ok(ScoringOutcome {
                scores,
                usage: usage.finish(),
            })
        })
    }
}

async fn send_scoring_with_retry(
    sender: &ScoringSender,
    body: &serde_json::Value,
    cancel: &fluxdb_core::CancelFlag,
    request_timeout: Duration,
    deadline: Instant,
    policy: ScoringPolicy,
) -> Result<serde_json::Value, ScoringError> {
    let body_json = serde_json::to_string(body).map_err(|error| {
        ScoringError::Core(fluxdb_core::Error::new(
            fluxdb_core::ErrorKind::Internal,
            format!("决策请求序列化失败: {error}"),
        ))
    })?;
    let mut failures = 0usize;
    let mut attempt = 0u32;
    loop {
        if cancel.is_cancelled() {
            return Err(ScoringError::Protocol(DecisionProtocolError::Cancelled));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ScoringError::Protocol(DecisionProtocolError::Timeout));
        }
        let timeout = request_timeout.min(remaining);
        let result = send_scoring_once(sender, &body_json, cancel, timeout, deadline).await;
        let error = match result {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        if !error.is_retryable() || failures >= policy.retry_count {
            return Err(error);
        }
        failures += 1;
        let delay = policy
            .retry_base
            .saturating_mul(1u32 << attempt.min(10))
            .min(policy.retry_max);
        attempt += 1;
        wait_backoff(delay, deadline, cancel).await?;
    }
}

async fn send_scoring_once(
    sender: &ScoringSender,
    body_json: &str,
    cancel: &fluxdb_core::CancelFlag,
    timeout: Duration,
    deadline: Instant,
) -> Result<serde_json::Value, ScoringError> {
    let sender = sender.clone();
    let body_json = body_json.to_string();
    let cancel_owned = cancel.clone();
    let mut handle = tokio::task::spawn_blocking(move || {
        sender.call_blocking(&body_json, &cancel_owned, timeout)
    });
    loop {
        tokio::select! {
            joined = &mut handle => {
                return match joined {
                    Ok(result) => result,
                    Err(_) => Err(ScoringError::Protocol(DecisionProtocolError::Network)),
                };
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                if cancel.is_cancelled() {
                    return Err(ScoringError::Protocol(DecisionProtocolError::Cancelled));
                }
                if Instant::now() >= deadline {
                    return Err(ScoringError::Protocol(DecisionProtocolError::Timeout));
                }
            }
        }
    }
}

async fn wait_backoff(
    delay: Duration,
    deadline: Instant,
    cancel: &fluxdb_core::CancelFlag,
) -> Result<(), ScoringError> {
    let target = (Instant::now() + delay).min(deadline);
    loop {
        if cancel.is_cancelled() {
            return Err(ScoringError::Protocol(DecisionProtocolError::Cancelled));
        }
        let now = Instant::now();
        if now >= target {
            return Ok(());
        }
        let step = (target - now).min(Duration::from_millis(50));
        tokio::time::sleep(step).await;
    }
}

type ScoringBatch = (serde_json::Value, Vec<i64>);

fn split_scoring_batch(
    body: serde_json::Value,
    mut ids: Vec<i64>,
) -> Option<(ScoringBatch, ScoringBatch)> {
    if ids.len() <= 1 {
        return None;
    }
    let right_ids = ids.split_off(ids.len() / 2);
    let questions = body.get("questions")?.as_object()?;
    let build = |group: Vec<i64>| {
        let mut smaller_questions = serde_json::Map::new();
        for id in &group {
            let key = format!("candidate_{id}");
            if let Some(question) = questions.get(&key) {
                smaller_questions.insert(key, question.clone());
            }
        }
        let mut smaller = body.clone();
        smaller["questions"] = serde_json::Value::Object(smaller_questions);
        (smaller, group)
    };
    Some((build(ids), build(right_ids)))
}

#[cfg(test)]
mod scoring_runtime_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct TestLease;

    impl DecisionCredentialLease for TestLease {
        fn lease(&self, _model_profile_id: &str) -> fluxdb_core::Result<crate::SecretLease> {
            Ok(crate::SecretLease::new("test-key"))
        }
    }

    fn candidate(id: i64) -> SystemOneScoreCandidate {
        SystemOneScoreCandidate {
            id,
            title: format!("t{id}"),
            heading: String::new(),
            content: format!("content {id}"),
            previous_score: None,
        }
    }

    fn provider(transport: Arc<dyn DecisionTransport>) -> SystemOneDecisionProvider {
        SystemOneDecisionProvider::new(
            "profile",
            "jev-test",
            "https://example.invalid/systemone",
            crate::AuthStyle::Bearer,
            Arc::new(TestLease),
            transport,
            Duration::from_millis(500),
        )
    }

    fn success_response(body_json: &str, usage: bool) -> serde_json::Value {
        let body: serde_json::Value = serde_json::from_str(body_json).expect("body");
        let mut answers = serde_json::Map::new();
        for key in body["questions"].as_object().expect("questions").keys() {
            let id = key.strip_prefix("candidate_").expect("prefix");
            let score = id.parse::<i64>().expect("id") as f64 / 100.0;
            answers.insert(
                key.clone(),
                serde_json::json!({"type": "noul", "noul": score}),
            );
        }
        let mut response = serde_json::json!({"answers": answers});
        if usage {
            response["usage"] =
                serde_json::json!({"input_tokens": 10, "output_tokens": 2});
        }
        response
    }

    fn fast_policy(concurrency: usize) -> ScoringPolicy {
        ScoringPolicy {
            concurrency,
            retry_count: 3,
            retry_base: Duration::ZERO,
            retry_max: Duration::ZERO,
            total_deadline: Duration::from_secs(5),
        }
    }

    struct RetryTransport {
        calls: AtomicUsize,
    }

    impl DecisionTransport for RetryTransport {
        fn call(
            &self,
            _endpoint: &str,
            _auth: &crate::TransportAuth,
            body_json: &str,
            _cancel: &fluxdb_core::CancelFlag,
            _timeout: Duration,
        ) -> Result<serde_json::Value, DecisionProtocolError> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                return Err(DecisionProtocolError::HttpStatus(503));
            }
            Ok(success_response(body_json, true))
        }
    }

    #[test]
    fn retries_transient_failure_and_records_usage() {
        let transport = Arc::new(RetryTransport {
            calls: AtomicUsize::new(0),
        });
        let provider = provider(transport.clone());
        let outcome = provider
            .score_relevance_with_policy(
                "query",
                &[candidate(1), candidate(2)],
                &[],
                &fluxdb_core::CancelFlag::new(),
                fast_policy(2),
            )
            .expect("score");
        assert_eq!(transport.calls.load(Ordering::SeqCst), 2);
        assert_eq!(outcome.scores, vec![(1, 0.01), (2, 0.02)]);
        assert_eq!(
            outcome.usage,
            Some(Usage {
                input_tokens: 10,
                output_tokens: 2,
                cached_input_tokens: 0,
            })
        );
    }

    struct SplitTransport {
        calls: AtomicUsize,
    }

    impl DecisionTransport for SplitTransport {
        fn call(
            &self,
            _endpoint: &str,
            _auth: &crate::TransportAuth,
            body_json: &str,
            _cancel: &fluxdb_core::CancelFlag,
            _timeout: Duration,
        ) -> Result<serde_json::Value, DecisionProtocolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let body: serde_json::Value = serde_json::from_str(body_json).expect("body");
            if body["questions"].as_object().expect("questions").len() > 1 {
                return Err(DecisionProtocolError::HttpStatusDetail {
                    status: 400,
                    detail: "too many questions, at most 1 per request".into(),
                });
            }
            Ok(success_response(body_json, true))
        }
    }

    #[test]
    fn splits_batches_rejected_for_batch_limit() {
        let transport = Arc::new(SplitTransport {
            calls: AtomicUsize::new(0),
        });
        let provider = provider(transport.clone());
        let outcome = provider
            .score_relevance_with_policy(
                "query",
                &[candidate(1), candidate(2), candidate(3)],
                &[],
                &fluxdb_core::CancelFlag::new(),
                fast_policy(1),
            )
            .expect("score");
        assert_eq!(outcome.scores, vec![(1, 0.01), (2, 0.02), (3, 0.03)]);
        // 3 个候选 → 2 (被拒) → [1] + [2,3] (被拒) → [2] + [3]
        assert_eq!(transport.calls.load(Ordering::SeqCst), 5);
    }

    struct ConcurrentTransport {
        active: AtomicUsize,
        max_active: AtomicUsize,
    }

    impl DecisionTransport for ConcurrentTransport {
        fn call(
            &self,
            _endpoint: &str,
            _auth: &crate::TransportAuth,
            body_json: &str,
            _cancel: &fluxdb_core::CancelFlag,
            _timeout: Duration,
        ) -> Result<serde_json::Value, DecisionProtocolError> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active.fetch_max(active, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(100));
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(success_response(body_json, true))
        }
    }

    #[test]
    fn scores_batches_concurrently_and_sums_usage() {
        let transport = Arc::new(ConcurrentTransport {
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
        });
        let provider = provider(transport.clone());
        let candidates: Vec<_> = (1..=17).map(candidate).collect();
        let outcome = provider
            .score_relevance_with_policy(
                "query",
                &candidates,
                &[],
                &fluxdb_core::CancelFlag::new(),
                fast_policy(2),
            )
            .expect("score");
        assert_eq!(outcome.scores.len(), 17);
        assert!(
            transport.max_active.load(Ordering::SeqCst) >= 2,
            "两个批次应并发发送"
        );
        assert_eq!(
            outcome.usage,
            Some(Usage {
                input_tokens: 20,
                output_tokens: 4,
                cached_input_tokens: 0,
            })
        );
    }

    struct BlockingTransport {
        entered: Arc<AtomicBool>,
    }

    impl DecisionTransport for BlockingTransport {
        fn call(
            &self,
            _endpoint: &str,
            _auth: &crate::TransportAuth,
            _body_json: &str,
            _cancel: &fluxdb_core::CancelFlag,
            _timeout: Duration,
        ) -> Result<serde_json::Value, DecisionProtocolError> {
            self.entered.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(800));
            Err(DecisionProtocolError::Network)
        }
    }

    #[test]
    fn cancellation_returns_while_request_is_in_flight() {
        let entered = Arc::new(AtomicBool::new(false));
        let provider = provider(Arc::new(BlockingTransport {
            entered: Arc::clone(&entered),
        }));
        let cancel = fluxdb_core::CancelFlag::new();
        let started = Instant::now();
        let worker = std::thread::spawn({
            let cancel = cancel.clone();
            move || {
                provider.score_relevance_with_policy(
                    "query",
                    &[candidate(1)],
                    &[],
                    &cancel,
                    fast_policy(1),
                )
            }
        });
        let wait_started = Instant::now();
        while !entered.load(Ordering::SeqCst) && wait_started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(entered.load(Ordering::SeqCst), "请求应已开始");
        cancel.request();
        let error = worker
            .join()
            .expect("join")
            .expect_err("cancelled");
        assert_eq!(error.kind, fluxdb_core::ErrorKind::Cancelled);
        assert!(
            started.elapsed() < Duration::from_millis(700),
            "取消应在阻塞请求结束前返回"
        );
    }
}
