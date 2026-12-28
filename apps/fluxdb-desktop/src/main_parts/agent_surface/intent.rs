// 统一意图分派：共享组件本地交互、AppCommand 与页面能力动作共用同一入口与变更来源。

use fluxdb_app::{AppCommand, AppEvent};
use gpui::{Context, Window};

use crate::NavicatMain;

use super::change::{ChangeSource, with_change_source};
use super::model::ElementId;
use super::registry::{ActionContext, CapabilityAction, CapabilityRegistry, CapabilityResult};

/// 共享组件点击等桌面本地交互。
#[derive(Clone, Debug)]
pub enum LocalUiIntent {
    InvokeSurfaceHandler {
        element: ElementId,
        args: serde_json::Value,
    },
}

/// 桌面端统一意图：业务命令、本地交互与页面能力最终都经 `IntentDispatcher` 执行。
#[derive(Clone, Debug)]
pub enum UiIntent {
    Dispatch(Box<AppCommand>),
    /// 共享组件本地动作；人工点击没有 ActionContext 时经 `dispatch_local` 执行。
    #[allow(dead_code)]
    Local(LocalUiIntent),
    Capability(CapabilityAction),
}

/// 分派结果；调用方按意图类别取对应结果。
#[derive(Clone, Debug)]
pub enum IntentOutcome {
    Event(Box<AppEvent>),
    Local,
    Capability(CapabilityResult),
}

/// 统一执行 intent 并设置 `ChangeSource`；嵌套/恢复由 `with_change_source` 负责。
pub struct IntentDispatcher<'a> {
    registry: Option<&'a CapabilityRegistry>,
    source: ChangeSource,
}

impl<'a> IntentDispatcher<'a> {
    /// 仅执行 `Dispatch` / `Local`（或按需回退到内置能力表）。
    pub fn new(source: ChangeSource) -> Self {
        Self {
            registry: None,
            source,
        }
    }

    /// 绑定能力注册表，供 AI/能力意图复用同一份能力表。
    pub fn with_registry(registry: &'a CapabilityRegistry, source: ChangeSource) -> Self {
        Self {
            registry: Some(registry),
            source,
        }
    }

    fn scoped<T>(&self, run: impl FnOnce() -> T) -> T {
        with_change_source(self.source.clone(), run)
    }

    /// 执行三类 intent；调用期间 `ChangeContext` 与 `ActionContext.source` 均为本来源。
    pub fn dispatch(&self, intent: UiIntent, ctx: &mut ActionContext<'_, '_>) -> IntentOutcome {
        let source = self.source.clone();
        ctx.source = source;
        self.scoped(move || match intent {
            UiIntent::Capability(action) => {
                let result = match self.registry {
                    Some(registry) => registry.invoke(&action, ctx),
                    None => CapabilityResult::rejected("能力注册表未绑定"),
                };
                IntentOutcome::Capability(result)
            }
            UiIntent::Dispatch(command) => {
                let ActionContext { app, cx, .. } = ctx;
                IntentOutcome::Event(Box::new(app.dispatch(*command, cx)))
            }
            UiIntent::Local(local) => {
                let ActionContext {
                    app, window, cx, ..
                } = ctx;
                invoke_local(local, app, window, cx);
                IntentOutcome::Local
            }
        })
    }

    /// 共享组件人工点击没有标签/页面上下文，直接用 app/window/cx 执行本地意图。
    pub fn dispatch_local(
        &self,
        intent: LocalUiIntent,
        app: &mut NavicatMain,
        window: &mut Window,
        cx: &mut Context<NavicatMain>,
    ) -> IntentOutcome {
        self.scoped(|| {
            invoke_local(intent, app, window, cx);
            IntentOutcome::Local
        })
    }
}

