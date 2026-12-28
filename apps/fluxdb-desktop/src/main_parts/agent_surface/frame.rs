// 单次渲染收集的语义帧；页面业务代码不读写这里，共享组件按渲染顺序登记节点。

use super::model::SemanticNode;

/// 能力投影 state 字段的脱敏声明；具体脱敏由统一 Policy 执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateRedaction {
    Url {
        max_chars: usize,
    },
    UrlText {
        max_chars: usize,
    },
    HeadersText {
        max_chars: usize,
    },
    HeadersList {
        max_items: usize,
        max_name_chars: usize,
        max_value_chars: usize,
    },
    Secret,
}

/// 一帧内组件节点与能力投影的合并结果；state 为页面级脱敏元数据。
#[derive(Clone, Debug, Default)]
pub struct SurfaceProjection {
    pub nodes: Vec<SemanticNode>,
    pub state: serde_json::Map<String, serde_json::Value>,
    pub state_redactions: Vec<(String, StateRedaction)>,
}

impl SurfaceProjection {
    pub fn redact_state(&mut self, path: &str, redaction: StateRedaction) {
        self.state_redactions.push((path.to_string(), redaction));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceScope {
    pub page: fluxdb_app::PageId,
    pub kind: fluxdb_app::PageKind,
    pub title: String,
    pub busy: bool,
}

#[derive(Clone, Debug)]
pub struct SurfaceFrame {
    scope: SurfaceScope,
    nodes: Vec<SemanticNode>,
}

impl SurfaceFrame {
    pub fn new(scope: SurfaceScope) -> Self {
        Self {
            scope,
            nodes: Vec::new(),
        }
    }

    /// 同一元素在一次渲染中只保留最后登记的一份，避免列表虚拟化重复项。
    pub fn record(&mut self, node: SemanticNode) {
        if let Some(existing) = self.nodes.iter_mut().find(|item| item.id == node.id) {
            *existing = node;
        } else {
            self.nodes.push(node);
        }
    }

    pub fn compose_with_state(
        &self,
        state: serde_json::Map<String, serde_json::Value>,
        revision: fluxdb_app::PageRevision,
    ) -> super::compose::ComposedSurface {
        super::compose::compose_with_state(&self.scope, &self.nodes, state, revision)
    }

    pub fn compose_with_projection(
        &self,
        projection: &SurfaceProjection,
        revision: fluxdb_app::PageRevision,
    ) -> super::compose::ComposedSurface {
        let mut state = projection.state.clone();
        super::policy::sanitize_state(&mut state, &projection.state_redactions);
        self.compose_with_state(state, revision)
    }
}
