impl NavicatMain {
    fn begin_data_cell_edit(
        &mut self,
        state: DataCellEditState,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.data_cell_editing = Some(state);
        self.data_cell_batch_edit_rows = None;
        self.temporal_part_editing = None;
        self.data_cell_edit_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// 打开单格内联编辑，同时标记表格的 `editing_cell` 让覆盖输入框渲染出来。
    fn begin_data_cell_edit_in_table(
        &mut self,
        state: DataCellEditState,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_data_cell_edit(state, value, window, cx);
        if let Some(table_state) = self.active_data_table_state(state.tab_id) {
            table_state.update(cx, |table, cx| {
                table.delegate_mut().editing_cell = Some(state);
                table.refresh(cx);
            });
        }
    }

    /// 打开全量/多行单元格编辑器：数据页走详情抽屉，查询结果走结果单元格详情。
    fn open_data_cell_detail(
        &mut self,
        state: DataCellEditState,
        cells_editable: bool,
        cx: &mut Context<Self>,
    ) {
        if !cells_editable {
            self.query_result_cell_detail.insert(
                QueryPaneKey::new(state.tab_id, state.pane_id),
                QueryResultCellDetail {
                    row: state.source_row,
                    column: state.source_col,
                },
            );
            cx.notify();
            return;
        }
        self.dispatch(
            AppCommand::OpenCellDetail {
                tab_id: state.tab_id,
                row: state.source_row,
                column: state.source_col,
            },
            cx,
        );
        let event = self
            .controller
            .dispatch(AppCommand::StartCellDetailEdit(state.tab_id));
        if let AppEvent::Failed(error) = &event {
            self.show_message(error.message.clone(), AppMessageKind::Warning, cx);
        }
        self.apply_app_event(&event, cx);
    }

    fn commit_data_cell_edit(&mut self, cx: &mut Context<Self>) {
        let _ = self.commit_data_cell_edit_with_refresh(true, cx);
    }

    fn commit_data_cell_edit_with_refresh(
        &mut self,
        refresh_table: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editing) = self.data_cell_editing.take() else {
            return true;
        };
        let value = self.data_cell_edit_input.read(cx).value().to_string();
        // 批量填充时目标行里可能有值与输入相同、有的不同，不能按当前格短路。
        let batch_edit = self.data_cell_batch_edit_rows.is_some();
        if !batch_edit
            && self
                .current_data_cell_value(editing)
                .as_ref()
                .is_some_and(|current| data_cell_edit_text_unchanged(current, value.as_str()))
        {
            if refresh_table {
                self.refresh_active_data_table(editing.tab_id, cx);
            }
            cx.notify();
            return true;
        }
        let Some(meta) = self.data_cell_meta_for_edit(editing) else {
            self.show_message(tr("app.data.error.field_missing").as_ref(), AppMessageKind::Error, cx);
            self.data_cell_editing = Some(editing);
            cx.notify();
            return false;
        };
        let Ok(value) = data_cell_value_from_text(&meta, value.as_str()) else {
            self.show_message(tr("app.data.error.type_mismatch").as_ref(), AppMessageKind::Warning, cx);
            self.data_cell_editing = Some(editing);
            cx.notify();
            return false;
        };
        self.apply_data_cell_edit_value(editing, value, refresh_table, cx);
        true
    }

    fn current_data_cell_value(&self, editing: DataCellEditState) -> Option<CellValue> {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == editing.tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => editor.page.as_ref(),
                TabKind::QueryEditor(editor) => {
                    active_query_result_editor_state(editor).and_then(|editor| editor.page.as_ref())
                }
                _ => None,
            })
            .and_then(|page| page.rows.get(editing.source_row))
            .and_then(|row| row.values.get(editing.source_col))
            .cloned()
    }

    fn data_cell_meta_for_edit(&self, editing: DataCellEditState) -> Option<DataTableColumnMeta> {
        self.controller
            .state()
            .tabs
            .iter()
            .find(|tab| tab.id == editing.tab_id)
            .and_then(|tab| match &tab.kind {
                TabKind::DataEditor(editor) => editor.page.as_ref(),
                TabKind::QueryEditor(editor) => {
                    active_query_result_editor_state(editor).and_then(|editor| editor.page.as_ref())
                }
                _ => None,
            })
            .and_then(|page| page.columns.get(editing.source_col).cloned())
            .map(|column| DataTableColumnMeta {
                choices: self.column_choices_for_editing_cell(editing, &column.name),
                name: column.name,
                type_name: column.type_name.unwrap_or_else(|| "unknown".to_string()),
                comment: column.comment,
                nullable: column.nullable,
                primary_key: column.primary_key,
            })
    }

    fn commit_data_cell_edit_before_cell_change(
        &mut self,
        target: DataCellEditState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !data_cell_edit_should_commit_before_cell_change(self.data_cell_editing, target) {
            return true;
        }

        let Some(editing) = self.data_cell_editing else {
            return true;
        };
        let tab_id = editing.tab_id;
        if !self.commit_data_cell_edit_with_refresh(false, cx) {
            return false;
        }

        cx.defer_in(window, move |this, _, cx| {
            this.refresh_active_data_table(tab_id, cx);
        });
        true
    }

    fn apply_data_cell_edit_value(
        &mut self,
        editing: DataCellEditState,
        value: CellValue,
        refresh_table: bool,
        cx: &mut Context<Self>,
    ) {
        self.data_cell_editing = None;
        self.temporal_part_editing = None;
        let batch_rows = self.data_cell_batch_edit_rows.take();
        if let Some(rows) = batch_rows {
            // ponytail: 逐行发命令，几十行够用；超大选区再改成批量命令。
            for row in rows {
                self.dispatch(
                    AppCommand::EditDataCell {
                        tab_id: editing.tab_id,
                        row,
                        column: editing.source_col,
                        value: value.clone(),
                    },
                    cx,
                );
            }
        } else {
            self.dispatch(
                AppCommand::EditDataCell {
                    tab_id: editing.tab_id,
                    row: editing.source_row,
                    column: editing.source_col,
                    value,
                },
                cx,
            );
        }
        if refresh_table {
            self.refresh_active_data_table(editing.tab_id, cx);
        }
        cx.notify();
    }

    fn cancel_data_cell_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(editing) = self.data_cell_editing.take() else {
            return false;
        };
        self.data_cell_batch_edit_rows = None;
        self.temporal_part_editing = None;
        self.refresh_active_data_table(editing.tab_id, cx);
        cx.notify();
        true
    }

    fn begin_temporal_part_edit(
        &mut self,
        state: TemporalPartEditState,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.temporal_part_editing = Some(state);
        self.temporal_part_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn apply_temporal_part_input(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.temporal_part_editing else {
            return;
        };
        let edit_input = match editing.target {
            TemporalEditTarget::DataCell(_) => self.data_cell_edit_input.clone(),
            TemporalEditTarget::CellDetail(_) => self.cell_detail_input.clone(),
        };
        let current = edit_input.read(cx).value().to_string();
        let Some(next) = temporal_value_after_part_input(current.as_str(), editing, value) else {
            return;
        };
        edit_input.update(cx, |input, cx| {
            input.set_value(next, window, cx);
        });
    }
}
