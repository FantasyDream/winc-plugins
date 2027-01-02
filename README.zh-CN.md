# Winc 插件集 (FantasyDream)

[English](README.md) · 简体中文

面向 [Winc](https://github.com/DEEIX-AI/Winc) 的一组 Java 与多语言开发效率代码插件。

## 包含插件

| 插件 | ID | 版本 | 说明 |
| --- | --- | --- | --- |
| [External Libraries (外部依赖)](plugins/external-libraries/README.zh-CN.md) | `fantasydream.external-libraries` | `0.1.0` | 在侧栏展示项目外部依赖（Maven/Gradle/JDK、Cargo、Go、npm、Python），支持归档源码读取、字节码反编译与反向定位。 |
| [Spring Endpoints (Spring 端点查询)](plugins/spring-endpoints/README.zh-CN.md) | `fantasydream.spring-endpoints` | `0.3.0` | 对标 IDEA 的 Spring 端点侧栏（模块分组、按需跨类常量 URL 解析、一键生成 `.http` 交由 Winc 原生调试与 `Ctrl+Alt+U` 跳转）。 |
| [Type & Implementation Navigation (接口与实现跳转)](plugins/type-navigation/README.zh-CN.md) | `fantasydream.type-navigation` | `0.2.0` | 基于标准 LSP 在行号栏显示 IDEA 风格可点击图标，在接口/父类与实现类/重写方法之间跳转，并支持 MyBatis Mapper 接口与 XML 双向跳转。 |

## 安装方式

### 通过 Winc 插件市场

在 Winc 中打开 **设置 → 插件 → 浏览**，搜索插件 ID（`fantasydream.external-libraries`、`fantasydream.spring-endpoints` 或 `fantasydream.type-navigation`）即可安装。

### 通过 Git 地址手动安装

在 Winc 中打开 **设置 → 插件 → 添加插件**，输入仓库地址：

```text
https://github.com/FantasyDream/winc-plugins
```

选择需要安装的插件即可。

## 数据读取、存储与网络说明

本仓库所有插件均仅在本地运行：

- **读取**：当前工作区路径与文件、Winc 通知的打开文档信息、本地依赖缓存目录（如 Maven `~/.m2`、Gradle、Cargo、Go、npm、Python 环境）及 Winc 转发的标准 LSP 响应。
- **存储**：仅 `fantasydream.external-libraries` 会在系统临时目录缓存只读解压/反编译的依赖源码文件，便于编辑器只读查看；不保存任何遥测或凭证数据。
- **网络发送**：所有插件均**不联网**，不会向任何外部服务器发送代码或使用数据；Maven/Gradle 等工具均仅以本地离线模式调用。

## 本地构建与测试

```sh
cargo test --locked --workspace
cargo build --locked --release --workspace
python3 -m unittest discover -s tests -v
```

三个插件均使用 Rust（`crates/`）编写，由 GitHub Actions 透明编译为免运行时依赖的各平台原生可执行程序，并发布至 GitHub Releases。

## 开源协议

[MIT](LICENSE)
