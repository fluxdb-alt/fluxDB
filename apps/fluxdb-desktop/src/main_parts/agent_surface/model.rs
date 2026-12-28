// 语义界面基础模型：共享组件与能力投影都只产出这些结构，不感知 UI Pilot 协议细节。

use fluxdb_app::{CandidateEffect, ObjectRef};
use fluxdb_core::ToolRisk;

/// 共享组件在单次渲染中登记的稳定语义引用。
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementId(pub String);

/// 与具体页面无关的控件角色；页面自定义区域归入 `Section`/`Custom`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SemanticRole {
    Button,
    Input,
    Switch,
    Tab,
    Select,
    ListItem,
    Dialog,
    Table,
    Section,
    Pager,
}

impl SemanticRole {
    pub fn code(&self) -> &str {
        match self {
            Self::Button => "button",
            Self::Input => "input",
            Self::Switch => "switch",
            Self::Tab => "tab",
            Self::Select => "select",
            Self::ListItem => "list_item",
            Self::Dialog => "dialog",
            Self::Table => "table",
            Self::Section => "section",
            Self::Pager => "pager",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SemanticState {
    pub enabled: bool,
    pub selected: bool,
    pub checked: Option<bool>,
    pub expanded: Option<bool>,
    pub readonly: bool,
    pub loading: bool,
}

impl SemanticState {
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }
}

/// 组件标记；hidden/secret 会阻止进入发布物，confirm 用于动作审批提示。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SemanticMarks {
    pub hidden: bool,
    pub secret: bool,
    pub confirm: Option<String>,
}

// 共享组件标记构造器供页面迁移时声明 hidden/secret/confirm 使用。
#[allow(dead_code)]
impl SemanticMarks {
    /// 节点不进入快照、目标与候选。
    pub fn hidden() -> Self {
        Self {
            hidden: true,
            ..Self::default()
        }
    }

    /// 节点值不进入状态或候选，动作固定参数同样剥离。
    pub fn secret() -> Self {
        Self {
            secret: true,
            ..Self::default()
        }
    }

    /// 节点动作需要人工审批，并展示该提示文本。
    pub fn confirm(text: impl Into<String>) -> Self {
        Self {
            confirm: Some(text.into()),
            ..Self::default()
        }
    }

    /// 合并外层区域标记与内层组件标记：hidden/secret 取或（父级不可被子级解除），
    /// confirm 保留双方非空文本并去重后按外层到内层以中文分号连接。
    pub fn inherit(outer: &Self, inner: &Self) -> Self {
        let mut parts: Vec<&str> = Vec::new();
        for text in [outer.confirm.as_deref(), inner.confirm.as_deref()]
            .into_iter()
            .flatten()
        {
            let text = text.trim();
            if !text.is_empty() && !parts.contains(&text) {
                parts.push(text);
            }
        }
        Self {
            hidden: outer.hidden || inner.hidden,
            secret: outer.secret || inner.secret,
            confirm: (!parts.is_empty()).then(|| parts.join("；")),
        }
    }
}

/// 组件公开的动作；变更语义由组件 API 定义，不依赖点击事件反射。
#[derive(Clone, Debug, PartialEq)]
pub struct ActionDescriptor {
    pub op: String,
    pub title: String,
    pub args: serde_json::Value,
    pub args_schema: serde_json::Value,
    pub effect: CandidateEffect,
    pub risk: ToolRisk,
    pub object: Option<ObjectRef>,
    pub confirm: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SemanticNode {
    pub id: ElementId,
    pub role: SemanticRole,
    pub label: String,
    pub section: Option<String>,
    pub value: Option<String>,
    pub state: SemanticState,
    pub actions: Vec<ActionDescriptor>,
    pub marks: SemanticMarks,
}

impl SemanticNode {
    pub fn new(id: impl Into<String>, role: SemanticRole, label: impl Into<String>) -> Self {
        Self {
            id: ElementId(id.into()),
            role,
            label: label.into(),
            section: None,
            value: None,
            state: SemanticState::enabled(),
            actions: Vec::new(),
            marks: SemanticMarks::default(),
        }
    }
}
