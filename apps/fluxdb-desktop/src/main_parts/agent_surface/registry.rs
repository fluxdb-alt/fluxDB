// 能力注册表：每个业务能力独立声明作用域、语义投影与执行映射，页面不引用它。

use std::cell::RefCell;
use std::rc::Rc;

use fluxdb_app::{AppCommand, AppEvent, PageKind, ReceiptOutcome, TabId, TabState};
use gpui::{App, Context, Window};

use crate::NavicatMain;

use super::frame::{SurfaceProjection, SurfaceScope};

pub struct SurfaceRead<'a> {
    pub app: &'a NavicatMain,
    pub tab: &'a TabState,
    /// 读取仅存于 GPUI Entity 中的页面状态（如终端 grid/transcript）。
    pub cx: &'a App,
}

#[derive(Clone, Debug)]
pub struct CapabilityAction {
    pub op: String,
    pub args: serde_json::Value,
    /// 共享组件动作对应的元素标识；业务能力动作可为空。
    pub element: Option<super::model::ElementId>,
}

pub struct ActionContext<'a, 'ctx> {
    pub app: &'a mut NavicatMain,
    pub window: &'a mut Window,
    pub cx: &'a mut Context<'ctx, NavicatMain>,
    pub tab_id: TabId,
    pub page_kind: PageKind,
    pub source: super::change::ChangeSource,
}

