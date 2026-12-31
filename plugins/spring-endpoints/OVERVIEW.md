# Spring Endpoints

Query and browse Spring MVC / WebFlux HTTP endpoints directly from standard LSP `workspace/symbol` (such as `java-analyzer`), with AntPath / PathPattern URL matching.

## Features

- **LSP Endpoint Indexing**: Queries `workspace/symbol` via Winc's `winc/lspRequest` (with automatic prefix fan-out beyond 128 symbols), including endpoints inside external dependencies.
- **Quick URL Lookup (`Ctrl+Alt+U`)**: Paste a full URL (`https://example.com/api/users/42?tab=profile`), a path (`/users/42`), `POST /users`, or a controller name to jump directly to the handler method.
- **Sidebar Section**: Browse all indexed Spring endpoints, filter by URL/controller, or filter by HTTP method.
- **AntPath / PathPattern Matching**: Matches `{id}`, `{id:[0-9]+}`, `*`, `**`, and custom gateway context prefixes (`extraBasePaths`).
- **Automatic Refresh**: Updates on Java/Kotlin file open, active editor switch, or source save.
