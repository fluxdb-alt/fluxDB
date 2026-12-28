// UI Pilot 桌面端接线：由能力层投影当前页语义并发布，执行已校验的页面动作。
//
// 只读取页面可见状态（脱敏，不含连接配置/凭据），不直接调模型或判权限。

impl NavicatMain {
    /// 人工点击与 Agent press 共用处理器；缺少绑定（或页面刚切换）时静默忽略。
    fn run_surface_handler(
        &mut self,
        id: &str,
        args: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = agent_surface::IntentDispatcher::new(agent_surface::ChangeSource::Human)
            .dispatch_local(
                agent_surface::LocalUiIntent::InvokeSurfaceHandler {
                    element: agent_surface::ElementId(id.to_string()),
                    args: args.clone(),
                },
                self,
                window,
                cx,
            );
    }

    fn clear_published_surface(&mut self) {
        let broker = self.controller.ui_page_broker();
        if let Some(previous) = self.ai_chat.pilot_page_id.take() {
            broker.clear(&previous);
        }
        self.capability_registry.leave_scope();
        self.ai_chat.pilot_signature = None;
        self.ai_chat.surface_bindings.clear();
    }

    /// 由能力层投影当前页语义，合并共享组件节点后发布给 broker。
    fn pilot_publish_active_page(&mut self, cx: &mut Context<Self>) {
        let broker = self.controller.ui_page_broker();
        // AI 主标签在前台时，操控与上下文都绑定到进入 AI 前的业务页。
        let Some(tab) = self.ai_context_source_tab().cloned() else {
            self.clear_published_surface();
            return;
        };
        let registry = self.capability_registry.clone();
        let surface = agent_surface::SurfaceRead {
            app: self,
            tab: &tab,
            cx,
        };
        let Some(scope) = registry.enter_scope(&surface) else {
            self.clear_published_surface();
            return;
        };
        let projection = registry.project(&surface, &scope);
        let mut frame = agent_surface::SurfaceFrame::new(scope.clone());
        for node in self.ai_chat.surface_nodes.clone() {
            frame.record(node);
        }
        let modal_active = self.ai_chat.surface_modal_active;
        for mut node in projection.nodes.clone() {
            // 模态打开时能力层业务动作同样属于背景页，不能绕过共享组件层的 offPage 隔离。
            if modal_active {
                agent_surface::downgrade_off_page(&mut node);
            }
            frame.record(node);
        }
        let preview =
            frame.compose_with_projection(&projection, fluxdb_app::PageRevision(0));
        let Ok(signature) = serde_json::to_string(&preview.publication) else {
            return;
        };
        if let Some(previous) = self.ai_chat.pilot_page_id.as_ref()
            && previous != &scope.page
        {
            broker.clear(previous);
        }
        if self.ai_chat.pilot_page_id.as_ref() == Some(&scope.page)
            && self.ai_chat.pilot_signature.as_deref() == Some(signature.as_str())
        {
            return;
        }
        self.ai_chat.pilot_page_id = Some(scope.page.clone());
        self.ai_chat.pilot_revision = self.ai_chat.pilot_revision.saturating_add(1).max(1);
        let revision = fluxdb_app::PageRevision(self.ai_chat.pilot_revision);
        let composed = frame.compose_with_projection(&projection, revision);
        self.ai_chat.pilot_signature = Some(signature);
        self.ai_chat.surface_bindings = composed.bindings;
        broker.publish(composed.publication);
        cx.notify();
    }

