// 动作校验：模型输出必须落在最新候选表内、revision 一致、参数通过 schema。
//
// 任何一项失败都不执行，也不做猜测性修正；对应参考实现的 `validate_choice`
// 与 StalePage 语义。

use super::protocol::{
    ActionId, CandidateId, PageAction, PageCandidate, PagePublication, PageRevision,
};

#[derive(Clone, Debug, PartialEq)]
pub struct PageDecision {
    pub candidate_id: CandidateId,
    pub args: serde_json::Value,
    pub confidence: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PilotError {
    StaleRevision {
        expected: PageRevision,
        latest: PageRevision,
    },
    UnknownCandidate(CandidateId),
    InvalidTarget(String),
    InvalidArgs(String),
    InvalidDecision(String),
    BudgetExhausted,
    NoProgress,
    Unavailable(String),
    Cancelled,
}

impl std::fmt::Display for PilotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleRevision { expected, latest } => {
                write!(
                    f,
                    "页面已变化（期望 revision {}，最新 {}）",
                    expected.0, latest.0
                )
            }
            Self::UnknownCandidate(id) => write!(f, "候选不在当前页面: {}", id.0),
            Self::InvalidTarget(reason) => write!(f, "目标无效: {reason}"),
            Self::InvalidArgs(reason) => write!(f, "参数无效: {reason}"),
            Self::InvalidDecision(reason) => write!(f, "决策响应无效: {reason}"),
            Self::BudgetExhausted => f.write_str("页面操控预算已用尽"),
            Self::NoProgress => f.write_str("连续多次操作后页面无变化"),
            Self::Unavailable(reason) => write!(f, "界面操控不可用: {reason}"),
            Self::Cancelled => f.write_str("已停止"),
        }
    }
}

impl std::error::Error for PilotError {}

pub fn merged_args(
    candidate: &PageCandidate,
    extra: &serde_json::Value,
) -> Result<serde_json::Value, PilotError> {
    let has_extra = match extra {
        serde_json::Value::Null => false,
        serde_json::Value::Object(map) => !map.is_empty(),
        _ => return Err(PilotError::InvalidArgs("参数必须是对象".into())),
    };
    let schema_empty = candidate.args_schema.is_null()
        || candidate
            .args_schema
            .as_object()
            .is_some_and(|m| m.is_empty());
    if has_extra && schema_empty {
        return Err(PilotError::InvalidArgs("该候选不接受额外参数".into()));
    }
    let mut merged = serde_json::Map::new();
    match &candidate.args {
        serde_json::Value::Null => {}
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                merged.insert(key.clone(), value.clone());
            }
        }
        _ => return Err(PilotError::InvalidArgs("候选固定参数必须是对象".into())),
    }
    if let serde_json::Value::Object(map) = extra {
        for (key, value) in map {
            if merged.insert(key.clone(), value.clone()).is_some() {
                return Err(PilotError::InvalidArgs("参数不得覆盖候选固定值".into()));
            }
        }
    }
    let value = serde_json::Value::Object(merged);
    if !schema_empty {
        crate::validate_schema(&candidate.args_schema, &value).map_err(PilotError::InvalidArgs)?;
    }
    Ok(value)
}

/// 把决策转成代码权威动作；只接受发布里真实存在的候选与目标。
pub fn validate_decision(
    publication: &PagePublication,
    latest_revision: PageRevision,
    decision: &PageDecision,
    action_id: ActionId,
) -> Result<PageAction, PilotError> {
    if publication.revision != latest_revision {
        return Err(PilotError::StaleRevision {
            expected: latest_revision,
            latest: publication.revision,
        });
    }
    let candidate = publication
        .candidate(&decision.candidate_id)
        .ok_or_else(|| PilotError::UnknownCandidate(decision.candidate_id.clone()))?;
    if let Some(target) = candidate.target.as_ref()
        && !publication.targets.contains_key(target)
    {
        return Err(PilotError::InvalidTarget(format!(
            "候选引用的目标不存在: {}",
            target.0
        )));
    }
    let args = merged_args(candidate, &decision.args)?;
    Ok(PageAction {
        action_id,
        page: publication.page.clone(),
        expected_revision: publication.revision,
        candidate_id: candidate.id.clone(),
        args,
    })
}

