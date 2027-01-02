# Changelog

## 0.3.0

- Resolved cross-class static constants in `@RequestMapping` / HTTP mapping annotations (e.g. `ApiUrlConstants.GATEWAY_ADMIN + "/path"`) and module `server.port` / `context-path` on demand without full-repo scanning.
- Added IDEA-style module grouping, module/method filter dropdowns, expand/collapse all, single-click navigation toggle, and a compact bottom action bar with **Open .http** (delegating request execution to Winc's native `.http` client) and **Open Source**.

## 0.2.0

- Reimplemented as a standalone native Rust executable (`winc-spring-endpoints`) with zero runtime dependencies.
- Replaced custom static Java/Kotlin file scanning with standard LSP `workspace/symbol` via `winc/lspRequest` (with automatic prefix fan-out past 128 symbols and external dependency support).
- Added localized `README.md` / `README.zh-CN.md` and `MIT` license metadata under `fantasydream.spring-endpoints`.

## 0.1.0

- Initial release with sidebar view and `Ctrl+Alt+U` Spring endpoint lookup.
