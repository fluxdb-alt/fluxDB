// ER 画布视口交互层（er-ui-relationship-canvas.md §7/§8）。
//
// 画布 div 树：尺寸探针 + 连线绘制层 + 节点层 + 汇总徽标层。
// - 空白拖动平移画布；表头按住拖动单表（4px 阈值，未移动释放 = 选择）；
//   字段区滚轮只滚字段；滚动条拖拽只调滚动；按钮/徽标点击不穿透。
// - 每帧由 scene + 可变环境（坐标/滚动/选中/固定）物化 ErFrame：
//   节点网格索引查询可见节点，边按两端卡片联合包围盒保守筛选后解析字段端口并路由。
// - 拖动/滚动只更新对应状态并 notify，不重建场景拓扑、不每帧全图布局。

/// 折线拐角圆角半径（px）。
const EDGE_CORNER_R: f32 = 7.0;
/// 字段端口点半径（px）。
const PORT_R: f32 = 3.0;
/// 节点拖动开始阈值（px）。
const NODE_DRAG_THRESHOLD: f32 = 4.0;

/// 画布主视图。scene/frame 为 None 时仍渲染探针以测量画布尺寸并触发建场景。
#[allow(clippy::too_many_arguments)]
fn er_canvas_view(
    tab_id: TabId,
    scene: Option<Rc<ErScene>>,
    frame: Option<ErFrame>,
    viewport: ErViewport,
    canvas_size: Option<(f32, f32)>,
    expandable: bool,
    field_highlight: Option<(String, String)>,
    overlay: ErCanvasOverlay,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> impl IntoElement {
    let current_tab = tab_id;
    let selected_idx = frame
        .as_ref()
        .and_then(|f| f.node_views.iter().find(|v| v.selected).map(|v| v.idx));
    let er_scale = viewport.safe_scale();
    let lod = ErLod::from_scale(er_scale);
    // 可见节点的汇总徽标数据：(世界位置, 表名, 方向, 计数)。低缩放/无字段时隐藏。
    let badges: Vec<(f32, f32, String, bool, usize)> = frame
        .as_ref()
        .map(|f| {
            let mut out = Vec::new();
            if !lod.shows_fields() {
                return out;
            }
            for &i in &f.visible_nodes {
                let v = &f.node_views[i];
                let meta = {
                    let s = scene.as_ref().unwrap();
                    &s.nodes[v.idx]
                };
                let bx = v.x + v.width;
                let (top, bottom) = summary_counts(meta, v.scroll_px);
                if top > 0 {
                    out.push((bx, v.y + field_viewport_offset(), v.name.to_string(), true, top));
                }
                if bottom > 0 {
                    let rows = meta.columns.len().min(MAX_FIELD_ROWS) as f32;
                    out.push((
                        bx,
                        v.y + field_viewport_offset() + rows * NODE_FIELD_ROW,
                        v.name.to_string(),
                        false,
                        bottom,
                    ));
                }
            }
            out
        })
        .unwrap_or_default();

    // 焦点 = 悬停表（优先）或选中表；用于边高亮与无关节点/边淡化。
    let focus_idx: Option<usize> = {
        let hover_idx = overlay.hover_table.as_deref().and_then(|name| {
            scene
                .as_ref()
                .and_then(|s| s.nodes.iter().find(|m| m.name == name).map(|m| m.idx))
        });
        hover_idx.or(selected_idx)
    };
    let mut related_nodes: std::collections::HashSet<usize> = std::collections::HashSet::new();
    if let (Some(focus), Some(s)) = (focus_idx, scene.as_ref()) {
        related_nodes.insert(focus);
        for e in &s.edges {
            if e.from_idx == focus {
                related_nodes.insert(e.to_idx);
            }
            if e.to_idx == focus {
                related_nodes.insert(e.from_idx);
            }
        }
    }

    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .overflow_hidden()
                .bg(colors.canvas_bg)
                .id(format!("er-canvas-root-{}", tab_id.0))
                // 指针离开画布时清除边的悬停高亮与说明浮层，避免残留。
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        return;
                    }
                    let mut canvas = this.er_canvas.borrow_mut();
                    if canvas.er_hover_edge.get(&current_tab).and_then(|h| h.as_ref()).is_some() {
                        canvas.er_hover_edge.insert(current_tab, None);
                        drop(canvas);
                        cx.notify();
                    }
                }))
                // 尺寸探针：回报画布真实可见区域并触发建场景。
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .child(ErCanvasProbe { tab_id, view: cx.entity().clone() }),
                )
                // 空白：点击先试命中关系线（选中说明），否则取消选择并开始平移。
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        // 世界坐标 = (屏幕坐标 - 画布原点 - pan) / scale（绘制 `world*scale + pan + origin`，命中须一致）。
                        let (ox, oy) = this.er_canvas.borrow().er_canvas_origins.get(&current_tab).copied().unwrap_or((0.0, 0.0));
                        let vp = this.er_canvas.borrow().er_viewports.get(&current_tab).copied().unwrap_or_default();
                        let wx = vp.to_world_x(f32::from(event.position.x) - ox);
                        let wy = vp.to_world_y(f32::from(event.position.y) - oy);
                        this.er_canvas
                            .borrow_mut()
                            .er_hover_edge
                            .insert(current_tab, None);
                        // 关系线命中：只扫本帧可见折线（有界）。命中返回说明文本 + 逻辑关系 id
                        // （物理外键 id 为 None）。克隆避免持有对 this 的不可变借用。
                        let hit_edge = this.er_canvas.borrow_mut().er_frame_edges
                            .get(&current_tab)
                            .and_then(|edges| {
                                edges
                                    .iter()
                                    .filter(|e| e.points.windows(2).any(|w| {
                                        dist_point_seg(wx, wy, w[0], w[1]) <= 6.0
                                    }))
                                    .next()
                            })
                            .cloned();
                        this.mark_er_interacted(current_tab);
                        if let Some(edge) = hit_edge {
                            // 本地逻辑关系：点击直接展开抽屉并选中该关系（供编辑/确认）；物理外键仅提示。
                            if let Some(rel_id) = edge.logical_rel_id {
                                this.er_select_relationship(current_tab, rel_id.to_string(), cx);
                            } else {
                                this.show_message(edge.desc.to_string(), AppMessageKind::Info, cx);
                            }
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        if this.er_canvas.borrow().er_selected_table.get(&current_tab).cloned().flatten().is_some() {
                            this.er_canvas.borrow_mut().er_selected_table.insert(current_tab, None);
                        }
                        this.er_canvas.borrow_mut().er_field_highlights.remove(&current_tab);
                        // 借用注意：左值 borrow_mut 与右值内 borrow 同语句=双重借用 panic。
                        // 先取 pan 快照（右值），再写 viewport_drag。
                        let (drag_pan_x, drag_pan_y) = {
                            let c = this.er_canvas.borrow();
                            (
                                c.er_viewports.get(&current_tab).map(|v| v.pan_x).unwrap_or(0.0),
                                c.er_viewports.get(&current_tab).map(|v| v.pan_y).unwrap_or(0.0),
                            )
                        };
                        this.er_canvas.borrow_mut().er_viewport_drag = Some((
                            current_tab,
                            f32::from(event.position.x),
                            f32::from(event.position.y),
                            drag_pan_x,
                            drag_pan_y,
                        ));
                        cx.notify();
                    }),
                )
                .on_mouse_move(
                    cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                        // 字段连线拖拽：更新光标 + 吸附目标行；其余拖拽行为在拖线期间全部挂起。
                        let link_tab = this.er_canvas.borrow().er_link_drag.as_ref().map(|d| d.tab);
                        if link_tab == Some(current_tab) {
                            if event.pressed_button != Some(MouseButton::Left) {
                                this.er_canvas.borrow_mut().er_link_drag = None;
                                cx.notify();
                                return;
                            }
                            let (ox, oy) = this.er_canvas.borrow().er_canvas_origins.get(&current_tab).copied().unwrap_or((0.0, 0.0));
                            let vp = this.er_canvas.borrow().er_viewports.get(&current_tab).copied().unwrap_or_default();
                            let sx = f32::from(event.position.x) - ox;
                            let sy = f32::from(event.position.y) - oy;
                            // 吸附：命中真实字段行即吸附该行端口（靠光标近的一侧）；否则跟手。
                            let (nodes, nodes_scene) = {
                                let c = this.er_canvas.borrow();
                                (
                                    c.er_frame_nodes.get(&current_tab).cloned().unwrap_or_default(),
                                    this.er_scenes.get(&current_tab).cloned(),
                                )
                            };
                            let wx = vp.to_world_x(sx);
                            let wy = vp.to_world_y(sy);
                            let target = nodes_scene.as_ref().and_then(|s| {
                                field_row_at(&nodes, &s.nodes, wx, wy, vp.safe_scale()).map(|(t, c)| {
                                    let side = nearest_port_side(&nodes, &t, wx);
                                    (t, c, side)
                                })
                            });
                            // 过滤：不允许连回源表自身（自关联走已有编辑入口）。
                            let from_table = this.er_canvas.borrow().er_link_drag.as_ref().map(|d| d.from_table.clone());
                            let target = target.filter(|(t, _, _)| from_table.as_deref() != Some(t.as_str()));
                            // 未命中字段行：若落在另一张表卡片上（表头/页脚/字段未加载），
                            // 记录目标表 + 空列名 → 释放后只预填左右表，字段留给表单选。
                            let target = target.or_else(|| {
                                node_at(&nodes, wx, wy)
                                    .filter(|t| from_table.as_deref() != Some(t.as_str()))
                                    .map(|t| (t, String::new(), ErPortSide::Left))
                            });
                            let mut canvas = this.er_canvas.borrow_mut();
                            if let Some(d) = canvas.er_link_drag.as_mut() {
                                d.cursor = (sx, sy);
                                d.target = target;
                            }
                            drop(canvas);
                            cx.notify();
                            return;
                        }
                        // 节点拖动：超阈值才开始移动该表；连线端点/邻接边随坐标每帧重解析。
                        let drag_snapshot = this.er_canvas.borrow_mut().er_node_drag.clone();
                        if let Some((tab, name, dx, dy, ox, oy, moved)) = drag_snapshot {
                            if tab == current_tab {
                                let cxp = f32::from(event.position.x);
                                let cyp = f32::from(event.position.y);
                                let moved_now =
                                    moved || ((cxp - dx).abs() > NODE_DRAG_THRESHOLD || (cyp - dy).abs() > NODE_DRAG_THRESHOLD);
                                if event.pressed_button != Some(MouseButton::Left) {
                                    this.finish_node_drag(current_tab);
                                } else if moved_now {
                                    // 借用注意：viewport 读取放在场景坐标可变借入前，避免 RefCell 冲突。
                                    let vp = this.er_canvas.borrow().er_viewports.get(&tab).copied().unwrap_or_default();
                                    if let Some(pos) = this.er_canvas.borrow_mut().er_scene_positions
                                        .get_mut(&tab)
                                        .and_then(|m| m.get_mut(&name))
                                    {
                                        // 屏幕增量 ÷ scale 才是世界增量（视图变换缩放，§六.24）。
                                        let inv = 1.0 / vp.safe_scale();
                                        *pos = (ox + (cxp - dx) * inv, oy + (cyp - dy) * inv);
                                    }
                                    this.er_canvas.borrow_mut().er_node_drag = Some((tab, name.clone(), dx, dy, ox, oy, true));
                                    this.er_canvas.borrow_mut().er_pinned.entry(tab).or_default().insert(name);
                                    this.mark_er_interacted(tab);
                                }
                                cx.notify();
                            }
                        }
                        let viewport_drag = this.er_canvas.borrow_mut().er_viewport_drag.clone();
                        if let Some((tab, down_x, down_y, pan_x, pan_y)) = viewport_drag {
                            if event.pressed_button != Some(MouseButton::Left) {
                                this.er_canvas.borrow_mut().er_viewport_drag = None;
                                cx.notify();
                            } else if tab == current_tab {
                                let mut canvas = this.er_canvas.borrow_mut();
                                let vp = canvas.er_viewports.entry(tab).or_default();
                                vp.pan_x = pan_x + (f32::from(event.position.x) - down_x);
                                vp.pan_y = pan_y + (f32::from(event.position.y) - down_y);
                                drop(canvas);
                                cx.notify();
                            }
                        }
                        let scroll_drag = this.er_canvas.borrow_mut().er_scroll_drag.clone();
                        if let Some((tab, _name)) = scroll_drag {
                            if tab == current_tab && event.pressed_button != Some(MouseButton::Left) {
                                this.er_canvas.borrow_mut().er_scroll_drag = None;
                                cx.notify();
                            }
                        }
                        // 无拖拽时检测悬停关系线（有界：仅本帧可见折线），用于高亮与说明浮层。
                        let dragging = {
                            let c = this.er_canvas.borrow();
                            event.pressed_button.is_some()
                                || c.er_viewport_drag.is_some()
                                || c.er_node_drag.is_some()
                                || c.er_scroll_drag.is_some()
                                || c.er_link_drag.is_some()
                        };
                        let (ox, oy) = this.er_canvas.borrow().er_canvas_origins.get(&current_tab).copied().unwrap_or((0.0, 0.0));
                        let vp = this.er_canvas.borrow().er_viewports.get(&current_tab).copied().unwrap_or_default();
                        let screen_x = f32::from(event.position.x) - ox;
                        let screen_y = f32::from(event.position.y) - oy;
                        let new_hover = if dragging {
                            None
                        } else {
                            let wx = vp.to_world_x(screen_x);
                            let wy = vp.to_world_y(screen_y);
                            let threshold = 6.0 / vp.safe_scale().max(ER_MIN_SCALE);
                            this.er_canvas
                                .borrow()
                                .er_frame_edges
                                .get(&current_tab)
                                .and_then(|edges| er_edge_hit(edges, wx, wy, threshold))
                                .map(|(idx, desc)| ErHoverEdge {
                                    idx,
                                    desc,
                                    screen_x,
                                    screen_y,
                                })
                        };
                        let changed = {
                            let mut canvas = this.er_canvas.borrow_mut();
                            let before = canvas.er_hover_edge.get(&current_tab).cloned().flatten();
                            let same = match (&before, &new_hover) {
                                (Some(a), Some(b)) => {
                                    a.idx == b.idx && a.screen_x == b.screen_x && a.screen_y == b.screen_y
                                }
                                (None, None) => true,
                                _ => false,
                            };
                            if !same {
                                canvas.er_hover_edge.insert(current_tab, new_hover.clone());
                            } else if let Some(b) = &new_hover {
                                canvas.er_hover_edge.insert(current_tab, Some(b.clone()));
                            }
                            !same
                        };
                        if changed {
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _event: &gpui::MouseUpEvent, window, cx| {
                        // 字段连线释放：命中目标字段端口 → 打开关系表单并预填该字段配对（§手动连线）。
                        let link = this.er_canvas.borrow_mut().er_link_drag.take();
                        if let Some(d) = link {
                            if d.tab == current_tab {
                                let from_t = d.from_table.clone();
                                let from_c = d.from_column.clone();
                                this.mark_er_interacted(current_tab);
                                let self_drop = d
                                    .target
                                    .as_ref()
                                    .is_some_and(|(t, c, _)| t == &from_t && c == &from_c);
                                match d.target.as_ref() {
                                    Some((to_t, to_c, _)) if !self_drop => {
                                        this.er_prepare_new_relationship_from_ports(
                                            current_tab, &from_t, &from_c, to_t, to_c, window, cx,
                                        );
                                    }
                                    _ => {
                                        this.show_message(
                                            tr("app.er_interaction.drop_hint").to_string(),
                                            AppMessageKind::Info,
                                            cx,
                                        );
                                    }
                                }
                                // 释放后清理悬停记录，避免源端口圆点残留。
                                let mut canvas = this.er_canvas.borrow_mut();
                                let clear_hover = canvas
                                    .er_row_hover
                                    .get(&current_tab)
                                    .cloned()
                                    .flatten()
                                    .is_some_and(|(t, _)| t == from_t);
                                if clear_hover {
                                    canvas.er_row_hover.remove(&current_tab);
                                }
                                drop(canvas);
                                cx.notify();
                                return;
                            }
                        }
                        // 未移动的表头按下 = 选择该表（切换）。
                        // 借用注意：先克隆快照再判断，不在 if 条件里持有 RefCell 借用。
                        let drag_snapshot = this.er_canvas.borrow_mut().er_node_drag.clone();
                        if let Some((tab, name, _, _, _, _, moved)) = drag_snapshot {
                            if tab == current_tab && !moved {
                                let cur = this.er_canvas.borrow().er_selected_table.get(&tab_id).cloned().flatten();
                                this.er_canvas.borrow_mut().er_selected_table.insert(
                                    tab,
                                    if cur.as_deref() == Some(name.as_str()) { None } else { Some(name.clone()) },
                                );
                                this.mark_er_interacted(tab);
                            }
                            this.finish_node_drag(current_tab);
                        }
                        let clear_viewport_drag = this.er_canvas.borrow().er_viewport_drag.as_ref().is_some_and(|(tab, ..)| *tab == current_tab);
                        if clear_viewport_drag {
                            this.er_canvas.borrow_mut().er_viewport_drag = None;
                        }
                        let clear_scroll_drag = this.er_canvas.borrow().er_scroll_drag.as_ref().is_some_and(|(tab, _)| *tab == current_tab);
                        if clear_scroll_drag {
                            this.er_canvas.borrow_mut().er_scroll_drag = None;
                        }
                        cx.notify();
                    }),
                )
                .on_key_down(
                    cx.listener(move |this, event: &gpui::KeyDownEvent, _, cx| {
                        let key = &event.keystroke.key;
                        let delta = match key.as_str() {
                            "PageDown" | "Down" => Some(NODE_FIELD_ROW),
                            "PageUp" | "Up" => Some(-NODE_FIELD_ROW),
                            "escape" => {
                                this.er_canvas.borrow_mut().er_field_highlights.remove(&current_tab);
                                // Esc 取消进行中的字段连线拖拽（不落库）。
                                this.er_canvas.borrow_mut().er_link_drag = None;
                                if this.er_canvas.borrow().er_selected_table.get(&current_tab).cloned().flatten().is_some() {
                                    this.er_canvas.borrow_mut().er_selected_table.insert(current_tab, None);
                                    cx.notify();
                                }
                                None
                            }
                            _ => None,
                        };
                        if let Some(d) = delta {
                            scroll_focused_fields(current_tab, this, d);
                            cx.notify();
                        }
                    }),
                )
                // 滚轮：Cmd/Ctrl 围绕光标缩放；普通滚轮平移画布（字段区自身先消费滚动）。
                // 1833 表的画布必须能直接滚动浏览；字段滚动留在字段元素上。
                .on_scroll_wheel(
                    cx.listener(move |this, event: &gpui::ScrollWheelEvent, _, cx| {
                        // 与系统滚动方向一致：delta 即内容位移（向下滚 delta.y 为负 → 内容上移）。
                        let (dx, dy) = match event.delta {
                            gpui::ScrollDelta::Lines(p) => (p.x * NODE_FIELD_ROW, p.y * NODE_FIELD_ROW),
                            gpui::ScrollDelta::Pixels(p) => (p.x.as_f32(), p.y.as_f32()),
                        };
                        if dx == 0.0 && dy == 0.0 {
                            return;
                        }
                        if event.modifiers.secondary() {
                            let (ox, oy) = this.er_canvas.borrow().er_canvas_origins
                                .get(&current_tab)
                                .copied()
                                .unwrap_or((0.0, 0.0));
                            let anchor = (
                                f32::from(event.position.x) - ox,
                                f32::from(event.position.y) - oy,
                            );
                            let factor = if dy > 0.0 { 1.15 } else { 1.0 / 1.15 };
                            let mut canvas = this.er_canvas.borrow_mut();
                            let vp = canvas.er_viewports.entry(current_tab).or_default();
                            vp.zoom_around(anchor, factor);
                        } else {
                            let mut canvas = this.er_canvas.borrow_mut();
                            let vp = canvas.er_viewports.entry(current_tab).or_default();
                            vp.pan_x += dx;
                            vp.pan_y += dy;
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                // 触摸板双指捏合：围绕捏合中心缩放（PinchEvent.delta 为增量，正=放大）。
                .on_pinch(
                    cx.listener(move |this, event: &gpui::PinchEvent, _, cx| {
                        if event.delta == 0.0 {
                            return;
                        }
                        let (ox, oy) = this.er_canvas.borrow_mut().er_canvas_origins
                            .get(&current_tab)
                            .copied()
                            .unwrap_or((0.0, 0.0));
                        let anchor = (
                            f32::from(event.position.x) - ox,
                            f32::from(event.position.y) - oy,
                        );
                        let factor = 1.0 + event.delta;
                        let mut canvas = this.er_canvas.borrow_mut();
                        let vp = canvas.er_viewports.entry(current_tab).or_default();
                        vp.zoom_around(anchor, factor);
                        drop(canvas);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                // 连线层。
                .child(
                    div().absolute().inset_0().child(ErCanvas {
                        edges: frame.as_ref().map(|f| f.edge_views.clone()).unwrap_or_default(),
                        selected_idx,
                        hovered_edge: overlay.hover_edge.as_ref().map(|h| h.idx),
                        focus_idx,
                        edge_color: colors.muted,
                        muted: colors.muted,
                        accent: er_accent_color(cx),
                        pan_x: viewport.pan_x,
                        pan_y: viewport.pan_y,
                        scale: viewport.scale,
                    }),
                )
                // 节点层：只挂载可见节点；卡片内点击 stop_propagation 不穿透画布。
                .children(frame.as_ref().map(|f| {
                    let s = scene.as_ref().unwrap();
                    f.visible_nodes.iter().map(|&i| {
                        let nv = &f.node_views[i];
                        let meta = &s.nodes[i];
                        let card_color = er_component_color(colors, meta.color_idx);
                        // 该表的高亮字段（从汇总端口定位到精确字段后高亮该行）。
                        let hi = field_highlight
                            .as_ref()
                            .filter(|(t, _)| t == &meta.name)
                            .map(|(_, fld)| fld.as_str());
                        let focused = focus_idx == Some(meta.idx);
                        let dimmed = focus_idx.is_some() && !related_nodes.contains(&meta.idx);
                        node_view(
                            tab_id,
                            meta,
                            nv,
                            expandable,
                            viewport,
                            hi,
                            card_color,
                            colors,
                            focused,
                            dimmed,
                            cx,
                        )
                    })
                }).into_iter().flatten())
                // 字段端口层：悬停字段行浮现端口圆点；按住拖出临时连线（§手动连线）。
                // 必须在节点层之后（浮层在上，圆点才能点/拖）。空图/折叠态自动退化为空层。
                .children(er_port_overlay(
                    tab_id,
                    frame.as_ref(),
                    scene.as_deref(),
                    viewport,
                    &overlay,
                    colors,
                    cx,
                ))
                // 汇总徽标层：字段离屏时的上下汇总端口标记（点击定位，§4.2）。
                .children(badges.into_iter().map(|(bx, by, table, is_top, count)| {
                    let badge_tab = tab_id;
                    let tip = if is_top {
                        tr("app.er_interaction.hidden_above")
                            .replace("%{count}", &count.to_string())
                    } else {
                        tr("app.er_interaction.hidden_below")
                            .replace("%{count}", &count.to_string())
                    };
                    div()
                        .absolute()
                        .left(px(bx * viewport.safe_scale() + viewport.pan_x - 2.))
                        .top(px(by * viewport.safe_scale() + viewport.pan_y - 9.))
                        .h(px(18.))
                        .px(px(4.))
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.panel_bg)
                        .text_size(ui_text_size(10.))
                        .text_color(colors.muted)
                        .cursor_pointer()
                        .hover(|s| s.bg(colors.hover))
                        .id(format!("er-badge-{}-{}-{}", tab_id.0, table, if is_top { "t" } else { "b" }))
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                // 精确定位隐藏字段：上端滚上方隐藏字段、下端滚下方隐藏字段。
                                reveal_hidden_fields(badge_tab, this, &table, is_top, !is_top);
                                cx.notify();
                            }),
                        )
                        .child(app_icon(if is_top { AppIcon::ArrowUp } else { AppIcon::ArrowDown }, 11., colors.muted))
                        .child(format!("{count}"))
                })))
                // 关系线悬停说明浮层：跟随光标，限制在画布内。
                .children(overlay.hover_edge.as_ref().map(|hover| {
                    let (cw, ch) = canvas_size.unwrap_or((960.0, 640.0));
                    let max_x = (cw - 280.0).max(8.0);
                    let max_y = (ch - 48.0).max(8.0);
                    let tx = (hover.screen_x + 14.0).min(max_x).max(8.0);
                    let ty = (hover.screen_y + 16.0).min(max_y).max(8.0);
                    div()
                        .absolute()
                        .left(px(tx))
                        .top(px(ty))
                        .max_w(px(360.))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(colors.radius)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.panel_bg)
                        .text_size(ui_text_size(11.))
                        .text_color(colors.text)
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(hover.desc.clone())
                }))
}