pub fn is_control_op(op: &str) -> bool {
    matches!(op, "reobserve" | "ask_user" | "blocked" | "query" | "done")
}

/// `query` 控制候选的默认/最大返回条数与文本上限。
pub const DEFAULT_QUERY_LIMIT: usize = 20;
pub const MAX_QUERY_LIMIT: usize = 50;
pub const MAX_QUERY_TEXT_CHARS: usize = 200;

/// 解析并校验 `query` 控制候选的合并参数；只接受 `text` 与可选 `limit`。
pub fn parse_query_args(args: &serde_json::Value) -> Result<(String, usize), String> {
    let object = args
        .as_object()
        .ok_or_else(|| "query 参数必须是对象".to_string())?;
    if let Some(extra) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "text" | "limit"))
    {
        return Err(format!("query 不接受字段: {extra}"));
    }
    let text = object
        .get("text")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "query 缺少 text".to_string())?
        .trim();
    if text.is_empty() {
        return Err("query 文本不能为空".into());
    }
    if text.chars().count() > MAX_QUERY_TEXT_CHARS {
        return Err(format!("query 文本超过 {MAX_QUERY_TEXT_CHARS} 字符"));
    }
    let limit = match object.get("limit") {
        None | Some(serde_json::Value::Null) => DEFAULT_QUERY_LIMIT,
        Some(value) => {
            let value = value
                .as_i64()
                .ok_or_else(|| "query limit 必须是整数".to_string())?;
            if !(1..=MAX_QUERY_LIMIT as i64).contains(&value) {
                return Err(format!("query limit 必须在 1..={MAX_QUERY_LIMIT}"));
            }
            value as usize
        }
    };
    Ok((text.to_string(), limit))
}

