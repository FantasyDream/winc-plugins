# Type & Implementation Navigation (`fantasydream.type-navigation`)

English · [简体中文](README.zh-CN.md)

Display clickable IntelliJ IDEA-style gutter navigation icons in Winc to jump between interfaces, supertypes, implementations, overridden methods, and MyBatis Mapper XML statements.

## Features

- **Cross-Language LSP Navigation**: Works with any language server supporting `documentSymbol`, `implementation`, `typeHierarchy`, or `declaration` (`java-analyzer`, `rust-analyzer`, `typescript-language-server`, `gopls`, etc.).
- **IDEA-Style Gutter Badges**:
  - Green downward badge (`icons/impl.svg`): Jump to implementations or overriding methods (`winc/showPick` when multiple).
  - Blue upward badge (`icons/super.svg`): Jump to parent interfaces, base types, or overridden super-methods.
  - Amber XML badge (`icons/mybatis-xml.svg`): Jump from Java/Kotlin MyBatis Mapper interfaces & methods to matching `<mapper>` / `<select|insert|update|delete>` statements in XML.
  - Blue Mapper badge (`icons/mybatis-java.svg`): Jump back from MyBatis XML statements to the corresponding Mapper interface/method.
- **External Dependency Support**: Automatically opens external dependency targets read-only with workspace LSP attached.

## Permissions & Data Handling

- **Permissions**: Requires `file: all` (to resolve external dependency previews and workspace MyBatis XML/Java files) and `process` to run the plugin host process.
- **Data read**: Open document metadata, workspace MyBatis XML / Mapper source files, and standard LSP responses forwarded by Winc.
- **Data stored**: In-memory symbol/MyBatis index only.
- **Data sent**: None.

## License

[MIT](LICENSE)