/// 字段端口浮层：圆点（悬停浮现）+ 连线拖拽临时折线。
/// 端口圆点不能放进字段行（卡片 overflow_hidden 会裁掉），必须在画布层浮层绘制。
/// 圆点位置 = 本帧 class=field_row 的真实几何（resolve_field_port 与锚点同源）。
fn er_port_overlay(
    tab_id: TabId,
    frame: Option<&ErFrame>,
    scene: Option<&ErScene>,
    viewport: ErViewport,
    overlay: &ErCanvasOverlay,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Vec<AnyElement> {
    let scale = viewport.safe_scale();
    if !ErLod::from_scale(scale).shows_fields() {
        return Vec::new(); // Minimal LOD 无字段行端口
    }
    let (Some(f), Some(s)) = (frame, scene) else {
        return Vec::new();
    };
    let to_screen = |x: f32, y: f32| (x * scale + viewport.pan_x, y * scale + viewport.pan_y);

    // 需要浮现圆点的行：悬停行 / 悬停端口 / 拖拽源行。
    let mut rows: Vec<(String, String)> = Vec::new();
    if let Some(r) = &overlay.row_hover {
        rows.push(r.clone());
    }
    if let Some(r) = &overlay.port_hover {
        if !rows.contains(r) {
            rows.push(r.clone());
        }
    }
    if let Some(d) = &overlay.link_drag {
        let r = (d.from_table.clone(), d.from_column.clone());
        if !rows.contains(&r) {
            rows.push(r);
        }
    }

    let mut dots: Vec<AnyElement> = Vec::new();
    let mouse_down_side = if let Some(d) = &overlay.link_drag {
        Some(d.from_side)
    } else {
        None
    };
    for (table, column) in rows.iter().map(|(t, c)| (t.clone(), c.clone())) {
        // 该行是否属于可见节点。
        let Some(port_l) = resolve_field_port(&f.node_views, &s.nodes, &table, &column, ErPortSide::Left, scale) else {
            continue;
        };
        let port_r = resolve_field_port(&f.node_views, &s.nodes, &table, &column, ErPortSide::Right, scale);
        for (side, p) in [(ErPortSide::Left, Some(port_l)), (ErPortSide::Right, port_r)] {
            let Some((wx, wy)) = p else { continue };
            let (sx, sy) = to_screen(wx, wy);
            let is_source = overlay
                .link_drag
                .as_ref()
                .is_some_and(|d| d.from_table == table && d.from_column == column && d.from_side == side);
            let is_target = overlay
                .link_drag
                .as_ref()
                .and_then(|d| d.target.as_ref())
                .is_some_and(|(t, c, sd)| *t == table && *c == column && *sd == side);
            let active = is_source || is_target;
            let dragging_this = mouse_down_side == Some(side) && is_source;
            let dot_c = if active { er_accent_color(cx) } else { colors.muted };
            let tip_text = tr("app.er_interaction.drag_link_tip")
                .replace("%{table}", &table)
                .replace("%{column}", &column);
            let hov_table = table.clone();
            let hov_col = column.clone();
            let down_table = table.clone();
            let down_col = column.clone();
            dots.push(
                div()
                    .absolute()
                    .left(px(sx - 7.0))
                    .top(px(sy - 7.0))
                    .size(px(if active { 14.0 } else { 10.0 }))
                    .left(px(if active { sx - 7.0 } else { sx - 5.0 }))
                    .top(px(if active { sy - 7.0 } else { sy - 5.0 }))
                    .rounded_full()
                    .bg(dot_c)
                    .border_1()
                    .border_color(colors.panel_bg)
                    .when(active, |d| d.border_2())
                    .hover(|d| d.bg(er_accent_color(cx)))
                    .when(!dragging_this, |d| d.cursor(gpui::CursorStyle::Crosshair))
                    .id(format!("er-port-{}-{}-{}-{}", tab_id.0, table, column, if side == ErPortSide::Left { "l" } else { "r" }))
                    .tooltip(move |window, cx| Tooltip::new(tip_text.clone()).build(window, cx))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        // 借用：先 clone 目标值，再取可变借用写回（避免临时 RefMut 存活到 if 内）。
                        let value = if *hovered { Some((hov_table.clone(), hov_col.clone())) } else { None };
                        let mut canvas = this.er_canvas.borrow_mut();
                        let entry = canvas.er_port_hover.entry(tab_id).or_default();
                        if *hovered {
                            *entry = value;
                        } else if entry.as_ref() == Some(&(hov_table.clone(), hov_col.clone())) {
                            *entry = None;
                        }
                        drop(canvas);
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            // 从端口开始拖线：记录源端口 + 光标，进入拖线态（不触发节点拖动/平移）。
                            let (ox, oy) = this.er_canvas.borrow().er_canvas_origins.get(&tab_id).copied().unwrap_or((0.0, 0.0));
                            this.er_canvas.borrow_mut().er_link_drag = Some(ErLinkDrag {
                                tab: tab_id,
                                from_table: down_table.clone(),
                                from_column: down_col.clone(),
                                from_side: side,
                                cursor: (f32::from(event.position.x) - ox, f32::from(event.position.y) - oy),
                                target: None,
                            });
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }
    }

    // 临时连线：源端口 → 光标（未吸附）或目标端口（吸附）。
    if let Some(d) = &overlay.link_drag {
        if let Some((sx, sy)) = resolve_field_port(&f.node_views, &s.nodes, &d.from_table, &d.from_column, d.from_side, scale) {
            let (a_sx, a_sy) = to_screen(sx, sy);
            let (b_sx, b_sy) = match &d.target {
                Some((t, c, sd)) => match resolve_field_port(&f.node_views, &s.nodes, t, c, *sd, scale) {
                    Some((wx, wy)) => to_screen(wx, wy),
                    None => d.cursor,
                },
                None => d.cursor,
            };
            let out = 18.0;
            let ax = if d.from_side == ErPortSide::Right { a_sx + out } else { a_sx - out };
            let pts = [(a_sx, a_sy), (ax, a_sy), (ax, b_sy), (b_sx, b_sy)];
            dots.push(
        ErLinkPreview {
            points: pts,
            color: er_accent_color(cx),
        }
        .into_any_element(),
    );
        }
    }
    dots
}

/// 点到线段距离（关系线命中用）。
fn dist_point_seg(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (ax, ay) = a;
    let (bx, by) = b;
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= f32::EPSILON {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    let (cx, cy) = (ax + t * dx, ay + t * dy);
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

/// 尺寸探针：回报画布真实尺寸；条件满足则触发建场景（见 canvas.rs）。
struct ErCanvasProbe {
    tab_id: TabId,
    view: gpui::Entity<NavicatMain>,
}

impl IntoElement for ErCanvasProbe {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for ErCanvasProbe {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<gpui::ElementId> {
        Some(("er-canvas-probe", self.tab_id.0).into())
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style::default();
        style.size = gpui::Size::full();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }
    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        cx: &mut App,
    ) {
        let tab_id = self.tab_id;
        let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if size.0 <= 0.0 || size.1 <= 0.0 {
            return;
        }
        self.view.update(cx, |this, cx| {
            {
                // 借用注意：paint 属 GPUI「cannot unwind」路径，任何 RefCell 双重借用都会直接
                // abort（非可捕获 panic）。先只读比较，再分开写，避免条件里临时 RefMut 存活。
                let mut canvas = this.er_canvas.borrow_mut();
                let size_changed = canvas.er_canvas_sizes.get(&tab_id) != Some(&size);
                if size_changed {
                    canvas.er_canvas_sizes.insert(tab_id, size);
                }
                // 记录画布区在窗口中的原点：空白点击命中测试需用它把屏幕坐标换算到世界坐标
                // （绘制已含画布原点偏移，命中不能只减 pan 而遗漏原点，否则画布不在窗口原点时错位）。
                let ori = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                let ori_changed = canvas.er_canvas_origins.get(&tab_id) != Some(&ori);
                if ori_changed {
                    canvas.er_canvas_origins.insert(tab_id, ori);
                }
            } // drop(canvas)：notify 前不持有任何 RefCell 借用
            maybe_build_scene(tab_id, this);
            // 首次显示：尺寸/场景就绪后自动适配居中一次（此后尊重用户视口，§六.23）。
            this.er_fit_once_on_first_show(tab_id);
            cx.notify();
        });
    }
}

/// 连线绘制层：圆角折线 + 端点标记。字段锚点画柔和小圆点；
/// 汇总/待加载/缺失锚点画小方块（与真实字段端口明显区别，§4.2）。
struct ErCanvas {
    edges: Rc<Vec<ErEdgeView>>,
    selected_idx: Option<usize>,
    hovered_edge: Option<usize>,
    focus_idx: Option<usize>,
    edge_color: gpui::Rgba,
    muted: gpui::Rgba,
    accent: gpui::Rgba,
    pan_x: f32,
    pan_y: f32,
    scale: f32,
}

impl IntoElement for ErCanvas {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for ErCanvas {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<gpui::ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style::default();
        style.size = gpui::Size::full();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }
    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let ox = f32::from(bounds.origin.x);
        let oy = f32::from(bounds.origin.y);
        let scale = self.scale.clamp(ER_MIN_SCALE, ER_MAX_SCALE);
        let lod = ErLod::from_scale(scale);
        // 点阵背景：每帧至多 400 个 quad，避免大画布铺满时拖慢滚动。
        const DOT_STEP: f32 = 32.0;
        let dot_spacing = DOT_STEP * scale;
        if dot_spacing >= 12.0 {
            let dot_color = self.muted.opacity(0.14);
            let dot = px(1.5);
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            let start_x = (-self.pan_x / dot_spacing).floor() * dot_spacing + self.pan_x;
            let start_y = (-self.pan_y / dot_spacing).floor() * dot_spacing + self.pan_y;
            let cols = (bw / dot_spacing).ceil() as usize;
            let rows = (bh / dot_spacing).ceil() as usize;
            for row in 0..rows.min(20) {
                let sy = oy + start_y + row as f32 * dot_spacing;
                for col in 0..cols.min(20) {
                    let sx = ox + start_x + col as f32 * dot_spacing;
                    window.paint_quad(gpui::fill(
                        gpui::bounds(gpui::point(px(sx), px(sy)), gpui::size(dot, dot)),
                        dot_color,
                    ));
                }
            }
        }
        let to_screen = |(x, y): (f32, f32)| {
            point(
                px(x * scale + self.pan_x + ox),
                px(y * scale + self.pan_y + oy),
            )
        };
        let mark_size = (10.0 * scale).clamp(7.0, 18.0);
        for e in self.edges.iter() {
            let hovered = self.hovered_edge == Some(e.idx);
            let incident = self
                .selected_idx
                .map(|s| e.from_idx == s || e.to_idx == s)
                .or_else(|| {
                    self.focus_idx
                        .map(|f| e.from_idx == f || e.to_idx == f)
                })
                .unwrap_or(false);
            let highlighted = hovered || incident;
            // 悬停某条边时其余边淡化；聚焦某表时非关联边淡化。
            let dimmed = if hovered {
                false
            } else if self.hovered_edge.is_some() {
                true
            } else {
                self.focus_idx.is_some() && !incident
            };
            let base = if dimmed {
                self.edge_color.opacity(0.28)
            } else if highlighted {
                self.accent
            } else {
                self.edge_color
            };
            let width = if highlighted { 2.0 } else if lod == ErLod::Minimal { 1.5 } else { 1.25 };
            if e.points.len() < 2 {
                continue;
            }
            let mut builder = gpui::PathBuilder::stroke(px(width));
            if e.is_logical {
                builder = builder.dash_array(&[px(6.), px(4.)]);
            }
            let pts: Vec<gpui::Point<gpui::Pixels>> =
                e.points.iter().map(|p| to_screen(*p)).collect();
            builder.move_to(pts[0]);
            let r = EDGE_CORNER_R;
            for i in 1..pts.len() {
                let prev = pts[i - 1];
                let cur = pts[i];
                let seg_len = (((cur.x - prev.x).as_f32()).powi(2)
                    + ((cur.y - prev.y).as_f32()).powi(2))
                .sqrt();
                if i >= pts.len() - 1 || seg_len <= f32::EPSILON {
                    builder.line_to(cur);
                    continue;
                }
                let next = pts[i + 1];
                let ux = (cur.x - prev.x).as_f32() / seg_len;
                let uy = (cur.y - prev.y).as_f32() / seg_len;
                let seg2 = (((next.x - cur.x).as_f32()).powi(2)
                    + ((next.y - cur.y).as_f32()).powi(2))
                .sqrt();
                if seg2 <= f32::EPSILON {
                    builder.line_to(cur);
                    continue;
                }
                let ux2 = (next.x - cur.x).as_f32() / seg2;
                let uy2 = (next.y - cur.y).as_f32() / seg2;
                if (ux * uy2 - uy * ux2).abs() < 0.01 {
                    builder.line_to(cur);
                    continue;
                }
                let rr = r.min(seg_len / 2.0).min(seg2 / 2.0);
                let cut = point(px(cur.x.as_f32() - ux * rr), px(cur.y.as_f32() - uy * rr));
                let enter = point(px(cur.x.as_f32() + ux2 * rr), px(cur.y.as_f32() + uy2 * rr));
                builder.line_to(cut);
                builder.curve_to(enter, cur);
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, base);
            }

            // 端点标记：物理外键画方向箭头/普通端点；逻辑关系按可靠基数画 crow's foot。
            let from_dir = edge_endpoint_dir(&e.points, true);
            let to_dir = edge_endpoint_dir(&e.points, false);
            let endpoints = [
                (e.from_anchor, e.from_card, true, from_dir),
                (e.to_anchor, e.to_card, false, to_dir),
            ];
            for (anchor, mark, is_from, dir) in endpoints {
                let c = to_screen((anchor.x, anchor.y));
                let color = if highlighted {
                    self.accent
                } else if dimmed {
                    self.muted.opacity(0.3)
                } else {
                    self.muted
                };
                if lod == ErLod::Minimal {
                    draw_circle(window, c, PORT_R, color);
                    continue;
                }
                match anchor.kind {
                    ErAnchorKind::Field => {
                        if e.is_logical && mark != ErCardinalityMark::None {
                            draw_cardinality_mark(window, c, dir, mark, color, mark_size);
                        } else if !is_from && !e.is_logical {
                            // 物理外键/未知基数：只在被引用端画方向箭头，不猜 crow's foot。
                            draw_arrow(window, c, dir, color, mark_size);
                        } else {
                            draw_circle(window, c, PORT_R, color);
                        }
                    }
                    ErAnchorKind::SummaryTop
                    | ErAnchorKind::SummaryBottom
                    | ErAnchorKind::Pending
                    | ErAnchorKind::Missing => {
                        draw_square(window, c, PORT_R + 1.0, color);
                    }
                }
            }
        }
    }
}

/// 命中本帧可见折线（世界距离阈值内最近的一条），返回 (边下标, 说明)。
fn er_edge_hit(
    edges: &[ErEdgeView],
    wx: f32,
    wy: f32,
    threshold: f32,
) -> Option<(usize, String)> {
    let mut best: Option<(usize, String, f32)> = None;
    for e in edges {
        if e.points.len() < 2 {
            continue;
        }
        let mut min_d = f32::INFINITY;
        for w in e.points.windows(2) {
            let d = dist_point_seg(wx, wy, w[0], w[1]);
            if d < min_d {
                min_d = d;
            }
        }
        if min_d <= threshold && best.as_ref().map(|b| min_d < b.2).unwrap_or(true) {
            best = Some((e.idx, e.desc.to_string(), min_d));
        }
    }
    best.map(|(idx, desc, _)| (idx, desc))
}

/// 端点沿路径向内的单位方向（世界坐标，返回 (dx, dy)）。
fn edge_endpoint_dir(points: &[(f32, f32)], from: bool) -> (f32, f32) {
    if points.len() < 2 {
        return (1.0, 0.0);
    }
    let (p, q) = if from {
        (points[0], points[1])
    } else {
        (points[points.len() - 1], points[points.len() - 2])
    };
    let dx = q.0 - p.0;
    let dy = q.1 - p.1;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= f32::EPSILON {
        (1.0, 0.0)
    } else {
        (dx / len, dy / len)
    }
}

/// Crow's foot / 单竖线 / 圆圈+竖线端点标记。
/// `dir` 为从卡片边界沿路径向内的单位方向（屏幕坐标轴与单仿射缩放一致）。
fn draw_cardinality_mark(
    window: &mut Window,
    c: gpui::Point<gpui::Pixels>,
    dir: (f32, f32),
    mark: ErCardinalityMark,
    color: gpui::Rgba,
    size: f32,
) {
    let x = c.x.as_f32();
    let y = c.y.as_f32();
    let (dx, dy) = dir;
    let (pxv, pyv) = (-dy, dx);
    let l = size;
    let w = size * 0.58;
    let at = |along: f32, side: f32| point(px(x + dx * along + pxv * side), px(y + dy * along + pyv * side));
    let mut pb = gpui::PathBuilder::stroke(px(1.4));
    match mark {
        ErCardinalityMark::None => return,
        ErCardinalityMark::Many => {
            // 三叉：尖端在离卡片稍远处，叉脚落在卡片边界。
            let apex = at(l * 1.15, 0.0);
            pb.move_to(apex);
            pb.line_to(at(0.0, w));
            pb.move_to(apex);
            pb.line_to(at(0.0, 0.0));
            pb.move_to(apex);
            pb.line_to(at(0.0, -w));
        }
        ErCardinalityMark::One => {
            pb.move_to(at(l, w));
            pb.line_to(at(l, -w));
        }
        ErCardinalityMark::ZeroOrOne => {
            // 小圆 + 竖线：圆靠近卡片，竖线在外侧。
            draw_circle(window, at(l * 0.35, 0.0), (size * 0.22).max(2.0), color);
            pb.move_to(at(l, w));
            pb.line_to(at(l, -w));
        }
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// 物理外键方向箭头：三角形尖端贴卡片边界，指向卡片。
fn draw_arrow(
    window: &mut Window,
    c: gpui::Point<gpui::Pixels>,
    dir: (f32, f32),
    color: gpui::Rgba,
    size: f32,
) {
    let x = c.x.as_f32();
    let y = c.y.as_f32();
    let (dx, dy) = dir;
    let (pxv, pyv) = (-dy, dx);
    let l = size * 0.9;
    let w = size * 0.5;
    let mut pb = gpui::PathBuilder::fill();
    let tip = point(px(x), px(y));
    pb.move_to(tip);
    pb.line_to(point(px(x + dx * l + pxv * w), px(y + dy * l + pyv * w)));
    pb.line_to(point(px(x + dx * l - pxv * w), px(y + dy * l - pyv * w)));
    pb.line_to(tip);
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// 连线拖拽临时折线：虚线强调色，屏幕坐标（画布内）折线。
/// 与 ErCanvas 同一绘制约定：`bounds.origin + 点`（点已在画布内坐标）。
struct ErLinkPreview {
    points: [(f32, f32); 4],
    color: gpui::Rgba,
}

impl IntoElement for ErLinkPreview {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for ErLinkPreview {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<gpui::ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style::default();
        style.size = gpui::Size::full();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }
    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let ox = f32::from(bounds.origin.x);
        let oy = f32::from(bounds.origin.y);
        let pts: Vec<gpui::Point<gpui::Pixels>> = self
            .points
            .iter()
            .map(|(x, y)| point(px(ox + x), px(oy + y)))
            .collect();
        let mut builder = gpui::PathBuilder::stroke(px(1.6)).dash_array(&[px(6.), px(4.)]);
        builder.move_to(pts[0]);
        for p in pts.iter().skip(1) {
            builder.line_to(*p);
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, self.color);
        }
    }
}

/// 实心小圆（PathBuilder 填充近似：小正圆用多段弧）。
fn draw_circle(window: &mut Window, c: gpui::Point<gpui::Pixels>, r: f32, color: gpui::Rgba) {
    let mut pb = gpui::PathBuilder::fill();
    pb.move_to(point(px(c.x.as_f32() + r), c.y));
    pb.arc_to(point(px(r), px(r)), px(0.), true, true, point(px(c.x.as_f32() - r), c.y));
    pb.arc_to(point(px(r), px(r)), px(0.), true, true, point(px(c.x.as_f32() + r), c.y));
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// 实心小方块（汇总/待加载端口标记）。
fn draw_square(window: &mut Window, c: gpui::Point<gpui::Pixels>, half: f32, color: gpui::Rgba) {
    let x = c.x.as_f32();
    let y = c.y.as_f32();
    let mut pb = gpui::PathBuilder::fill();
    pb.move_to(point(px(x - half), px(y - half)));
    pb.line_to(point(px(x + half), px(y - half)));
    pb.line_to(point(px(x + half), px(y + half)));
    pb.line_to(point(px(x - half), px(y + half)));
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// 右下角小地图（§六.25）：显示世界节点分布 + 当前视口矩形，点击/拖动把世界点居中导航。
/// 叠加为画布后置兄弟（GPUI 无 z-index，后置者在上）；world bbox 由 paint 经
/// `er_world_bbox` 计算，绘制与导航共用同一归一化映射，开销有界（节点多时采样）。
const ER_MINIMAP_W: f32 = 180.0;
const ER_MINIMAP_H: f32 = 120.0;
const ER_MINIMAP_PAD: f32 = 10.0;

/// 世界包围盒 → 小地图本地像素的等比映射（居中留白）：返回 (scale, offset_x, offset_y)。
fn er_minimap_transform(
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    ow: f32,
    oh: f32,
) -> (f32, f32, f32) {
    let world_w = (max_x - min_x).max(1.0);
    let world_h = (max_y - min_y).max(1.0);
    let avail_w = (ow - 2.0 * ER_MINIMAP_PAD).max(1.0);
    let avail_h = (oh - 2.0 * ER_MINIMAP_PAD).max(1.0);
    let scale = (avail_w / world_w).min(avail_h / world_h);
    let off_x = ER_MINIMAP_PAD + (avail_w - world_w * scale) / 2.0;
    let off_y = ER_MINIMAP_PAD + (avail_h - world_h * scale) / 2.0;
    (scale, off_x, off_y)
}

/// 把小地图本地像素矩形标记进占用栅格（合并重叠节点，避免半透明叠加变黑）。
fn er_minimap_mark(
    occ: &mut [bool],
    gw: usize,
    gh: usize,
    cell: f32,
    rect: (f32, f32, f32, f32),
) {
    if gw == 0 || gh == 0 {
        return;
    }
    let (x0, y0, x1, y1) = rect;
    let c0 = (x0 / cell).floor().clamp(0.0, (gw - 1) as f32) as usize;
    let r0 = (y0 / cell).floor().clamp(0.0, (gh - 1) as f32) as usize;
    let c1 = ((x1 - 0.001) / cell).floor().clamp(c0 as f32, (gw - 1) as f32) as usize;
    let r1 = ((y1 - 0.001) / cell).floor().clamp(r0 as f32, (gh - 1) as f32) as usize;
    for row in r0..=r1 {
        let base = row * gw;
        for col in c0..=c1 {
            occ[base + col] = true;
        }
    }
}

fn er_minimap_view(
    tab_id: TabId,
    colors: UiColors,
    cx: &mut Context<NavicatMain>,
) -> Div {
    let mtab = tab_id;
    let vp_color = er_accent_color(cx);
    let mm = div()
        .absolute()
        .bottom(px(12.))
        .right(px(12.))
        .w(px(ER_MINIMAP_W))
        .h(px(ER_MINIMAP_H))
        .rounded(colors.radius_lg)
        .border_1()
        .border_color(colors.border_soft)
        .bg(colors.panel_bg)
        .shadow_sm()
        .overflow_hidden()
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let (ox, oy, w, h) = this.er_canvas.borrow().er_minimap_rect.get(&mtab).copied().unwrap_or((0.0, 0.0, ER_MINIMAP_W, ER_MINIMAP_H));
                let nx = (f32::from(event.position.x) - ox) / w.max(1.0);
                let ny = (f32::from(event.position.y) - oy) / h.max(1.0);
                if this.er_minimap_center_world(mtab, nx, ny) {
                    cx.notify();
                }
            }),
        )
        .on_mouse_move(
            cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let (ox, oy, w, h) = this.er_canvas.borrow().er_minimap_rect.get(&mtab).copied().unwrap_or((0.0, 0.0, ER_MINIMAP_W, ER_MINIMAP_H));
                let nx = (f32::from(event.position.x) - ox) / w.max(1.0);
                let ny = (f32::from(event.position.y) - oy) / h.max(1.0);
                if this.er_minimap_center_world(mtab, nx, ny) {
                    cx.notify();
                }
            }),
        );
    mm.child(ErMinimap {
        tab_id,
        view: cx.entity().clone(),
        bg: colors.canvas_bg,
        node: er_muted_fill(colors),
        vp: vp_color,
    })
}

