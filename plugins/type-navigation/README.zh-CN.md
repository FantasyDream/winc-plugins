# 接口与实现跳转 (`fantasydream.type-navigation`)

[English](README.md) · 简体中文

在 Winc 编辑器行号栏显示类似 IntelliJ IDEA 的彩色可点击跳转图标，基于标准 LSP 实现接口 ↔ 实现类、重写方法 ↔ 父方法以及 MyBatis Mapper 接口 ↔ XML SQL 语句的双向快速跳转。

## 主要功能

- **跨语言 LSP 导航**：利用标准 LSP（`textDocument/documentSymbol`、`textDocument/implementation`、`textDocument/prepareTypeHierarchy`、`typeHierarchy/supertypes`、`textDocument/declaration`）支持 Java、Kotlin、TypeScript、Rust、Go 等语言。
- **IDEA 风格彩色行首图标**：
  - 绿色向下徽章：跳转到实现类 / 重写方法（多实现时弹出 `winc/showPick` 列表选择）。
  - 蓝色向上徽章：跳转到接口 / 父类 / 父方法。
  - 琥珀色 XML 徽章：从 MyBatis Mapper 接口或方法跳转到对应 XML 的 `<mapper>` 或 `<select|insert|update|delete>` 语句。
  - 蓝色接口徽章：在 MyBatis `.xml` 文件行首直接跳回 Java/Kotlin Mapper 接口与对应方法。
- **兼容外部依赖源码**：跳转到工作区外依赖包源码时自动以只读模式打开并挂接工作区 LSP。

## 权限与数据说明

- **声明权限**：`file: all`（读取工作区 MyBatis XML/Java 文件及外部源码定位预览）与插件主进程运行权限。
- **数据读取**：仅读取 Winc 转发的文档信息、LSP 响应及工作区源码/XML 文件。
- **数据存储**：仅在进程内存中缓存当前文件跳转目标，不写入磁盘。
- **网络发送**：无，不向外发送任何数据。

## 开源协议

[MIT](LICENSE)
