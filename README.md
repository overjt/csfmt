<p align="center">
  <img src="https://raw.githubusercontent.com/overjt/csfmt/main/assets/icon.png" alt="csfmt logo" width="128" height="128" />
</p>

<p align="center"><a href="https://csfmt.overjt.com/">csfmt.overjt.com</a></p>

# `csfmt` — Native Rust Replacement for `dotnet format`

A zero-dependency, 100% pure-Rust C# 1–15 & Razor formatter, linter, `.dll` ECMA-335 metadata reader, semantic analyzer, and LSP 3.17 server designed as a drop-in replacement for `dotnet format` (`.editorconfig`, `.globalconfig`, `.sln`, `.slnx`, `.csproj`, `Directory.Build.props`, `Directory.Build.targets`).

- **~15x faster than `dotnet format whitespace`** on **12,335 real-world C# files** from 10 open-source repositories (Polly, Humanizer, Newtonsoft.Json, Serilog, Dapper, FluentValidation, MediatR, AutoMapper, ILSpy, EF Core): **2.48 s vs 36.4 s**, with 3–10x less memory.
- **All 12,335 files byte-identical to `dotnet format whitespace`** on those repositories, which were used during development. On 92 more repositories (138,581 files), 99.82% matched on the first run; after fixing what they showed, all but one file match (see [the methodology and the known difference](https://github.com/overjt/csfmt/blob/main/docs/BENCHMARKS.md)).
- **Whole solutions**: on 37 solutions, also used during development, `csfmt whitespace <solution>` leaves all 23,922 `.cs` files byte-identical to `dotnet format whitespace <solution>` and takes **6.7 s in total vs 279 s** (median 90 ms vs 5.4 s per solution, after a restore). [Exceptions and method](https://github.com/overjt/csfmt/blob/main/docs/BENCHMARKS.md#2-whole-solutions).
- **Code style (`csfmt style`)**: 9,371 of 9,375 files byte-identical to `dotnet format style` on 20 repositories with their own `.editorconfig`; [parity per rule](https://github.com/overjt/csfmt/blob/main/docs/BENCHMARKS.md#4-code-style-parity-csfmt-style) ranges from 97.51% to 99.80%, except turning expression bodies off (66.02%: most of the rest are lambdas that need semantic analysis).
- **Single binary**, `unsafe_code = "forbid"`, **0 external Rust crates** (`std` only), no .NET SDK or MSBuild required for formatting or linting.
- **Lossless C# 1–15 parser** (including C# 14 `extension(...)` blocks and C# 15 unions) with `#if` evaluation, plus Razor (`.razor` / `.cshtml`) `@code`/`@functions` formatting.
- **Zero-config reference discovery**: reads `obj/project.assets.json` and the installed .NET reference packs (CLI and LSP) for safe unused `using` removal (`IDE0005`, extension-method aware) and BCL hover.

---

## Benchmarks on Real Open-Source C# Repositories

Measured on Apple Silicon (`osx-arm64`), `rustc 1.95.0 --release` vs `.NET SDK 10.0.401` (`dotnet format whitespace --folder`, its fastest mode, without MSBuild). Each repository is formatted by both tools from the same original sources and the outputs are compared byte for byte:

| Repository | Files | Byte-identical | `csfmt` | `dotnet format` | Speedup | Idempotent |
| :--- | ---: | ---: | ---: | ---: | ---: | :---: |
| Polly | 803 | 100.0% | 93 ms | 2,275 ms | 24x | yes |
| Humanizer *(C# 14)* | 737 | 100.0% | 179 ms | 3,028 ms | 17x | yes |
| Newtonsoft.Json | 951 | 100.0% | 138 ms | 2,664 ms | 19x | yes |
| Serilog | 823 | 100.0% | 67 ms | 1,755 ms | 26x | yes |
| Dapper | 165 | 100.0% | 50 ms | 1,339 ms | 27x | yes |
| FluentValidation | 219 | 100.0% | 28 ms | 1,272 ms | 45x | as dotnet |
| MediatR | 160 | 100.0% | 23 ms | 1,041 ms | 45x | yes |
| AutoMapper | 520 | 100.0% | 62 ms | 2,007 ms | 32x | yes |
| ILSpy | 1,961 | 100.0% | 319 ms | 5,071 ms | 16x | yes |
| EF Core | 5,996 | 100.0% | 1,523 ms | 15,980 ms | 10x | yes |
| **Total** | **12,335** | **100%** | **2.48 s** | **36.4 s** | **15x** | **as dotnet** |

These repositories were used during development, so the numbers are in-sample. "As dotnet": `dotnet format` changes one FluentValidation file again when it runs on its own output, and `csfmt` does the same. Results on 92 other repositories and details in [docs/BENCHMARKS.md](https://github.com/overjt/csfmt/blob/main/docs/BENCHMARKS.md).

---

## Feature Matrix vs `dotnet format`

| Capability | `csfmt` | Notes |
| :--- | :---: | :--- |
| **`whitespace` (IDE0055 + `.editorconfig`)** | Byte parity on 150,915 of 150,916 files | Indentation, brace newlines, spacing, single-line preservation, EOL, BOM/charset, final newline; generated code skipped like `dotnet format` |
| **Preprocessor (`#if`)** | Same as `dotnet format` | Only active branches are formatted: no symbols in folder mode; first target framework + `DefineConstants` + SDK symbols for projects; `--define` adds symbols |
| **`.sln` / `.slnx` / `.csproj` / `.globalconfig`** | Full | SDK-style & legacy projects, `Directory.Build.props` / `Directory.Build.targets` inheritance, `<Compile Include/Remove>`, `<GlobalAnalyzerConfigFiles>` |
| **Razor (`.razor` / `.cshtml`)** | Full | Lossless formatting of `@code { ... }` and `@functions { ... }` blocks while preserving HTML/Razor markup byte-for-byte (`--include-razor` for workspace/folder scans, automatic for explicit files & `--stdin --assume-filename`) |
| **`style`: syntactic code-style rules** | Partial | `IDE0011`, `IDE0021`–`0027`, `IDE0036`, `IDE0040`, `IDE0054`/`0074`, `IDE0053` (lambdas, where syntax decides: a block of one `return`/`throw` to an expression, `=> throw` to a block; the conversions that need the delegate type stay named as not fixed), `IDE0061`, `IDE0063`, `IDE0065`, `IDE0160`/`0161`, import ordering — applied only at or above `--severity` (default `warn`), with Roslyn's severity precedence; `--diagnostics` / `--exclude-diagnostics` |
| **`style`: other Roslyn rules** | Via `dotnet format` | The rules that need semantic analysis (`var`, `this.`, `readonly`, pattern matching, ...) and the ones not implemented yet are not applied. csfmt names the ones the configuration enables; `--dotnet-fallback` runs `dotnet format style` on them |
| **Naming rules (`dotnet_naming_rule.*` / `IDE1006`)** | Same as `dotnet format` | Roslyn's rule parsing, order and symbol exclusions (overrides, interface implementations, generated partial members, `[SuppressMessage]`). Where the answer depends on an interface that cannot be found (project not restored, single file, stdin), the member is not reported. Extra: safe intra-file auto-rename (`--fix-naming` in `lint` and `style`) |
| **Unused `using` removal (`IDE0005`)** | Full (safe) | Extension-method & XML `cref` aware via auto-discovered SDK + `project.assets.json` `.dll`s in CLI and LSP; a `using` stays when a reference of the project or a name in the file is unknown (`-v detailed` names the missing reference) |
| **CI drop-in flags** | Full | `--verify-no-changes` (MSBuild-style `file(line,col): error WHITESPACE: ...` output), `--report <json>` with `dotnet format` diagnostic ids, `--diff`, `--no-restore`, `--folder`, `--severity`, `--diagnostics`, `--exclude-diagnostics`, `--include`/`--exclude`, `--include-generated`, `--binarylog`, `-v q\|m\|n\|d\|diag`, `--stdin` |
| **Encodings** | Full | UTF-8 (with or without BOM), UTF-16 LE/BE and Windows-1252 files are read and written back in their encoding; `charset` converts |
| **Fast syntactic linter (`CSL001`–`CSL015`)** | Extra | `async void`, empty `catch`, `.Result`/`.Wait()`, `throw ex;`, `Thread.Sleep` in async, `using new HttpClient()`, etc., with `--fix` & `--fix-naming` |
| **LSP 3.17 server (`csfmt lsp`)** | Extra | Auto-discovered `.dll` refs, diagnostics (`syntax` + `CSL` + `IDE1006` + `CS8019`), minimal-edit document and range formatting, definition, references, hover, documentSymbol, `codeAction` |
| **Analyzers (`dotnet format analyzers`)** | Via `dotnet format` | csfmt runs no analyzer assemblies. It names the analyzer diagnostics the configuration enables; `--dotnet-fallback` (and `csfmt analyzers --dotnet-fallback`) runs `dotnet format analyzers` on them |
| **Visual Basic** | Out of scope | |

### Differences from `dotnet format` worth knowing

- csfmt applies the syntactic code-style rules only. When the configuration enables, at the `--severity` level, a rule that needs semantic analysis, a rule csfmt does not implement, or (without a subcommand) an analyzer's diagnostic, csfmt prints a warning naming them. `--dotnet-fallback` then runs `dotnet format style` / `dotnet format analyzers` on those diagnostics, so the result is `dotnet format`'s. Visual Basic is out of scope.
- Like `dotnet format`, files with syntax errors are formatted around the errors (only whitespace, never a token; style fixes are not applied to them), with a warning. `--skip-syntax-errors` leaves them untouched.
- Like `dotnet format`, without `end_of_line` the whitespace `csfmt` rewrites gets the platform newline, so a CRLF file formatted on macOS/Linux can end up with mixed line endings. Set `end_of_line` for identical results on every platform.
- `dotnet format <solution>` also checks files that a build target writes to `obj/` while it loads the project. csfmt does not run build targets, so `dotnet format --verify-no-changes` can fail where csfmt passes (1 of 37 solutions measured).
- `#pragma warning disable format` (or `IDE0055`) regions are left alone, as in Roslyn.
- Like `dotnet format`, after a restore the sources that NuGet packages add to a project (`contentFiles`, and `<Compile>` items in a package's `build/*.props` or `*.targets`) are formatted with it: `--verify-no-changes` reports them, and formatting rewrites them in the NuGet package folder. Any `--include` or `--exclude` leaves out those outside the current directory.

---

## Installation

### One-command installers (macOS, Linux & Windows)
```bash
# macOS / Linux (verifies SHA256 checksum)
curl -fsSL https://raw.githubusercontent.com/overjt/csfmt/main/scripts/install.sh | sh
```

```powershell
# Windows (PowerShell, verifies SHA256 checksum)
irm https://raw.githubusercontent.com/overjt/csfmt/main/scripts/install.ps1 | iex
```

### .NET Global Tool, Homebrew, or Cargo
```bash
# .NET Global Tool
dotnet tool install -g Csfmt.Tool

# Homebrew (macOS / Linux)
brew install overjt/tap/csfmt
# or from this repo's formula:
brew install --formula packaging/homebrew/csfmt.rb

# Cargo (from GitHub)
cargo install --git https://github.com/overjt/csfmt csfmt-cli
```

### Build from source
```bash
cargo build --release --bin csfmt
# Binary at: target/release/csfmt
```

---

## Quick Start

### Drop-in `dotnet format` usage
```bash
# Format whitespace on a solution, project, or folder
csfmt whitespace MySolution.sln --no-restore
csfmt whitespace MyApp.csproj --verify-no-changes --report format-report.json
csfmt whitespace --folder ./src --diff

# Format Razor (.razor / .cshtml) @code & @functions blocks
csfmt whitespace Components/Counter.razor
csfmt whitespace --include-razor MyBlazorApp.csproj

# Format syntactic style + safe IDE1006 auto-rename + safe unused-using removal (auto-discovers SDK & NuGet DLLs!)
csfmt style MySolution.slnx --remove-unused-usings --fix-naming --severity warn

# Fast syntactic linter + IDE1006 naming rules (with safe auto-fixes & intra-file naming renames)
csfmt lint ./src
csfmt lint --fix --fix-naming ./src

# Format the FEATURE_X side of #if FEATURE_X; leave files with syntax errors untouched
csfmt whitespace MyApp.csproj --define FEATURE_X
csfmt whitespace --folder ./src --skip-syntax-errors

# Inspect parser coverage & throughput on a codebase
csfmt parse-check ./src

# Inspect .NET assembly metadata directly (ECMA-335)
csfmt inspect-dll path/to/MyAssembly.dll --extensions-only

# Semantic check (unused usings + optional var type hints)
csfmt check-sema MyApp.csproj --var-hints
```

### `pre-commit` integration
See [`.pre-commit-hooks.yaml`](https://github.com/overjt/csfmt/blob/main/.pre-commit-hooks.yaml):
```yaml
repos:
  - repo: https://github.com/overjt/csfmt
    rev: v0.1.5
    hooks:
      - id: csfmt-whitespace
      - id: csfmt-lint
```

### Editor / LSP integration (VS Code, Zed, Neovim)
Launch `csfmt lsp` over stdio — see [`editors/vscode/README.md`](https://github.com/overjt/csfmt/blob/main/editors/vscode/README.md) for ready-to-use VS Code, Zed, and Neovim configurations.

---

## Architecture

See [docs/ARCHITECTURE.md](https://github.com/overjt/csfmt/blob/main/docs/ARCHITECTURE.md) for the 8-crate deep-module workspace layout (`csfmt-syntax`, `csfmt-config`, `csfmt-format`, `csfmt-lint`, `csfmt-metadata`, `csfmt-sema`, `csfmt-lsp`, `csfmt-cli`).

---

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](https://github.com/overjt/csfmt/blob/main/LICENSE-APACHE))
- MIT license ([LICENSE-MIT](https://github.com/overjt/csfmt/blob/main/LICENSE-MIT))

at your option (`MIT OR Apache-2.0`).

The repository includes test data and code derived from [Roslyn](https://github.com/dotnet/roslyn) (MIT, Copyright (c) .NET Foundation and Contributors): see [THIRD-PARTY-NOTICES.md](https://github.com/overjt/csfmt/blob/main/THIRD-PARTY-NOTICES.md).
