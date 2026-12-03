## New features

- **Oracle 11g support**: the bundled oracledb driver patch adds the 11g protocol version, ACCEPT layout, O5LOGON authentication, TTC digests and CLR chunking. 11g pagination falls back to `ROWNUM`, and when the 12.1 / 11g privilege views lack `INHERITED`, role inheritance is inferred from `ROLE_ROLE_PRIVS`. Live tests cover 11g / 12c / 19c / 23ai.
- **Table overview tab**: double-click a Tables group in the sidebar to open an overview of the current database / schema, showing name, comment, row count, size and last modified time. Search locally by table name and comment, and double-click a row to open its data page.
- **Edit-to-commit**: a new data-page toggle commits as soon as an edit is applied instead of showing a confirmation dialog. It is off by default, scoped per tab, and keeps the change with an error message if the commit fails.
- **Per-connection backup folders**: backup paths now use `{backup_dir}/{connection}/{database}/{file}`, so same-named databases from different connections no longer share a folder. Default file names use a minute-level timestamp, and the restore file picker opens the current connection's backup folder first.
- **Saved query management**: saved queries in the sidebar can be renamed or deleted from the context menu. Deletion asks for confirmation and also clears open tabs and save targets that point at the query.
- **MCP enhancements**: the local MCP HTTP port is configurable in settings (default 47821) and the endpoint restarts when it changes. `connections_list` now includes `database_kind` so external models can pick the right SQL dialect.

## Fixes

- **MySQL JSON columns were projected as NULL in query results**: unsupported types such as JSON, SET and GEOMETRY now fall back to reading the raw bytes.
- **SQLite structure view hid generated columns**: columns now come from `PRAGMA table_xinfo`, with VIRTUAL / STORED expressions read from the table DDL.
- **Editor long lines and CJK width**: long lines can scroll horizontally to the end again, and CJK / full-width / emoji characters use a consistent display width for soft wrapping and cursor following.
- **MySQL 5.7 index metadata**: viewing indexes no longer fails with `1054 Unknown column 'expression'`; the users and privileges entry is hidden below MySQL 8.0.

## Improvements

- The update manifest keeps at most five historical releases and caps release notes at 48 KB, so it no longer grows without bound.

## Known limits

- Oracle 11g pagination uses `ROWNUM`. Role inheritance on 12.1 / 11g is inferred from `ROLE_ROLE_PRIVS` and may differ from the `INHERITED` flag available in 12.2+.
- MySQL versions below 8.0 do not expose user and privilege management.
- The MCP HTTP port accepts 1–65535; external clients must reconnect after it changes.