/// 校验 choice 响应（供 Jev decisions 适配）：概率有限且在 [0,1]、和为 1、
/// 选中项必须是最大概率项。返回选中 id 与置信度。
pub fn validate_choice_answer(
    choices: &[String],
    answer_choice: &str,
    probabilities: &std::collections::BTreeMap<String, f64>,
) -> Result<f32, PilotError> {
    if choices.iter().all(|id| id != answer_choice) {
        return Err(PilotError::InvalidDecision("choice 不在候选集内".into()));
    }
    if probabilities
        .keys()
        .any(|id| !choices.iter().any(|choice| choice == id))
    {
        return Err(PilotError::InvalidDecision(
            "概率表包含候选集之外的 ID".into(),
        ));
    }
    let Some(&selected) = probabilities.get(answer_choice) else {
        return Err(PilotError::InvalidDecision("缺少选中项概率".into()));
    };
    let mut sum = 0.0;
    let mut max = f64::MIN;
    for value in probabilities.values() {
        if !value.is_finite() || !(0.0..=1.0).contains(value) {
            return Err(PilotError::InvalidDecision(
                "概率必须是 [0,1] 有限数".into(),
            ));
        }
        sum += value;
        if *value > max {
            max = *value;
        }
    }
    if !probabilities.is_empty() && (sum - 1.0).abs() >= 0.02 {
        return Err(PilotError::InvalidDecision("概率和必须接近 1".into()));
    }
    if selected < max - 1e-6 {
        return Err(PilotError::InvalidDecision(
            "选中项不是概率最大的候选".into(),
        ));
    }
    Ok(selected as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_pilot::protocol::{
        CandidateEffect, PageId, PageKind, PageSnapshot, PageTarget, PageTargetId,
    };
    use std::collections::BTreeMap;

    fn publication() -> PagePublication {
        let candidate = PageCandidate {
            id: CandidateId("set_filter#1".into()),
            op: "set_filter".into(),
            title: "设筛选".into(),
            target: Some(PageTargetId("filter-bar".into())),
            args: serde_json::json!({"field": "amount"}),
            args_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["field", "op"],
                "properties": {
                    "field": {"type": "string", "enum": ["amount"]},
                    "op": {"type": "string", "enum": ["gt", "eq"]},
                    "value": {"type": "string"}
                }
            }),
            effect: CandidateEffect::LocalUiMutation,
            risk: fluxdb_core::ToolRisk::Read,
            requires_approval: false,
            object: None,
        };
        let mut targets = BTreeMap::new();
        targets.insert(
            PageTargetId("filter-bar".into()),
            PageTarget {
                id: PageTargetId("filter-bar".into()),
                label: "筛选栏".into(),
                object: None,
            },
        );
        PagePublication {
            page: PageId::new("data:orders"),
            kind: PageKind::DataTable,
            revision: PageRevision(7),
            snapshot: PageSnapshot {
                page: PageId::new("data:orders"),
                kind: PageKind::DataTable,
                title: "orders".into(),
                revision: PageRevision(7),
                busy: false,
                state: serde_json::json!({"rows": 7}),
            },
            targets,
            candidates: vec![candidate],
            truncated: false,
        }
    }

    #[test]
    fn valid_candidate_with_schema_passes() {
        let publication = publication();
        let action = validate_decision(
            &publication,
            PageRevision(7),
            &PageDecision {
                candidate_id: CandidateId("set_filter#1".into()),
                args: serde_json::json!({"op": "gt", "value": "1000"}),
                confidence: Some(0.9),
            },
            ActionId("a1".into()),
        );
        assert!(action.is_ok(), "{action:?}");
        let action = action.expect("action");
        assert_eq!(action.expected_revision, PageRevision(7));
        assert_eq!(action.args["field"], "amount");
    }

    #[test]
    fn unknown_candidate_stale_revision_and_bad_args_are_rejected() {
        let publication = publication();
        let stale = validate_decision(
            &publication,
            PageRevision(8),
            &PageDecision {
                candidate_id: CandidateId("set_filter#1".into()),
                args: serde_json::Value::Null,
                confidence: None,
            },
            ActionId("a1".into()),
        );
        assert!(matches!(stale, Err(PilotError::StaleRevision { .. })));

        let unknown = validate_decision(
            &publication,
            PageRevision(7),
            &PageDecision {
                candidate_id: CandidateId("drop_table".into()),
                args: serde_json::Value::Null,
                confidence: None,
            },
            ActionId("a2".into()),
        );
        assert!(matches!(unknown, Err(PilotError::UnknownCandidate(_))));

        let bad_args = validate_decision(
            &publication,
            PageRevision(7),
            &PageDecision {
                candidate_id: CandidateId("set_filter#1".into()),
                args: serde_json::json!({"op": "hack"}),
                confidence: None,
            },
            ActionId("a3".into()),
        );
        assert!(matches!(bad_args, Err(PilotError::InvalidArgs(_))));

        let override_fixed = validate_decision(
            &publication,
            PageRevision(7),
            &PageDecision {
                candidate_id: CandidateId("set_filter#1".into()),
                args: serde_json::json!({"field": "status"}),
                confidence: None,
            },
            ActionId("a4".into()),
        );
        assert!(matches!(override_fixed, Err(PilotError::InvalidArgs(_))));
    }

    #[test]
    fn jev_choice_validation_rejects_non_max_and_bad_sum() {
        let choices = vec!["c1".to_string(), "c2".to_string()];
        let mut probs = BTreeMap::new();
        probs.insert("c1".into(), 0.4);
        probs.insert("c2".into(), 0.6);
        assert!(validate_choice_answer(&choices, "c1", &probs).is_err());
        assert!(validate_choice_answer(&choices, "c2", &probs).is_ok());

        probs.insert("c1".into(), 0.7);
        assert!(validate_choice_answer(&choices, "c2", &probs).is_err());

        let mut bad = BTreeMap::new();
        bad.insert("c1".into(), 1.5);
        assert!(validate_choice_answer(&choices, "c1", &bad).is_err());
    }
}
