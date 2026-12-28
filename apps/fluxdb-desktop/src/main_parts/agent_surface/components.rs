// 共享组件语义登记：组件在渲染帧内登记节点与统一处理器，人工点击与 Agent 动作走同一条路径。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use fluxdb_app::CandidateEffect;
use fluxdb_core::ToolRisk;
use gpui::{App, Context, Entity, EntityId, Global, InteractiveElement, SharedString, Window};
use gpui_component::Disableable;
use gpui_component::button::Button;
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::searchable_list::SearchableVec;
use gpui_component::select::{Select, SelectItem, SelectState};
use gpui_component::switch::Switch;
use gpui_component::tab::{Tab, TabBar};

use super::change::AgentChangeRejected;
use super::model::{ActionDescriptor, SemanticMarks, SemanticNode, SemanticRole};

pub type SurfaceHandler = Rc<
    dyn for<'a, 'b> Fn(
        &mut crate::NavicatMain,
        &'b serde_json::Value,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) -> Result<(), AgentChangeRejected>,
>;
pub type SurfaceHandlers = HashMap<String, SurfaceHandler>;
type SurfaceTabSelect = dyn for<'a> Fn(&mut crate::NavicatMain, usize, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static;

struct CapturedNode {
    node: SemanticNode,
    /// 登记时所在模态层 token；None 表示背景页节点。
    modal: Option<u64>,
}

#[derive(Default)]
struct Capture {
    active: bool,
    nodes: Vec<CapturedNode>,
    handlers: SurfaceHandlers,
    /// 当前渲染帧嵌套的区域标记栈（外层在前）；仅对本次捕获帧生效。
    regions: Vec<(u64, SemanticMarks)>,
    /// 当前嵌套的模态层栈；仅对本次捕获帧生效。
    modals: Vec<u64>,
    /// 本帧最后进入的模态层，即最上层模态；其外节点一律不生成候选。
    top_modal: Option<u64>,
    next_token: u64,
    had_modal: bool,
}

impl Capture {
    fn next_token(&mut self) -> u64 {
        self.next_token = self.next_token.max(1);
        let token = self.next_token;
        self.next_token = token.wrapping_add(1);
        token
    }
}

/// 单个视图渲染帧的捕获所有者；由 `SurfaceCaptureRoot` 持有并在绘制结束提交。
#[derive(Clone)]
pub struct SurfaceCapture {
    inner: Rc<RefCell<Capture>>,
}

impl SurfaceCapture {
    fn begin() -> Self {
        let capture = Capture {
            active: true,
            next_token: 1,
            ..Capture::default()
        };
        Self {
            inner: Rc::new(RefCell::new(capture)),
        }
    }

    fn push_region(&self, marks: SemanticMarks) -> Option<ScopeGuard> {
        let mut capture = self.inner.borrow_mut();
        if !capture.active {
            return None;
        }
        let token = capture.next_token();
        capture.regions.push((token, marks));
        Some(ScopeGuard::Region {
            capture: self.clone(),
            token,
        })
    }

    fn push_modal(&self) -> Option<ScopeGuard> {
        let mut capture = self.inner.borrow_mut();
        if !capture.active {
            return None;
        }
        let token = capture.next_token();
        capture.modals.push(token);
        capture.top_modal = Some(token);
        Some(ScopeGuard::Modal {
            capture: self.clone(),
            token,
        })
    }

    fn begin_modal_overlay(&self) {
        let mut capture = self.inner.borrow_mut();
        if !capture.active {
            return;
        }
        let token = capture.next_token();
        capture.modals.push(token);
        capture.top_modal = Some(token);
    }

    fn finish(&self) -> (Vec<SemanticNode>, SurfaceHandlers) {
        let mut capture = self.inner.borrow_mut();
        capture.active = false;
        capture.regions.clear();
        capture.modals.clear();
        let top_modal = capture.top_modal.take();
        capture.had_modal = top_modal.is_some();
        let captured = std::mem::take(&mut capture.nodes);
        let mut handlers = std::mem::take(&mut capture.handlers);
        let mut active_nodes = Vec::with_capacity(captured.len());
        let mut off_page_nodes = Vec::new();
        for captured in captured {
            let mut node = captured.node;
            match top_modal {
                None => active_nodes.push(node),
                Some(top) if captured.modal == Some(top) => active_nodes.push(node),
                Some(_) => {
                    // 非顶层模态/背景页节点只保留只读 offPage 上下文：清空动作与处理器，禁止 AI 穿透。
                    downgrade_off_page(&mut node);
                    handlers.remove(&node.id.0);
                    off_page_nodes.push(node);
                }
            }
        }
        // 顶层模态节点优先，避免背景 offPage 节点占满快照截断上限。
        active_nodes.extend(off_page_nodes);
        (active_nodes, handlers)
    }

    fn modal_active(&self) -> bool {
        self.inner.borrow().had_modal
    }

    #[cfg(test)]
    fn detached() -> Self {
        Self::begin()
    }

    #[cfg(test)]
    fn region<T>(&self, marks: SemanticMarks, render: impl FnOnce() -> T) -> T {
        let _guard = self.push_region(marks);
        render()
    }

    #[cfg(test)]
    fn modal<T>(&self, render: impl FnOnce() -> T) -> T {
        let _guard = self.push_modal();
        render()
    }
}

#[derive(Default)]
struct CaptureStore {
    /// 按视图实体隔离的当前渲染帧；只保存弱引用，异常终止的帧不会泄漏到其他窗口。
    frames: RefCell<HashMap<EntityId, Weak<RefCell<Capture>>>>,
}

impl Global for CaptureStore {}

/// 解析当前渲染目标对应的捕获帧；共享组件与作用域 helper 统一经此读写本视图状态。
pub trait SurfaceCaptureTarget {
    fn current_capture(&self) -> Option<SurfaceCapture>;
}

impl SurfaceCaptureTarget for SurfaceCapture {
    fn current_capture(&self) -> Option<SurfaceCapture> {
        Some(self.clone())
    }
}

impl SurfaceCaptureTarget for Context<'_, crate::NavicatMain> {
    fn current_capture(&self) -> Option<SurfaceCapture> {
        let store = self.try_global::<CaptureStore>()?;
        store
            .frames
            .borrow()
            .get(&self.entity_id())
            .and_then(Weak::upgrade)
            .map(|inner| SurfaceCapture { inner })
    }
}

/// 开始当前视图的捕获帧；返回句柄由根元素持有并在 `paint` 结束时提交。
pub fn begin_component_capture(cx: &mut Context<'_, crate::NavicatMain>) -> SurfaceCapture {
    if cx.try_global::<CaptureStore>().is_none() {
        cx.set_global(CaptureStore::default());
    }
    let capture = SurfaceCapture::begin();
    let store = cx.global::<CaptureStore>();
    let mut frames = store.frames.borrow_mut();
    frames.retain(|_, weak| weak.strong_count() > 0);
    frames.insert(cx.entity_id(), Rc::downgrade(&capture.inner));
    capture
}

/// 最近一次完成的捕获帧是否包含最上层模态作用域；供能力投影合并时阻断背景页动作。
pub fn capture_modal_active(capture: &SurfaceCapture) -> bool {
    capture.modal_active()
}

/// 把非顶层节点降级为只读 offPage：清空动作与处理器，禁止候选/穿透。
pub fn downgrade_off_page(node: &mut SemanticNode) {
    node.actions.clear();
    node.state.enabled = false;
    node.state.readonly = true;
}

