// 知识库后台导入：进度弹框、任务中心进度同步与取消。
//
// 导入在后台线程分批执行，UI 只消费进度通道并在结束时刷新一次文档列表；
// 关闭弹框不会停止任务，可从任务中心重新打开并停止。

#[derive(Clone, Debug)]
enum KnowledgeImportOutcome {
    Done { imported: usize, failed: usize },
    Canceled { imported: usize, failed: usize },
    Failed(String),
}

#[derive(Clone, Debug)]
struct KnowledgeImportRunState {
    task_center_id: u64,
    cancel: Arc<AtomicBool>,
    stage: fluxdb_core::KnowledgeImportStage,
    processed: usize,
    total: usize,
    failed: usize,
    cancel_requested: bool,
    outcome: Option<KnowledgeImportOutcome>,
}

impl KnowledgeImportRunState {
    fn is_running(&self) -> bool {
        self.outcome.is_none()
    }

    fn fraction(&self) -> Option<f32> {
        (self.total > 0).then(|| {
            (self.processed as f32 / self.total as f32).clamp(0., 1.)
        })
    }

    fn stage_label(&self) -> String {
        match self.stage {
            fluxdb_core::KnowledgeImportStage::Scanning => {
                tr("app.knowledge.import.stage_scanning").to_string()
            }
            fluxdb_core::KnowledgeImportStage::Importing => {
                tr("app.knowledge.import.stage_importing").to_string()
            }
        }
    }
}

fn knowledge_import_outcome_text(outcome: &KnowledgeImportOutcome) -> String {
    match outcome {
        KnowledgeImportOutcome::Done { imported, failed } => tr("app.knowledge.import.done")
            .replace("%{imported}", &imported.to_string())
            .replace("%{failed}", &failed.to_string()),
        KnowledgeImportOutcome::Canceled { imported, failed } => {
            let _ = failed;
            tr("app.knowledge.import.canceled").replace("%{imported}", &imported.to_string())
        }
        KnowledgeImportOutcome::Failed(error) => {
            tr("app.knowledge.import.failed").replace("%{error}", error)
        }
    }
}

fn knowledge_import_target(paths: &[String]) -> String {
    match paths {
        [] => String::new(),
        [first] => first.clone(),
        [first, rest @ ..] => format!("{first} (+{})", rest.len()),
    }
}

