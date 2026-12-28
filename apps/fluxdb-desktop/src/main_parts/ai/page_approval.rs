// 页面写操作审批卡：动作已通过结构与 revision 校验，等待人工批准后才执行。

const MAX_SURFACE_APPROVAL_PREVIEW_CHARS: usize = 2_000;

/// 待审批的页面动作；只保存动作与展示所需的有界文本，不保存凭据或页面正文。
#[derive(Clone)]
struct PendingSurfaceApproval {
    action: fluxdb_app::PageAction,
    plan_hash: String,
    op: String,
    page_title: String,
    target_label: Option<String>,
    preview: Option<String>,
}

fn surface_approval_preview(
    publication: &fluxdb_app::PagePublication,
    action: &fluxdb_app::PageAction,
) -> Option<String> {
    let has_args = action
        .args
        .as_object()
        .is_some_and(|args| !args.is_empty());
    let raw = if has_args {
        serde_json::to_string_pretty(&action.args).ok()
    } else {
        publication
            .snapshot
            .state
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    }?;
    if raw.trim().is_empty() {
        return None;
    }
    let mut preview: String = raw
        .chars()
        .take(MAX_SURFACE_APPROVAL_PREVIEW_CHARS)
        .collect();
    if raw.chars().count() > MAX_SURFACE_APPROVAL_PREVIEW_CHARS {
        preview.push('…');
    }
    Some(preview)
}

fn page_approval_modal(
    pending: PendingSurfaceApproval,
    focus_handle: FocusHandle,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    let row = |label: SharedString, value: SharedString| {
        div()
            .flex()
            .items_start()
            .gap_2()
            .child(
                div()
                    .w(px(76.))
                    .flex_none()
                    .text_color(colors.muted)
                    .child(label),
            )
            .child(
                div()
                    .min_w(px(0.))
                    .flex_1()
                    .whitespace_normal()
                    .child(value),
            )
    };
    div()
        .id("PageActionApprovalModal")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(if colors.is_dark {
            hsla(220. / 360., 0.12, 0.08, 0.54)
        } else {
            hsla(210. / 360., 0.20, 0.20, 0.16)
        })
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.reject_pending_surface_approval(cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .id("page-approval-panel")
                .w(px(560.))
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
                .key_context("PageActionApprovalModal")
                .on_action(cx.listener(|this, _: &CancelDialog, _, cx| {
                    this.reject_pending_surface_approval(cx);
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
                                .child(tr("app.ai.chat.ui_pilot.approval.title")),
                        )
                        .child(
                            div()
                                .id("page-approval-close")
                                .aria_label(tr("app.common.close"))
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
                                    cx.listener(move |this, _, _, cx| {
                                        this.reject_pending_surface_approval(cx);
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
                        .gap_3()
                        .text_size(ui_text_size(13.))
                        .child(
                            div()
                                .text_color(colors.muted)
                                .child(tr("app.ai.chat.ui_pilot.approval.description")),
                        )
                        .child(row(
                            tr("app.ai.chat.ui_pilot.approval.operation"),
                            ai_pilot_step_label(&pending.op),
                        ))
                        .when(!pending.page_title.trim().is_empty(), |this| {
                            this.child(row(
                                tr("app.ai.chat.ui_pilot.approval.page"),
                                SharedString::from(pending.page_title.clone()),
                            ))
                        })
                        .when_some(pending.target_label.clone(), |this, target| {
                            this.child(row(
                                tr("app.ai.chat.ui_pilot.approval.target"),
                                SharedString::from(target),
                            ))
                        })
                        .when_some(pending.preview.clone(), |this, preview| {
                            this.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(ui_text_size(11.))
                                            .text_color(colors.muted)
                                            .child(tr("app.ai.chat.ui_pilot.approval.detail")),
                                    )
                                    .child(
                                        div()
                                            .max_h(px(180.))
                                            .overflow_y_scrollbar()
                                            .rounded(colors.radius)
                                            .border_1()
                                            .border_color(colors.border_soft)
                                            .bg(colors.canvas_bg)
                                            .px_2p5()
                                            .py_2()
                                            .text_size(ui_text_size(11.))
                                            .line_height(ui_text_size(17.))
                                            .font_family(PLATFORM_MONOSPACE_FONT)
                                            .whitespace_normal()
                                            .child(preview),
                                    ),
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
                        .child(
                            div()
                                .debug_selector(|| "page-approval-reject".into())
                                .child(
                                    Button::new("page-approval-reject")
                                        .label(tr("app.ai.chat.ui_pilot.approval.reject"))
                                        .w(px(92.))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.reject_pending_surface_approval(cx);
                                            cx.stop_propagation();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "page-approval-approve".into())
                                .child(
                                    Button::new("page-approval-approve")
                                        .label(tr("app.ai.chat.ui_pilot.approval.approve"))
                                        .primary()
                                        .w(px(132.))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.approve_pending_surface_approval(window, cx);
                                            cx.stop_propagation();
                                        })),
                                ),
                        ),
                ),
        )
}
