# Spring Endpoints (`fantasydream.spring-endpoints`)

English · [简体中文](README.zh-CN.md)

Browse and search Spring MVC / WebFlux HTTP endpoints in Winc, powered directly by standard LSP `workspace/symbol` (such as `java-analyzer`) and AntPath / PathPattern URL matching.

## Features

- **LSP-Powered Endpoint Discovery**: Queries `workspace/symbol` via Winc's `winc/lspRequest` (with automatic prefix fan-out beyond `java-analyzer`'s 128-symbol limit), including endpoints defined in external dependency sources (`readOnly`, workspace LSP attached).
- **Sidebar View**: Filter endpoints in real time by URL, path, or controller name, filter by HTTP method (`ALL`, `GET`, `POST`, `PUT`, `DELETE`, `PATCH`), and click to jump directly to the handler line.
- **Quick URL Lookup (`Ctrl+Alt+U`)**: Paste a full URL (such as `https://example.com/api/users/42?tab=profile`), a path (`/users/42`), `POST /contract/add`, or a controller name to match `{id}`, regex variables, wildcards, and configured gateway/context prefixes.
- **Automatic Refresh**: Updates automatically when opening/switching JVM files or saving `.java` / `.kt` / `.kts` files.

## Permissions & Data Handling

- **Permissions**: Requires `file: all` (to display relative paths / external library URIs reported by LSP) and `process` to run the plugin host process.
- **Data read**: Open document metadata and `workspace/symbol` responses forwarded by Winc from the active language server.
- **Data stored**: In-memory endpoint index only; nothing written to disk.
- **Data sent**: None.

## License

[MIT](LICENSE)
