// 目标解析：把用户说的表/对象名解析成结构化 ObjectRef；多连接同名时停下来消歧。
//
// 解析只基于已保存连接/对象元数据，不连接数据库、不读取凭据；写操作即使唯一命中，
// 审批卡仍展示完整路径；多命中绝不自动选择。

use std::collections::BTreeMap;

use super::protocol::ObjectRef;

/// 会话内绑定上限：单会话只会消歧少量对象，超出时按名字有序淘汰最早项，防止无限增长。
const MAX_SESSION_BINDINGS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Unique {
        target: ObjectRef,
    },
    Ambiguous {
        name: String,
        candidates: Vec<ObjectRef>,
    },
    NotFound {
        name: String,
    },
}

impl Resolution {
    /// 对外回执/日志使用的结构化摘要；不包含凭据，只含完整对象路径与候选。
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Resolution::Unique { target } => serde_json::json!({
                "status": "unique",
                "target": target,
                "path": target.display_path(),
            }),
            Resolution::Ambiguous { name, candidates } => serde_json::json!({
                "status": "ambiguous",
                "name": name,
                "candidates": candidates,
                "candidate_paths": candidates.iter().map(ObjectRef::display_path).collect::<Vec<_>>(),
            }),
            Resolution::NotFound { name } => serde_json::json!({
                "status": "not_found",
                "name": name,
            }),
        }
    }
}

#[derive(Default)]
pub struct TargetResolver {
    /// 会话内绑定：用户消歧后的名字 → 完整对象路径；新会话清空。
    bindings: BTreeMap<String, ObjectRef>,
}

impl TargetResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bind(&mut self, name: &str, object: ObjectRef) {
        let key = normalize(name);
        if !self.bindings.contains_key(&key)
            && self.bindings.len() >= MAX_SESSION_BINDINGS
            && let Some(oldest) = self.bindings.keys().next().cloned()
        {
            self.bindings.remove(&oldest);
        }
        self.bindings.insert(key, object);
    }

    /// 新会话/切换会话时清空；绑定只在内存中，不落盘、不含凭据。
    pub fn clear(&mut self) {
        self.bindings.clear();
    }

    pub fn binding(&self, name: &str) -> Option<&ObjectRef> {
        self.bindings.get(&normalize(name))
    }

    /// 可选限定：用户显式说了连接/库/schema/类型时先过滤，再判定是否仍歧义。
    pub fn resolve_scoped(
        &self,
        name: &str,
        known: &[ObjectRef],
        connection: Option<&str>,
        database: Option<&str>,
    ) -> Resolution {
        let needle = normalize(name);
        if needle.is_empty() {
            return Resolution::NotFound {
                name: name.to_string(),
            };
        }
        if connection.is_none()
            && database.is_none()
            && let Some(bound) = self.bindings.get(&needle)
        {
            return Resolution::Unique {
                target: bound.clone(),
            };
        }
        let mut matches: Vec<ObjectRef> = known
            .iter()
            .filter(|item| normalize(&item.object) == needle)
            .filter(|item| {
                connection.is_none_or(|wanted| item.connection_id.eq_ignore_ascii_case(wanted))
            })
            .filter(|item| {
                database.is_none_or(|wanted| {
                    item.database
                        .as_deref()
                        .is_some_and(|value| value.eq_ignore_ascii_case(wanted))
                })
            })
            .cloned()
            .collect();
        matches.sort();
        matches.dedup();
        match matches.len() {
            0 => Resolution::NotFound {
                name: name.to_string(),
            },
            1 => Resolution::Unique {
                target: matches.remove(0),
            },
            _ => Resolution::Ambiguous {
                name: name.to_string(),
                candidates: matches,
            },
        }
    }

    pub fn resolve(&self, name: &str, known: &[ObjectRef]) -> Resolution {
        self.resolve_scoped(name, known, None, None)
    }
}

fn normalize(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(connection: &str, database: &str, name: &str) -> ObjectRef {
        ObjectRef {
            connection_id: connection.into(),
            database: Some(database.into()),
            schema: None,
            object: name.into(),
        }
    }

    #[test]
    fn duplicate_table_names_across_connections_are_ambiguous() {
        let known = vec![
            object("shop", "shop_db", "orders"),
            object("archive", "archive_db", "orders"),
        ];
        let resolver = TargetResolver::new();
        let Resolution::Ambiguous { candidates, .. } = resolver.resolve("orders", &known) else {
            panic!("同名跨连接必须判为歧义");
        };
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|c| c.object == "orders"));
    }

    #[test]
    fn explicit_scope_and_session_binding_make_target_unique() {
        let known = vec![
            object("shop", "shop_db", "orders"),
            object("archive", "archive_db", "orders"),
        ];
        let mut resolver = TargetResolver::new();
        let Resolution::Unique { target: found } =
            resolver.resolve_scoped("orders", &known, Some("shop"), None)
        else {
            panic!("显式连接应消除歧义");
        };
        assert_eq!(found.connection_id, "shop");

        resolver.bind("orders", found);
        let Resolution::Unique { target: bound } = resolver.resolve("ORDERS", &known) else {
            panic!("当前会话绑定应生效");
        };
        assert_eq!(bound.connection_id, "shop");
    }

    #[test]
    fn explicit_database_scope_filters_even_with_session_binding() {
        let known = vec![
            object("shop", "shop_db", "orders"),
            object("shop", "archive_db", "orders"),
        ];
        let mut resolver = TargetResolver::new();
        resolver.bind("orders", known[0].clone());
        let Resolution::Unique { target } =
            resolver.resolve_scoped("orders", &known, None, Some("archive_db"))
        else {
            panic!("显式库限定不能被会话绑定绕过");
        };
        assert_eq!(target.database.as_deref(), Some("archive_db"));
        resolver.clear();
        assert!(resolver.binding("orders").is_none());
    }

    #[test]
    fn unknown_name_does_not_guess() {
        let resolver = TargetResolver::new();
        assert_eq!(
            resolver.resolve("missing", &[object("shop", "shop_db", "orders")]),
            Resolution::NotFound {
                name: "missing".into()
            }
        );
    }
}