pub fn finish_component_capture(
    cx: &mut App,
    capture: &SurfaceCapture,
) -> (Vec<SemanticNode>, SurfaceHandlers) {
    if cx.has_global::<CaptureStore>() {
        let store = cx.global::<CaptureStore>();
        store.frames.borrow_mut().retain(|_, weak| {
            weak.upgrade().is_some_and(|strong| {
                !Rc::ptr_eq(&strong, &capture.inner) && weak.strong_count() > 0
            })
        });
    }
    capture.finish()
}

enum ScopeGuard {
    Region { capture: SurfaceCapture, token: u64 },
    Modal { capture: SurfaceCapture, token: u64 },
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        match self {
            Self::Region { capture, token } => {
                let mut state = capture.inner.borrow_mut();
                if let Some(index) = state.regions.iter().rposition(|(id, _)| *id == *token) {
                    state.regions.remove(index);
                }
            }
            Self::Modal { capture, token } => {
                let mut state = capture.inner.borrow_mut();
                if let Some(index) = state.modals.iter().rposition(|id| id == token) {
                    state.modals.remove(index);
                }
            }
        }
    }
}

/// 同步区域 helper：区域内登记的组件节点自动继承 `marks`；支持嵌套，退出后恢复外层标记。
pub fn surface_region<'a, 'app, T>(
    cx: &'a mut Context<'app, crate::NavicatMain>,
    marks: SemanticMarks,
    render: impl FnOnce(&'a mut Context<'app, crate::NavicatMain>) -> T,
) -> T {
    let _guard = cx
        .current_capture()
        .and_then(|capture| capture.push_region(marks));
    render(cx)
}

/// 模态作用域 helper：作用域内登记的组件归属一个模态层；本帧最上层模态以外的节点
/// 在提交时降级为只读 offPage（无动作/处理器），避免背景页被 AI 点击穿透。
/// 支持嵌套：仅最后进入的模态层可生成候选；关闭后下一帧恢复背景节点。
pub fn surface_modal<'a, 'app, T>(
    cx: &'a mut Context<'app, crate::NavicatMain>,
    render: impl FnOnce(&'a mut Context<'app, crate::NavicatMain>) -> T,
) -> T {
    let _guard = cx
        .current_capture()
        .and_then(|capture| capture.push_modal());
    render(cx)
}

/// 为当前捕获帧开启持续到 `finish_component_capture` 的模态层。
/// 用于 `gpui-component Root` 在视图渲染之后才构建的 Dialog/Sheet 层：
/// 此前登记的页面节点全部降级为 offPage，之后登记的弹层节点成为顶层候选。
pub fn begin_modal_overlay(cx: &mut Context<'_, crate::NavicatMain>) {
    if let Some(capture) = cx.current_capture() {
        capture.begin_modal_overlay();
    }
}

/// 把当前区域栈由外到内叠加到节点自身标记上；父级 hidden/secret 不可被子节点解除。
fn inherited_marks(capture: &Capture, own: SemanticMarks) -> SemanticMarks {
    capture
        .regions
        .iter()
        .rev()
        .fold(own, |merged, (_, outer)| {
            SemanticMarks::inherit(outer, &merged)
        })
}

fn record_component(
    target: &impl SurfaceCaptureTarget,
    mut node: SemanticNode,
    handler: SurfaceHandler,
) {
    let Some(capture) = target.current_capture() else {
        return;
    };
    let mut capture = capture.inner.borrow_mut();
    if !capture.active {
        return;
    }
    // 继承结果先写入节点，再参与去重覆盖，保证同 id 后登记节点仍带完整外层标记。
    node.marks = inherited_marks(&capture, node.marks);
    let modal = capture.modals.last().copied();
    let top_modal = capture.top_modal;
    let key = node.id.0.clone();
    let captured = CapturedNode { node, modal };
    if let Some(existing) = capture
        .nodes
        .iter_mut()
        .find(|item| item.node.id == captured.node.id)
    {
        // 顶层模态节点优先：同帧后渲染的背景同名节点不得覆盖弹框节点。
        if existing.modal == top_modal && top_modal.is_some() && modal != top_modal {
            return;
        }
        *existing = captured;
    } else {
        capture.nodes.push(captured);
    }
    capture.handlers.insert(key, handler);
}

/// 登记自定义按钮：返回 key 供人工点击走同一处理器；禁用时节点不暴露候选。
pub fn register_surface_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    enabled: bool,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    register_surface_button_with_marks(id, label, enabled, SemanticMarks::default(), handler, cx)
}

/// 登记按钮：处理器可返回 `AgentChangeRejected` 拒绝 Agent，人工点击不受影响。
pub fn register_surface_button_checked(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    enabled: bool,
    handler: impl for<'a> Fn(
        &mut crate::NavicatMain,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) -> Result<(), AgentChangeRejected>
    + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    register_surface_button_with_handler(
        id,
        label,
        enabled,
        SemanticMarks::default(),
        Rc::new(move |this, _, window, cx| handler(this, window, cx)),
        cx,
    )
}

/// 带组件标记的登记按钮：hidden/secret/confirm 由共享组件声明并交给统一策略处理。
pub fn register_surface_button_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    enabled: bool,
    marks: SemanticMarks,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    register_surface_button_with_handler(
        id,
        label,
        enabled,
        marks,
        Rc::new(move |this, _, window, cx| {
            handler(this, window, cx);
            Ok(())
        }),
        cx,
    )
}

fn register_surface_button_with_handler(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    enabled: bool,
    marks: SemanticMarks,
    handler: SurfaceHandler,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    let id = id.into();
    let label = label.into();
    let key = id.to_string();
    let mut node = SemanticNode::new(key.clone(), SemanticRole::Button, label.to_string());
    node.state.enabled = enabled;
    node.marks = marks;
    if enabled {
        node.actions.push(ActionDescriptor {
            op: "press".into(),
            title: format!("点击 {}", label),
            args: serde_json::json!({}),
            args_schema: serde_json::Value::Null,
            effect: CandidateEffect::LocalUiMutation,
            risk: ToolRisk::Read,
            object: None,
            confirm: None,
        });
    }
    record_component(cx, node, handler);
    key
}

/// 共享文本按钮：普通点击与 Agent `press` 都通过同一个处理器执行。
pub fn surface_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Button {
    surface_button_with_marks(id, label, SemanticMarks::default(), handler, cx)
}

/// 带组件标记的共享文本按钮。
pub fn surface_button_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    marks: SemanticMarks,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Button {
    surface_button_enabled_with_marks(id, label, true, marks, handler, cx)
}

/// 带禁用态的共享文本按钮：禁用时节点不暴露候选，人工与 Agent 都不能触发。
pub fn surface_button_enabled(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    enabled: bool,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Button {
    surface_button_enabled_with_marks(id, label, enabled, SemanticMarks::default(), handler, cx)
}

/// 带禁用态与组件标记的共享文本按钮。
pub fn surface_button_enabled_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    enabled: bool,
    marks: SemanticMarks,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Button {
    let id = id.into();
    let label = label.into();
    let click_id =
        register_surface_button_with_marks(id.clone(), label.clone(), enabled, marks, handler, cx);
    Button::new(id)
        .label(label)
        .disabled(!enabled)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.run_surface_handler(&click_id, &serde_json::Value::Null, window, cx);
        }))
}

fn register_surface_switch(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    marks: SemanticMarks,
    handler: SurfaceHandler,
    cx: &impl SurfaceCaptureTarget,
) -> (SharedString, String) {
    let id = id.into();
    let label = label.into();
    let key = id.to_string();
    let mut node = SemanticNode::new(key.clone(), SemanticRole::Switch, label.to_string());
    node.state.enabled = enabled;
    node.state.checked = Some(checked);
    node.marks = marks;
    if enabled {
        node.actions.push(ActionDescriptor {
            op: "toggle".into(),
            title: if checked {
                format!("关闭 {label}")
            } else {
                format!("开启 {label}")
            },
            args: serde_json::json!({}),
            args_schema: serde_json::Value::Null,
            effect: CandidateEffect::LocalUiMutation,
            risk: ToolRisk::Read,
            object: None,
            confirm: None,
        });
    }
    record_component(cx, node, handler);
    (id, key)
}

