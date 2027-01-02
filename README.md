# Winc Plugins by FantasyDream

English · [简体中文](README.zh-CN.md)

A collection of Java / polyglot IDE productivity code plugins for [Winc](https://github.com/DEEIX-AI/Winc).

## Included Plugins

| Plugin | ID | Version | Description |
| --- | --- | --- | --- |
| [External Libraries](plugins/external-libraries/README.md) | `fantasydream.external-libraries` | `0.1.0` | Browse external project dependencies (Maven/Gradle/JDK, Cargo, Go, npm, Python) in the sidebar with archive reading, decompilation, and reverse locate. |
| [Spring Endpoints](plugins/spring-endpoints/README.md) | `fantasydream.spring-endpoints` | `0.3.0` | IDEA-style Spring MVC / WebFlux endpoints explorer with module grouping, on-demand constant URL resolution, one-click Winc `.http` generation, and `Ctrl+Alt+U` lookup. |
| [Type & Implementation Navigation](plugins/type-navigation/README.md) | `fantasydream.type-navigation` | `0.2.0` | Clickable IDEA-style gutter icons powered by standard LSP (interfaces, supertypes, implementations, overridden methods) plus bidirectional MyBatis Mapper XML navigation. |

## Installation

### From Winc Plugin Marketplace

Open **Settings → Plugins → Browse** in Winc and search for the plugin ID (`fantasydream.external-libraries`, `fantasydream.spring-endpoints`, or `fantasydream.type-navigation`).

### From Git URL

In Winc, open **Settings → Plugins → Add Plugin**, paste:

```text
https://github.com/FantasyDream/winc-plugins
```

Select one or more plugins from the repository to install.

## Data & Privacy

All plugins in this repository run locally on your machine:

- **Read**: Workspace files, open document paths/metadata reported by Winc, local dependency caches (e.g., Maven `~/.m2`, Gradle, Cargo, Go, npm, Python venvs), and standard LSP responses forwarded by Winc.
- **Store**: `fantasydream.external-libraries` materializes read-only extracted/decompiled dependency source previews under the system temporary directory. No plugin persists telemetry or credentials.
- **Network**: None of these plugins connect to external servers or upload user code/data. Dependency discovery uses `--offline` / local caches only.

## Building & Testing

```sh
cargo test --locked --workspace
cargo build --locked --release --workspace
python3 -m unittest discover -s tests -v
```

All three plugins are implemented in Rust (`crates/`) and compiled into standalone native executables via GitHub Actions with zero runtime interpreter dependencies, then attached to GitHub Releases.

## License

[MIT](LICENSE)