/// 小地图节点填充色（明暗自适应，弱于正文）。
fn er_muted_fill(colors: UiColors) -> gpui::Rgba {
    colors.muted.opacity(if colors.is_dark { 0.55 } else { 0.5 })
}

/// 小地图绘制元素：世界节点分布（聚合）+ 当前视口矩形。paint 回报自身窗口边界供导航归一化。
/// 尺寸由父 div 固定（w/h layout 由父级决定），此处按 Size::full 填满（同 ErCanvasProbe）。
struct ErMinimap {
    tab_id: TabId,
    view: gpui::Entity<NavicatMain>,
    bg: gpui::Rgba,
    node: gpui::Rgba,
    vp: gpui::Rgba,
}

impl IntoElement for ErMinimap {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for ErMinimap {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        Some(("er-minimap", self.tab_id.0).into())
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style::default();
        style.size = gpui::Size::full();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }
    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let tab_id = self.tab_id;
        let ox = f32::from(bounds.origin.x);
        let oy = f32::from(bounds.origin.y);
        let ow = f32::from(bounds.size.width).max(1.0);
        let oh = f32::from(bounds.size.height).max(1.0);
        self.view.update(cx, |this, _cx| {
            // 回报小地图窗口边界（点击导航归一化）。
            this.er_canvas.borrow_mut().er_minimap_rect.insert(tab_id, (ox, oy, ow, oh));
            // 背景。
            window.paint_quad(gpui::fill(bounds, self.bg));
            let Some((min_x, min_y, max_x, max_y)) = this.er_world_bbox(tab_id) else {
                return;
            };
            let (scale, off_x, off_y) =
                er_minimap_transform(min_x, min_y, max_x, max_y, ow, oh);
            let m2x = |wx: f32| (wx - min_x) * scale + off_x;
            let m2y = |wy: f32| (wy - min_y) * scale + off_y;
            // 节点分布：把卡片矩形写进占用栅格后合并绘制，重叠不叠色、每帧开销有界。
            let positions = this
                .er_canvas
                .borrow()
                .er_scene_positions
                .get(&tab_id)
                .cloned()
                .unwrap_or_default();
            let cell = 2.0_f32;
            let gw = (ow / cell).ceil() as usize;
            let gh = (oh / cell).ceil() as usize;
            let mut occ = vec![false; gw * gh];
            let scene = this.er_scenes.get(&tab_id);
            let mut marked = false;
            if let Some(scene) = scene {
                for m in &scene.nodes {
                    if let Some(&(wx, wy)) = positions.get(m.name.as_str()) {
                        let h = card_height(m.status, m.columns.len());
                        let x0 = m2x(wx);
                        let y0 = m2y(wy);
                        let x1 = m2x(wx + NODE_WIDTH).max(x0 + 0.5);
                        let y1 = m2y(wy + h).max(y0 + 0.5);
                        er_minimap_mark(&mut occ, gw, gh, cell, (x0, y0, x1, y1));
                        marked = true;
                    }
                }
            }
            if !marked {
                for &(wx, wy) in positions.values() {
                    let x0 = m2x(wx);
                    let y0 = m2y(wy);
                    er_minimap_mark(&mut occ, gw, gh, cell, (x0, y0, x0 + 0.5, y0 + 0.5));
                }
            }
            for row in 0..gh {
                let base = row * gw;
                let mut col = 0;
                while col < gw {
                    if !occ[base + col] {
                        col += 1;
                        continue;
                    }
                    let start = col;
                    while col < gw && occ[base + col] {
                        col += 1;
                    }
                    window.paint_quad(gpui::fill(
                        gpui::bounds(
                            gpui::point(px(ox + start as f32 * cell), px(oy + row as f32 * cell)),
                            gpui::size(px((col - start) as f32 * cell), px(cell)),
                        ),
                        self.node,
                    ));
                }
            }
            // 当前视口矩形（世界可视范围映射到小地图；视口大于 bbox 时裁到小地图边界）。
            if let Some(vp) = this.er_canvas.borrow().er_viewports.get(&tab_id).copied() {
                let (cw, ch) = this
                    .er_canvas
                    .borrow()
                    .er_canvas_sizes
                    .get(&tab_id)
                    .copied()
                    .unwrap_or((ow, oh));
                let px0 = m2x(vp.to_world_x(0.0)).clamp(0.0, ow);
                let py0 = m2y(vp.to_world_y(0.0)).clamp(0.0, oh);
                let px1 = m2x(vp.to_world_x(cw)).clamp(0.0, ow);
                let py1 = m2y(vp.to_world_y(ch)).clamp(0.0, oh);
                let w_w = (px1 - px0).max(1.0);
                let h_h = (py1 - py0).max(1.0);
                window.paint_quad(gpui::fill(
                    gpui::bounds(
                        gpui::point(px(ox + px0), px(oy + py0)),
                        gpui::size(px(w_w), px(h_h)),
                    ),
                    self.vp.opacity(0.12),
                ));
                let edge = self.vp.opacity(0.75);
                let t = 1.0_f32;
                for (bx, by, bw, bh) in [
                    (px0, py0, w_w, t),
                    (px0, py0 + h_h - t, w_w, t),
                    (px0, py0, t, h_h),
                    (px0 + w_w - t, py0, t, h_h),
                ] {
                    window.paint_quad(gpui::fill(
                        gpui::bounds(
                            gpui::point(px(ox + bx), px(oy + by)),
                            gpui::size(px(bw), px(bh)),
                        ),
                        edge,
                    ));
                }
            }
        });
    }
}
