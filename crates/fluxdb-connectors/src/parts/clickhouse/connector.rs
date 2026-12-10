// ClickHouse 连接器。
//
// 数据编辑走「全值定位 + count() 恰好 1 行 + mutations_sync=2」的安全模型
// （见 `write.rs`）；没有事务，部分失败会在错误消息中如实说明。

#[derive(Clone, Debug, Default)]
pub struct ClickHouseConnector {
    config: Option<ConnectionConfig>,
}

impl ClickHouseConnector {
    pub fn new() -> Self {
        Self { config: None }
    }

    pub fn with_config(config: ConnectionConfig) -> Self {
        Self {
            config: Some(config),
        }
    }

    fn config(&self) -> fluxdb_core::Result<&ConnectionConfig> {
        self.config
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Internal, "ClickHouse 连接器缺少连接配置"))
    }
}

impl Connector for ClickHouseConnector {
    fn kind(&self) -> DatabaseKind {
        DatabaseKind::ClickHouse
    }

    fn test_connection(&self, config: &ConnectionConfig) -> fluxdb_core::Result<()> {
        if config.kind != DatabaseKind::ClickHouse {
            return Err(Error::new(ErrorKind::Connection, "连接类型不匹配"));
        }
        let client = ClickHouseClient::connect(config)?;
        client.query("SELECT 1", true)?;
        Ok(())
    }

    fn list_objects(&self, path: Option<&ObjectPath>) -> fluxdb_core::Result<Vec<ObjectSummary>> {
        clickhouse_list_objects(self.config()?, path)
    }

    fn create_database(&self, request: &CreateDatabaseRequest) -> fluxdb_core::Result<()> {
        clickhouse_create_database(self.config()?, request)
    }

    fn delete_database(
        &self,
        connection_id: ConnectionId,
        database: &str,
    ) -> fluxdb_core::Result<()> {
        clickhouse_delete_database(self.config()?, connection_id, database)
    }

    fn load_data(
        &self,
        path: &ObjectPath,
        offset: u64,
        limit: u64,
        sort: &[SortSpec],
        filters: &[FilterSpec],
    ) -> fluxdb_core::Result<DataPage> {
        clickhouse_load_data(self.config()?, path, offset, limit, sort, filters, None)
    }

    fn load_data_expression(
        &self,
        path: &ObjectPath,
        offset: u64,
        limit: u64,
        sort: &[SortSpec],
        filters: &fluxdb_core::FilterExpression,
    ) -> fluxdb_core::Result<DataPage> {
        clickhouse_load_data(
            self.config()?,
            path,
            offset,
            limit,
            sort,
            &[],
            Some(filters),
        )
    }

    fn table_ddl(&self, path: &ObjectPath) -> fluxdb_core::Result<String> {
        clickhouse_table_ddl(self.config()?, path)
    }

    fn load_cell_text(
        &self,
        path: &ObjectPath,
        identity: &RowIdentity,
        column: &str,
    ) -> fluxdb_core::Result<String> {
        clickhouse_load_cell_text(self.config()?, path, identity, column)
    }

    fn load_cell_binary(
        &self,
        path: &ObjectPath,
        identity: &RowIdentity,
        column: &str,
    ) -> fluxdb_core::Result<Vec<u8>> {
        clickhouse_load_cell_binary(self.config()?, path, identity, column)
    }

    fn list_indexes(&self, path: &ObjectPath) -> fluxdb_core::Result<Vec<IndexInfo>> {
        clickhouse_list_indexes(self.config()?, path)
    }

    fn load_table_design_metadata(
        &self,
        path: &ObjectPath,
    ) -> fluxdb_core::Result<TableDesignMetadata> {
        clickhouse_table_design_metadata(self.config()?, path)
    }

    fn list_foreign_keys(&self, _: &ObjectPath) -> fluxdb_core::Result<Vec<ForeignKeyInfo>> {
        Ok(Vec::new())
    }

    fn list_triggers(&self, _: &ObjectPath) -> fluxdb_core::Result<Vec<TriggerInfo>> {
        Ok(Vec::new())
    }

    fn list_completion_tables(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        filter: &str,
        limit: u64,
    ) -> fluxdb_core::Result<Vec<CompletionTable>> {
        clickhouse_completion_tables(self.config()?, database, schema, filter, limit)
    }

    fn list_completion_tables_all_schemas(
        &self,
        database: Option<&str>,
        filter: &str,
        limit: u64,
    ) -> fluxdb_core::Result<Vec<CompletionTable>> {
        clickhouse_completion_tables(self.config()?, database, None, filter, limit)
    }

    fn list_completion_columns(
        &self,
        database: Option<&str>,
        schema: Option<&str>,
        table: &str,
    ) -> fluxdb_core::Result<Vec<CompletionColumn>> {
        clickhouse_completion_columns(self.config()?, database, schema, table)
    }

    fn list_completion_routines(
        &self,
        _: Option<&str>,
        _: Option<&str>,
        filter: &str,
        limit: u64,
    ) -> fluxdb_core::Result<Vec<CompletionRoutine>> {
        clickhouse_completion_routines(self.config()?, filter, limit)
    }

    fn apply_changes(&self, changes: &DataChangeSet) -> fluxdb_core::Result<AppliedChangeOutcome> {
        clickhouse_apply_changes(self.config()?, changes)
    }

    fn preview_data_export(
        &self,
        path: &ObjectPath,
        fields: &[String],
        sort: &[SortSpec],
        filters: &[FilterSpec],
    ) -> fluxdb_core::Result<DataExportPreview> {
        clickhouse_preview_data_export(self.config()?, path, fields, sort, filters)
    }

    fn execute(&self, request: &QueryRequest) -> fluxdb_core::Result<QueryExecutionResult> {
        clickhouse_execute_query(self.config()?, request)
    }

    fn execute_with_progress(
        &self,
        request: &QueryRequest,
        on_summary: &mut dyn FnMut(QueryExecutionSummary),
        should_cancel: &dyn Fn() -> bool,
    ) -> fluxdb_core::Result<QueryExecutionResult> {
        clickhouse_execute_query_with_progress(
            self.config()?,
            request,
            on_summary,
            should_cancel,
        )
    }

    fn execute_parameterized(
        &self,
        request: &fluxdb_core::ParameterizedQueryRequest,
    ) -> fluxdb_core::Result<QueryExecutionResult> {
        clickhouse_execute_parameterized(self.config()?, &request.request, &request.parameters)
    }

    fn server_activity(&self, _: ConnectionId) -> fluxdb_core::Result<ServerActivity> {
        clickhouse_server_activity(self.config()?)
    }

    fn cancel_server_query(&self, _: ConnectionId, session_id: &str) -> fluxdb_core::Result<()> {
        clickhouse_kill_query(self.config()?, session_id)
    }

    fn kill_server_session(&self, _: ConnectionId, session_id: &str) -> fluxdb_core::Result<()> {
        // HTTP 接口没有持久会话；终止「会话」等价于终止其正在执行的查询。
        clickhouse_kill_query(self.config()?, session_id)
    }

    fn run_server_maintenance(
        &self,
        request: &fluxdb_core::ServerMaintenanceRequest,
    ) -> fluxdb_core::Result<String> {
        clickhouse_server_maintenance(self.config()?, request)
    }
}
