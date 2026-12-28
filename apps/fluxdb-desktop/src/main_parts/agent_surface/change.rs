// 变更来源：人工点击与 Agent 动作共用同一处理器，但来源可被处理器查询并显式拒绝。

use std::cell::RefCell;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeSource {
    Human,
    Agent { action_id: String },
    System,
}

impl ChangeSource {
    pub fn is_agent(&self) -> bool {
        matches!(self, Self::Agent { .. })
    }
}

/// 当前处理器看到的变更上下文；只承载来源，不把 UI 状态复制进协议。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeContext {
    source: ChangeSource,
}

impl ChangeContext {
    pub fn new(source: ChangeSource) -> Self {
        Self { source }
    }

    pub fn source(&self) -> &ChangeSource {
        &self.source
    }

    pub fn is_agent(&self) -> bool {
        self.source().is_agent()
    }

    /// 处理器可调用此方法拒绝 Agent 变更；人工与系统调用不受影响。
    pub fn reject_agent(&self) -> Result<(), AgentChangeRejected> {
        if self.is_agent() {
            Err(AgentChangeRejected)
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentChangeRejected;

impl std::fmt::Display for AgentChangeRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("当前动作不允许由 Agent 直接修改")
    }
}

impl std::error::Error for AgentChangeRejected {}

thread_local! {
    static SOURCES: RefCell<Vec<ChangeSource>> = const { RefCell::new(Vec::new()) };
}

struct SourceGuard;

impl Drop for SourceGuard {
    fn drop(&mut self) {
        SOURCES.with(|sources| {
            sources.borrow_mut().pop();
        });
    }
}

/// 在一次处理器调用期间设置来源；支持嵌套，退出后恢复外层来源。
pub fn with_change_source<T>(source: ChangeSource, run: impl FnOnce() -> T) -> T {
    SOURCES.with(|sources| sources.borrow_mut().push(source));
    let _guard = SourceGuard;
    run()
}

/// 当前处理器来源；不在显式来源内时按系统变更处理，避免伪造 Agent 拒绝。
pub fn current_change_context() -> ChangeContext {
    SOURCES.with(|sources| {
        let source = sources
            .borrow()
            .last()
            .cloned()
            .unwrap_or(ChangeSource::System);
        ChangeContext::new(source)
    })
}

/// 供共享组件处理器直接调用：Agent 来源返回拒绝，人工/系统返回 Ok。
pub fn reject_agent_change() -> Result<(), AgentChangeRejected> {
    current_change_context().reject_agent()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_sources_restore_and_agent_can_be_rejected() {
        assert!(!current_change_context().is_agent());
        with_change_source(ChangeSource::Human, || {
            assert!(!current_change_context().is_agent());
            assert!(reject_agent_change().is_ok());
            with_change_source(
                ChangeSource::Agent {
                    action_id: "a1".into(),
                },
                || {
                    assert!(current_change_context().is_agent());
                    assert_eq!(reject_agent_change(), Err(AgentChangeRejected));
                },
            );
            assert!(!current_change_context().is_agent());
        });
        assert!(!current_change_context().is_agent());
    }
}
