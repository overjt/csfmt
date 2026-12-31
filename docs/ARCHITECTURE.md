# Architecture — `csfmt`

`csfmt` is a native replacement for `dotnet format` written in Rust: a lossless C# 1–15
parser, `.editorconfig`/`.globalconfig`/MSBuild project evaluation, the whitespace formatter
(`IDE0055` and friends), Razor `@code` formatting, Roslyn style rules, a syntactic linter with
`IDE1006` naming rules, an ECMA-335 `.dll` metadata reader, a small semantic layer and an
LSP 3.17 server.

Constraints: `unsafe_code = "forbid"`, no external crates (`std` only), one binary.

## 1. Crates

```mermaid
flowchart LR
    CLI["csfmt-cli\n(dotnet format compatible CLI:\nwhitespace, style, lint, parse-check,\ninspect-dll, check-sema, lsp)"]
    LSP["csfmt-lsp\n(LSP 3.17 server)"]
    FMT["csfmt-format\n(whitespace + Razor + style rules)"]
    LINT["csfmt-lint\n(CSL rules + IDE1006 naming)"]
    SEMA["csfmt-sema\n(symbols, unused usings, var, IDE features)"]
    CFG["csfmt-config\n(.editorconfig, .globalconfig,\n.sln/.slnx/.csproj, Directory.Build.*,\npreprocessor symbols, references)"]
    SYN["csfmt-syntax\n(lexer + lossless CST parser)"]
    META["csfmt-metadata\n(ECMA-335 .dll reader)"]

    CLI --> FMT
    CLI --> LINT
    CLI --> SEMA
    CLI --> LSP
    CLI --> CFG
    CLI --> SYN
    CLI --> META

    LSP --> FMT
    LSP --> LINT
    LSP --> SEMA
    LSP --> CFG
    LSP --> SYN

    FMT --> SYN
    FMT --> CFG
    LINT --> SYN
    LINT --> CFG
    SEMA --> SYN
    SEMA --> META
```

## 2. Modules

1. **`csfmt-syntax`** — lexer and recursive-descent/Pratt parser producing a lossless concrete
   syntax tree (every byte of the source is a token or trivia).
   - C# 1–15, including `extension(...)` blocks, unions, labeled `break`/`continue`,
     list/property/relational patterns, raw, interpolated and verbatim strings, function
     pointers and collection expressions.
   - `#if`/`#elif`/`#else` are evaluated when preprocessor symbols are given
     (`parse_with_symbols`); inactive branches become `DisabledText` trivia and are never
     formatted, like Roslyn.
   - Recursion is bounded by a per-thread stack budget (`set_thread_stack_budget`), and very
     long operator chains are reported as "too long or complex" instead of overflowing the
     stack.
2. **`csfmt-config`** — configuration and workspace model.
   - `.editorconfig` (glob sections, precedence, `root = true`) and `.globalconfig`.
   - `.sln`, `.slnx` and `.csproj` evaluation: SDK-style and legacy projects,
     `Directory.Build.props`/`.targets`, `<Compile Include/Remove>`, `GlobalAnalyzerConfigFiles`.
   - Preprocessor symbols as `dotnet format` sees them (`symbols.rs`): first target framework,
     `Debug|AnyCPU`, `DefineConstants` with MSBuild conditions, and the SDK's implicit
     framework symbols.
   - Severity semantics (`dotnet_diagnostic.*.severity` over option suffixes over category
     defaults) and Roslyn's table of C# code-style rules (`roslyn_rules.rs`, generated from the
     SDK by `scripts/roslyn-rules`): what tells which enabled diagnostics csfmt leaves to
     `dotnet format`.
   - Zero-configuration reference discovery from `obj/project.assets.json` and SDK packs.
