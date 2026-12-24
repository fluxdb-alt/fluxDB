# <img src="apps/fluxdb-desktop/assets/app-icon.png" alt="" width="28" align="absmiddle"> FluxDB

**一个为真正写 SQL 的人做的、快速的原生数据库客户端。Rust + GPUI，不用 Electron、不用 JVM、不用 WebView —— 秒开，空载约 135 MB，百万行照样滚得动。**

FluxDB 把 MySQL、PostgreSQL、SQL Server、Oracle、TiDB、MariaDB、人大金仓 KingbaseES、达梦 DM8、SQLite、ClickHouse、MongoDB 和 Redis 放进同一个窗口：查询、编辑数据、设计结构、比对与同步、备份，以及调试 Redis —— 并且带一个权限边界明确、可审计的 AI Agent。

**简体中文 | [English](./README.md)**

[![Release](https://img.shields.io/github/v/release/fluxdb-alt/fluxDB)](https://github.com/fluxdb-alt/fluxDB/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/fluxdb-alt/fluxDB/ci.yml)](https://github.com/fluxdb-alt/fluxDB/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-blue)](./LICENSE)
![Platforms](https://img.shields.io/badge/平台-macOS%20%7C%20Windows%20%7C%20Linux-blue)

[下载](#安装) · [性能对比](#性能对比) · [功能一览](#功能一览) · [数据库支持](#数据库支持) · [操作手册](./docs/user-guide.md) · [反馈问题](https://github.com/fluxdb-alt/fluxDB/issues)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/readme-data-grid-dark.png">
  <img src="docs/screenshots/readme-data-grid-light.png" alt="FluxDB 数据网格" width="100%">
</picture>

## 为什么选择 FluxDB

大多数数据库客户端要么很重（Electron、JVM），要么收费。FluxDB 两样都不是。它是一个单体的原生二进制，启动快、常驻小，并且覆盖你真正要做的事：写 SQL、改数据、迁移结构、在干出后悔的事之前先备份。

**它很小。** 空载内存是 DBeaver 的三分之一；滚动大表时的内存不到 DBeaver 和 dbx 的一半。

**它很全。** 跨引擎的结构与数据同步、备份恢复、可视化表设计、ER 图、测试数据生成、MongoDB 工作台、带 CLI 和 Pub/Sub 的 Redis 工作台，以及一个不经你批准就无法执行破坏性语句的 AI Agent。

**它对覆盖范围很诚实。** [数据库支持表](#数据库支持) 按引擎逐项列出哪些可用、哪些部分可用、哪些还没有。没有营销星号。

## 性能对比

同一台机器、同一张 PostgreSQL 表、同一个操作。内存为该阶段的中位占用，约每秒采样一次；滚动为大结果集上的 25 秒连续滚动。

| | FluxDB | dbx | DBeaver |
| --- | --- | --- | --- |
| 空载内存 | **135 MB** | 206 MB | 413 MB |
| 查询阶段中位峰值 | **220 MB** | 395 MB | 569 MB |
| 滚动阶段中位内存 | **271 MB** | 650 MB | 625 MB |
| 滚动帧率（目标 60 fps） | **52.6 fps** | 50.5 fps | 43.5 fps |
| 滚动丢帧率 | **12.3 %** | 15.9 % | 27.5 % |

原始采样、脚本与测量说明见 [`bench-results/`](./bench-results)。你的数字会不一样；把它们放在这里是让你可以复核，而不是让你直接相信。

## 功能一览

- **用一个懂你 schema 的编辑器写 SQL。** 关键字、表、列、函数补全，折叠、格式化、历史、分屏，以及一个能搜到连接、表和历史的命令面板。
- **不手写 `UPDATE` 也能改数据。** 分页浏览、筛选、排序、表单视图、可编辑并回写的结果集 —— 危险操作一律确认。顺着外键跳到关联行，旁边就是 ER 迷你图。
- **设计并迁移结构。** 可视化表设计直接产出目标方言的 DDL，结构比对带分块预览，跨引擎数据同步支持断点续传和行级失败策略。
- **先把备份做了。** 原生 `mysqldump` / `pg_dump` / `mongodump` / `VACUUM INTO`，工具没装时还有内置的一致性快照逻辑备份，带 SHA-256 校验。
- **造测试数据。** 每列 40+ 生成器，外键从真实父表取值，最多 20 万行，可预览数据、SQL 或任务日志。
- **MongoDB 和 Redis 是一等公民。** MongoDB 集合工作台（筛选、投影、聚合、索引）和带键编辑、CLI、Pub/Sub 的 Redis 工作台 —— 不是在 SQL 客户端上钉一个表格。
- **数据库旁边就能调接口。** 内置 HTTP / WebSocket 工作台：集合、环境与变量、多种鉴权、JavaScript 脚本、Cookie Jar、响应耗时分析，以及 OpenAPI / Swagger / Postman / HAR / cURL / YApi 导入导出。使用说明见 [HTTP 客户端文档](./docs/http-client.md)。
- **让 AI 帮忙，但别把钥匙给它。** Agent 只读取有界的 schema 切片，只改你授权的编辑器范围，执行 `db.run` 或 `redis.execute` 前必须审批。
- **用你的语言。** 简体中文与英文，运行时切换。

### 少点几下，少敲几行

**一个标签，两条查询。** 编辑器可任意分屏，每屏保留自己的文本和结果：拿明细 SQL 对照聚合 SQL，不用来回切标签。

![左右两个查询分屏，各自带独立结果网格](docs/screenshots/readme-split-panes-dark.png)

**看宽表不用横向拖。** 切到表单视图逐字段看完整一行；外键字段直接点「打开」，省掉一次手写 `WHERE`。

![单条记录的表单视图，外键字段提供一键跳转到父表](docs/screenshots/readme-form-view-dark.png)

**造测试数据不用写 INSERT。** 按列选生成器、外键从父表取值、设定行数，执行前可预览数据、SQL 或任务日志。

![测试数据生成：按列配置生成器，外键从父表取值](docs/screenshots/readme-data-generation-dark.png)

### 手不离键盘

**手不离键盘也能打开表。** `⌘P` 在当前库里搜索表名，命中字符高亮，回车直接打开。

<img width="1100" height="688" alt="⌘P 快速打开表" src="https://github.com/user-attachments/assets/24258317-5ec3-4379-b02f-55c7aa5549bd" />

**补全懂你的 schema。** `JOIN` 位置补表名，别名之后补列 —— 输入 `o.` 就列出 `orders` 的真实字段，右侧同步显示表结构文档。

<img width="1100" height="688" alt="JOIN 别名后的字段补全" src="https://github.com/user-attachments/assets/34c2c50a-a0de-407a-95b9-7323084b8226" />

## 安装

从[最新版本](https://github.com/fluxdb-alt/fluxDB/releases/latest)选择对应平台的包。

| 平台 | 架构 | 安装包 |
| --- | --- | --- |
| macOS | Apple Silicon (ARM64) | `FluxDB-<version>-macos-arm64.dmg` |
| macOS | Intel (x64) | `FluxDB-<version>-macos-x64.dmg` |
| Windows | x64 | `FluxDB-<version>-windows-x64-setup.exe` |
| Linux | x64 | `fluxdb_<version>_amd64.deb` |

- **macOS**：打开 DMG，把 FluxDB 拖进「应用程序」。当前为 ad-hoc 签名、未公证；若 macOS 拦截首次启动，请确认下载来源后到「系统设置 → 隐私与安全性」放行。
- **Windows**：运行安装器，可选创建桌面快捷方式。
- **Linux**：面向 Ubuntu 22.04/24.04 等 Debian 系发行版，支持 X11 与 Wayland。执行 `sudo apt install ./fluxdb_<version>_amd64.deb`。

也可以用包管理器安装：

```sh
# Windows (Scoop)
scoop bucket add fluxdb https://github.com/fluxdb-alt/fluxDB
scoop install fluxdb

# macOS (Homebrew，自建 tap；会自动清除未公证应用的隔离属性)
brew tap fluxdb-alt/fluxdb https://github.com/fluxdb-alt/fluxDB
brew install --cask fluxdb

# Linux (apt 仓库，Debian/Ubuntu)
echo "deb [trusted=yes] https://fluxdb-alt.github.io/fluxDB stable main" | sudo tee /etc/apt/sources.list.d/fluxdb.list
sudo apt update && sudo apt install fluxdb
```

发布页每个资产旁会显示 SHA-256 摘要。暂不提供 Windows ARM64、Linux ARM64、AppImage、Flatpak 与 Snap。

MySQL、MariaDB、TiDB、PostgreSQL 和 MongoDB 的原生备份 / 恢复依赖本机的 `mysqldump` / `mariadb-dump`、`mysql` / `mariadb`、`pg_dump` / `psql`、`mongodump` / `mongorestore` 与 `mongosh`。没有 `mysqldump` / `pg_dump` 时内置逻辑 SQL 备份仍可用；基础查询和编辑不依赖这些工具。

安装后选择「添加连接」，选数据库类型，填写连接信息并测试。详见[操作手册](./docs/user-guide.md)，目前手册为中文截图和 macOS 快捷键。

## 最近更新

### v0.1.25

- **个人知识库**：新增内置知识库模块（可开关），支持 Markdown 笔记、SQL Notebook、文件夹、收藏、导入导出与本地 SAG2 检索（可选决策模型重排）；内置使用手册随应用离线打包并按版本同步更新为只读文档，AI 通过知识库工具检索。
- **知识库 MCP 与 AI 工具治理**：外部 MCP 支持只读检索、读取文档与列出文件夹，并可单独授权写入 Markdown 文档；知识库页面正文与检索片段不预填首条消息，仅通过快照工具按需读取。
- **单元格 View as 与显示时区**：支持时间戳、JSON / XML、Base64、URL 与进制转换，以及全局与按列显示时区，仅影响显示和复制。
- **OceanBase 兼容模式**：MySQL 连接新增 OceanBase 兼容模式，跳过默认 `sql_mode` 合并设置，改为分条设置会话字符集与时区。
- **编辑器、查询与 AI**：选中文本时输入成对符号自动包裹选区，`SELECT *` 可展开为显式列；删除模型不再被历史会话阻塞，改进 AI 对话滚动跟随与表页懒加载；修复 MySQL 默认库仅显示连接库的问题。

[完整更新说明](./release-notes/v0.1.25/zh-CN.md) · [历史版本](https://github.com/fluxdb-alt/fluxDB/releases)

### v0.1.24

- **HTTP / WebSocket 工作台**：接口请求工作台进入正式版，支持集合与文件夹、环境与变量、请求构建、多种鉴权、响应耗时分析、Cookie Jar、JavaScript 脚本与 WebSocket 调试；支持 OpenAPI / Swagger / Postman / HAR / cURL / YApi / 自定义脚本导入导出与代码片段生成。
- **AI Agent 与 MCP**：暴露已保存 HTTP 请求的检索、描述、发送与创建工具，内部 Agent 与 MCP 共享执行；Agent 可操作 HTTP 面板，写方法按策略进入审批流程，凭据不进入返回值与调用历史。
- **模块开关与工作台**：设置页可分别启用 / 停用数据库客户端与 HTTP 接口，关闭后隐藏对应入口与设置分组并保留未保存标签页；工作台首页按启用模块自适应布局，最近使用合并为跨模块可筛选列表。
- **修复**：批量导入接口时同微秒 id 冲突导致请求被覆盖、导入时同名 title / tag 产生重复文件夹、cURL 导入内容溢出。

[完整更新说明](./release-notes/v0.1.24/zh-CN.md) · [历史版本](https://github.com/fluxdb-alt/fluxDB/releases)

### v0.1.23

- **DuckDB 支持**：新增内置连接器，支持本地 `.duckdb` 文件与 `:memory:`，持久复用文件实例；支持表浏览与编辑、Schema / 索引 / 外键 / 约束元数据、DuckLake、初始化 SQL 与查询超时。
- **本地文件直开**：支持直接打开 CSV、TSV、TXT、Excel、Parquet 与 JSON / NDJSON 文件并按表查询展示；CSV / TSV / TXT / JSON 可编辑，Parquet 与 Excel 只读。
- **查询控制**：支持中断取消、语句超时，以及 `EXPLAIN (FORMAT JSON)` 可视化执行计划。
- **AI 与修复**：DuckDB AI SQL 策略拦截扩展加载与任意本地文件读取；隐藏 DuckDB 不支持的菜单，修复编辑连接清空 DuckLake 选项后旧配置残留。

[完整更新说明](./release-notes/v0.1.23/zh-CN.md) · [历史版本](https://github.com/fluxdb-alt/fluxDB/releases)

### v0.1.22-http.1（特殊分支预览）

基于 `feat/http-client` 分支构建的独立预发布版本，与正式版本互不影响，也不参与应用内自动更新。新增内置 HTTP / API 请求工作台：集合、环境与变量、多种鉴权、JavaScript 脚本、Cookie Jar、WebSocket 调试、响应耗时分析，以及 OpenAPI / Swagger / Postman / HAR / cURL / YApi / 自定义脚本导入导出。

[下载预览版](https://github.com/fluxdb-alt/fluxDB/releases/tag/v0.1.22-http.1) · [HTTP 客户端文档](./docs/http-client.md)

### v0.1.22

- **ClickHouse 支持**：新增连接器，支持 HTTP / HTTPS、自定义 CA 与双向 TLS、SSH 隧道和只读连接；可浏览库、表、视图与字典，执行查询、表设计、数据编辑（MergeTree 家族）、逻辑备份恢复、CSV / Excel 导入导出，并接入补全、查询计划、AI 页面上下文与受控执行。
- **字典与备份恢复**：Dictionary 引擎对象单独归类，可查看 DDL 并参与 AI 引用；备份按「字典 → 表 → 视图」排序，恢复先建字典；含外部数据源或凭据的字典跳过导出并提示。
- **Excel 导入导出**：表数据与查询结果支持 XLSX 导出，数字 / 布尔写原生单元格并避免大整数精度丢失；导入支持 `xlsx` / `xlsm` / `xls`，读取第一个工作表。
- **SQL 文件关联打开**：双击、拖拽或单实例转发 `.sql` 文件在查询页签打开，三端声明打开方式；超长单行强制软换行，大文件语句切分改为线性缓存。
- **数据表格编辑增强**：支持拖拽框选、右键批量填充、方向键 / `Shift` 扩展选区、`Esc` 清筛选，以及 `Enter` / 右键 / `Shift+Enter` 编辑入口；新增可由主题驱动的斑马纹。
- **安装与个性化**：新增 Scoop、Homebrew cask 与 apt 仓库；Windows 便携模式；可配置斑马纹深度、列宽自适应、编辑器行号与 macOS 关闭窗口行为。
- **修复**：ClickHouse 设计表边界、达梦查询超时 `-6852` 与外键元数据冷启动、ClickHouse / SQLite 补全限定符、Homebrew cask 已弃用的 `postflight`。

[完整更新说明](./release-notes/v0.1.22/zh-CN.md) · [历史版本](https://github.com/fluxdb-alt/fluxDB/releases)

<details>
<summary>更早的版本</summary>

### v0.1.21

- **Oracle 11g 支持**：内置驱动补丁补齐 11g 协议、O5LOGON 认证、TTC 与 CLR 处理；11g 分页使用 `ROWNUM`，12.1 / 11g 缺少 `INHERITED` 时推断角色继承。真库用例覆盖 11g、12c、19c 与 23ai。
- **表概览**：双击 Tables 分组查看当前库 / schema 的表名、注释、数据量、占用空间与修改时间，支持按表名和注释搜索，双击行打开数据页。
- **编辑与查询管理**：数据页新增可选的「编辑即提交」开关，编辑落定后无需确认；保存查询支持侧边栏右键重命名与删除。
- **备份目录按连接拆分**：备份存放于 `{备份目录}/{连接}/{库}/{文件}`，默认文件名改为分钟级时间戳，恢复时优先打开当前连接的备份目录。
- **MCP**：本地 HTTP 端口可配置（默认 47821），`connections_list` 返回 `database_kind` 以便选择 SQL 方言。
- **修复**：MySQL JSON / SET / GEOMETRY 在查询结果中不再显示为 NULL；SQLite 结构视图显示生成列与表达式；编辑器长行可横向滚动到末尾且 CJK 列宽一致；MySQL 5.7 查看索引不再报 1054，8.0 以下隐藏用户与权限入口。

[完整更新说明](./release-notes/v0.1.21/zh-CN.md)

### v0.1.20

- **结构同步与数据同步**：新增同步编排、分块预览与流式执行，支持跨类型建表与类型映射；结构同步覆盖 CHECK 约束、外键引用动作、索引类型 / predicate 与生成列，SQLite 支持原生索引建删。任务中心记录同步任务，向导在预览或执行前必须显式选择表。
- **迁移 SQL 与断点续传**：数据同步可导出迁移 SQL，语句执行成功后才追加落盘，默认文件名带表名与本地时间，追加模式不重复文件头；跨库写入补齐冲突模式、行级失败策略与 LOB 摘要，同步账本记录续传签名、块游标与失败行。
- **备份与恢复**：新增 MongoDB 原生归档备份 / 恢复（`mongodump` / `mongorestore`），凭据经临时 0600 配置文件传递；新增 PostgreSQL 逻辑备份；MySQL / PostgreSQL 逻辑备份改为一致性快照、keyset 分页与多行 `INSERT` 批量写入。恢复弹框支持 MongoDB，备份列表路径可点击复制。
- **表注释与复制列名**：侧边栏表行悬停显示表注释，对象搜索、快速打开（`⌘P`）与命令面板均可按注释匹配；`⌘⇧C` / `Ctrl+Shift+C` 支持复制选区并附带列名。
- **同步完成状态与界面打磨**：新增成功 / 部分失败 / 已取消状态条与表数、行数统计；统一跟随主题的数据库品牌图标底板；结构对比增加加载态；库即 Schema 的数据库隐藏 Schema 字段。
- **修复**：SQL Server 展开对象树报 207、MySQL 9.x `mysqldump` 拒绝 `--connect-timeout`、编辑连接无法关闭只读、MySQL 侧边栏表体积显示旧值；Redis 键类型随值内容变化、JSON 查看态长值被截断、服务端无 RedisJSON 时选 JSON 创建被静默存成 string。

[完整更新说明](./release-notes/v0.1.20/zh-CN.md)

### v0.1.19

- **查询结果导出与全选复制**：数据页和查询结果页支持 `⌘A` / `Ctrl+A` 全选当前页单元格并按 TSV 复制；查询结果工具栏新增导出，条件沿用实际执行的 SQL 且可编辑，支持字段选择与 TXT / CSV / XLSX / JSON / XML，按全量 SQL 分批读取、可取消。
- **测试数据生成**：按列选择 40+ 生成器并配置参数，外键读取父表取值池，支持行数（上限 20 万）、随机种子、数据语言、NULL 比例、唯一冲突策略与追加 / 清空后写入，提供数据、SQL 与任务日志预览。
- **查询编辑器分屏**：标签内可任意左右 / 上下分屏，每屏独立编辑、运行与结果；关闭有内容的分屏可选择丢弃或移到新标签。
- **外键导航与表单视图**：数据页新增「表格 | 表单」切换，外键单元格和右侧关系面板可等值跳转，面板含内联预览与 ER 迷你图。
- **查找与切换增强**：新增统一命令面板（`⇧⌘P`）、标签抽屉切换（`Ctrl+Tab`）、可搜索标签切换器（`⇧⌘E`）、标签编号直达（`⌥1`–`⌥9`）与一个快捷键绑定多张表的表快捷组。
- **侧边栏表大小**：MySQL / MariaDB / TiDB、PostgreSQL / KingbaseES 与 SQL Server 在侧边栏显示表占用大小，宽度不足 220px 时自动隐藏。
- **改进与修复**：新增 Flux Amber 内置主题；修复启动时 SQL 历史丢失、数字开头表名漏记历史与历史快捷搜索跨库的问题。

[完整更新说明](./release-notes/v0.1.19/zh-CN.md)

</details>

## 数据库支持

FluxDB 内置 12 种数据库连接器。

| 类型 | 数据库 |
| --- | --- |
| 关系型 | <img src="https://cdn.simpleicons.org/mysql" width="16" height="16" alt="MySQL"> MySQL · <img src="https://cdn.simpleicons.org/mariadb" width="16" height="16" alt="MariaDB"> MariaDB · <img src="https://cdn.simpleicons.org/tidb" width="16" height="16" alt="TiDB"> TiDB · <img src="https://cdn.simpleicons.org/postgresql" width="16" height="16" alt="PostgreSQL"> PostgreSQL · KingbaseES · <img src="https://cdn.jsdelivr.net/gh/devicons/devicon/icons/microsoftsqlserver/microsoftsqlserver-original.svg" width="16" height="16" alt="SQL Server"> SQL Server · <img src="https://cdn.simpleicons.org/sqlite" width="16" height="16" alt="SQLite"> SQLite · <img src="https://cdn.jsdelivr.net/gh/devicons/devicon/icons/oracle/oracle-original.svg" width="16" height="16" alt="Oracle"> Oracle · Dameng DM8 |
| 分析型（列式） | <img src="https://cdn.simpleicons.org/clickhouse" width="16" height="16" alt="ClickHouse"> ClickHouse |
| 文档 | <img src="https://cdn.simpleicons.org/mongodb" width="16" height="16" alt="MongoDB"> MongoDB |
| 键值 | <img src="https://cdn.simpleicons.org/redis" width="16" height="16" alt="Redis"> Redis |

[完整能力清单](./docs/database-support.zh-CN.md)

## AI Agent

FluxDB 内置可选的 AI Agent，用于理解 schema、编写 SQL、排查数据和生成报告。它不是不受限制的桌面助手。

- **schema 发现**：搜索连接、库、schema、表、视图和列，默认不整表读取。
- **有界读取**：只读取各工具契约允许的行或内容。
- **授权的编辑器操作**：只修改明确授权的 SQL 范围，且绝不隐式执行。
- **受控的 SQL 与 Redis 执行**：`db.run`、`redis.execute` 等写入或高风险工具需要审批。
- **限定上下文**：只读取已授权的附件、页面引用或编辑器快照。
- **BI 与报告**：生成可保存的报告草稿、图表、表格与说明。
- **MCP 与插件**：配置 MCP Client / Server、模型绑定、插件、工具权限与用量诊断。
- **自带模型**：配置你自己的模型服务与 API Key。密钥走受控存储，不进入普通日志、导出或 AI 上下文。

**写操作先等你点头。** 写入类工具会停在审批卡：目标、完整语句、风险等级和预计影响行数。批准后才执行，拒绝则什么都不会发生；执行完左侧网格同步刷新。

<img width="1400" height="737" alt="AI 审批卡，批准后数据网格同步刷新" src="https://github.com/user-attachments/assets/4e0ee16c-118f-4f52-9810-e1d9fd1db756" />

## 演示

**完整演示** · 2 分 46 秒 · MP4，约 8.6 MB

https://github.com/user-attachments/assets/f6075999-a87f-4644-9d14-dbda49a7981d

## 从源码运行

<details>
<summary>构建依赖、运行与打包</summary>

### 前置条件

安装最新稳定版 [Rust 工具链](https://rustup.rs)（项目使用 Rust edition 2024），以及对应平台的原生构建工具：

| 平台 | 构建依赖 |
| --- | --- |
| macOS | Xcode Command Line Tools，可通过 `xcode-select --install` 安装 |
| Windows | Visual Studio Build Tools（含「使用 C++ 的桌面开发」与 Windows SDK），使用 MSVC 工具链；发布构建需要 SDK 的 `fxc.exe` |
| Linux | C / C++ 编译器、pkg-config、CMake、Clang、OpenSSL、字体与 X11 / Wayland 开发库；完整列表见 [CI 配置](./.github/workflows/ci.yml) |

### 运行

```bash
git clone https://github.com/fluxdb-alt/fluxDB.git
cd fluxDB
cargo run --locked -p fluxdb-desktop
```

首次构建会下载并编译依赖，可能耗时较久。

### 构建与打包

```bash
cargo build --locked --release -p fluxdb-desktop
```

在 macOS 上生成包含所需动态库的 `.app` 与 `.dmg`：

```bash
./scripts/package-macos.sh
```

脚本支持 `PROFILE=debug`、`CREATE_DMG=0` 等选项；详见[打包脚本](./scripts/package-macos.sh)。Windows 安装器与 Linux DEB 步骤见[发布工作流](./.github/workflows/release.yml)。

</details>

## 参与贡献

欢迎提交问题、功能建议、文档改进和代码贡献。

- **报告 Bug**：请先搜索[已有 issue](https://github.com/fluxdb-alt/fluxDB/issues)，然后附上应用版本、操作系统与架构、数据库类型与版本、复现步骤、期望与实际结果，以及在有帮助时提供脱敏后的日志或截图。
- **提出功能建议**：说明使用场景和它解决的问题。较大的改动请先讨论再实现。
- **贡献代码**：fork 仓库、创建聚焦的分支，并在 PR 中说明原因与验证结果。开发约定见 [AGENTS.md](./AGENTS.md)，界面改动见 [UI 规范](./docs/ui-style.md)（均为中文）。

提交前建议运行本地门禁：

```bash
./scripts/check.sh
```

跨平台构建差异仍需在发布前通过 CI 验证。

本项目开发流程深度使用 AI 辅助，人工负责需求定义、方案审阅、测试验收和发布把关。

## 路线图

当前优先完善既有数据库的真实场景覆盖、稳定性和跨平台发布体验。后续候选方向包括：

- **SQL Server 后续**：Windows 集成认证与 Azure AD、包含数据库用户、列级权限、用户自定义服务器角色、命名实例自动发现，以及数据库级物理备份恢复。
- **MongoDB 后续**：性能指标面板、批量删除与批量写入、表格行内编辑、事务与变更流。
- **更多数据库**：按社区需求评估 DuckDB、Elasticsearch / OpenSearch 等方向。

路线图不代表当前版本已经支持。

## 支持与赞助

如果 FluxDB 对你有帮助，欢迎给项目一个 Star，向朋友推荐，或通过反馈问题、完善文档和贡献代码参与维护。

也欢迎通过以下方式赞助，支持持续开发和 AI 工具费用。感谢每一份支持！

| 支付宝 | 微信 |
| :---: | :---: |
| <img src="docs/sponsor/alipay.png" alt="支付宝赞助二维码" width="160"> | <img src="docs/sponsor/wechat.png" alt="微信赞助二维码" width="160"> |

## 致谢

感谢以下开源项目提供的基础能力与设计参考：

- [Zed](https://github.com/zed-industries/zed)：GPUI 生态、编辑器与原生桌面应用架构。
- [GPUI Component / gpui-kit](https://github.com/longbridge/gpui-kit)：输入框、弹窗等基础 UI 组件。
- [dbx](https://github.com/t8y2/dbx)：多数据库抽象与连接管理设计参考。
- [RedisInsight](https://github.com/RedisInsight/RedisInsight)：Redis 可视化交互设计参考。

## 许可证

FluxDB 采用 [GNU GPL v3.0 或更新版本](./LICENSE) 开源许可证。

项目版权与授权声明见 [NOTICE](./NOTICE)。