/// 共享开关：当前值由调用方受控传入；人工点击与 Agent `toggle` 都走登记处理器，处理器收到目标值。
pub fn surface_switch(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    on_toggle: impl for<'a> Fn(
        &mut crate::NavicatMain,
        bool,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Switch {
    surface_switch_with_marks(
        id,
        label,
        checked,
        enabled,
        SemanticMarks::default(),
        on_toggle,
        cx,
    )
}

/// 带组件标记的共享开关。
pub fn surface_switch_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    checked: bool,
    enabled: bool,
    marks: SemanticMarks,
    on_toggle: impl for<'a> Fn(
        &mut crate::NavicatMain,
        bool,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Switch {
    let label = label.into();
    let next = !checked;
    let handler: SurfaceHandler = Rc::new(move |this, _, window, cx| {
        on_toggle(this, next, window, cx);
        Ok(())
    });
    let (id, click_id) =
        register_surface_switch(id, label.clone(), checked, enabled, marks, handler, cx);
    let this = cx.entity().downgrade();
    Switch::new(id)
        .checked(checked)
        .disabled(!enabled)
        .accessibility_label(label)
        .on_click(move |_, window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.run_surface_handler(&click_id, &serde_json::Value::Null, window, cx);
            });
        })
}

/// 登记一组页签：每个页签一个 Tab 节点，`select` 与人工点击都走同一个回调。
pub fn register_surface_tabs(
    id: impl Into<SharedString>,
    labels: &[SharedString],
    selected_index: usize,
    enabled: bool,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        usize,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> Vec<SharedString> {
    register_surface_tabs_with_marks(
        id,
        labels,
        selected_index,
        enabled,
        SemanticMarks::default(),
        on_select,
        cx,
    )
}

/// 带组件标记的登记页签组：标记应用到每个页签节点。
pub fn register_surface_tabs_with_marks(
    id: impl Into<SharedString>,
    labels: &[SharedString],
    selected_index: usize,
    enabled: bool,
    marks: SemanticMarks,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        usize,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> Vec<SharedString> {
    let id = id.into();
    let on_select: Rc<SurfaceTabSelect> = Rc::new(on_select);
    labels
        .iter()
        .enumerate()
        .map(|(index, label)| {
            let key = format!("{id}:{index}");
            let mut node = SemanticNode::new(key.clone(), SemanticRole::Tab, label.to_string());
            node.state.enabled = enabled;
            node.state.selected = index == selected_index;
            node.marks = marks.clone();
            if enabled {
                node.actions.push(ActionDescriptor {
                    op: "select".into(),
                    title: format!("切换到 {label}"),
                    args: serde_json::json!({}),
                    args_schema: serde_json::Value::Null,
                    effect: CandidateEffect::LocalUiMutation,
                    risk: ToolRisk::Read,
                    object: None,
                    confirm: None,
                });
            }
            let on_select = on_select.clone();
            record_component(
                cx,
                node,
                Rc::new(move |this, _, window, cx| {
                    if enabled {
                        on_select(this, index, window, cx);
                    }
                    Ok(())
                }),
            );
            SharedString::from(key)
        })
        .collect()
}

/// 共享页签条：当前选中项由调用方受控传入；人工点击与 Agent `select` 都走同一处理器。
pub fn surface_tab_bar(
    id: impl Into<SharedString>,
    labels: &[SharedString],
    selected_index: usize,
    enabled: bool,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        usize,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> TabBar {
    surface_tab_bar_with_marks(
        id,
        labels,
        selected_index,
        enabled,
        SemanticMarks::default(),
        on_select,
        cx,
    )
}

/// 带组件标记的共享页签条。
pub fn surface_tab_bar_with_marks(
    id: impl Into<SharedString>,
    labels: &[SharedString],
    selected_index: usize,
    enabled: bool,
    marks: SemanticMarks,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        usize,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> TabBar {
    let id = id.into();
    let bar_id = id.to_string();
    let click_ids = register_surface_tabs_with_marks(
        id.clone(),
        labels,
        selected_index,
        enabled,
        marks,
        on_select,
        cx,
    );
    let view = cx.entity().downgrade();
    let mut bar =
        TabBar::new(id)
            .selected_index(selected_index)
            .on_click(move |index, window, cx| {
                let Some(key) = click_ids.get(*index).cloned() else {
                    return;
                };
                let _ = view.update(cx, |this, cx| {
                    this.run_surface_handler(&key, &serde_json::Value::Null, window, cx);
                });
            });
    for (index, label) in labels.iter().enumerate() {
        let debug = format!("{bar_id}:{index}");
        bar = bar.child(Tab::from(label.clone()).debug_selector(move || debug.clone()));
    }
    bar
}

/// 登记弹框：自定义弹框壳在渲染时上报打开状态，Agent `close` 与页内关闭入口共用处理器。
pub fn register_surface_dialog(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    on_close: impl for<'a> Fn(
        &mut crate::NavicatMain,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    register_surface_dialog_with_marks(id, title, SemanticMarks::default(), on_close, cx)
}

/// 带组件标记的登记弹框。
pub fn register_surface_dialog_with_marks(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    marks: SemanticMarks,
    on_close: impl for<'a> Fn(
        &mut crate::NavicatMain,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    let id = id.into();
    let title = title.into();
    let key = id.to_string();
    let mut node = SemanticNode::new(key.clone(), SemanticRole::Dialog, title.to_string());
    node.marks = marks;
    node.actions.push(ActionDescriptor {
        op: "close".into(),
        title: format!("关闭 {title}"),
        args: serde_json::json!({}),
        args_schema: serde_json::Value::Null,
        effect: CandidateEffect::LocalUiMutation,
        risk: ToolRisk::Read,
        object: None,
        confirm: None,
    });
    record_component(
        cx,
        node,
        Rc::new(move |this, _, window, cx| {
            on_close(this, window, cx);
            Ok(())
        }),
    );
    key
}

/// 登记列表项：可见列表行（自定义布局）通过返回的 key 在人工点击时调用同一处理器。
pub fn register_surface_list_item(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    register_surface_list_item_with_marks(
        id,
        label,
        selected,
        enabled,
        SemanticMarks::default(),
        on_select,
        cx,
    )
}

/// 带组件标记的登记列表项。
pub fn register_surface_list_item_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    marks: SemanticMarks,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    let id = id.into();
    let label = label.into();
    let key = id.to_string();
    let mut node = SemanticNode::new(key.clone(), SemanticRole::ListItem, label.to_string());
    node.state.enabled = enabled;
    node.state.selected = selected;
    node.marks = marks;
    if enabled {
        node.actions.push(ActionDescriptor {
            op: "select".into(),
            title: format!("选择 {label}"),
            args: serde_json::json!({}),
            args_schema: serde_json::Value::Null,
            effect: CandidateEffect::LocalUiMutation,
            risk: ToolRisk::Read,
            object: None,
            confirm: None,
        });
    }
    record_component(
        cx,
        node,
        Rc::new(move |this, _, window, cx| {
            if enabled {
                on_select(this, window, cx);
            }
            Ok(())
        }),
    );
    key
}

#[allow(clippy::too_many_arguments)]
fn register_surface_select(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: Option<&str>,
    options: &[String],
    enabled: bool,
    marks: SemanticMarks,
    handler: SurfaceHandler,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    let id = id.into();
    let label = label.into();
    let key = id.to_string();
    let mut node = SemanticNode::new(key.clone(), SemanticRole::Select, label.to_string());
    node.value = selected.map(str::to_string);
    node.state.enabled = enabled;
    node.state.readonly = !enabled;
    node.marks = marks;
    if enabled && !options.is_empty() {
        node.actions.push(ActionDescriptor {
            op: "choose".into(),
            title: format!("选择 {label}"),
            args: serde_json::json!({}),
            args_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["value"],
                "properties": {
                    "value": {"type": "string", "enum": options}
                }
            }),
            effect: CandidateEffect::LocalUiMutation,
            risk: ToolRisk::Read,
            object: None,
            confirm: None,
        });
    }
    record_component(cx, node, handler);
    key
}

/// 共享下拉选择：当前值由绑定的 `SelectState` 提供；`option_values` 为稳定的选项值。
/// Agent `choose` 与人工选择都走同一业务入口。
pub fn surface_select<I>(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    state: Entity<SelectState<SearchableVec<I>>>,
    option_values: &[String],
    enabled: bool,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        usize,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Select<SearchableVec<I>>
where
    I: SelectItem + 'static,
    I::Value: ToString,
{
    surface_select_with_marks(
        id,
        label,
        state,
        option_values,
        enabled,
        SemanticMarks::default(),
        on_select,
        cx,
    )
}

/// 带组件标记的共享下拉选择。
#[allow(clippy::too_many_arguments)]
pub fn surface_select_with_marks<I>(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    state: Entity<SelectState<SearchableVec<I>>>,
    option_values: &[String],
    enabled: bool,
    marks: SemanticMarks,
    on_select: impl for<'a> Fn(
        &mut crate::NavicatMain,
        usize,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Select<SearchableVec<I>>
where
    I: SelectItem + 'static,
    I::Value: ToString,
{
    let id = id.into();
    let label = label.into();
    let selected = state.read(cx).selected_value().map(ToString::to_string);
    let handler_values = option_values.to_vec();
    let on_select: Rc<SurfaceTabSelect> = Rc::new(on_select);
    let handler: SurfaceHandler = Rc::new(move |this, args, window, cx| {
        if !enabled {
            return Ok(());
        }
        let Some(value) = args.get("value").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        let Some(index) = handler_values.iter().position(|option| option == value) else {
            return Ok(());
        };
        on_select(this, index, window, cx);
        Ok(())
    });
    let key = register_surface_select(
        id,
        label.clone(),
        selected.as_deref(),
        option_values,
        enabled,
        marks,
        handler,
        cx,
    );
    Select::new(&state).id(key).accessibility_label(label)
}

const MAX_SURFACE_INPUT_VALUE_CHARS: usize = 512;

#[allow(clippy::too_many_arguments)]
fn register_surface_input(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    value: &str,
    enabled: bool,
    marks: SemanticMarks,
    max_chars: usize,
    handler: SurfaceHandler,
    cx: &impl SurfaceCaptureTarget,
) -> String {
    let id = id.into();
    let label = label.into();
    let key = id.to_string();
    let mut node = SemanticNode::new(key.clone(), SemanticRole::Input, label.to_string());
    node.value = Some(
        value
            .chars()
            .take(MAX_SURFACE_INPUT_VALUE_CHARS)
            .collect::<String>(),
    );
    node.state.enabled = enabled;
    node.state.readonly = !enabled;
    node.marks = marks;
    if enabled {
        node.actions.push(ActionDescriptor {
            op: "set_text".into(),
            title: format!("输入 {label}"),
            args: serde_json::json!({}),
            args_schema: serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": {"type": "string", "maxLength": max_chars}
                }
            }),
            effect: CandidateEffect::LocalUiMutation,
            risk: ToolRisk::Read,
            object: None,
            confirm: None,
        });
    }
    record_component(cx, node, handler);
    key
}

