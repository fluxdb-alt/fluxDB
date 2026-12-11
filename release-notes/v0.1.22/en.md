## New features

- **ClickHouse support**: a new ClickHouse connector with HTTP/HTTPS (8123/8443), custom CA and mutual TLS, SSH tunnels and read-only connections. Browse databases, tables, views and dictionaries; run paged, filtered and sorted queries; create and drop databases; import CSV; and use logical backup/restore. The table designer adds ClickHouse column types, `Nullable` wrapping and `ENGINE` / `ORDER BY` / `PARTITION BY` / `TTL` / `SETTINGS` options. Row editing locates rows by their full values and verifies a unique match, with history, rollback and `ALTER TABLE` mutation syntax. Completion, query plans, AI page context and controlled execution also cover ClickHouse.
- **Dictionary objects and backup/restore**: Dictionary-engine objects get their own tree group, with DDL viewing and AI references. Backups order objects as dictionaries → tables → views, and restore creates dictionaries before the tables that depend on them. Dictionaries with external sources or credentials are skipped with a notice, and restore only accepts dictionaries sourced from the local ClickHouse.
- **Excel import and export**: table data and query results can be exported to XLSX with native numeric and boolean cells, preserving large integers and long values while leaving NULLs empty. Import accepts `xlsx` / `xlsm` / `xls`, reads the first worksheet and converts dates, numbers and booleans.
- **Open `.sql` files with FluxDB**: double-clicking, dropping or forwarding a `.sql` path through the single-instance handler opens it in a query tab. All three platforms declare the file association (macOS UTI, Windows `OpenWithProgids`, Linux `MimeType`), with a native file picker and import entry point.
- **Data grid editing enhancements**: drag with the left button to select a rectangle or whole rows, and multi-select then batch-fill by column from the context menu. Arrow keys move the current cell, `Shift` + arrows extend the selection, and `Esc` clears the current filter while keeping the sort. `Enter` edits the current cell and `Shift+Enter` opens the full/multiline editor; the context menu also gains an "Edit" action.
- **Windows portable mode**: when `portable.ini` sits next to the executable, data, logs and the single-instance lock move to `<exe>/data`, and the mutex is scoped per data directory. Portable mode disables in-app updates and asks users to replace the program manually; releases add a Windows portable zip.
- **Package manager installs**: Scoop manifests, a Homebrew cask and an apt repository. After a release, manifests refresh automatically and a PR is opened, while `.deb` packages are pushed to the gh-pages apt repository.
- **Personalization settings**: a theme-driven zebra-stripe toggle with light / medium / strong depth, content-fitted column widths (off by default), a show/hide switch for SQL editor line numbers, and a macOS close-window choice between minimizing to the tray and quitting.

## Improvements

- The tab bar adds a fixed "New query" button that stays visible when tabs overflow. Newly opened table or query tabs scroll into view automatically without disturbing manual horizontal scrolling.
- Table overview columns for name and comment can be resized by dragging; the modified-time column fills the remaining width.
- Dameng table design supports `CHAR` / `BYTE` length units for character fields and preserves the original unit on save.
- SQL completion now resolves qualifiers correctly: ClickHouse and SQLite `database.` switch the metadata bucket by database, materialized-view internal tables (`.inner_id.*`) are hidden from the table list, and ClickHouse completes `PREWHERE` / `FINAL` / `SAMPLE` / `ARRAY JOIN` / `SETTINGS` after a table name.
- The editor soft-wraps extremely long single lines to avoid a first-frame layout stall. Statement splitting now uses linear offset mapping and a buffer-version cache, removing O(n²) work and per-frame re-splitting on large files.

## Fixes

- Fixed ClickHouse table-design edge cases: nullable can be turned off after switching composite types, renaming/deleting columns updates sort keys, non-MergeTree tables no longer infer `ORDER BY`, materialized views use `DROP TABLE`, `CHECK` accepts the no-parentheses form, and identifiers match case-insensitively with backslash-escaped DDL scanning.
- Fixed Dameng query timeout `0` incorrectly falling back to a 5-second connect timeout and failing with `-6852`; foreign-key metadata is now filtered per table first, so tables without foreign keys avoid a slow cold-start query.
- Fixed the Homebrew cask using the deprecated `postflight`, replaced with `postflight_steps`.

## Known limits

- ClickHouse does not yet support transactions or table-level atomic rollback, user/privilege management, the server process panel, structure comparison/sync, cross-connection data transfer, row updates/deletes on non-MergeTree tables, or physical backups. Dictionaries/tables/views with external sources or credentials are skipped during backup.
- ClickHouse logical backups have no cross-object consistent snapshot, and their manifests are marked `consistent=false`.
- Excel import reads only the first worksheet. Windows portable mode does not participate in in-app updates and requires replacing the program files manually.
- Scoop / Homebrew manifests and the apt repository are refreshed by the post-release "Package Repositories" workflow; its automated PR must be merged for them to take effect.
