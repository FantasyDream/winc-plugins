# 外部依赖 (`fantasydream.external-libraries`)

[English](README.md) · 简体中文

在 Winc 侧边栏资源管理器底部提供可折叠的 **外部依赖** 分区，支持浏览 Java（Maven / Gradle / JDK `.jar` 与 `.jmod`）、Rust（Cargo）、Go Modules、Node.js（`node_modules`）与 Python（`venv` / `site-packages`）依赖。

## 主要功能

- **多语言依赖发现**：
  - **Java**：自动识别 Maven（`pom.xml`）、Gradle（`build.gradle*`）依赖，并根据项目配置匹配对应版本的 JDK 固定置顶显示，所有依赖包扁平展示，不再额外套多层分类文件夹。
  - **Rust / Go / Node.js / Python**：支持 Cargo crate、Go 模块、`node_modules` 及 Python 虚拟环境与标准库。
- **归档浏览与源码查看**：
  - 懒加载浏览 `.jar` / `.zip` / `.jmod` 内部结构，支持单子级包路径折叠（`compactPackages`）。
  - 优先读取配对 `-sources.jar` / `src.zip` 源码，缺失 `.class` 源码时自动调用 `java-analyzer` 或 `javap` 反编译并以只读方式打开（自动挂接工作区 LSP）。
- **反向定位**：
  - 支持工具栏图标与编辑器/标签页右键菜单将当前打开的外部源码自动定位到外部依赖树对应节点（兼容 `java-analyzer` 与归档缓存路径）。

## 权限与数据说明

- **声明权限**：`file: all`（读取工作区外本地依赖仓库、JDK 与归档缓存）与 `process`（调用本机 `mvn`、`gradle`、`java`、`javap`、`cargo`、`go` 等工具解析依赖信息）。
- **数据读取**：项目构建配置文件与本机依赖缓存目录（如 `~/.m2`、Gradle 缓存、JDK 目录等）。
- **数据存储**：仅在系统临时目录缓存只读解压/反编译源码以便编辑器展示。
- **网络发送**：无，不向任何外部服务上传数据；Maven 调用优先离线模式执行。

## 开源协议

[MIT](LICENSE)