    /// 执行 app 层已校验的页面动作；需要审批时先挂起，批准后再执行。
    fn apply_ai_page_action(
        &mut self,
        action: fluxdb_app::PageAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let broker = self.controller.ui_page_broker();
        let publication = broker.latest(&action.page);
        let expired = broker.is_action_expired(&action.action_id);
        let binding = self.ai_chat.surface_bindings.get(&action.candidate_id).cloned();
        let validated = match agent_surface::validate_page_action(
            publication.as_ref(),
            &action,
            binding.as_ref(),
            expired,
            false,
        ) {
            Ok(validated) => validated,
            Err(agent_surface::RouteFailure::ApprovalRequired(_)) => {
                let Some(latest) = publication.as_ref() else {
                    broker.complete(fluxdb_app::PageReceipt {
                        action_id: action.action_id,
                        outcome: fluxdb_app::ReceiptOutcome::Stale,
                        detail: "页面快照不存在".into(),
                        revision_after: None,
                        page_after: None,
                    });
                    return;
                };
                let candidate = latest.candidate(&action.candidate_id);
                let target_label = candidate
                    .and_then(|candidate| candidate.target.as_ref())
                    .and_then(|target| latest.targets.get(target))
                    .map(|target| target.label.clone());
                let Some(plan_hash) =
                    agent_surface::page_action_plan_hash(latest, &action, binding.as_ref())
                else {
                    broker.complete(fluxdb_app::PageReceipt {
                        action_id: action.action_id,
                        outcome: fluxdb_app::ReceiptOutcome::Rejected,
                        detail: "候选已失效".into(),
                        revision_after: None,
                        page_after: None,
                    });
                    return;
                };
                let pending = PendingSurfaceApproval {
                    op: candidate
                        .map(|candidate| candidate.op.clone())
                        .unwrap_or_else(|| "unknown".into()),
                    plan_hash,
                    page_title: latest.snapshot.title.clone(),
                    target_label,
                    preview: surface_approval_preview(latest, &action),
                    action,
                };
                self.pending_surface_approval = Some(pending);
                cx.notify();
                return;
            }
            Err(failure) => {
                broker.complete(failure.receipt(&action.action_id, None));
                return;
            }
        };
        self.execute_ai_page_action(validated, window, cx);
    }

    fn execute_ai_page_action(
        &mut self,
        validated: agent_surface::ValidatedAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let broker = self.controller.ui_page_broker();
        let action = validated.action.clone();
        let Some(latest) = broker.latest(&action.page) else {
            broker.complete(fluxdb_app::PageReceipt {
                action_id: action.action_id,
                outcome: fluxdb_app::ReceiptOutcome::Stale,
                detail: "页面快照不存在".into(),
                revision_after: None,
                page_after: None,
            });
            return;
        };
        let page_kind = latest.kind;
        if validated.binding.is_none() {
            broker.complete(fluxdb_app::PageReceipt {
                action_id: action.action_id,
                outcome: fluxdb_app::ReceiptOutcome::Rejected,
                detail: "候选没有能力绑定".into(),
                revision_after: None,
                page_after: None,
            });
            return;
        }
        let registry = self.capability_registry.clone();
        let Some(tab_id) = self.ai_context_source_tab().and_then(|tab| {
            let scope = registry.current_scope(&agent_surface::SurfaceRead {
                app: self,
                tab,
                cx,
            });
            (scope.map(|scope| scope.page) == Some(action.page.clone())
                && registry
                    .mounted_scope()
                    .is_some_and(|mounted| mounted.page == action.page))
            .then_some(tab.id)
        }) else {
            broker.complete(fluxdb_app::PageReceipt {
                action_id: action.action_id,
                outcome: fluxdb_app::ReceiptOutcome::Stale,
                detail: "目标页面已不在前台".into(),
                revision_after: None,
                page_after: None,
            });
            return;
        };
        let source = agent_surface::ChangeSource::Agent {
            action_id: action.action_id.0.clone(),
        };
        let dispatcher = agent_surface::IntentDispatcher::with_registry(&registry, source.clone());
        let capability_action = agent_surface::CapabilityAction {
            op: validated.candidate.op.clone(),
            args: action.args.clone(),
            element: validated
                .binding
                .as_ref()
                .map(|binding| binding.element.clone()),
        };
        let mut ctx = agent_surface::ActionContext {
            app: self,
            window,
            cx,
            tab_id,
            page_kind,
            source,
        };
        let result = match dispatcher.dispatch(
            agent_surface::UiIntent::Capability(capability_action),
            &mut ctx,
        ) {
            agent_surface::IntentOutcome::Capability(result) => result,
            other => unreachable!("能力意图应返回 CapabilityResult: {other:?}"),
        };
        let succeeded = result.outcome == fluxdb_app::ReceiptOutcome::Ok;
        if succeeded {
            self.ai_chat.pilot_signature = None;
            self.pilot_publish_active_page(cx);
        }
        broker.complete(fluxdb_app::PageReceipt {
            action_id: action.action_id,
            outcome: result.outcome,
            detail: result.detail,
            revision_after: succeeded
                .then_some(fluxdb_app::PageRevision(self.ai_chat.pilot_revision)),
            page_after: (succeeded && result.navigates)
                .then(|| self.ai_chat.pilot_page_id.clone())
                .flatten(),
        });
    }