impl NavicatMain {
    fn start_knowledge_import(
        &mut self,
        folder_id: Option<String>,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        if self
            .knowledge_ui
            .import_run
            .as_ref()
            .is_some_and(KnowledgeImportRunState::is_running)
        {
            self.knowledge_ui.import_dialog_open = true;
            self.show_message(
                tr("app.knowledge.import.already_running"),
                AppMessageKind::Warning,
                cx,
            );
            cx.notify();
            return;
        }
        if paths.is_empty() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let task_center_id = self.task_center.begin(
            TaskCenterKind::KnowledgeImport,
            tr("app.knowledge.import.title").to_string(),
            knowledge_import_target(&paths),
            Some(cancel.clone()),
        );
        self.task_center.update_progress(
            task_center_id,
            None,
            Some(tr("app.knowledge.import.stage_scanning").to_string()),
            Some(tr("app.knowledge.import.log_started").to_string()),
        );
        self.knowledge_ui.import_run = Some(KnowledgeImportRunState {
            task_center_id,
            cancel: cancel.clone(),
            stage: fluxdb_core::KnowledgeImportStage::Scanning,
            processed: 0,
            total: 0,
            failed: 0,
            cancel_requested: false,
            outcome: None,
        });
        self.knowledge_ui.import_dialog_open = true;
        let controller = self.controller.clone();
        let cancel_for_status = cancel.clone();
        let cancel_background = cancel;
        let task = cx.spawn(async move |view, cx| {
            let (progress_tx, progress_rx) =
                mpsc::channel::<fluxdb_core::KnowledgeImportProgress>();
            let result = cx
                .background_spawn(async move {
                    controller.dispatch_knowledge_import_task(
                        folder_id,
                        paths,
                        cancel_background.as_ref(),
                        &mut |progress| {
                            let _ = progress_tx.send(progress);
                        },
                    )
                })
                .fuse();
            futures::pin_mut!(result);
            loop {
                while let Ok(progress) = progress_rx.try_recv() {
                    cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            this.apply_knowledge_import_progress(progress, cx);
                        });
                    });
                }
                if let Some(event) = result.as_mut().now_or_never() {
                    cx.update(|cx| {
                        let Some(view) = view.upgrade() else {
                            return;
                        };
                        view.update(cx, |this, cx| {
                            while let Ok(progress) = progress_rx.try_recv() {
                                this.apply_knowledge_import_progress(progress, cx);
                            }
                            this.finish_knowledge_import(event, &cancel_for_status, cx);
                        });
                    });
                    break;
                }
                smol::Timer::after(Duration::from_millis(100)).await;
            }
        });
        self.knowledge_ui.import_task = Some(task);
        cx.notify();
    }

    fn apply_knowledge_import_progress(
        &mut self,
        progress: fluxdb_core::KnowledgeImportProgress,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.knowledge_ui.import_run.as_mut() else {
            return;
        };
        run.stage = progress.stage;
        run.processed = progress.processed;
        run.total = progress.total;
        run.failed = progress.failed;
        run.cancel_requested = run.cancel.load(Ordering::Relaxed);
        let stage_label = run.stage_label();
        let stage_text = if progress.stage == fluxdb_core::KnowledgeImportStage::Importing
            && progress.total > 0
        {
            format!("{stage_label} {}/{}", progress.processed, progress.total)
        } else {
            stage_label
        };
        let fraction = run.fraction();
        let task_center_id = run.task_center_id;
        self.task_center
            .update_progress(task_center_id, fraction, Some(stage_text), None);
        cx.notify();
    }

    fn cancel_knowledge_import(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = self.knowledge_ui.import_run.as_mut() {
            run.cancel.store(true, Ordering::Relaxed);
            run.cancel_requested = true;
            let task_center_id = run.task_center_id;
            self.task_center.mark_cancel_requested(task_center_id);
        }
        cx.notify();
    }

    fn close_knowledge_import_dialog(&mut self, cx: &mut Context<Self>) {
        self.knowledge_ui.import_dialog_open = false;
        if self
            .knowledge_ui
            .import_run
            .as_ref()
            .is_some_and(|run| !run.is_running())
        {
            self.knowledge_ui.import_run = None;
        }
        cx.notify();
    }

    fn reopen_knowledge_import_dialog(&mut self, task_center_id: u64, cx: &mut Context<Self>) {
        if self
            .knowledge_ui
            .import_run
            .as_ref()
            .is_some_and(|run| run.task_center_id == task_center_id && run.is_running())
        {
            self.knowledge_ui.import_dialog_open = true;
            self.task_center.open = false;
            self.task_center.selected = None;
            cx.notify();
            return;
        }
        self.show_message(
            tr("app.task_center.open_unavailable"),
            AppMessageKind::Warning,
            cx,
        );
    }

    fn finish_knowledge_import(
        &mut self,
        event: AppEvent,
        cancel: &AtomicBool,
        cx: &mut Context<Self>,
    ) {
        self.knowledge_ui.import_task = None;
        // 结束后只刷新一次列表，导入期间不逐批重载。
        let refresh_error = match self.dispatch(AppCommand::RefreshKnowledgeDocuments, cx) {
            AppEvent::Failed(error) => Some(error.message),
            _ => None,
        };
        let outcome = match event {
            AppEvent::KnowledgeImported(summary) => {
                if summary.canceled {
                    KnowledgeImportOutcome::Canceled {
                        imported: summary.imported,
                        failed: summary.failed,
                    }
                } else {
                    KnowledgeImportOutcome::Done {
                        imported: summary.imported,
                        failed: summary.failed,
                    }
                }
            }
            AppEvent::Failed(error) => {
                let message = error.message;
                if cancel.load(Ordering::Relaxed) {
                    KnowledgeImportOutcome::Canceled {
                        imported: self
                            .knowledge_ui
                            .import_run
                            .as_ref()
                            .map(|run| run.processed.min(run.total))
                            .unwrap_or(0),
                        failed: 0,
                    }
                } else {
                    KnowledgeImportOutcome::Failed(message)
                }
            }
            _ => KnowledgeImportOutcome::Failed(
                tr("app.knowledge.import.log_no_result").to_string(),
            ),
        };
        let message = knowledge_import_outcome_text(&outcome);
        let status = match &outcome {
            KnowledgeImportOutcome::Done { imported, failed } if *failed > 0 && *imported == 0 => {
                TaskCenterStatus::Failed
            }
            KnowledgeImportOutcome::Done { .. } => TaskCenterStatus::Success,
            KnowledgeImportOutcome::Canceled { .. } => TaskCenterStatus::Canceled,
            KnowledgeImportOutcome::Failed(_) => TaskCenterStatus::Failed,
        };
        let error = match &outcome {
            KnowledgeImportOutcome::Failed(error) => Some(error.clone()),
            _ => refresh_error,
        };
        if let Some(run) = self.knowledge_ui.import_run.as_mut() {
            run.outcome = Some(outcome.clone());
            let task_center_id = run.task_center_id;
            let fraction = Some(if status == TaskCenterStatus::Success {
                1.
            } else {
                run.fraction().unwrap_or(0.)
            });
            let stage = status.label(false).to_string();
            self.task_center.update_progress(
                task_center_id,
                fraction,
                Some(stage.clone()),
                Some(message.clone()),
            );
            self.finish_task_center_record(task_center_id, status, stage, error);
        }
        let kind = match &outcome {
            KnowledgeImportOutcome::Done { failed, .. } if *failed > 0 => {
                AppMessageKind::Warning
            }
            KnowledgeImportOutcome::Done { imported, .. } if *imported == 0 => {
                // 没有可导入文档时给出空结果提示。
                self.show_message(
                    tr("app.knowledge.import.empty"),
                    AppMessageKind::Warning,
                    cx,
                );
                cx.notify();
                return;
            }
            KnowledgeImportOutcome::Done { .. } => AppMessageKind::Success,
            KnowledgeImportOutcome::Canceled { .. } => AppMessageKind::Warning,
            KnowledgeImportOutcome::Failed(_) => AppMessageKind::Error,
        };
        self.show_message(message, kind, cx);
        cx.notify();
    }
}

