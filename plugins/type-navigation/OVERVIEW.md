# Type & Implementation Navigation (`fantasydream.type-navigation`)

Cross-language LSP & MyBatis Mapper navigation plugin for Winc.

- Displays clickable IDEA-style gutter icons (`icons/impl.svg`, `icons/super.svg`, `icons/mybatis-xml.svg`, `icons/mybatis-java.svg`) on declaration lines.
- Uses standard LSP requests (`textDocument/documentSymbol`, `textDocument/implementation`, `textDocument/prepareTypeHierarchy`, `typeHierarchy/supertypes`, `textDocument/declaration`) via `winc/lspRequest`.
- Bidirectional MyBatis navigation: jump from Mapper interfaces and methods to `<mapper>` / `<select|insert|update|delete>` in XML, and from XML statements back to the Java/Kotlin Mapper method.
- Automatically attaches workspace LSP and read-only mode when jumping into external dependency sources.
