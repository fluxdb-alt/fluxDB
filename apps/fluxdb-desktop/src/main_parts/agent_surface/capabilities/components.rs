// 通用组件能力：Agent 的 press 动作执行共享组件登记的同一个处理器。

use fluxdb_app::PageKind;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct ComponentCapability;

impl Capability for ComponentCapability {
    fn scope(&self, _surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        None
    }

    fn always_available(&self) -> bool {
        true
    }

    fn project(
        &self,
        _surface: &SurfaceRead<'_>,
        _scope: &SurfaceScope,
        _out: &mut SurfaceProjection,
    ) {
    }

    fn handles(&self, op: &str, _page_kind: PageKind) -> bool {
        matches!(
            op,
            "press" | "toggle" | "set_text" | "select" | "choose" | "close"
        )
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let Some(element) = action.element.as_ref() else {
            return CapabilityResult::rejected("控件标识缺失");
        };
        let Some(handler) = ctx.app.ai_chat.surface_handlers.get(&element.0).cloned() else {
            return CapabilityResult::rejected("控件交互已失效");
        };
        let ActionContext {
            app, window, cx, ..
        } = ctx;
        if let Err(rejected) = handler(app, &action.args, window, cx) {
            return CapabilityResult::rejected(rejected.to_string());
        }
        CapabilityResult::ok(match action.op.as_str() {
            "toggle" => "已切换控件",
            "set_text" => "已设置输入",
            "select" => "已选择",
            "choose" => "已选择选项",
            "close" => "已关闭弹框",
            _ => "已点击控件",
        })
    }
}