/// 把外部业务状态同步到未聚焦的输入框；聚焦时不打断用户输入。
/// `InputState::set_value` 不触发 `Change`，Agent 的 `set_text` 仍需由 `on_set` 回写业务状态。
pub fn sync_surface_input_value(
    input: &Entity<InputState>,
    expected: &str,
    placeholder: Option<SharedString>,
    window: &mut Window,
    cx: &mut Context<'_, crate::NavicatMain>,
) {
    let presentation = input.read(cx).presentation();
    if presentation.focus_handle().is_focused(window) {
        return;
    }
    let value_changed = input.read(cx).value().as_ref() != expected;
    let placeholder_changed = placeholder
        .as_ref()
        .is_some_and(|placeholder| presentation.placeholder().as_ref() != placeholder.as_ref());
    if !value_changed && !placeholder_changed {
        return;
    }
    input.update(cx, |input, cx| {
        if value_changed {
            input.set_value(expected.to_string(), window, cx);
        }
        if placeholder_changed && let Some(placeholder) = placeholder {
            input.set_placeholder(placeholder, window, cx);
        }
    });
}

/// 共享输入框：当前值由绑定的 `InputState` 提供；人工输入与 Agent `set_text` 都落到同一业务处理器。
pub fn surface_input(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    input: Entity<InputState>,
    enabled: bool,
    max_chars: usize,
    on_set: impl for<'a, 'b> Fn(
        &mut crate::NavicatMain,
        &'b str,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Input {
    surface_input_with_marks(
        id,
        label,
        input,
        enabled,
        SemanticMarks::default(),
        max_chars,
        on_set,
        cx,
    )
}

/// 带组件标记的共享输入框。
#[allow(clippy::too_many_arguments)]
pub fn surface_input_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    input: Entity<InputState>,
    enabled: bool,
    marks: SemanticMarks,
    max_chars: usize,
    on_set: impl for<'a, 'b> Fn(
        &mut crate::NavicatMain,
        &'b str,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Input {
    let value = input.read(cx).value().to_string();
    let target = input.clone();
    let handler: SurfaceHandler = Rc::new(move |this, args, window, cx| {
        let Some(text) = args.get("text").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        if text.chars().count() > max_chars {
            return Ok(());
        }
        target.update(cx, |state, cx| {
            state.set_value(text.to_string(), window, cx)
        });
        on_set(this, text, window, cx);
        Ok(())
    });
    let key = register_surface_input(id, label, &value, enabled, marks, max_chars, handler, cx);
    Input::new(&input).id(key)
}

/// 共享多行输入框：当前值由绑定的 `TextareaState` 提供；人工输入与 Agent `set_text` 都落到同一业务处理器。
pub fn surface_textarea(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    input: Entity<TextareaState>,
    enabled: bool,
    max_chars: usize,
    on_set: impl for<'a, 'b> Fn(
        &mut crate::NavicatMain,
        &'b str,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Textarea {
    surface_textarea_with_marks(
        id,
        label,
        input,
        enabled,
        SemanticMarks::default(),
        max_chars,
        on_set,
        cx,
    )
}

/// 带组件标记的共享多行输入框。
#[allow(clippy::too_many_arguments)]
pub fn surface_textarea_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    input: Entity<TextareaState>,
    enabled: bool,
    marks: SemanticMarks,
    max_chars: usize,
    on_set: impl for<'a, 'b> Fn(
        &mut crate::NavicatMain,
        &'b str,
        &mut Window,
        &mut Context<'a, crate::NavicatMain>,
    ) + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Textarea {
    let value = input.read(cx).value().to_string();
    let target = input.clone();
    let handler: SurfaceHandler = Rc::new(move |this, args, window, cx| {
        let Some(text) = args.get("text").and_then(serde_json::Value::as_str) else {
            return Ok(());
        };
        if text.chars().count() > max_chars {
            return Ok(());
        }
        target.update(cx, |state, cx| {
            state.set_value(text.to_string(), window, cx)
        });
        on_set(this, text, window, cx);
        Ok(())
    });
    let label = label.into();
    let key = register_surface_input(
        id,
        label.clone(),
        &value,
        enabled,
        marks,
        max_chars,
        handler,
        cx,
    );
    Textarea::new(&input)
        .accessibility_id(key)
        .aria_label(label)
}

/// 共享图标/自定义内容按钮：语义标签仅用于可访问性与快照，视觉内容由调用方 `.child(...)` 提供。
pub fn surface_button_content(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Button {
    surface_button_content_with_marks(id, label, SemanticMarks::default(), handler, cx)
}

/// 带组件标记的共享图标/自定义内容按钮。
pub fn surface_button_content_with_marks(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    marks: SemanticMarks,
    handler: impl for<'a> Fn(&mut crate::NavicatMain, &mut Window, &mut Context<'a, crate::NavicatMain>)
    + 'static,
    cx: &mut Context<'_, crate::NavicatMain>,
) -> Button {
    let id = id.into();
    let label = label.into();
    let click_id =
        register_surface_button_with_marks(id.clone(), label.clone(), true, marks, handler, cx);
    Button::new(id)
        .accessibility_label(label)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.run_surface_handler(&click_id, &serde_json::Value::Null, window, cx);
        }))
}

