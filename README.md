# <img src="apps/fluxdb-desktop/assets/app-icon.png" alt="" width="28" align="absmiddle"> FluxDB

**A fast, native database client for people who live in SQL. Rust + GPUI, no Electron, no JVM, no WebView — it opens in about a second, idles at roughly 135 MB, and keeps scrolling a million rows.**

FluxDB puts MySQL, PostgreSQL, SQL Server, Oracle, TiDB, MariaDB, KingbaseES, Dameng DM8, SQLite, ClickHouse, MongoDB and Redis in one window: query, edit data, design schemas, compare and sync structures, back up, and debug Redis — with an AI Agent that has explicit, auditable permission boundaries.

**English | [简体中文](./README.zh-CN.md)**

[![Release](https://img.shields.io/github/v/release/fluxdb-alt/fluxDB)](https://github.com/fluxdb-alt/fluxDB/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/fluxdb-alt/fluxDB/ci.yml)](https://github.com/fluxdb-alt/fluxDB/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0-blue)](./LICENSE)
![Platforms](https://img.shields.io/badge/Platforms-macOS%20%7C%20Windows%20%7C%20Linux-blue)

[Download](#install) · [Benchmarks](#benchmarks) · [Features](#what-it-does) · [Database support](#database-support) · [User guide](./docs/user-guide.md) · [Report an issue](https://github.com/fluxdb-alt/fluxDB/issues)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/readme-data-grid-dark.png">
  <img src="docs/screenshots/readme-data-grid-light.png" alt="FluxDB data grid" width="100%">
</picture>

## Why FluxDB

Most database clients are either heavy (Electron, JVM) or paid. FluxDB is neither. It is a single native binary that starts fast, stays small, and covers the work you actually do: write SQL, edit rows, migrate a schema, take a backup before you do something regrettable.

**It is small.** Idle memory is a third of DBeaver's. Scrolling a large table takes less than half the memory of either DBeaver or dbx.

**It is complete.** Structure and data sync across engines, backup/restore, visual table design, ER diagrams, a test-data generator, a MongoDB workbench, a Redis workbench with CLI and Pub/Sub, and an AI Agent that cannot run a destructive statement without your approval.

**It is honest about coverage.** The [database support table](#database-support) lists, per engine, what works, what is partial and what is missing. No marketing asterisks.

## Benchmarks

Measured on the same machine, same PostgreSQL table, same operation. Memory is the median footprint across the phase, sampled roughly every second; scroll is a 25-second continuous scroll over a large result set.

| | FluxDB | dbx | DBeaver |
| --- | --- | --- | --- |
| Idle memory | **135 MB** | 206 MB | 413 MB |
| Query, peak median | **220 MB** | 395 MB | 569 MB |
| Scrolling, median | **271 MB** | 650 MB | 625 MB |
| Scroll frame rate (60 fps target) | **52.6 fps** | 50.5 fps | 43.5 fps |
| Frames dropped while scrolling | **12.3 %** | 15.9 % | 27.5 % |

Raw samples, scripts and the measurement notes are in [`bench-results/`](./bench-results). Your numbers will differ; these are here so you can check them, not so you will believe them.

## What it does

- **Write SQL with an editor that knows your schema.** Completion for keywords, tables, columns and functions, folding, formatting, history, split panes, and a command palette that reaches connections, tables and history.
- **Edit data without writing `UPDATE` by hand.** Paginated browsing, filters, sorting, form view, editable result sets that write back — with confirmation on anything destructive. Follow foreign keys into the related row, and see the ER mini-map.
- **Design and migrate schemas.** Visual table design that emits the target dialect's DDL, structure comparison with chunked previews, and data sync across engines with resumable runs and per-row failure policies.
- **Back up before you break it.** Native `mysqldump` / `pg_dump` / `mongodump` / `VACUUM INTO` paths, plus a built-in consistent-snapshot logical backup with SHA-256 verification when the tools are not installed.
- **Generate test data.** 40+ generators per column, foreign keys drawn from the real parent table, up to 200,000 rows, previewable as data, SQL or a task log.
- **Work with MongoDB and Redis like first-class citizens.** A MongoDB collection workspace (filter, projection, aggregation, indexes) and a Redis workbench with key editing, CLI and Pub/Sub — not a grid bolted onto a SQL client.
- **Debug APIs alongside your databases.** A built-in HTTP / WebSocket workbench with collections, environments and variables, multiple auth schemes, JavaScript scripts, Cookie Jar, response timing breakdown, and OpenAPI / Swagger / Postman / HAR / cURL / YApi import and export. See the [HTTP client guide](./docs/http-client.md).
- **Let AI help without handing it the keys.** The Agent reads only bounded slices of your schema, edits only the editor range you authorize, and needs approval before `db.run` or `redis.execute`.
- **Stay in your language.** English and Simplified Chinese, switchable at runtime.

### Fewer clicks, less typing

**Two queries, one tab.** Split the editor any number of times; each pane keeps its own text and its own results, so you can compare a detail query against an aggregate without losing your place.

![Two query panes side by side, each with its own result grid](docs/screenshots/readme-split-panes-dark.png)

**Read a wide row without scrolling sideways.** Switch to form view to see one record in full, field by field — and follow a foreign key with one click instead of writing a `WHERE`.

![Form view of a row, with foreign-key fields offering one-click jumps to the parent table](docs/screenshots/readme-form-view-dark.png)

**Fill a table without writing INSERTs.** Pick a generator per column, draw foreign keys from the parent table, set the row count, and preview the rows, the SQL or the task log before anything runs.

![Test data generation with per-column generators and foreign keys drawn from parent tables](docs/screenshots/readme-data-generation-dark.png)

### Stay on the keyboard

**Open a table without leaving the keyboard.** `⌘P` searches the tables in the current database, highlights the matching characters, and opens the one you pick.

<img width="1100" height="688" alt="Quick open table with the command palette" src="https://github.com/user-attachments/assets/24258317-5ec3-4379-b02f-55c7aa5549bd" />

**Completion that knows your schema.** Tables in `JOIN` position, and columns after an alias — typing `o.` lists the real columns of `orders`, with a documentation panel beside the list.

<img width="1100" height="688" alt="Schema-aware SQL completion after a JOIN alias" src="https://github.com/user-attachments/assets/34c2c50a-a0de-407a-95b9-7323084b8226" />

## Install

Pick the package for your platform from the [latest release](https://github.com/fluxdb-alt/fluxDB/releases/latest).

| Platform | Architecture | Package |
| --- | --- | --- |
| macOS | Apple Silicon (ARM64) | `FluxDB-<version>-macos-arm64.dmg` |
| macOS | Intel (x64) | `FluxDB-<version>-macos-x64.dmg` |
| Windows | x64 | `FluxDB-<version>-windows-x64-setup.exe` |
| Linux | x64 | `fluxdb_<version>_amd64.deb` |

- **macOS**: open the DMG and drag FluxDB into Applications. The app is currently ad-hoc signed and not notarized. If macOS blocks the first launch, verify the download source and allow it in System Settings → Privacy & Security.
- **Windows**: run the installer and optionally create a desktop shortcut.
- **Linux**: targets Debian-based distributions such as Ubuntu 22.04/24.04 with X11 or Wayland. Run `sudo apt install ./fluxdb_<version>_amd64.deb`.

Package managers are also available:

```sh
# Windows (Scoop)
scoop bucket add fluxdb https://github.com/fluxdb-alt/fluxDB
scoop install fluxdb

# macOS (Homebrew, self-hosted tap; clears the quarantine flag of the unsigned app)
brew tap fluxdb-alt/fluxdb https://github.com/fluxdb-alt/fluxDB
brew install --cask fluxdb

# Linux (apt repository, Debian/Ubuntu)
echo "deb [trusted=yes] https://fluxdb-alt.github.io/fluxDB stable main" | sudo tee /etc/apt/sources.list.d/fluxdb.list
sudo apt update && sudo apt install fluxdb
```

SHA-256 digests are shown next to each asset on the release page. Windows ARM64, Linux ARM64, AppImage, Flatpak and Snap are not currently available.

Native backup/restore for MySQL, MariaDB, TiDB, PostgreSQL and MongoDB depends on the local `mysqldump` / `mariadb-dump`, `mysql` / `mariadb`, `pg_dump` / `psql`, `mongodump` / `mongorestore` and `mongosh` clients. The built-in logical SQL backup still works without `mysqldump` / `pg_dump`, and basic queries and editing do not require these tools.

After installation, choose "Add connection", select a database type, enter the connection details and test the connection. See the [user guide](./docs/user-guide.md); it currently uses Chinese screenshots and macOS shortcuts.

## Latest changes

### v0.1.25

- **Personal knowledge base**: a built-in knowledge base module (can be toggled off) with Markdown notes, SQL Notebooks, folders, favorites, import/export and local SAG2 retrieval with optional decision-model reranking; the built-in manual ships offline and is synced by version as a read-only knowledge document for AI retrieval.
- **Knowledge MCP and AI tool governance**: external MCP clients can search, read documents and list folders, with optional separate authorization to write Markdown documents; knowledge page bodies and search snippets are not pre-filled into the first message and are read through snapshot tools on demand.
- **Cell View as and display time zone**: timestamp, JSON/XML, Base64, URL and radix conversions plus global and per-column display time zones, affecting display and copy only.
- **OceanBase compatibility mode**: MySQL connections can enable OceanBase compatibility mode, skipping the default merged `sql_mode` setup and setting session character set and time zone individually.
- **Editor, query and AI**: paired symbols wrap selected text; `SELECT *` expands into explicit columns; deleting a model is no longer blocked by conversation history; improved AI chat scroll-follow and lazy table page opening; fixed MySQL default-database visibility.

[Full release notes](./release-notes/v0.1.25/en.md) · [All releases](https://github.com/fluxdb-alt/fluxDB/releases)

### v0.1.24

- **HTTP / WebSocket workbench**: the API request workbench is now part of the stable release, with collections and folders, environments and variables, request building, multiple auth schemes, response timing breakdown, Cookie Jar, JavaScript scripts and WebSocket debugging, plus OpenAPI / Swagger / Postman / HAR / cURL / YApi / custom-script import and export and code snippets.
- **AI Agent and MCP**: saved HTTP requests can be searched, described, sent and created through shared Agent and MCP tools; the Agent can operate the HTTP panel, write methods go through the approval policy, and credentials stay out of tool results and call history.
- **Module switches and workbench**: settings can enable or disable the database client and HTTP API modules independently, hiding their entries and settings groups while keeping unsaved tabs; the home workbench adapts its layout to enabled modules, and recent items merge into one filterable cross-module list.
- **Fixes**: batch import overwriting requests due to same-microsecond ID collisions, duplicate folders when title and tag match, and cURL import content overflow.

[Full release notes](./release-notes/v0.1.24/en.md) · [All releases](https://github.com/fluxdb-alt/fluxDB/releases)

### v0.1.23

- **DuckDB support**: a built-in connector for local `.duckdb` files and `:memory:`, with persistent per-file instances, table browsing/editing, schema/index/foreign-key/constraint metadata, DuckLake, initialization SQL and query timeout.
- **Open local files directly**: open CSV, TSV, TXT, Excel, Parquet and JSON/NDJSON files with DuckDB queries and table views. CSV/TSV/TXT/JSON are editable; Parquet and Excel are read-only.
- **Query controls**: cancel running statements, enforce statement timeouts, and view `EXPLAIN (FORMAT JSON)` execution plans.
- **AI and fixes**: DuckDB AI SQL policy blocks extension loading and arbitrary local file functions; hidden unsupported DuckDB menus, and fixed cleared DuckLake options remaining in saved connections.

[Full release notes](./release-notes/v0.1.23/en.md) · [All releases](https://github.com/fluxdb-alt/fluxDB/releases)

### v0.1.22-http.1 (preview build)

A special branch build from `feat/http-client`, independent of the stable release and not part of the auto-update channel. Adds a built-in HTTP / API request workbench: collections, environments and variables, multiple auth schemes, JavaScript scripts, Cookie Jar, WebSocket debugging, response timing analysis, and OpenAPI / Swagger / Postman / HAR / cURL / YApi / custom-script import and export.

[Download preview build](https://github.com/fluxdb-alt/fluxDB/releases/tag/v0.1.22-http.1) · [HTTP client guide](./docs/http-client.md)

### v0.1.22

- **ClickHouse support**: a new connector with HTTP/HTTPS, custom CA and mutual TLS, SSH tunnels and read-only connections. Browse databases, tables, views and dictionaries; run queries, table design, data editing (MergeTree family), logical backup/restore and CSV / Excel import/export, with completion, query plans, AI page context and controlled execution.
- **Dictionaries and backup/restore**: Dictionary-engine objects get their own tree group with DDL viewing and AI references. Backups order dictionaries → tables → views so restore can create dictionaries first; dictionaries with external sources or credentials are skipped with a notice.
- **Excel import and export**: table data and query results export to XLSX with native numeric/boolean cells and no loss of large integers; import accepts `xlsx` / `xlsm` / `xls` and reads the first worksheet.
- **Open `.sql` files with FluxDB**: double-click, drop or forward a `.sql` path through the single-instance handler to open it in a query tab, with associations declared on all three platforms. Extremely long lines soft-wrap, and statement splitting on large files now uses linear offsets and caching.
- **Data grid editing**: drag selection, context-menu batch fill, arrow-key and `Shift` selection, `Esc` to clear filters, and `Enter` / context-menu / `Shift+Enter` edit entry points, plus theme-driven zebra stripes.
- **Install and personalization**: Scoop, Homebrew cask and an apt repository; Windows portable mode; configurable zebra depth, content-fitted column widths, editor line numbers and macOS close-window behavior.
- **Fixes**: ClickHouse table-design edge cases, the Dameng `-6852` query-timeout error and slow foreign-key metadata cold start, ClickHouse / SQLite completion qualifiers, and the deprecated Homebrew cask `postflight`.

[Full release notes](./release-notes/v0.1.22/en.md) · [All releases](https://github.com/fluxdb-alt/fluxDB/releases)

<details>
<summary>Older releases</summary>

### v0.1.21

- **Oracle 11g support**: the bundled driver patch adds the 11g protocol, O5LOGON authentication, TTC and CLR handling. 11g pagination uses `ROWNUM`, and role inheritance on 12.1 / 11g is inferred when `INHERITED` is unavailable. Live tests cover 11g, 12c, 19c and 23ai.
- **Table overview**: double-click a Tables group to list the current database / schema with comment, row count, size and modified time; search by name or comment and double-click a row to open its data page.
- **Faster data editing and query management**: an optional edit-to-commit toggle applies changes without a confirmation dialog, and saved queries can be renamed or deleted from the sidebar context menu.
- **Per-connection backup folders**: backups are stored under `{backup_dir}/{connection}/{database}/{file}` with shorter minute-level file names, and restore starts in the current connection's folder.
- **MCP**: the local HTTP port is configurable (default 47821), and `connections_list` reports `database_kind` for dialect selection.
- **Fixes**: MySQL JSON / SET / GEOMETRY values no longer appear as NULL in query results; the SQLite structure view shows generated columns and expressions; editor long lines scroll to the end with consistent CJK width; MySQL 5.7 index viewing no longer fails with error 1054 and users/privileges are hidden below 8.0.

[Full release notes](./release-notes/v0.1.21/en.md)

### v0.1.20

- **Structure and data sync**: sync orchestration with chunked previews and streaming execution, cross-dialect table creation and type mapping. Structure sync covers CHECK constraints, foreign-key actions, index types / predicates and generated columns; SQLite can create and drop native indexes. The task center records sync jobs, and the wizard requires an explicit table selection before preview or execution.
- **Migration SQL and resumable data sync**: export migration SQL after each statement succeeds, with table-and-time file names, append mode and no repeated header. Cross-database writes add conflict modes, per-row failure policies and LOB summaries; the sync ledger records resume signatures, chunk cursors and failed rows.
- **Backup and restore**: MongoDB native archive backup / restore (`mongodump` / `mongorestore`) with credentials passed through a temporary 0600 config file; PostgreSQL logical backup; MySQL / PostgreSQL logical backups now use consistent snapshots, keyset pagination and multi-row `INSERT` batches. Restore accepts MongoDB, and backup-list paths can be clicked to copy.
- **Table comments and copy headers**: sidebar table rows show comments on hover, and object search, quick open (`⌘P`) and the command palette match comments. `⌘⇧C` / `Ctrl+Shift+C` copies a selection with column names.
- **Sync completion and UI polish**: dedicated success / partial-failure / cancelled status bars with table and row totals; unified theme-aware database brand tiles; a loading state for structure comparison; the Schema field is hidden for databases where the database is the schema.
- **Fixes**: SQL Server object-tree error 207, MySQL 9.x `mysqldump` rejecting `--connect-timeout`, read-only connections that could not be disabled when edited, stale MySQL table sizes in the sidebar, and Redis JSON display issues (key types changing with value content, long values cut off in the read-only view, and JSON keys silently stored as strings when the RedisJSON module is missing).

[Full release notes](./release-notes/v0.1.20/en.md)

### v0.1.19

- **Query result export and select-all**: data pages and query results select every cell with `⌘A` / `Ctrl+A` and copy it as TSV. The query result toolbar gains an export that reuses the SQL actually executed and lets you edit it, with field selection and TXT / CSV / XLSX / JSON / XML output, reading the full SQL in batches with cancellation.
- **Test data generator**: pick from 40+ generators per column and configure their parameters, with foreign-key columns drawing from a parent-table value pool. Set rows (up to 200,000), seed, data language, NULL rate, unique-conflict policy and append or truncate-then-write, with data, SQL and task-log previews.
- **Query editor split panes**: split a tab horizontally or vertically any number of times, each pane with its own editor, run action and results; closing a pane with content offers to discard it or move it to a new tab.
- **Foreign-key navigation and form view**: a "Table | Form" switch on data pages, equality jumps from foreign-key cells and the right-hand relations panel, inline previews and an ER mini-map.
- **Faster finding and switching**: a unified command palette (`⇧⌘P`), a Ctrl+Tab tab drawer, a searchable tab switcher (`⇧⌘E`), numbered tab access (`⌥1`–`⌥9`) and table shortcut groups that bind one key to several tables.
- **Table sizes in the sidebar**: MySQL / MariaDB / TiDB, PostgreSQL / KingbaseES and SQL Server show table sizes, hidden when the sidebar is narrower than 220 px.
- **Improvements and fixes**: the built-in Flux Amber theme; fixed SQL history loss at startup, history skipping digit-prefixed table names, and history quick search leaking across databases.

[Full release notes](./release-notes/v0.1.19/en.md)

</details>

## Database support

FluxDB ships built-in connectors for 12 databases.

| Type | Databases |
| --- | --- |
| Relational | <img src="https://cdn.simpleicons.org/mysql" width="16" height="16" alt="MySQL"> MySQL · <img src="https://cdn.simpleicons.org/mariadb" width="16" height="16" alt="MariaDB"> MariaDB · <img src="https://cdn.simpleicons.org/tidb" width="16" height="16" alt="TiDB"> TiDB · <img src="https://cdn.simpleicons.org/postgresql" width="16" height="16" alt="PostgreSQL"> PostgreSQL · KingbaseES · <img src="https://cdn.jsdelivr.net/gh/devicons/devicon/icons/microsoftsqlserver/microsoftsqlserver-original.svg" width="16" height="16" alt="SQL Server"> SQL Server · <img src="https://cdn.simpleicons.org/sqlite" width="16" height="16" alt="SQLite"> SQLite · <img src="https://cdn.jsdelivr.net/gh/devicons/devicon/icons/oracle/oracle-original.svg" width="16" height="16" alt="Oracle"> Oracle · Dameng DM8 |
| Analytical (columnar) | <img src="https://cdn.simpleicons.org/clickhouse" width="16" height="16" alt="ClickHouse"> ClickHouse |
| Document | <img src="https://cdn.simpleicons.org/mongodb" width="16" height="16" alt="MongoDB"> MongoDB |
| Key-value | <img src="https://cdn.simpleicons.org/redis" width="16" height="16" alt="Redis"> Redis |

[Full capability matrix](./docs/database-support.md)

## AI Agent

FluxDB includes an optional AI Agent for understanding schemas, writing SQL, investigating data and generating reports. It is not an unrestricted desktop assistant.

- **Schema discovery**: search connections, databases, schemas, tables, views and columns without reading whole tables by default.
- **Bounded reads**: read only the rows or content allowed by each tool contract.
- **Authorized editor actions**: edit only an explicitly authorized SQL range and never execute it implicitly.
- **Controlled SQL and Redis execution**: write or high-risk tools such as `db.run` and `redis.execute` require approval.
- **Scoped context**: read only authorized attachments, page references or editor snapshots.
- **BI and reports**: generate report drafts, charts, tables and explanations as saveable artifacts.
- **MCP and plugins**: configure MCP Client/Server, model bindings, plugins, tool permissions and usage diagnostics.
- **User-provided models**: configure your own model service and API key. Secrets use controlled storage and do not enter ordinary logs, exports or AI context.

**Writes wait for you.** A write tool stops at the approval card: target, the exact statement, risk level and estimated rows. Approve it and the statement runs; deny it and nothing happens. The grid above refreshes with the result.

<img width="1400" height="737" alt="AI approval card, then the data grid refreshes with the updated rows" src="https://github.com/user-attachments/assets/4e0ee16c-118f-4f52-9810-e1d9fd1db756" />

## Demo

**Full demo** · 2 min 46 sec · MP4, about 8.6 MB

https://github.com/user-attachments/assets/f6075999-a87f-4644-9d14-dbda49a7981d

## Run from source

<details>
<summary>Build dependencies, running and packaging</summary>

### Prerequisites

Install the latest stable [Rust toolchain](https://rustup.rs) (the project uses Rust edition 2024) and the native build tools for your platform:

| Platform | Build dependencies |
| --- | --- |
| macOS | Xcode Command Line Tools, available through `xcode-select --install` |
| Windows | Visual Studio Build Tools with Desktop development with C++ and the Windows SDK, using the MSVC toolchain; release builds require the SDK's `fxc.exe` |
| Linux | C/C++ compiler, pkg-config, CMake, Clang, OpenSSL, font and X11/Wayland development libraries; see the [CI configuration](./.github/workflows/ci.yml) for the complete list |

### Run

```bash
git clone https://github.com/fluxdb-alt/fluxDB.git
cd fluxDB
cargo run --locked -p fluxdb-desktop
```

The first build downloads and compiles dependencies and may take a while.

### Build and package

```bash
cargo build --locked --release -p fluxdb-desktop
```

On macOS, generate an `.app` and `.dmg` containing the required dynamic libraries:

```bash
./scripts/package-macos.sh
```

The script supports options such as `PROFILE=debug` and `CREATE_DMG=0`; see the [packaging script](./scripts/package-macos.sh). Windows installer and Linux DEB steps are defined in the [release workflow](./.github/workflows/release.yml).

</details>

## Contributing

Issues, feature proposals, documentation improvements and code contributions are welcome.

- **Report a bug**: search [existing issues](https://github.com/fluxdb-alt/fluxDB/issues) first, then include the app version, operating system and architecture, database type and version, reproduction steps, expected and actual results, and sanitized logs or screenshots where useful.
- **Suggest a feature**: describe the use case and the problem it solves. Discuss larger changes before implementation.
- **Contribute code**: fork the repository, create a focused branch and explain the reason and validation results in the pull request. See [AGENTS.md](./AGENTS.md) for development conventions and the [UI style guide](./docs/ui-style.md) for interface changes (both in Chinese).

Run the local quality gate before submitting:

```bash
./scripts/check.sh
```

Cross-platform build differences still require CI verification before release.

AI is used extensively in the development workflow. Humans own requirements, review, validation and release approval.

## Roadmap

Current priorities are real-world coverage for existing databases, stability and the cross-platform release experience. Candidate directions include:

- **SQL Server follow-up**: Windows integrated authentication and Azure AD, contained database users, column-level permissions, user-defined server roles, named-instance auto-discovery, and database-level physical backup/restore.
- **MongoDB follow-up**: performance metrics, bulk delete and bulk writes, in-table row editing, transactions and change streams.
- **More databases**: evaluate DuckDB, Elasticsearch/OpenSearch and others based on community demand.

The roadmap does not imply current support.

## Support and sponsorship

If FluxDB is useful to you, consider starring the repository, sharing it with others, or contributing through issues, documentation and code.

You can also sponsor ongoing development and AI tooling costs.

| Alipay | WeChat |
| :---: | :---: |
| <img src="docs/sponsor/alipay.png" alt="Alipay sponsorship QR code" width="160"> | <img src="docs/sponsor/wechat.png" alt="WeChat sponsorship QR code" width="160"> |

## Acknowledgements

- [Zed](https://github.com/zed-industries/zed): GPUI ecosystem, editor and native desktop architecture.
- [GPUI Component / gpui-kit](https://github.com/longbridge/gpui-kit): reusable UI components.
- [dbx](https://github.com/t8y2/dbx): multi-database abstraction and connection-management design reference.
- [RedisInsight](https://github.com/RedisInsight/RedisInsight): Redis visualization and interaction design reference.

## License

FluxDB is licensed under the [GNU GPL v3.0 or later](./LICENSE).

See [NOTICE](./NOTICE) for copyright and attribution details.
