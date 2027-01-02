# Spring Endpoints (`fantasydream.spring-endpoints`)

English · [简体中文](README.zh-CN.md)

IDEA-inspired Spring MVC / WebFlux endpoint explorer for Winc, powered by standard LSP `workspace/symbol` (such as `java-analyzer`), lightweight constant evaluation, AntPath / PathPattern URL matching, and Winc's native `.http` client.

## Features

- **LSP + Constant-Resolved Endpoint Discovery**: Queries `workspace/symbol` via `winc/lspRequest` (with prefix fan-out past 128 symbols), and resolves cross-class `@RequestMapping` constants (e.g. `ApiUrlConstants.GATEWAY_ADMIN + "/users"`) plus `application*.yml/.properties` (`server.port`, `context-path`) on demand.
- **Module-Grouped Sidebar View**: Filter by Maven/Gradle module or HTTP method (`ALL`, `GET`, `POST`, `PUT`, `DELETE`, `PATCH`), search by URL/controller, toggle single-click editor navigation, and expand/collapse module groups.
- **Native `.http` Debugging**: Select any endpoint to preview its full request line and click **Open .http** to generate a temporary `.http` file in Winc's editor—run requests directly via Winc's native gutter Play button (HTTPS, proxies, `{{variables}}`, JSON formatting, and response tab).
- **Quick URL Lookup (`Ctrl+Alt+U`)**: Paste a full URL (such as `https://example.com/api/users/42?tab=profile`), a path (`/users/42`), `POST /contract/add`, or a controller name to jump straight to the handler method.

## Permissions & Data Handling

- **Permissions**: Requires `file: all` (to read controller annotations/constants, external library URIs reported by LSP, and write temporary `.http` scratch files) and `process` strictly for its own native binary.
- **Data read**: Open document metadata, `workspace/symbol` responses forwarded by Winc, local `.java`/`.kt` mapping annotations/constants, and module `application*.yml/.properties`.
- **Data stored**: In-memory cache plus temporary `.http` files in the OS temp directory when you click **Open .http**.
- **Data sent**: None. Zero network traffic from the plugin; HTTP execution is delegated entirely to Winc's native `.http` editor.

## License

[MIT](LICENSE)