impl ActionContext<'_, '_> {
    pub fn dispatch(&mut self, command: AppCommand) -> AppEvent {
        // 与桌面端统一入口一致，经 dispatcher 的 `UiIntent::Dispatch` 分支执行。
        let dispatcher = super::intent::IntentDispatcher::new(self.source.clone());
        match dispatcher.dispatch(super::intent::UiIntent::Dispatch(Box::new(command)), self) {
            super::intent::IntentOutcome::Event(event) => *event,
            _ => unreachable!("Dispatch intent 总是返回 AppEvent"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityResult {
    pub outcome: ReceiptOutcome,
    pub detail: String,
    /// 成功后需要把新的前台页面写回回执的 `page_after`。
    pub navigates: bool,
}

impl CapabilityResult {
    pub fn ok(detail: impl Into<String>) -> Self {
        Self {
            outcome: ReceiptOutcome::Ok,
            detail: detail.into(),
            navigates: false,
        }
    }

    pub fn navigation(detail: impl Into<String>) -> Self {
        Self {
            outcome: ReceiptOutcome::Ok,
            detail: detail.into(),
            navigates: true,
        }
    }

    pub fn rejected(detail: impl Into<String>) -> Self {
        Self {
            outcome: ReceiptOutcome::Rejected,
            detail: detail.into(),
            navigates: false,
        }
    }
}

pub trait Capability {
    /// 当前标签页是否由该能力提供语义作用域。
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope>;

    fn supports(&self, surface: &SurfaceRead<'_>) -> bool {
        self.scope(surface).is_some()
    }

    /// 不声明页面作用域、但需随当前页挂载的通用能力（如共享组件动作）。
    fn always_available(&self) -> bool {
        false
    }

    /// 只读投影：补充业务语义节点与有界状态，不得触发 IO 或写操作。
    fn project(&self, surface: &SurfaceRead<'_>, scope: &SurfaceScope, out: &mut SurfaceProjection);

    fn handles(&self, op: &str, page_kind: PageKind) -> bool;

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult;
}

pub struct CapabilityRegistry {
    /// 已注册但当前作用域未挂载的能力；离开页面或切换作用域时回收到这里。
    available: RefCell<Vec<Rc<dyn Capability>>>,
    /// 当前页面作用域挂载的能力；投影与执行只读取这份集合。
    mounted: RefCell<Vec<Rc<dyn Capability>>>,
    /// 当前挂载的页面作用域；未进入页面时能力不参与投影与执行。
    mounted_scope: RefCell<Option<SurfaceScope>>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self {
            available: RefCell::new(Vec::new()),
            mounted: RefCell::new(Vec::new()),
            mounted_scope: RefCell::new(None),
        }
    }

    /// 显式注册能力；应用启动时由组合根一次性装配，不在每次发布时重建静态表。
    pub fn register(&mut self, capability: impl Capability + 'static) -> &mut Self {
        self.available.get_mut().push(Rc::new(capability));
        self
    }

    pub fn builtin() -> Self {
        let mut registry = Self::new();
        registry
            .register(super::capabilities::BackupListCapability)
            .register(super::capabilities::ComponentCapability)
            .register(super::capabilities::CreateTableCapability)
            .register(super::capabilities::ObjectListCapability)
            .register(super::capabilities::MongoCapability)
            .register(super::capabilities::MongoServerPanelCapability)
            .register(super::capabilities::MongoWorkbenchCapability)
            .register(super::capabilities::DataTableCapability)
            .register(super::capabilities::ErDiagramCapability)
            .register(super::capabilities::HttpRequestCapability)
            .register(super::capabilities::KnowledgeCapability)
            .register(super::capabilities::SqlEditorCapability)
            .register(super::capabilities::RedisAddKeyCapability)
            .register(super::capabilities::RedisBrowserCapability)
            .register(super::capabilities::RedisKeyDetailCapability)
            .register(super::capabilities::RedisPubSubCapability)
            .register(super::capabilities::RedisServerPanelCapability)
            .register(super::capabilities::RedisWorkbenchCapability)
            .register(super::capabilities::ServerPanelCapability)
            .register(super::capabilities::SettingsCapability)
            .register(super::capabilities::TerminalCapability)
            .register(super::capabilities::UserAdminCapability)
            .register(super::capabilities::WebSocketCapability);
        registry
    }

    /// 进入当前页面作用域：只挂载支持该页面的能力，其余回收到未挂载集合。
    /// 无页面作用域时保持全部未挂载，避免旧页面能力残留。
    pub fn enter_scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let scope = self.current_scope(surface);
        self.leave_scope();
        let scope = scope?;
        let mut available = self.available.borrow_mut();
        let mut pending = std::mem::take(&mut *available);
        let mut mounted = Vec::new();
        for capability in pending.drain(..) {
            if capability.always_available() || capability.supports(surface) {
                mounted.push(capability);
            } else {
                available.push(capability);
            }
        }
        *self.mounted.borrow_mut() = mounted;
        *self.mounted_scope.borrow_mut() = Some(scope.clone());
        Some(scope)
    }

    /// 离开页面/清空当前作用域：注销活动能力，后续投影与动作执行均被拒绝。
    pub fn leave_scope(&self) {
        if let Some(scope) = self.mounted_scope.borrow_mut().take() {
            let _ = scope;
            let mut available = self.available.borrow_mut();
            available.append(&mut self.mounted.borrow_mut());
        }
    }

    pub fn mounted_scope(&self) -> Option<SurfaceScope> {
        self.mounted_scope.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn mount_scope_for_test(&self, scope: SurfaceScope) {
        *self.mounted.borrow_mut() = std::mem::take(&mut *self.available.borrow_mut());
        *self.mounted_scope.borrow_mut() = Some(scope);
    }

    pub fn current_scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        if let Some(scope) = self
            .mounted
            .borrow()
            .iter()
            .find_map(|capability| capability.scope(surface))
        {
            return Some(scope);
        }
        self.available
            .borrow()
            .iter()
            .find_map(|capability| capability.scope(surface))
    }

    pub fn project(&self, surface: &SurfaceRead<'_>, scope: &SurfaceScope) -> SurfaceProjection {
        let mounted = self.mounted_scope.borrow();
        if !mounted
            .as_ref()
            .is_some_and(|active| active.page == scope.page && active.kind == scope.kind)
        {
            return SurfaceProjection::default();
        }
        let mut projection = SurfaceProjection::default();
        for capability in self.mounted.borrow().iter() {
            if capability.supports(surface) {
                capability.project(surface, scope, &mut projection);
            }
        }
        projection
    }

    pub fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let mounted = self.mounted_scope.borrow().clone();
        let Some(scope) = mounted else {
            return CapabilityResult::rejected("当前页面无已挂载能力");
        };
        if scope.kind != ctx.page_kind {
            return CapabilityResult::rejected("当前页面无已挂载能力");
        }
        let capability = self
            .mounted
            .borrow()
            .iter()
            .find(|capability| capability.handles(&action.op, ctx.page_kind))
            .cloned();
        let Some(capability) = capability else {
            return CapabilityResult::rejected("该动作当前页不支持");
        };
        // 变更来源由 IntentDispatcher 统一设置，能力与共享组件处理器直接读取同一上下文。
        capability.invoke(action, ctx)
    }
}
