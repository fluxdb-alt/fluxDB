## New features

- **HTTP / WebSocket workbench**: the built-in API request workbench is now part of the stable release, with request collections and folders, multiple environments and Base URLs, request building (table/bulk editing for query params and headers, multiple body types, per-request timeout / proxy / redirects / TLS / mTLS / Cookie Jar), multiple auth schemes (Basic, Bearer, JWT Bearer, Digest, OAuth 1.0, OAuth 2.0, Hawk, AWS Signature, NTLM, API Key, Akamai EdgeGrid, ASAP), response timing breakdown, SSE streaming, Cookie viewing, find and replace, copy and save.
- **Scripts and variables**: pre-request / post-response scripts support CommonJS, the `pm` API and `crypto-js`, with a script library and import scripts; environments, collection / folder variables, global parameters and path variables are supported, with the environment Base URL injected as `baseUrl`; global network settings are managed in the environment dialog on the HTTP page.
- **Import, export and code snippets**: import from OpenAPI / Swagger, Postman, HAR, cURL, YApi and custom scripts with a redesigned two-column import dialog supporting file drag-and-drop, import preview, target folder search, OpenAPI servers switching and HAR filters; export to OpenAPI 3.1 / 3.0, Swagger 2.0, Postman and HTML; code snippets generate cURL (including Windows) and Python requests.
- **WebSocket debugging**: `ws://` / `wss://` connections with handshake headers, proxy and TLS settings, text / binary message send and receive, clearing message history and connection status display.
- **AI Agent and MCP HTTP integration**: saved HTTP requests can be searched, described, sent and created through tools shared by the internal Agent and MCP; the Agent can open requests, switch environments, fill forms and send them, with edit conflicts denied by default; write methods follow the approval policy, and credentials stay out of tool results and call history.
- **Module switches and workbench**: settings adds feature module switches to enable or disable the database client and HTTP API independently; disabling a module hides its entries and settings group while keeping unsaved tabs with a notice and preserving saved data. Disabling the database module also hides database settings and AI/MCP database tools and rejects MCP database calls. The home workbench adapts its module card columns to the number of enabled modules, and recent items merge into one filterable cross-module list.

## Improvements

- The HTTP import dialog remembers the last selected source, request, script and folder strategy.
- Settings navigation is grouped by module, hiding the whole group when a module is disabled.
- HTTP request history redacts sensitive parameters so values are not written to history or context.

## Fixes

- Fixed batch import overwriting requests due to same-microsecond ID collisions.
- Fixed duplicate folders when an imported title matches its tag.
- Fixed cURL import content overflow.
