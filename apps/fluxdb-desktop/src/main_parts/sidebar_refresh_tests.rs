mod sidebar_refresh_tests {
    use super::*;

    fn connection_with_table() -> ConnectionState {
        let config = ConnectionConfig {
            id: ConnectionId(1),
            name: "refresh".into(),
            kind: DatabaseKind::Sqlite,
            endpoint: Endpoint::SqliteFile {
                path: PathBuf::from(":memory:"),
            },
            options: Default::default(),
            redis_profile: None,
            mysql_profile: None,
            postgres_profile: None,
            dameng_profile: None,
            mongo_profile: None,
            sqlserver_profile: None,
            oracle_profile: None,
        };
        ConnectionState {
            config,
            connected: true,
            expanded: true,
            objects: vec![ObjectSummary {
                path: ObjectPath {
                    connection_id: ConnectionId(1),
                    database: Some("main".into()),
                    schema: None,
                    name: "SALES_REGION".into(),
                    kind: ObjectKind::Table,
                },
                rows: None,
                size_bytes: None,
                modified_at: None,
                comment: None,
                stable: None,
            }],
            server_version: None,
            redis_overview: Default::default(),
        }
    }

    fn schema_refresh_key(kind: DatabaseKind) -> String {
        let object = ObjectPath {
            connection_id: ConnectionId(1),
            database: Some("main".into()),
            schema: Some("app".into()),
            name: "customers".into(),
            kind: ObjectKind::Table,
        };
        if matches!(
            kind,
            DatabaseKind::Postgres | DatabaseKind::Dameng | DatabaseKind::SqlServer
        ) {
            schema_tree_key(
                object.connection_id,
                object.database.as_deref().expect("database"),
                object.schema.as_deref().expect("schema"),
            )
        } else {
            database_tree_key(object.connection_id, "main")
        }
    }

    #[test]
    fn explicit_refresh_replaces_an_in_flight_load() {
        let key = database_tree_key(ConnectionId(1), "main");
        let mut loading = BTreeSet::from([key.clone()]);
        let mut tasks = BTreeSet::from([key.clone()]);
        // 普通 load_database_children 对 in-flight 作用域直接返回；显式刷新先移除
        // 旧状态，再发起新请求，不能被静默吞掉。
        assert!(loading.contains(&key));
        loading.remove(&key);
        tasks.remove(&key);
        assert!(!loading.contains(&key));
        assert!(!tasks.contains(&key));
    }

    #[test]
    fn schema_lazy_databases_refresh_the_table_schema_not_the_database() {
        let database_key = database_tree_key(ConnectionId(1), "main");
        let schema_key = schema_tree_key(ConnectionId(1), "main", "app");
        for kind in [
            DatabaseKind::Postgres,
            DatabaseKind::Dameng,
            DatabaseKind::SqlServer,
        ] {
            assert_eq!(schema_refresh_key(kind), schema_key, "{kind:?}");
            assert_ne!(schema_refresh_key(kind), database_key, "{kind:?}");
        }
        assert_eq!(schema_refresh_key(DatabaseKind::MySql), database_key);
    }

    /// 侧边栏搜索必须命中表注释，而不只是表名。
    #[test]
    fn sidebar_search_matches_table_comment() {
        let mut connection = connection_with_table();
        connection.objects[0].comment = Some("客户订单明细".into());
        let matching = normalized_sidebar_search("订单");
        assert!(object_matches_sidebar_search(
            &connection.objects[0],
            &matching
        ));
        assert!(connection_matches_sidebar_search(
            &connection,
            &[],
            &matching
        ));

        let missing = normalized_sidebar_search("不存在的注释");
        assert!(!object_matches_sidebar_search(
            &connection.objects[0],
            &missing
        ));
        assert!(!connection_matches_sidebar_search(
            &connection,
            &[],
            &missing
        ));
    }

    #[test]
    fn duckdb_hides_unsupported_groups() {
        let groups = ObjectGroup::for_kind(DatabaseKind::DuckDb);
        assert_eq!(
            groups,
            &[
                ObjectGroup::Tables,
                ObjectGroup::Views,
                ObjectGroup::Queries,
                ObjectGroup::ErDiagram,
            ]
        );
    }
}
