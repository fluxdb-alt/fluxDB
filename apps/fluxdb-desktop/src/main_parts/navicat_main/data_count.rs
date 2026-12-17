/// 表统计信息估算不超过该值时，打开表/应用筛选后自动执行精确统计。
/// 超过则保留「计算总数」按钮，避免大表在用户不知情时跑全表 COUNT。
const DATA_AUTO_TOTAL_ROWS_THRESHOLD: u64 = 100_000;

fn should_auto_count_data_rows(estimate: Option<u64>) -> bool {
    estimate.is_some_and(|estimate| estimate <= DATA_AUTO_TOTAL_ROWS_THRESHOLD)
}

/// 从对象树已加载的统计信息取整表行数估算（忽略筛选，仅用于决定是否自动统计）。
fn data_rows_estimate(state: &AppState, path: &ObjectPath) -> Option<u64> {
    state
        .connections
        .iter()
        .find(|connection| connection.config.id == path.connection_id)?
        .objects
        .iter()
        .find(|object| object.path == *path)?
        .rows
}

impl NavicatMain {
    /// 当前页是否已有生效的筛选条件；有筛选时整表估算不再代表结果行数。
    fn data_filter_is_active(&self, tab_id: TabId) -> bool {
        self.data_filter_rules
            .get(&tab_id)
            .is_some_and(|rules| rules.iter().any(|rule| rule.enabled))
            || self
                .data_filter_texts
                .get(&tab_id)
                .is_some_and(|text| !text.trim().is_empty())
            || self
                .local_table_filters
                .get(&tab_id)
                .is_some_and(|filters| filters.values().any(|values| !values.is_empty()))
    }

    /// 小表自动统计：估算值足够小时直接后台跑精确 COUNT；估算缺失或过大则交给按钮。
    fn maybe_auto_count_data_rows(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        // 已有总行数说明当前筛选条件未变，翻页/重新加载不应重复统计。
        if self._data_total_count_tasks.contains_key(&tab_id)
            || self.data_total_rows.contains_key(&tab_id)
        {
            return;
        }
        let Some(object) = self
            .controller
            .state()
            .tabs
            .iter()
            .find_map(|tab| match &tab.kind {
                TabKind::DataEditor(editor) if tab.id == tab_id => Some(editor.object.clone()),
                _ => None,
            })
        else {
            return;
        };
        if should_auto_count_data_rows(data_rows_estimate(
            self.controller.state(),
            &object,
        )) {
            self.request_data_total_rows(tab_id, cx);
        }
    }

    /// 让当前页总行数失效：筛选变化时取消旧统计，避免把旧条件下的结果展示给用户。
    fn invalidate_data_total_rows(&mut self, tab_id: TabId) {
        self.data_total_rows.remove(&tab_id);
        self._data_total_count_tasks.remove(&tab_id);
        *self
            ._data_total_count_generations
            .entry(tab_id)
            .or_insert(0) += 1;
    }

    /// 后台统计当前筛选条件下的总行数；计数不读取数据行，也不阻塞 UI。
    fn request_data_total_rows(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if self._data_total_count_tasks.contains_key(&tab_id) {
            return;
        }
        let Some((object, local_file)) = self
            .controller
            .state()
            .tabs
            .iter()
            .find_map(|tab| match &tab.kind {
                TabKind::DataEditor(editor) if tab.id == tab_id => {
                    Some((editor.object.clone(), editor.local_file.clone()))
                }
                _ => None,
            })
        else {
            return;
        };
        let expression = match self.data_filter_expression_for_tab(tab_id) {
            Ok(expression) => expression,
            Err(error) => {
                self.show_message(error.to_string(), AppMessageKind::Warning, cx);
                return;
            }
        };
        let generation = {
            let generation = self
                ._data_total_count_generations
                .entry(tab_id)
                .or_insert(0);
            *generation += 1;
            *generation
        };
        self.data_total_rows.remove(&tab_id);
        let controller = self.controller.clone();
        let connection_id = object.connection_id;
        let task = cx.spawn(async move |view, cx| {
            let result = if let Some(path) = local_file {
                cx.background_spawn(async move {
                    controller.count_local_file_rows(connection_id, &path, &expression)
                })
                .await
            } else {
                cx.background_spawn(async move { controller.count_data_rows(&object, &expression) })
                    .await
            };
            cx.update(|cx| {
                let Some(view) = view.upgrade() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    // 期间筛选已变化或已发起新统计：旧结果直接丢弃。
                    if this
                        ._data_total_count_generations
                        .get(&tab_id)
                        .copied()
                        != Some(generation)
                    {
                        return;
                    }
                    this._data_total_count_tasks.remove(&tab_id);
                    match result {
                        Ok(count) => {
                            this.data_total_rows.insert(tab_id, count);
                        }
                        Err(error) => {
                            this.show_message(error.to_string(), AppMessageKind::Error, cx);
                        }
                    }
                    cx.notify();
                });
            });
        });
        self._data_total_count_tasks.insert(tab_id, task);
        cx.notify();
    }
}

#[cfg(test)]
mod auto_count_tests {
    use super::{should_auto_count_data_rows, DATA_AUTO_TOTAL_ROWS_THRESHOLD};

    #[test]
    fn auto_count_only_for_small_estimates() {
        assert!(should_auto_count_data_rows(Some(0)));
        assert!(should_auto_count_data_rows(Some(DATA_AUTO_TOTAL_ROWS_THRESHOLD)));
        assert!(!should_auto_count_data_rows(Some(
            DATA_AUTO_TOTAL_ROWS_THRESHOLD + 1
        )));
        assert!(!should_auto_count_data_rows(None));
    }
}