fn invoke_local(
    intent: LocalUiIntent,
    app: &mut NavicatMain,
    window: &mut Window,
    cx: &mut Context<NavicatMain>,
) {
    match intent {
        LocalUiIntent::InvokeSurfaceHandler { element, args } => {
            // 缺少绑定（或页面刚切换）时静默忽略，与人工点击保持同一语义。
            let Some(handler) = app.ai_chat.surface_handlers.get(&element.0).cloned() else {
                return;
            };
            let _ = handler(app, &args, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use fluxdb_app::{AppController, ReceiptOutcome, TabId};
    use fluxdb_core::Settings;
    use fluxdb_storage::{FileStorage, Storage as _};
    use gpui::{AppContext as _, TestAppContext};
    use gpui_component::{Root, ThemeMode};

    use super::super::components::SurfaceHandler;
    use super::*;
    use crate::agent_surface::{current_change_context, reject_agent_change};
    use crate::{app_assets_base_path, extend_component_i18n, init_i18n, navicat_main_new};

    #[test]
    fn dispatcher_scopes_change_source_and_restores_outer_layer() {
        with_change_source(ChangeSource::Human, || {
            let dispatcher = IntentDispatcher::new(ChangeSource::Agent {
                action_id: "a1".into(),
            });
            let observed = dispatcher.scoped(|| current_change_context().source().clone());
            assert_eq!(
                observed,
                ChangeSource::Agent {
                    action_id: "a1".into()
                }
            );
            assert_eq!(current_change_context().source(), &ChangeSource::Human);
        });
        assert_eq!(current_change_context().source(), &ChangeSource::System);
    }

    #[gpui::test]
    fn dispatcher_routes_local_capability_and_dispatch_with_source(cx: &mut TestAppContext) {
        let _guard = crate::i18n_e2e_tests::locale_guard();
        let temp = tempfile::tempdir().expect("isolated profile");
        let storage = FileStorage::new(temp.path().join("profile"));
        let settings = Settings {
            locale: "en".into(),
            show_sidebar: false,
            ..Default::default()
        };
        storage.save_settings(&settings).expect("settings");
        init_i18n(
            &app_assets_base_path().join("locales"),
            &storage.root_dir().join("locales"),
            "en",
        );
        let mut controller = AppController::new();
        controller.dispatch(AppCommand::SaveSettings(settings));
        cx.update(|cx| {
            extend_component_i18n();
            gpui_component::init(cx);
        });
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let view = cx.new(|cx| {
                let mut app = navicat_main_new(window, cx, controller, storage, ThemeMode::Light);
                app.ai_chat.recovery_pending = false;
                app
            });
            Root::new(view, window, cx)
        });
        let view = cx.update(|window, cx| {
            window
                .root::<Root>()
                .expect("root")
                .expect("typed root")
                .read(cx)
                .view()
                .clone()
                .downcast::<NavicatMain>()
                .expect("production view")
        });

        let local_source = Rc::new(RefCell::new(None));
        let local_args = Rc::new(RefCell::new(None));
        let local_hits = Rc::new(Cell::new(0usize));
        let local_handler: SurfaceHandler = {
            let local_source = local_source.clone();
            let local_args = local_args.clone();
            let local_hits = local_hits.clone();
            Rc::new(move |_app, args, _window, _cx| {
                local_hits.set(local_hits.get() + 1);
                *local_source.borrow_mut() = Some(current_change_context().source().clone());
                *local_args.borrow_mut() = Some(args.clone());
                Ok(())
            })
        };
        view.update(cx, |app, _cx| {
            app.ai_chat
                .surface_handlers
                .insert("local-button".into(), local_handler);
        });

        let local_outcome = view.update_in(cx, |app, window, cx| {
            IntentDispatcher::new(ChangeSource::Human).dispatch_local(
                LocalUiIntent::InvokeSurfaceHandler {
                    element: ElementId("local-button".into()),
                    args: serde_json::json!({ "clicked": true }),
                },
                app,
                window,
                cx,
            )
        });
        assert!(matches!(local_outcome, IntentOutcome::Local));
        assert_eq!(local_hits.get(), 1);
        assert_eq!(
            local_args.borrow().clone(),
            Some(serde_json::json!({ "clicked": true }))
        );
        assert_eq!(local_source.borrow().clone(), Some(ChangeSource::Human));
        // 缺失绑定静默忽略，不改变来源。
        let missing_outcome = view.update_in(cx, |app, window, cx| {
            IntentDispatcher::new(ChangeSource::Human).dispatch_local(
                LocalUiIntent::InvokeSurfaceHandler {
                    element: ElementId("missing".into()),
                    args: serde_json::Value::Null,
                },
                app,
                window,
                cx,
            )
        });
        assert!(matches!(missing_outcome, IntentOutcome::Local));
        assert_eq!(local_hits.get(), 1);
        assert_eq!(current_change_context().source(), &ChangeSource::System);

        let local_agent_source = ChangeSource::Agent {
            action_id: "local-a1".into(),
        };
        let local_intent_outcome = view.update_in(cx, |app, window, cx| {
            let mut action_ctx = ActionContext {
                app,
                window,
                cx,
                tab_id: TabId(1),
                page_kind: fluxdb_app::PageKind::Other,
                source: ChangeSource::System,
            };
            let outcome = IntentDispatcher::new(local_agent_source.clone()).dispatch(
                UiIntent::Local(LocalUiIntent::InvokeSurfaceHandler {
                    element: ElementId("local-button".into()),
                    args: serde_json::json!({ "second": true }),
                }),
                &mut action_ctx,
            );
            assert_eq!(action_ctx.source, local_agent_source);
            outcome
        });
        assert!(matches!(local_intent_outcome, IntentOutcome::Local));
        assert_eq!(local_hits.get(), 2);
        assert_eq!(local_source.borrow().clone(), Some(local_agent_source));

        let capability_source = Rc::new(RefCell::new(None));
        let capability_args = Rc::new(RefCell::new(None));
        let capability_hits = Rc::new(Cell::new(0usize));
        let capability_handler: SurfaceHandler = {
            let capability_source = capability_source.clone();
            let capability_args = capability_args.clone();
            let capability_hits = capability_hits.clone();
            Rc::new(move |_app, args, _window, _cx| {
                capability_hits.set(capability_hits.get() + 1);
                *capability_source.borrow_mut() = Some(current_change_context().source().clone());
                *capability_args.borrow_mut() = Some(args.clone());
                Ok(())
            })
        };
        view.update(cx, |app, _cx| {
            app.ai_chat
                .surface_handlers
                .insert("capability-button".into(), capability_handler);
        });

        let registry = CapabilityRegistry::builtin();
        registry.mount_scope_for_test(super::super::frame::SurfaceScope {
            page: fluxdb_app::PageId::new("test-page"),
            kind: fluxdb_app::PageKind::Other,
            title: "测试页面".into(),
            busy: false,
        });
        let agent_source = ChangeSource::Agent {
            action_id: "a1".into(),
        };
        let dispatcher = IntentDispatcher::with_registry(&registry, agent_source.clone());
        let capability_result = view.update_in(cx, |app, window, cx| {
            let mut action_ctx = ActionContext {
                app,
                window,
                cx,
                tab_id: TabId(1),
                page_kind: fluxdb_app::PageKind::Other,
                source: ChangeSource::Human,
            };
            let outcome = dispatcher.dispatch(
                UiIntent::Capability(CapabilityAction {
                    op: "press".into(),
                    args: serde_json::json!({ "capability": true }),
                    element: Some(ElementId("capability-button".into())),
                }),
                &mut action_ctx,
            );
            assert_eq!(action_ctx.source, agent_source);
            match outcome {
                IntentOutcome::Capability(result) => result,
                other => panic!("unexpected outcome: {other:?}"),
            }
        });
        assert_eq!(capability_result.outcome, ReceiptOutcome::Ok);
        assert_eq!(capability_hits.get(), 1);
        assert_eq!(
            capability_args.borrow().clone(),
            Some(serde_json::json!({ "capability": true }))
        );
        assert_eq!(
            capability_source.borrow().clone(),
            Some(agent_source.clone())
        );
        assert_eq!(current_change_context().source(), &ChangeSource::System);

        let rejected_hits = Rc::new(Cell::new(0usize));
        let rejected_handler: SurfaceHandler = {
            let rejected_hits = rejected_hits.clone();
            Rc::new(move |_app, _args, _window, _cx| {
                reject_agent_change()?;
                rejected_hits.set(rejected_hits.get() + 1);
                Ok(())
            })
        };
        view.update(cx, |app, _cx| {
            app.ai_chat
                .surface_handlers
                .insert("rejected-button".into(), rejected_handler);
        });
        let rejected_result = view.update_in(cx, |app, window, cx| {
            let mut action_ctx = ActionContext {
                app,
                window,
                cx,
                tab_id: TabId(1),
                page_kind: fluxdb_app::PageKind::Other,
                source: ChangeSource::Human,
            };
            match dispatcher.dispatch(
                UiIntent::Capability(CapabilityAction {
                    op: "press".into(),
                    args: serde_json::json!({}),
                    element: Some(ElementId("rejected-button".into())),
                }),
                &mut action_ctx,
            ) {
                IntentOutcome::Capability(result) => result,
                other => panic!("unexpected outcome: {other:?}"),
            }
        });
        assert_eq!(rejected_result.outcome, ReceiptOutcome::Rejected);
        assert!(rejected_result.detail.contains("不允许"));
        assert_eq!(rejected_hits.get(), 0);
        // 同一处理器在人工来源下不被拒绝，证明拒绝只拦截 Agent。
        view.update_in(cx, |app, window, cx| {
            IntentDispatcher::new(ChangeSource::Human).dispatch_local(
                LocalUiIntent::InvokeSurfaceHandler {
                    element: ElementId("rejected-button".into()),
                    args: serde_json::json!({}),
                },
                app,
                window,
                cx,
            );
        });
        assert_eq!(rejected_hits.get(), 1);

        let dispatcher = IntentDispatcher::new(agent_source.clone());
        let (dispatch_outcome, ctx_event) = view.update_in(cx, |app, window, cx| {
            let mut action_ctx = ActionContext {
                app,
                window,
                cx,
                tab_id: TabId(1),
                page_kind: fluxdb_app::PageKind::Other,
                source: agent_source.clone(),
            };
            let outcome = dispatcher.dispatch(
                UiIntent::Dispatch(Box::new(AppCommand::SaveSettings(Settings::default()))),
                &mut action_ctx,
            );
            let ctx_event = action_ctx.dispatch(AppCommand::SaveSettings(Settings::default()));
            (outcome, ctx_event)
        });
        assert!(matches!(
            dispatch_outcome,
            IntentOutcome::Event(event) if matches!(*event, AppEvent::SettingsSaved)
        ));
        assert_eq!(ctx_event, AppEvent::SettingsSaved);
    }
}