3. **`csfmt-format`** — the formatter.
   - Whitespace passes (newlines, spacing, indentation, hygiene) over a linear-time index of
     the tree (`CstIndex`), matching Roslyn's formatting engine: brace placement, single-line
     statement and block preservation, case labels and patterns, initializers (multi-line
     collection initializers are left untouched, like Roslyn), comment continuation lines,
     final newline, line endings and BOM/charset.
   - Roslyn's side effects when it rewrites the trivia between two tokens
     (`rewritten_trivia.rs`: directive trailing whitespace, the platform newline without
     `end_of_line`) and `#pragma warning disable format` regions (`suppression.rs`).
   - `dotnet format style`'s pipeline for the syntactic code-style rules
     (`APPLIED_CODE_STYLE_RULES`) plus import ordering, each gated by its effective severity
     and `--severity`. Each fix is followed by a cleanup that formats only the whitespace
     around it, like Roslyn's code-action cleanup.
   - Every change is attributed to a `dotnet format` diagnostic id (`WHITESPACE`, `ENDOFLINE`,
     `FINALNEWLINE`, `CHARSET`, `IMPORTS`, `IDExxxx`) at its position in the original source,
     for `--report` and `--verify-no-changes`.
   - Razor: formats `@code`/`@functions` blocks and keeps the markup byte for byte.
4. **`csfmt-lint`** — 15 syntactic rules (`CSL001`–`CSL015`) with suppressions and fixes, and the
   `dotnet_naming_rule.*` engine (`IDE1006`) with safe file-local renames. `naming.rs` walks the
   declarations of a file; only when a name breaks a rule does it ask `NamingWorkspace` for the
   rest of the project (other parts of a type, interfaces, `GlobalSuppressions.cs`), which
   `csfmt-cli/src/naming_projects.rs` indexes on demand from the build's files, the referenced
   projects and the restored assemblies. Fixes are never
   applied to files with syntax errors; fixes that change behavior (`CSL006`) are offered only
   as editor code actions.
5. **`csfmt-metadata`** — PE32/PE32+ ECMA-335 reader for referenced assemblies.
6. **`csfmt-sema`** — hybrid `.cs` + `.dll` symbol index: partial types, `var` inference, unused
   `using` detection (`IDE0005`, aware of extension methods and XML `cref`s), definition,
   references and hover. A `using` is only unused when csfmt knows all it could be used for: every
   reference of the project was found (reference packs per target framework, packages, projects)
   and every name in the file is declared in one of them or in the sources. Otherwise it stays.
7. **`csfmt-lsp`** — JSON-RPC 2.0 server: diagnostics, minimal-edit document and range
   formatting, code actions, definition, references, hover and document symbols. Malformed
   messages get a parse error and the session continues.
8. **`csfmt-cli`** — the command line.
   - `dotnet format` compatible options (`--verify-no-changes`, `--report`, `--severity`,
     `--diagnostics`, `--exclude-diagnostics`, `--include`/`--exclude`, `--folder`,
     `--include-generated`, `--no-restore`, `--binarylog`) plus `--define`,
     `--skip-syntax-errors`, `--diff` and `--stdin`.
   - `--dotnet-fallback` runs `dotnet format style` / `dotnet format analyzers` on the enabled
     diagnostics csfmt does not fix (`dotnet_fallback.rs`); without it, csfmt names them.
   - Files are processed in parallel on 64 MiB stacks; a panic in one file is reported as an
     error for that file; writes are atomic (temporary file + rename).
   - Sources are decoded like Roslyn (UTF-8/UTF-16 byte order marks, UTF-8, then Windows-1252)
     and written back in their encoding unless `charset` asks for another one.

## 3. Distribution, CI and editors

- Installers: [`scripts/install.sh`](../scripts/install.sh) (macOS/Linux) and
  [`scripts/install.ps1`](../scripts/install.ps1) (Windows), both verifying SHA-256 checksums.
- Packaging: .NET global tool ([`packaging/dotnet-tool/`](../packaging/dotnet-tool/Csfmt.Tool.csproj)),
  Homebrew formula ([`packaging/homebrew/csfmt.rb`](../packaging/homebrew/csfmt.rb)).
- CI: [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) on Linux, macOS and Windows;
  releases: [`.github/workflows/release.yml`](../.github/workflows/release.yml).
- `pre-commit` hooks: [`.pre-commit-hooks.yaml`](../.pre-commit-hooks.yaml).
- Editors: VS Code extension and Zed/Neovim guides in [`editors/vscode/`](../editors/vscode/README.md).
- License: `MIT OR Apache-2.0`.

See [BENCHMARKS.md](BENCHMARKS.md) for parity and performance measurements.
