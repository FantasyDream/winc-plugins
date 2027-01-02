# Spring Endpoints

Query and browse Spring MVC / WebFlux HTTP endpoints directly from standard LSP `workspace/symbol` (such as `java-analyzer`), with AntPath / PathPattern URL matching.

## Features

- **LSP + Constant Resolution**: Queries `workspace/symbol` via Winc's `winc/lspRequest` (with prefix fan-out past 128 symbols), resolves cross-class `@RequestMapping` static constants and `application*.yml/.properties` config, including endpoints in external dependencies.
- **Module-Grouped Sidebar + Native `.http` Debugging**: Browse endpoints grouped by Maven/Gradle module, filter by module/HTTP method/search query, and click **Open .http** to generate a `.http` scratch file for Winc's native HTTP runner or **Open Source** to jump to the controller.
- **Quick URL Lookup (`Ctrl+Alt+U`)**: Paste a full URL (`https://example.com/api/users/42?tab=profile`), a path (`/users/42`), `POST /users`, or a controller name to jump directly to the handler method.
- **Sidebar Section**: Browse all indexed Spring endpoints, filter by URL/controller, or filter by HTTP method.
- **AntPath / PathPattern Matching**: Matches `{id}`, `{id:[0-9]+}`, `*`, `**`, and custom gateway context prefixes (`extraBasePaths`).
- **Automatic Refresh**: Updates on Java/Kotlin file open, active editor switch, or source save.