    fn approve_pending_surface_approval(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_surface_approval.take() else {
            return;
        };
        let action = pending.action;
        let broker = self.controller.ui_page_broker();
        let publication = broker.latest(&action.page);
        let expired = broker.is_action_expired(&action.action_id);
        let binding = self.ai_chat.surface_bindings.get(&action.candidate_id).cloned();
        let Some(latest) = publication.as_ref() else {
            broker.complete(fluxdb_app::PageReceipt {
                action_id: action.action_id,
                outcome: fluxdb_app::ReceiptOutcome::Stale,
                detail: "页面快照不存在".into(),
                revision_after: None,
                page_after: None,
            });
            cx.notify();
            return;
        };
        let Some(current_hash) =
            agent_surface::page_action_plan_hash(latest, &action, binding.as_ref())
        else {
            broker.complete(fluxdb_app::PageReceipt {
                action_id: action.action_id,
                outcome: fluxdb_app::ReceiptOutcome::Stale,
                detail: "候选已失效".into(),
                revision_after: None,
                page_after: None,
            });
            cx.notify();
            return;
        };
        if current_hash != pending.plan_hash {
            broker.complete(fluxdb_app::PageReceipt {
                action_id: action.action_id,
                outcome: fluxdb_app::ReceiptOutcome::Denied,
                detail: tr("app.ai.chat.ui_pilot.approval.changed_detail").to_string(),
                revision_after: None,
                page_after: None,
            });
            cx.notify();
            return;
        }
        match agent_surface::validate_page_action(
            publication.as_ref(),
            &action,
            binding.as_ref(),
            expired,
            true,
        ) {
            Ok(validated) => self.execute_ai_page_action(validated, window, cx),
            Err(failure) => broker.complete(failure.receipt(&action.action_id, None)),
        }
        cx.notify();
    }

    fn reject_pending_surface_approval(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_surface_approval.take() else {
            return;
        };
        self.controller
            .ui_page_broker()
            .complete(fluxdb_app::PageReceipt {
                action_id: pending.action.action_id,
                outcome: fluxdb_app::ReceiptOutcome::Denied,
                detail: tr("app.ai.chat.ui_pilot.approval.denied_detail").to_string(),
                revision_after: None,
                page_after: None,
            });
        cx.notify();
    }
}

impl NavicatMain {
    fn ai_context_source_tab(&self) -> Option<&TabState> {
        let state = self.controller.state();
        let active = state.active_tab()?;
        if !matches!(active.kind, TabKind::AiChat { .. }) {
            return Some(active);
        }
        self.ai_chat
            .context_tab
            .and_then(|id| state.tabs.iter().find(|tab| tab.id == id))
    }

    /// 当前页只向模型提供目标定位与有界选区，不携带页面正文、数据行或凭据。
    fn capture_ai_active_context(&self, cx: &App) -> fluxdb_app::UiContextSnapshot {
        let mut snapshot = fluxdb_app::capture(
            &fluxdb_app::CapturedTab::NoTab {
                connection_id: None,
                database: None,
                schema: None,
                last_object: None,
            },
            fluxdb_app::ContextLimits::default(),
        );
        let Some(tab) = self.ai_context_source_tab() else {
            return snapshot;
        };
        snapshot.tab_id = Some(tab.id.0);
        snapshot.target = tab.ai_context_target();
        if let Some(key) = tab.ai_query_pane_key()
            && let Some(editor) = self.query_editors.get(&key)
        {
            let range = editor.read(cx).selection_range().sorted();
            let text = editor.read(cx).buffer.snapshot();
            if range.start < range.end {
                snapshot.selected_text = Some(text.text_in_range(range));
            }
        }
        snapshot
    }

    fn capture_ai_context_json(&self, cx: &App) -> String {
        let snapshot = self.capture_ai_active_context(cx);
        let tab = self.ai_context_source_tab();
        let page_kind = tab
            .map(|tab| tab.ai_context_page_kind())
            .unwrap_or("no_page");
        let selection = snapshot.selected_text.as_deref().map(|text| {
            let bounded = fluxdb_app::bound_excerpt(text, fluxdb_app::ContextLimits::default());
            serde_json::json!({"text": bounded.text, "truncated": bounded.truncated})
        });
        serde_json::json!({
            "kind": "current_page",
            "page_kind": page_kind,
            "label": tab.map(|tab| tab.title.clone()),
            "tab_id": snapshot.tab_id,
            "revision": snapshot.tab_revision,
            "target": serde_json::from_str::<serde_json::Value>(&snapshot.target.to_json()).unwrap_or_default(),
            "selection": selection,
            "notes": snapshot.notes,
            "untrusted": true,
        })
        .to_string()
    }
}
