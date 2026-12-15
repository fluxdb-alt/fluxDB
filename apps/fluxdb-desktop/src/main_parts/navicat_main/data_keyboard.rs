impl NavicatMain {
    /// 数据表格键盘导航：方向键移动当前格，Shift+方向键扩展选区；
    /// Enter 编辑当前格，Shift+Enter 打开全量/多行编辑器。
    fn data_table_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 只在焦点落在主视图（表格区）时接管；输入框/编辑器聚焦时让给它们。
        if !self.focus_handle.is_focused(window) {
            return;
        }
        // 表格右键菜单打开时不操作背后的表格。
        if self.data_cell_context_menu.is_some() || self.data_row_context_menu.is_some() {
            return;
        }
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let key = event.keystroke.key.as_str();
        let Some(tab_id) = self.controller.state().active_tab else {
            return;
        };
        let Some(table_state) = self.active_data_table_state(tab_id) else {
            return;
        };

        if key == "enter" {
            if modifiers.shift {
                let target = table_state.update(cx, |table, _| {
                    table.delegate().keyboard_detail_target()
                });
                if let Some((state, cells_editable)) = target {
                    self.open_data_cell_detail(state, cells_editable, cx);
                    cx.stop_propagation();
                }
            } else {
                let target = table_state.update(cx, |table, _| {
                    table.delegate().keyboard_inline_edit_target()
                });
                if let Some((state, value)) = target {
                    self.begin_data_cell_edit_in_table(state, value, window, cx);
                    cx.stop_propagation();
                }
            }
            return;
        }

        if !matches!(key, "up" | "down" | "left" | "right") {
            return;
        }
        let extend = modifiers.shift;
        let changed = table_state.update(cx, |table, cx| {
            if !table.delegate_mut().keyboard_move_selection(key, extend) {
                return false;
            }
            let target = {
                let delegate = table.delegate();
                delegate
                    .selected_cell
                    .map(|(row, col)| (row, Some(col)))
                    .or_else(|| delegate.selected_row.map(|row| (row, None)))
            };
            if let Some((row, col)) = target {
                let (rows, cols) = {
                    let range = table.visible_range();
                    (range.rows().clone(), range.cols().clone())
                };
                if !rows.contains(&row) || col.is_some_and(|col| !cols.contains(&col)) {
                    table.scroll_to_row(row, cx);
                    if let Some(col) = col {
                        table.scroll_to_col(col, cx);
                    }
                }
            }
            table.refresh(cx);
            true
        });
        if changed {
            cx.notify();
            cx.stop_propagation();
        }
    }

    /// Esc 清当前数据页筛选（保留排序）；有未提交改动时走确认流程。
    fn clear_active_data_filter_on_escape(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tab_id) = self.controller.state().active_tab else {
            return false;
        };
        let is_data_editor = self.controller.state().tabs.iter().any(|tab| {
            tab.id == tab_id && matches!(&tab.kind, TabKind::DataEditor(_))
        });
        if !is_data_editor
            || self.data_filter_popover.is_some()
            || self.data_filter_panels.contains(&tab_id)
        {
            return false;
        }
        let has_filter = self
            .data_filter_rules
            .get(&tab_id)
            .is_some_and(|rules| !rules.is_empty())
            || self
                .data_filter_texts
                .get(&tab_id)
                .is_some_and(|text| !text.trim().is_empty());
        if !has_filter {
            return false;
        }
        if self.request_dirty_data_action(PendingDirtyDataAction::ClearFilter(tab_id), cx) {
            return true;
        }
        self.clear_data_filter_rules(tab_id, cx);
        self.perform_data_filter_and_sort(tab_id, cx);
        true
    }
}
