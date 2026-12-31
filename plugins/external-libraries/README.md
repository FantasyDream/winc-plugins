# External Libraries (`fantasydream.external-libraries`)

English · [简体中文](README.zh-CN.md)

Browse external project dependencies in a collapsible **External Libraries** section in Winc's file explorer — supporting Java (Maven, Gradle, JDK `.jar`/`.jmod` + `src.zip`), Rust (`cargo`), Go Modules (`go list`), Node.js (`node_modules`), and Python (`venv` / `site-packages`).

## Features

- **Multi-ecosystem discovery**:
  - **Java**: Discovers Maven (`pom.xml`), Gradle (`build.gradle` / `build.gradle.kts`), and matches the project's configured JDK (`pom.xml` / Gradle toolchain / `.java-version` / `.sdkmanrc`) as the top bundle.
  - **Rust / Go / Node.js / Python**: Discovers Cargo crates, Go modules, npm packages (including `@scope/*` and pnpm), and Python packages / stdlib.
- **Archive & source viewing**:
  - Lazily inspects `.jar`, `.zip`, and `.jmod` entries without unpacking whole archives upfront.
  - Compacts single-child directory/package chains (`compactPackages`).
  - Extracts `-sources.jar` / JDK `src.zip` entries or falls back to bytecode decompilation (`java-analyzer` / `javap`) as read-only tabs with LSP attached.
- **Reverse Locate**:
  - Automatically or manually locates the active editor file in the External Libraries tree (works for source archives, `java-analyzer` decompiled caches, and local dependency paths).

## Permissions & Data Handling

- **Permissions**: Requires `file: all` (to read external dependency archives/caches outside the workspace root) and `process` (to invoke local build/inspection tools such as `mvn`, `gradle`, `java`, `javap`, `cargo`, `go`, and `python3`).
- **Data read**: Workspace build descriptors (`pom.xml`, `build.gradle*`, `Cargo.toml`, `go.mod`, `package.json`), local package caches (`~/.m2`, Gradle cache, Cargo registry, `node_modules`, Python site-packages), and JDK installations.
- **Data stored**: Extracted or decompiled source files are written temporarily as read-only files under the system temp directory.
- **Data sent**: None. Local dependency resolution runs offline (`mvn -o`, local caches) and nothing is uploaded externally.

## License

[MIT](LICENSE)
