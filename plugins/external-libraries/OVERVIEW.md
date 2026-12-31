# External Libraries

A Winc code plugin that displays external project dependencies in a collapsible **External Libraries** section at the bottom of the file explorer.

## Features

- **Multi-ecosystem discovery**:
  - **Java**: Maven (`pom.xml`), Gradle (`build.gradle` / `build.gradle.kts`), and active JDK (`rt.jar` / `jmods` + `src.zip`)
  - **Rust**: Cargo (`Cargo.toml` via `cargo metadata`)
  - **Go**: Go Modules (`go.mod` via `go list -m -json all`)
  - **Node.js**: `node_modules` packages (including `@scope/*` and pnpm symlink cache roots)
  - **Python**: Active virtualenv / `site-packages` (`.dist-info` metadata) and Python stdlib
- **Archive & source resolution**:
  - Lazy browsing of `.jar`, `.zip`, and `.jmod` archives
  - Compact middle package/directory collapsing (`com.example.pkg` / `src/utils`)
  - Read-only cache extraction for `-sources.jar` / `src.zip` entries
  - Bytecode decompilation fallback via `java-analyzer` or `javap`
- **Reverse Locate**:
  - Locate the active editor file in the External Libraries tree (automatic via `autoReveal` or manual via button / editor context menu), including files opened from `java-analyzer` caches or plugin archive caches.

## Requirements

- Standalone native Rust executable (no runtime interpreter required)
- Optional ecosystem tools (`mvn`, `gradle`, `java`, `javap`, `java-analyzer`, `cargo`, `go`, `python3`) for discovering or inspecting their respective project types.