#[cfg(test)]
mod tests {
    use super::super::frame::{SurfaceFrame, SurfaceScope};
    use super::super::{RouteFailure, validate_page_action};
    use super::*;
    use fluxdb_app::{
        ActionId, CandidateId, PageAction, PageId, PageKind, PageRevision, PageTargetId,
    };

    fn test_scope() -> SurfaceScope {
        SurfaceScope {
            page: PageId::new("test-page"),
            kind: PageKind::Other,
            title: "测试页面".into(),
            busy: false,
        }
    }

    fn compose_nodes(
        nodes: Vec<SemanticNode>,
        revision: PageRevision,
    ) -> super::super::compose::ComposedSurface {
        let mut frame = SurfaceFrame::new(test_scope());
        for node in nodes {
            frame.record(node);
        }
        frame.compose_with_state(serde_json::Map::new(), revision)
    }

    #[test]
    fn capture_keeps_latest_node_and_handler_for_same_id() {
        let capture = SurfaceCapture::detached();
        let handler: SurfaceHandler = Rc::new(|_, _, _, _| Ok(()));
        record_component(
            &capture,
            SemanticNode::new("retry", SemanticRole::Button, "旧标签"),
            handler.clone(),
        );
        record_component(
            &capture,
            SemanticNode::new("retry", SemanticRole::Button, "重试"),
            handler,
        );
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].label, "重试");
        assert!(handlers.contains_key("retry"));

        // 渲染帧外登记不进入上一帧结果。
        record_component(
            &capture,
            SemanticNode::new("late", SemanticRole::Button, "迟到"),
            Rc::new(|_, _, _, _| Ok(())),
        );
        let capture = SurfaceCapture::detached();
        let (nodes, handlers) = capture.finish();
        assert!(nodes.is_empty());
        assert!(handlers.is_empty());
    }
    #[test]
    fn disabled_button_exposes_no_press_action() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button("disabled", "保存", false, |_, _, _| {}, &capture);
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 1);
        assert!(!nodes[0].state.enabled);
        assert!(nodes[0].actions.is_empty());
        assert!(handlers.contains_key("disabled"));
    }

    #[test]
    fn input_exposes_value_and_bounded_set_text_action() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_input(
            "knowledge-search-input",
            "检索",
            &"a".repeat(600),
            true,
            SemanticMarks::default(),
            512,
            Rc::new(|_, _, _, _| Ok(())),
            &capture,
        );
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].role, SemanticRole::Input);
        assert_eq!(nodes[0].value.as_deref().map(str::len), Some(512));
        assert_eq!(nodes[0].actions.len(), 1);
        assert_eq!(nodes[0].actions[0].op, "set_text");
        assert_eq!(
            nodes[0].actions[0].args_schema["properties"]["text"]["maxLength"],
            serde_json::json!(512)
        );
        assert!(handlers.contains_key("knowledge-search-input"));

        let capture = SurfaceCapture::detached();
        let _ = register_surface_input(
            "disabled-input",
            "检索",
            "abc",
            false,
            SemanticMarks::default(),
            512,
            Rc::new(|_, _, _, _| Ok(())),
            &capture,
        );
        let (nodes, _) = capture.finish();
        assert!(!nodes[0].state.enabled);
        assert!(nodes[0].state.readonly);
        assert!(nodes[0].actions.is_empty());
    }

    #[test]
    fn tabs_expose_selected_state_and_select_action() {
        let labels = vec![SharedString::from("文档"), SharedString::from("索引")];
        let capture = SurfaceCapture::detached();
        let ids = register_surface_tabs(
            "collection-tabs",
            &labels,
            1,
            true,
            |_, _, _, _| {},
            &capture,
        );
        assert_eq!(
            ids,
            vec![
                SharedString::from("collection-tabs:0"),
                SharedString::from("collection-tabs:1")
            ]
        );
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].role, SemanticRole::Tab);
        assert!(!nodes[0].state.selected);
        assert_eq!(nodes[0].actions.len(), 1);
        assert_eq!(nodes[0].actions[0].op, "select");
        assert!(nodes[1].state.selected);
        assert!(handlers.contains_key("collection-tabs:0"));
        assert!(handlers.contains_key("collection-tabs:1"));

        let capture = SurfaceCapture::detached();
        let _ = register_surface_tabs(
            "disabled-tabs",
            &labels,
            0,
            false,
            |_, _, _, _| {},
            &capture,
        );
        let (nodes, _) = capture.finish();
        assert!(nodes.iter().all(|node| !node.state.enabled));
        assert!(nodes.iter().all(|node| node.actions.is_empty()));
    }

    #[test]
    fn select_exposes_value_and_choose_action() {
        let options = vec!["String".to_string(), "Hash".to_string()];
        let capture = SurfaceCapture::detached();
        let _ = register_surface_select(
            "redis-add-key-type",
            "Select type",
            Some("Hash"),
            &options,
            true,
            SemanticMarks::default(),
            Rc::new(|_, _, _, _| Ok(())),
            &capture,
        );
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].role, SemanticRole::Select);
        assert_eq!(nodes[0].value.as_deref(), Some("Hash"));
        assert_eq!(nodes[0].actions.len(), 1);
        assert_eq!(nodes[0].actions[0].op, "choose");
        assert_eq!(
            nodes[0].actions[0].args_schema["properties"]["value"]["enum"],
            serde_json::json!(["String", "Hash"])
        );
        assert!(handlers.contains_key("redis-add-key-type"));

        let capture = SurfaceCapture::detached();
        let _ = register_surface_select(
            "disabled-select",
            "Select type",
            None,
            &options,
            false,
            SemanticMarks::default(),
            Rc::new(|_, _, _, _| Ok(())),
            &capture,
        );
        let (nodes, _) = capture.finish();
        assert!(!nodes[0].state.enabled);
        assert!(nodes[0].state.readonly);
        assert!(nodes[0].actions.is_empty());
    }

    #[test]
    fn dialog_exposes_title_and_close_action() {
        let capture = SurfaceCapture::detached();
        let key = register_surface_dialog(
            "server-panel-kill-modal",
            "终止查询",
            |_, _, _| {},
            &capture,
        );
        assert_eq!(key, "server-panel-kill-modal");
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].role, SemanticRole::Dialog);
        assert_eq!(nodes[0].label, "终止查询");
        assert_eq!(nodes[0].actions.len(), 1);
        assert_eq!(nodes[0].actions[0].op, "close");
        assert_eq!(nodes[0].actions[0].effect, CandidateEffect::LocalUiMutation);
        assert!(handlers.contains_key("server-panel-kill-modal"));
    }

    #[test]
    fn list_item_exposes_selected_state_and_select_action() {
        let capture = SurfaceCapture::detached();
        let key = register_surface_list_item(
            "knowledge-doc:doc-1",
            "设计文档",
            true,
            true,
            |_, _, _| {},
            &capture,
        );
        assert_eq!(key, "knowledge-doc:doc-1");
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].role, SemanticRole::ListItem);
        assert!(nodes[0].state.selected);
        assert_eq!(nodes[0].actions.len(), 1);
        assert_eq!(nodes[0].actions[0].op, "select");
        assert_eq!(nodes[0].actions[0].effect, CandidateEffect::LocalUiMutation);
        assert!(handlers.contains_key("knowledge-doc:doc-1"));

        let capture = SurfaceCapture::detached();
        let _ = register_surface_list_item(
            "knowledge-doc:doc-2",
            "草稿",
            false,
            false,
            |_, _, _| {},
            &capture,
        );
        let (nodes, _) = capture.finish();
        assert!(!nodes[0].state.enabled);
        assert!(nodes[0].actions.is_empty());
    }

    #[test]
    fn switch_exposes_checked_state_and_toggle_action() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_switch(
            "settings-toggle",
            "自动更新",
            true,
            true,
            SemanticMarks::default(),
            Rc::new(|_, _, _, _| Ok(())),
            &capture,
        );
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].role, SemanticRole::Switch);
        assert_eq!(nodes[0].state.checked, Some(true));
        assert_eq!(nodes[0].actions.len(), 1);
        assert_eq!(nodes[0].actions[0].op, "toggle");
        assert_eq!(nodes[0].actions[0].effect, CandidateEffect::LocalUiMutation);
        assert!(handlers.contains_key("settings-toggle"));

        let capture = SurfaceCapture::detached();
        let _ = register_surface_switch(
            "settings-disabled-toggle",
            "自动更新",
            false,
            false,
            SemanticMarks::default(),
            Rc::new(|_, _, _, _| Ok(())),
            &capture,
        );
        let (nodes, _) = capture.finish();
        assert!(!nodes[0].state.enabled);
        assert!(nodes[0].actions.is_empty());
    }

    #[test]
    fn marked_hidden_component_is_omitted_from_publication() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button_with_marks(
            "hidden-action",
            "隐藏操作",
            true,
            SemanticMarks::hidden(),
            |_, _, _| {},
            &capture,
        );
        let _ = register_surface_button("visible-action", "可见操作", true, |_, _, _| {}, &capture);
        let (nodes, handlers) = capture.finish();
        assert_eq!(nodes[0].marks, SemanticMarks::hidden());
        assert_eq!(nodes[1].marks, SemanticMarks::default());
        assert!(handlers.contains_key("hidden-action"));

        let composed = compose_nodes(nodes, PageRevision(1));
        assert!(
            !composed
                .publication
                .targets
                .contains_key(&PageTargetId("hidden-action".into()))
        );
        assert!(
            composed
                .publication
                .candidate(&CandidateId("hidden-action/press".into()))
                .is_none()
        );
        assert!(
            composed
                .bindings
                .keys()
                .all(|id| id.0 != "hidden-action/press")
        );
        let state_nodes = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap();
        assert!(
            state_nodes
                .iter()
                .all(|node| node["ref"] != "hidden-action")
        );
        assert!(
            state_nodes
                .iter()
                .any(|node| node["ref"] == "visible-action")
        );
    }

    #[test]
    fn marked_secret_component_scrubs_value_and_fixed_args() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_input(
            "api-key",
            "API Key",
            "sk-secret-value",
            true,
            SemanticMarks::secret(),
            512,
            Rc::new(|_, _, _, _| Ok(())),
            &capture,
        );
        let (mut nodes, _) = capture.finish();
        assert_eq!(nodes[0].marks, SemanticMarks::secret());
        // 模拟共享组件动作携带的固定参数，确认 secret 节点不会将其带入发布物。
        nodes[0].actions[0].args = serde_json::json!({ "current": "sk-secret-value" });

        let composed = compose_nodes(nodes, PageRevision(1));
        let serialized = serde_json::to_string(&composed.publication).unwrap();
        assert!(!serialized.contains("sk-secret-value"));
        let candidate = composed
            .publication
            .candidate(&CandidateId("api-key/set_text".into()))
            .unwrap();
        assert_eq!(candidate.args, serde_json::json!({}));
        let state_node = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["ref"] == "api-key")
            .unwrap();
        assert!(state_node["value"].is_null());
        assert_eq!(state_node["secret"], true);
    }

    #[test]
    fn marked_confirm_component_requires_approval_and_exposes_text() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button_with_marks(
            "delete-item",
            "删除",
            true,
            SemanticMarks::confirm("确认删除该条目"),
            |_, _, _| {},
            &capture,
        );
        let (nodes, _) = capture.finish();
        assert_eq!(nodes[0].marks.confirm.as_deref(), Some("确认删除该条目"));

        let revision = PageRevision(2);
        let composed = compose_nodes(nodes, revision);
        let candidate_id = CandidateId("delete-item/press".into());
        let candidate = composed.publication.candidate(&candidate_id).unwrap();
        assert!(candidate.requires_approval);
        let binding = composed.bindings.get(&candidate_id).unwrap();
        assert!(binding.requires_approval);
        assert_eq!(binding.approval.as_deref(), Some("确认删除该条目"));
        let state_node = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["ref"] == "delete-item")
            .unwrap();
        assert_eq!(state_node["confirm"], true);

        let action = PageAction {
            action_id: ActionId("a1".into()),
            page: test_scope().page,
            expected_revision: revision,
            candidate_id,
            args: serde_json::json!({}),
        };
        assert_eq!(
            validate_page_action(
                Some(&composed.publication),
                &action,
                Some(binding),
                false,
                false
            ),
            Err(RouteFailure::ApprovalRequired("确认删除该条目".into()))
        );
        assert!(
            validate_page_action(
                Some(&composed.publication),
                &action,
                Some(binding),
                false,
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn marks_apply_to_each_tab_and_marked_registration_helpers() {
        let labels = vec![SharedString::from("A"), SharedString::from("B")];
        let capture = SurfaceCapture::detached();
        let ids = register_surface_tabs_with_marks(
            "marked-tabs",
            &labels,
            0,
            true,
            SemanticMarks::confirm("切换前确认"),
            |_, _, _, _| {},
            &capture,
        );
        assert_eq!(ids.len(), 2);
        let _ = register_surface_dialog_with_marks(
            "marked-dialog",
            "标题",
            SemanticMarks::hidden(),
            |_, _, _| {},
            &capture,
        );
        let _ = register_surface_list_item_with_marks(
            "marked-item",
            "项",
            false,
            true,
            SemanticMarks::secret(),
            |_, _, _| {},
            &capture,
        );
        let (nodes, _) = capture.finish();
        assert_eq!(nodes.len(), 4);
        assert!(nodes[0].marks.confirm.is_some());
        assert!(nodes[1].marks.confirm.is_some());
        assert!(nodes[2].marks.hidden);
        assert!(nodes[3].marks.secret);
    }

    fn marks_of(nodes: &[SemanticNode], id: &str) -> SemanticMarks {
        nodes
            .iter()
            .find(|node| node.id.0 == id)
            .unwrap_or_else(|| panic!("missing node {id}"))
            .marks
            .clone()
    }

    #[test]
    fn region_hidden_hides_children_and_cannot_be_reexposed() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button("outside", "外部", true, |_, _, _| {}, &capture);
        capture.region(SemanticMarks::hidden(), || {
            let _ = register_surface_button("hidden-child", "子节点", true, |_, _, _| {}, &capture);
            // 子节点显式传默认标记也不能解除父级 hidden。
            let _ = register_surface_button_with_marks(
                "child-default-marks",
                "试图暴露",
                true,
                SemanticMarks::default(),
                |_, _, _| {},
                &capture,
            );
            // 同 id 在区域内重新登记仍继承 hidden。
            let _ = register_surface_button(
                "hidden-child",
                "子节点新标签",
                true,
                |_, _, _| {},
                &capture,
            );
        });
        let _ = register_surface_button("after", "之后", true, |_, _, _| {}, &capture);
        let (nodes, _) = capture.finish();
        assert_eq!(nodes.len(), 4);
        assert!(!marks_of(&nodes, "outside").hidden);
        assert!(marks_of(&nodes, "hidden-child").hidden);
        assert_eq!(
            nodes
                .iter()
                .find(|node| node.id.0 == "hidden-child")
                .unwrap()
                .label,
            "子节点新标签"
        );
        assert!(marks_of(&nodes, "child-default-marks").hidden);
        assert!(!marks_of(&nodes, "after").hidden);

        let composed = compose_nodes(nodes, PageRevision(1));
        assert!(
            !composed
                .publication
                .targets
                .contains_key(&PageTargetId("hidden-child".into()))
        );
        assert!(
            !composed
                .publication
                .targets
                .contains_key(&PageTargetId("child-default-marks".into()))
        );
        assert!(
            composed
                .publication
                .candidate(&CandidateId("hidden-child/press".into()))
                .is_none()
        );
        let state_nodes = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap();
        assert!(
            state_nodes
                .iter()
                .all(|node| node["ref"] != "hidden-child" && node["ref"] != "child-default-marks")
        );
        assert!(state_nodes.iter().any(|node| node["ref"] == "outside"));
        assert!(state_nodes.iter().any(|node| node["ref"] == "after"));
    }

    #[test]
    fn region_secret_redacts_child_value_label_section_action_and_args() {
        let capture = SurfaceCapture::detached();
        capture.region(SemanticMarks::secret(), || {
            let _ = register_surface_input(
                "secret-child",
                "API Key",
                "sk-secret-value",
                true,
                SemanticMarks::default(),
                512,
                Rc::new(|_, _, _, _| Ok(())),
                &capture,
            );
            let _ =
                register_surface_button("secret-button", "导出密钥", true, |_, _, _| {}, &capture);
        });
        let (mut nodes, _) = capture.finish();
        assert!(nodes.iter().all(|node| node.marks.secret));
        let input = nodes
            .iter_mut()
            .find(|node| node.id.0 == "secret-child")
            .unwrap();
        input.section = Some("设置 > 模型".into());
        input.actions[0].args = serde_json::json!({ "current": "sk-secret-value" });

        let composed = compose_nodes(nodes, PageRevision(1));
        let serialized = serde_json::to_string(&composed.publication).unwrap();
        for sensitive in [
            "sk-secret-value",
            "API Key",
            "设置 > 模型",
            "导出密钥",
            "输入 API Key",
        ] {
            assert!(
                !serialized.contains(sensitive),
                "secret region leaked {sensitive}"
            );
        }
        let candidate = composed
            .publication
            .candidate(&CandidateId("secret-child/set_text".into()))
            .unwrap();
        assert_eq!(candidate.title, "[REDACTED]");
        assert_eq!(candidate.args, serde_json::json!({}));
        assert_eq!(candidate.op, "set_text");
        let state_node = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["ref"] == "secret-child")
            .unwrap();
        assert_eq!(state_node["label"], "[REDACTED]");
        assert_eq!(state_node["section"], "[REDACTED]");
        assert!(state_node["value"].is_null());
        assert_eq!(state_node["secret"], true);
    }

    #[test]
    fn nested_regions_merge_confirm_without_dropping_confirmations() {
        let capture = SurfaceCapture::detached();
        capture.region(SemanticMarks::confirm("确认删除"), || {
            let _ =
                register_surface_button("inherit-confirm", "删除", true, |_, _, _| {}, &capture);
            capture.region(SemanticMarks::confirm("此操作不可恢复"), || {
                let _ = register_surface_button(
                    "both-confirm",
                    "彻底删除",
                    true,
                    |_, _, _| {},
                    &capture,
                );
            });
            capture.region(SemanticMarks::confirm("确认删除"), || {
                let _ =
                    register_surface_button("dedup-confirm", "删除", true, |_, _, _| {}, &capture);
            });
            capture.region(SemanticMarks::confirm("   "), || {
                let _ =
                    register_surface_button("empty-confirm", "删除", true, |_, _, _| {}, &capture);
            });
            let _ = register_surface_button_with_marks(
                "inner-confirm",
                "删除",
                true,
                SemanticMarks::confirm("同时清理缓存"),
                |_, _, _| {},
                &capture,
            );
            let _ = register_surface_button_with_marks(
                "inner-empty-confirm",
                "删除",
                true,
                SemanticMarks::confirm(""),
                |_, _, _| {},
                &capture,
            );
        });
        let (nodes, _) = capture.finish();
        assert_eq!(
            marks_of(&nodes, "inherit-confirm").confirm.as_deref(),
            Some("确认删除")
        );
        assert_eq!(
            marks_of(&nodes, "both-confirm").confirm.as_deref(),
            Some("确认删除；此操作不可恢复")
        );
        assert_eq!(
            marks_of(&nodes, "dedup-confirm").confirm.as_deref(),
            Some("确认删除")
        );
        assert_eq!(
            marks_of(&nodes, "empty-confirm").confirm.as_deref(),
            Some("确认删除")
        );
        assert_eq!(
            marks_of(&nodes, "inner-confirm").confirm.as_deref(),
            Some("确认删除；同时清理缓存")
        );
        assert_eq!(
            marks_of(&nodes, "inner-empty-confirm").confirm.as_deref(),
            Some("确认删除")
        );
    }

    #[test]
    fn region_stack_restores_on_exit_and_resets_between_captures() {
        let capture = SurfaceCapture::detached();
        capture.region(SemanticMarks::hidden(), || {
            let _ = register_surface_button("outer", "外层", true, |_, _, _| {}, &capture);
            capture.region(SemanticMarks::secret(), || {
                let _ = register_surface_button("inner", "内层", true, |_, _, _| {}, &capture);
            });
            let _ =
                register_surface_button("after-inner", "返回外层", true, |_, _, _| {}, &capture);
        });
        let _ = register_surface_button("after-region", "区域外", true, |_, _, _| {}, &capture);
        let (nodes, _) = capture.finish();
        let outer = marks_of(&nodes, "outer");
        assert!(outer.hidden && !outer.secret);
        let inner = marks_of(&nodes, "inner");
        assert!(inner.hidden && inner.secret);
        let after_inner = marks_of(&nodes, "after-inner");
        assert!(after_inner.hidden && !after_inner.secret);
        assert_eq!(marks_of(&nodes, "after-region"), SemanticMarks::default());

        // begin_component_capture 清空未退出的区域栈，finish 后不再生效。
        capture.region(SemanticMarks::secret(), || {
            let capture = SurfaceCapture::detached();
            let _ = register_surface_button("cleared", "清空", true, |_, _, _| {}, &capture);
            let (nodes, _) = capture.finish();
            assert_eq!(marks_of(&nodes, "cleared"), SemanticMarks::default());
        });
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button("fresh", "新帧", true, |_, _, _| {}, &capture);
        let (nodes, _) = capture.finish();
        assert_eq!(marks_of(&nodes, "fresh"), SemanticMarks::default());
    }

    fn node_of<'a>(nodes: &'a [SemanticNode], id: &str) -> &'a SemanticNode {
        nodes
            .iter()
            .find(|node| node.id.0 == id)
            .unwrap_or_else(|| panic!("missing node {id}"))
    }

    #[test]
    fn modal_layer_blocks_background_and_close_restores_next_frame() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button("background", "背景按钮", true, |_, _, _| {}, &capture);
        capture.modal(|| {
            let _ = register_surface_dialog("modal", "确认弹框", |_, _, _| {}, &capture);
            let _ =
                register_surface_button("modal-action", "弹框操作", true, |_, _, _| {}, &capture);
        });
        let (nodes, handlers) = capture.finish();

        // 顶层模态节点排在前面并保留动作与处理器。
        assert_eq!(nodes[0].id.0, "modal");
        assert_eq!(node_of(&nodes, "modal").actions[0].op, "close");
        assert_eq!(node_of(&nodes, "modal-action").actions[0].op, "press");
        assert!(handlers.contains_key("modal"));
        assert!(handlers.contains_key("modal-action"));

        // 背景节点降级为只读 offPage：无动作、无处理器，不产生候选。
        let background = node_of(&nodes, "background");
        assert!(!background.state.enabled);
        assert!(background.state.readonly);
        assert!(background.actions.is_empty());
        assert!(!handlers.contains_key("background"));

        let composed = compose_nodes(nodes.clone(), PageRevision(1));
        assert!(
            composed
                .publication
                .candidate(&CandidateId("modal/close".into()))
                .is_some()
        );
        assert!(
            composed
                .publication
                .candidate(&CandidateId("modal-action/press".into()))
                .is_some()
        );
        assert!(
            composed
                .publication
                .candidate(&CandidateId("background/press".into()))
                .is_none()
        );
        let state_nodes = composed.publication.snapshot.state["nodes"]
            .as_array()
            .unwrap();
        let background_state = state_nodes
            .iter()
            .find(|node| node["ref"] == "background")
            .expect("background offPage node stays in snapshot");
        assert_eq!(
            background_state["state"]["readonly"],
            serde_json::json!(true)
        );
        assert_eq!(
            background_state["state"]["enabled"],
            serde_json::json!(false)
        );

        // 关闭弹框后的下一帧背景节点恢复可执行。
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button("background", "背景按钮", true, |_, _, _| {}, &capture);
        let (nodes, handlers) = capture.finish();
        assert_eq!(node_of(&nodes, "background").actions[0].op, "press");
        assert!(handlers.contains_key("background"));
        let composed = compose_nodes(nodes, PageRevision(2));
        assert!(
            composed
                .publication
                .candidate(&CandidateId("background/press".into()))
                .is_some()
        );
    }

    #[test]
    fn nested_modal_keeps_only_topmost_layer_executable() {
        let capture = SurfaceCapture::detached();
        capture.modal(|| {
            let _ = register_surface_dialog("outer-modal", "外层弹框", |_, _, _| {}, &capture);
            capture.modal(|| {
                let _ = register_surface_dialog("inner-modal", "内层弹框", |_, _, _| {}, &capture);
                let _ = register_surface_button(
                    "inner-action",
                    "内层操作",
                    true,
                    |_, _, _| {},
                    &capture,
                );
            });
            let _ =
                register_surface_button("outer-action", "外层操作", true, |_, _, _| {}, &capture);
        });
        let (nodes, handlers) = capture.finish();

        assert_eq!(node_of(&nodes, "inner-modal").actions[0].op, "close");
        assert_eq!(node_of(&nodes, "inner-action").actions[0].op, "press");
        assert!(handlers.contains_key("inner-modal"));
        assert!(handlers.contains_key("inner-action"));
        for id in ["outer-modal", "outer-action"] {
            let node = node_of(&nodes, id);
            assert!(node.actions.is_empty(), "{id} must be read-only");
            assert!(node.state.readonly && !node.state.enabled);
            assert!(!handlers.contains_key(id), "{id} handler must be isolated");
        }

        let composed = compose_nodes(nodes, PageRevision(3));
        assert!(
            composed
                .publication
                .candidate(&CandidateId("inner-modal/close".into()))
                .is_some()
        );
        assert!(
            composed
                .publication
                .candidate(&CandidateId("inner-action/press".into()))
                .is_some()
        );
        for blocked in ["outer-modal/close", "outer-action/press"] {
            assert!(
                composed
                    .publication
                    .candidate(&CandidateId(blocked.into()))
                    .is_none(),
                "{blocked} must not become a candidate"
            );
        }
    }

    #[test]
    fn modal_off_page_preserves_region_secret_and_confirm_inheritance() {
        let capture = SurfaceCapture::detached();
        capture.region(SemanticMarks::secret(), || {
            let _ = register_surface_input(
                "background-secret",
                "密码",
                "hunter2",
                true,
                SemanticMarks::default(),
                512,
                Rc::new(|_, _, _, _| Ok(())),
                &capture,
            );
        });
        capture.modal(|| {
            capture.region(SemanticMarks::confirm("确认提交"), || {
                let _ =
                    register_surface_button("modal-submit", "提交", true, |_, _, _| {}, &capture);
            });
        });
        let (nodes, _) = capture.finish();

        let background = node_of(&nodes, "background-secret");
        assert!(background.marks.secret);
        assert!(background.state.readonly && !background.state.enabled);
        assert!(background.actions.is_empty());

        let submit = node_of(&nodes, "modal-submit");
        assert_eq!(submit.marks.confirm.as_deref(), Some("确认提交"));
        assert_eq!(submit.actions[0].op, "press");

        let composed = compose_nodes(nodes, PageRevision(4));
        let serialized = serde_json::to_string(&composed.publication).unwrap();
        assert!(!serialized.contains("hunter2"));
        assert!(
            composed
                .publication
                .candidate(&CandidateId("background-secret/set_text".into()))
                .is_none()
        );
        let submit_candidate = composed
            .publication
            .candidate(&CandidateId("modal-submit/press".into()))
            .expect("modal submit candidate");
        assert!(submit_candidate.requires_approval);
    }

    #[test]
    fn deferred_modal_overlay_blocks_earlier_nodes_until_capture_resets() {
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button("background", "背景按钮", true, |_, _, _| {}, &capture);
        // 模拟 gpui-component Root 在 NavicatMain 渲染之后构建 Dialog 层。
        capture.begin_modal_overlay();
        let _ = register_surface_dialog("root-dialog", "执行 SQL 文件", |_, _, _| {}, &capture);
        let (nodes, handlers) = capture.finish();

        assert_eq!(node_of(&nodes, "root-dialog").actions[0].op, "close");
        assert!(handlers.contains_key("root-dialog"));
        let background = node_of(&nodes, "background");
        assert!(background.actions.is_empty() && background.state.readonly);
        assert!(!handlers.contains_key("background"));
        let composed = compose_nodes(nodes, PageRevision(5));
        assert!(
            composed
                .publication
                .candidate(&CandidateId("root-dialog/close".into()))
                .is_some()
        );
        assert!(
            composed
                .publication
                .candidate(&CandidateId("background/press".into()))
                .is_none()
        );

        // 新捕获帧重置模态层，Root Dialog 关闭后背景恢复。
        let capture = SurfaceCapture::detached();
        let _ = register_surface_button("background", "背景按钮", true, |_, _, _| {}, &capture);
        let (nodes, handlers) = capture.finish();
        assert_eq!(node_of(&nodes, "background").actions[0].op, "press");
        assert!(handlers.contains_key("background"));
    }
}
