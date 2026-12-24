## New features

- **Personal knowledge base**: a built-in knowledge base module with Markdown notes and SQL Notebooks, folders, favorites, recent edits, import/export, full-text search and local SAG2 semantic retrieval; fenced `sql` blocks in SQL Notebooks can run directly against a database connection and show results.
- **Built-in manual moved into the knowledge base**: the FluxDB user manual ships offline with the app and is synced on startup from GitHub by app version as a read-only knowledge document with a SAG2 index; the manual is pinned at the top of the knowledge sidebar and cannot be edited, favorited, moved or deleted. AI retrieves it through the knowledge MCP tools instead of the removed standalone docs tools.
- **Knowledge base MCP and AI tool governance**: external MCP clients can search the knowledge base, read documents and list folders, with optional separate authorization to write Markdown documents (deletion and SQL Notebook execution stay unavailable), disabled by default; AI reading the current knowledge page requires explicit authorization, and document bodies and search snippets are never pre-filled into the first message.
- **Cell View as and display time zone**: convert timestamps to date-time, pretty-print/minify JSON and XML, encode/decode Base64 and URL, and convert number radix — affecting display and copy only; global and per-column display time zones convert values with a time zone while values without one stay unchanged.
- **Editor and query enhancements**: typing paired symbols with a selection wraps it, and one undo restores the original selection; `SELECT *` under the cursor can be expanded into explicit columns.

## Improvements

- Knowledge Markdown and Notebook previews add debounced refresh, content caching and virtualized list rendering, with GitHub-flavored Markdown rendering.
- Documents can be added to or removed from SAG retrieval individually while keeping their content; knowledge import supports Markdown files and folders.
- Deleting a model is no longer blocked by conversation history: history and usage records keep model name snapshots; model connection tests support thinking-model streaming output and thinking-only responses.
- Improved AI tool switches, Agent allowlists and HTTP environment settings interactions.
