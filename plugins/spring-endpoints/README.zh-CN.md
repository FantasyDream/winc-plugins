# Spring 端点查询 (`fantasydream.spring-endpoints`)

[English](README.md) · 简体中文

直接基于标准 LSP `workspace/symbol`（如 `java-analyzer`）与 AntPath / PathPattern URL 匹配算法，提供 Spring MVC / WebFlux 端点侧栏浏览器与 `Ctrl+Alt+U` 快速跳转。

## 主要功能

- **纯 LSP 驱动发现**：通过 `winc/lspRequest` 请求语言服务器的 `workspace/symbol`（在超过 128 条返回上限时自动并发分片补全），同时覆盖工作区与外部依赖源码中的接口。
- **侧栏端点树**：支持按 URL / 路径 / Controller 名实时过滤、按 HTTP 方法筛选（`ALL`、`GET`、`POST`、`PUT`、`DELETE`、`PATCH`），点击直达对应方法行。
- **快速 URL 匹配跳转（`Ctrl+Alt+U`）**：可直接粘贴完整 URL（如 `https://example.com/api/users/42?tab=profile`）、请求路径（`/users/42`）、`POST /contract/add` 或类名进行 AntPath 路径模板及前缀匹配。
- **自动刷新**：打开/切换 Java 或 Kotlin 文件以及保存源码后自动更新缓存。

## 权限与数据说明

- **声明权限**：`file: all`（展示工作区及外部依赖文件路径）与插件主进程运行权限。
- **数据读取**：仅读取 Winc 通知的打开文档信息与语言服务器返回的 `workspace/symbol` 结果。
- **数据存储**：仅保存在进程内存中，不写入磁盘。
- **网络发送**：无，不向外联网发送任何数据。

## 开源协议

[MIT](LICENSE)
