# Spring 端点查询 (`fantasydream.spring-endpoints`)

[English](README.md) · 简体中文

对标 IDEA Endpoints 的 Spring MVC / WebFlux 侧栏视图插件：基于标准 LSP `workspace/symbol`（如 `java-analyzer`）、按需静态常量解析与 AntPath / PathPattern URL 匹配，并复用 Winc 原生 `.http` 编辑器调试请求。

## 主要功能

- **LSP 索引 + 按需常量补全**：通过 `winc/lspRequest` 请求 `workspace/symbol`（超过 128 条上限时自动并发分片），并按需解析 `@RequestMapping` 中的跨类静态常量拼接（如 `ApiUrlConstants.GATEWAY_ADMIN + "/users"`）以及 `application*.yml/.properties`（`server.port`、`context-path`）。
- **按模块分组与多维筛选**：支持按 Maven/Gradle 子模块筛选、按 HTTP 方法筛选、实时搜索、全部展开/折叠以及「单击跳转源码」开关。
- **一键生成 `.http` 调试**：底部操作条展示选中端点的完整请求行，点击 **打开 `.http` 调试** 即可生成临时 `.http` 并在编辑器打开，直接使用 Winc 原生行号栏运行按钮发请求（支持 HTTPS、代理、`{{变量}}` 与响应分栏）。
- **快速 URL 匹配跳转（`Ctrl+Alt+U`）**：支持粘贴完整 URL、路径、`POST /contract/add` 或类名智能匹配跳转。

## 权限与数据说明

- **声明权限**：`file: all`（读取注解常量、外部依赖路径以及写入临时 `.http` 文件）及仅限本插件自身二进制的运行权限。
- **数据读取**：读取 Winc 转发的 `workspace/symbol` 结果、工作区相关 `.java`/`.kt` 映射注解常量及模块 `application*.yml/.properties`。
- **数据存储**：内存缓存，仅在点击 **打开 `.http` 调试** 时在系统临时目录生成 `.http` 文件。
- **网络发送**：无任何联网行为，请求发送完全交由 Winc 原生 `.http` 编辑器处理。

## 开源协议

[MIT](LICENSE)