fn knowledge_import_modal(
    run: &KnowledgeImportRunState,
    focus_handle: FocusHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let running = run.is_running();
    let fraction = run.fraction().unwrap_or(0.);
    let progress_text = if run.total > 0 {
        tr("app.knowledge.import.progress")
            .replace("%{processed}", &run.processed.to_string())
            .replace("%{total}", &run.total.to_string())
    } else {
        String::new()
    };
    let failed_text = if run.failed > 0 {
        tr("app.knowledge.import.failed_items").replace("%{count}", &run.failed.to_string())
    } else {
        String::new()
    };
    let outcome_text = run
        .outcome
        .as_ref()
        .map(knowledge_import_outcome_text)
        .unwrap_or_else(|| run.stage_label());
    let outcome_color = match &run.outcome {
        Some(KnowledgeImportOutcome::Done { failed, .. }) if *failed > 0 => colors.warning,
        Some(KnowledgeImportOutcome::Done { .. }) => colors.success,
        Some(KnowledgeImportOutcome::Failed(_)) => colors.danger,
        Some(KnowledgeImportOutcome::Canceled { .. }) => colors.muted,
        None => colors.muted,
    };
    let cancel_label = if run.cancel_requested {
        tr("app.knowledge.import.cancel_requested")
    } else {
        tr("app.knowledge.import.cancel")
    };
    div()
        .debug_selector(|| "knowledge-import-modal".into())
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(knowledge_modal_backdrop(colors))
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.close_knowledge_import_dialog(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(440.))
                .rounded(colors.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.panel_bg)
                .shadow(vec![box_shadow(
                    px(0.),
                    px(18.),
                    px(42.),
                    px(0.),
                    hsla(0., 0., 0., if colors.is_dark { 0.42 } else { 0.18 }),
                )])
                .overflow_hidden()
                .text_color(colors.text)
                .track_focus(&focus_handle)
                .key_context("KnowledgeImportModal")
                .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
                    this.close_knowledge_import_dialog(cx);
                    cx.stop_propagation();
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_5()
                        .pt_4()
                        .pb_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(ui_text_size(17.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(tr("app.knowledge.import.title")),
                        )
                        .child(
                            div()
                                .id("knowledge-import-close")
                                .debug_selector(|| "knowledge-import-close".into())
                                .size(px(28.))
                                .rounded(colors.radius)
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover(move |style| style.bg(colors.hover))
                                .child(app_icon(AppIcon::Close, 15., colors.muted))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.close_knowledge_import_dialog(cx);
                                        cx.stop_propagation();
                                    }),
                                ),
                        ),
                )
                .child(
                    div()
                        .px_5()
                        .pb_4()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(ui_text_size(13.))
                                        .text_color(outcome_color)
                                        .child(SharedString::from(outcome_text)),
                                )
                                .when(!progress_text.is_empty(), |this| {
                                    this.child(
                                        div()
                                            .flex_none()
                                            .text_size(ui_text_size(12.))
                                            .text_color(colors.muted)
                                            .child(SharedString::from(progress_text)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .debug_selector(|| "knowledge-import-progress".into())
                                .w_full()
                                .child(
                                    Progress::new("knowledge-import-progress-bar")
                                        .value(fraction * 100.)
                                        .loading(running && run.total == 0)
                                        .color(colors.warning)
                                        .xsmall()
                                        .w_full(),
                                ),
                        )
                        .when(!failed_text.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_size(ui_text_size(11.5))
                                    .text_color(colors.warning)
                                    .child(SharedString::from(failed_text)),
                            )
                        }),
                )
                .child(div().h(px(1.)).bg(colors.border_soft))
                .child(
                    div()
                        .h(px(58.))
                        .px_5()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .when(running, |this| {
                            this.child(
                                Button::new("knowledge-import-cancel")
                                    .debug_selector(|| "knowledge-import-cancel".into())
                                    .label(cancel_label)
                                    .disabled(run.cancel_requested)
                                    .w(px(96.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_knowledge_import(cx);
                                        cx.stop_propagation();
                                    })),
                            )
                        })
                        .when(!running, |this| {
                            this.child(
                                Button::new("knowledge-import-close-footer")
                                    .debug_selector(|| "knowledge-import-close-footer".into())
                                    .label(tr("app.common.close"))
                                    .w(px(78.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_knowledge_import_dialog(cx);
                                        cx.stop_propagation();
                                    })),
                            )
                        }),
                ),
        )
}
