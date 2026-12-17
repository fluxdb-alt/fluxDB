## New features

- **DuckDB support**: a new built-in DuckDB connector for local `.duckdb` database files and `:memory:` databases, reusing a persistent instance per file. Browse schemas/attached databases, indexes, foreign keys, constraints, sequences and column metadata; query tables and edit table data for local analytics.
- **Open local files directly**: open CSV, TSV, TXT, Excel, Parquet and JSON/NDJSON files directly and query them through DuckDB with a table-style view. CSV, TSV, TXT and JSON files are editable; Parquet and Excel are read-only.
- **DuckLake and connection options**: configure a DuckLake catalog/data path, initialization SQL and query timeout, including extension loading through initialization SQL. Fixed cleared DuckLake and other DuckDB options remaining in saved connections after editing.
- **Query control and plans**: cancel running DuckDB queries, enforce statement timeouts, and render `EXPLAIN (FORMAT JSON)` execution plans.
- **AI and security policy**: AI controlled SQL execution supports DuckDB dialect and namespace scopes, blocking extension loading, arbitrary local file readers and sensitive system tables. Read-only local-file table pages are not yet exposed to AI page data context.

## Improvements

- The DuckDB object tree keeps only Tables, Views, Queries and ER diagrams, hiding unsupported stored-procedure, function and backup groups.
- Hidden DuckDB menu entries for user/privilege management, server panel, new database, structure comparison, data transfer and sync run logs.
- Removed the macOS linker flag `-no_compact_unwind` so DuckDB C++ exceptions unwind correctly and cancellation/timeout errors return normally.

## Known limits

- Parquet and Excel files are read-only and cannot be edited or saved.
- DuckDB structure comparison, cross-connection data transfer and sync run logs are not supported yet; cross-type value conversion is not implemented.
- DuckDB has no user/privilege management, server session panel or logical backup/restore.
