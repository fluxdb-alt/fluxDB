# 数据库支持

各数据库的能力范围不同。下表按引擎逐项列出哪些可用、哪些部分可用、哪些还没有。具体操作见[操作手册](./user-guide.md)。

| 数据库 | 当前能力 | 备份 / 恢复 | 连接与限制 | 尚未支持 |
| --- | --- | --- | --- | --- |
| MySQL | SQL 查询、对象浏览、表结构管理、数据编辑、导入导出、原生客户端工具入口 | 原生 `mysqldump`；内置逻辑 SQL 备份（一致性快照 + keyset 分页）；SQL 恢复 | TLS / SSL、SSH 隧道、代理、超时、字符集 | - |
| TiDB | 复用 MySQL 协议链路，适配 SQL 方言、补全与表结构管理 | 复用 MySQL 逻辑备份与恢复 | 连接能力与 MySQL 一致 | - |
| MariaDB | 复用 MySQL 协议链路，支持对象浏览、SQL 查询、表结构管理、数据编辑、导入导出与用户权限；识别 MariaDB 服务端版本 | 原生 `mysqldump` / `mariadb-dump`；内置逻辑 SQL 备份；SQL 恢复 | 连接能力与 MySQL 一致；默认端口 3306 | - |
| PostgreSQL | SQL 查询、schema / 对象浏览、表结构管理、数据编辑、用户与角色、psql 工具入口 | 原生 `pg_dump` 纯 SQL；内置逻辑备份（可重复读快照）；`psql` 恢复 | TLS、SSH、代理、schema 范围、超时 | - |
| KingbaseES | 复用 PostgreSQL 连接器（PG 兼容模式）：连接、库 / schema / 对象浏览、SQL 查询、数据查看与编辑、表结构查看与设计；用户与权限页复用 PostgreSQL 实现，未单独回归测试 | 不支持原生备份恢复；请使用命令行 `sys_dump` / `ksql` | 仅 PG 兼容模式；默认端口 54321，用户名通常为 `system`，默认库 `test`；连接表单、TLS / SSH / 代理入口与 PostgreSQL 相同 | Oracle 兼容模式、原生备份恢复、外部 `psql` / `ksql` 工具入口 |
| SQL Server | T-SQL 查询、库 / schema / 对象浏览、表设计与数据编辑、表导入导出、登录名、数据库用户、角色成员与显式权限、对象级逻辑备份恢复、AI 页面上下文与受控执行 | 对象级逻辑 SQL 备份与恢复 | SQL Server 认证、TLS、显式端口；命名实例需填写实际端口 | Windows 集成认证、Azure AD、包含数据库用户、列级权限编辑、用户自定义服务器角色、SQL Browser / 命名实例自动发现，以及数据库级物理 `BACKUP DATABASE`。对象级逻辑备份恢复不能替代数据库级容灾。 |
| SQLite | 本地文件连接、SQL 查询、对象浏览、表结构管理、数据编辑 | 一致性 `VACUUM INTO` 快照；恢复到新文件并做完整性与外键检查 | 本地文件路径 | - |
| ClickHouse | SQL 查询、库 / 表 / 视图 / 字典浏览、表结构设计与数据编辑（仅 MergeTree 家族）、导入导出、SQL 补全、AI 页面上下文与受控执行 | 内置逻辑 SQL 备份与恢复（DDL + 分页数据）；没有跨对象一致快照，清单标记 `consistent=false` | HTTP / HTTPS（8123 / 8443）、TLS 自定义 CA 与客户端证书、SSH 隧道、只读连接 | 事务与表级原子回滚、用户与权限管理、服务器进程面板、结构对比与同步、跨连接数据传输、非 MergeTree 表的行级更新 / 删除、物理备份；含外部数据源或凭据的字典 / 表 / 视图在备份时跳过 |
| 达梦 DM8 | schema / 对象浏览、SQL 查询、表设计与管理、数据编辑、表导入 | 逻辑备份与 SQL 恢复；恢复目前只针对单个 schema | 实例与 schema 连接设置 | - |
| Oracle | SQL 查询、schema / 对象浏览、表设计与管理、数据编辑、筛选与排序、SQL 补全、用户与权限（当前账号的只读授权）、逻辑导出、AI 页面上下文与受控执行 | 本地逻辑导出（DDL + 分页数据）；回放 SQL 恢复 | Service Name 或 SID、CDB / PDB 目标；未加引号的标识符统一转大写 | 服务端 Data Pump、为当前账号以外的账号授权（`DBA_*` / `ALL_SYS_PRIVS` 需额外权限）、跨页一致性快照导出。分页导出既不是一致性快照也不是服务端原生备份。 |
| MongoDB | 连接串导入（`mongodb://` / `mongodb+srv://`）、库 / 集合 / 视图浏览、集合工作台（文档筛选 / 投影 / 排序、条件构建器、聚合、索引、集合信息）、文档增删改复制、JSON / JSONL / CSV 导入导出、集合重命名与删除、命令行终端、SQL 风格查询补全、AI 页面上下文与受控执行 | 原生 `mongodump` / `mongorestore` 整库归档（`--gzip`）；从备份记录发起恢复时可重映射到其他库 | `mongodb+srv://` 发现、SCRAM-SHA-1 / SCRAM-SHA-256 / MONGODB-X509、通过连接串导入 TLS 选项；单次查询最多 500 条文档 | 不支持按集合选择备份、`--oplog` 或性能指标面板；不支持 SSH 隧道、批量删除（且无撤销）、跨库集合移动、视图重命名 / 删除、时间序列或固定集合创建、表格行内编辑、事务与变更流。CSV 导入仅支持标量字段且必须为 UTF-8；新文档始终生成 ObjectId `_id`。 |
| Redis | 键空间浏览、值编辑、TTL、工作台、CLI、Pub/Sub | 无库级备份恢复 | TLS、SSH、Sentinel、Cluster、URI / Cloud；Cluster 仅使用 DB 0 | - |
