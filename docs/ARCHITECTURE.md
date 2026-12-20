# Arquitectura y Estado de Implementación — `csfmt`

> **Proyecto:** Reemplazo nativo de `dotnet format` y toolchain C# en 100 % Rust puro (Parser CST C# 1–14 + `.editorconfig`/`.globalconfig`/`.sln`/`.slnx`/`.csproj`/`Directory.Build.props`/`Directory.Build.targets`/auto-refs + Formateador IDE0055, Razor `.razor`/`.cshtml` & 27 reglas `style` + Linter + Naming `IDE1006` con auto-rename seguro + Lector ECMA-335 `.dll` + Capa Semántica + Servidor LSP 3.17)  
> **Restricciones cumplidas:** `unsafe_code = "forbid"`, **0 dependencias externas** (100 % `std` Rust), binario único `--release` de **2.3 MiB**, **290 tests** (100 % passing), **0 warnings de clippy**.

---

## 1. Arquitectura de 8 crates (Deep Modules y Seams)

```mermaid
flowchart LR
    CLI["csfmt-cli\n(CLI drop-in dotnet format:\nwhitespace, style, lint, parse-check,\ninspect-dll, check-sema, lsp;\n--include-razor, --fix-naming)"]
    LSP["csfmt-lsp\n(LSP 3.17 + auto-refs + codeAction + Windows URI)"]
    FMT["csfmt-format\n(O(N) IDE0055 whitespace + Razor +\n27 reglas style)"]
    LINT["csfmt-lint\n(15 reglas CSL + naming IDE1006\n+ auto-rename seguro)"]
    SEMA["csfmt-sema\n(símbolos, partial, using fix, var, IDE)"]
    CFG["csfmt-config\n(.editorconfig NFA, .globalconfig,\n.sln/.slnx/.csproj, Directory.Build.props/targets,\nproject.assets.json + SDK refs)"]
    SYN["csfmt-syntax\n(Lexer + CST lossless C# 1-14 incl. extension)"]
    META["csfmt-metadata\n(Lector binario PE/CLI ECMA-335 .dll)"]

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

---

## 2. Módulos y cobertura verificada

1. **`csfmt-syntax`** (`crates/csfmt-syntax/`, 37 tests):
   - Lexer + parser recursivo descendente/Pratt lossless de C# 1–14, incluyendo bloques **`extension(...)` de C# 14**, acceso null-conditional multilínea (`?\n.`), creación de arrays de tuplas `new (T1, T2)[]`, raw/interpolated/verbatim strings, XML docs y directivas `#if`/`#region`.
   - **Validación:** **3,698 / 3,698 archivos reales (100.0 %)** en 6 repositorios open-source (24.45 MB) con **0 errores sintácticos** y **100 % lossless**.
2. **`csfmt-config`** (`crates/csfmt-config/`, 49 tests):
   - Globs EditorConfig NFA O(S·T), herencia hasta `root = true`, `.globalconfig` (`is_global = true`, `global_level`), `EditorConfigCache` thread-safe, `is_rule_disabled`, `:hint` y normalización multiplataforma Windows/POSIX.
   - Descubrimiento real de `.sln`, `.slnx`, `.csproj` (`project.rs`) con herencia de **`Directory.Build.props` / `Directory.Build.targets`** (`<Import>` encadenados y `$([MSBuild]::GetPathOfFileAbove(...))` con protección contra ciclos) y **auto-descubrimiento cero-configuración de `.dll`** (`references.rs`: `obj/project.assets.json` + SDK `.NET` reference packs con fallback a runtime administrado filtrado por cabecera PE/CLR).
   - Parser completo de `dotnet_naming_rule.*` (`naming.rs`) y de las 27 opciones `dotnet format style`.
3. **`csfmt-format`** (`crates/csfmt-format/`, 91 tests):
   - Motor preservativo Roslyn-style **lineal $O(N)$** (`CstIndex` con pares de delimitadores precomputados, listas intrusivas y tablas de suma de prefijos, más Myers diff acotado).
   - **`FormatMode::Whitespace` (IDE0055):** **99.4 %** en Polly, **98.6 %** en Humanizer, **97.3 %** en Newtonsoft.Json, **96.5 %** en Serilog (**97.2 % de archivos / 99.81 % de líneas** en los 5 repos con espacios), **100 % idempotente** en los 6 repos y **24.3× más rápido** globalmente que `dotnet format whitespace`.
   - **Formateo Razor lossless (`format_razor_str`):** formatea bloques C# `@code { ... }` y `@functions { ... }` en archivos `.razor` y `.cshtml` respetando strings raw/verbatim/interpolados y comentarios, manteniendo intacto byte-a-byte todo el HTML y markup Razor externo.
   - **`FormatMode::Style` (27 reglas Roslyn IDE):** `IDE0160`/`IDE0161` (namespace), `IDE0065` (using placement), `IDE0040` (accessibility), `IDE0044` (readonly field), `IDE0036` (modifier order), `IDE0011` (prefer braces), `IDE0021`–`IDE0027` (expression-bodied methods/properties/indexers/accessors/constructors/operators), `IDE0007`/`IDE0008` (`var`), `IDE0018` (inline `out`), `IDE0016` (throw expression), `IDE1005` (conditional delegate call), `IDE0049` (predefined types), `IDE0029`/`IDE0030` (`??`), `IDE0054`/`IDE0074` (compound assignment `+=` / `??=`), `IDE0031` (`?.`), `IDE0017` (object initializer), `IDE0028` (collection initializer), `IDE0020`/`IDE0038` (`is` + cast), `IDE0019` (`as` + null check), `IDE0056` (`^1`), `IDE0057` (`[start..]`), `IDE0033` (explicit tuple names), `IDE0066` (switch expression), `IDE0083` (`is not`), `IDE0003` (remove redundant `this.`), más ordenación de `using` — todas respetando `is_rule_disabled`.
4. **`csfmt-lint`** (`crates/csfmt-lint/`, 59 tests): 15 reglas (`CSL001`–`CSL015`) con supresiones y auto-fixes + motor completo **`dotnet_naming_rule.*` (`IDE1006`)** con **auto-rename atómico seguro** (`lint_and_fix_with_options`) para símbolos privados/locales intra-archivo.
5. **`csfmt-metadata`** (`crates/csfmt-metadata/`, 6 tests): Lector PE32/PE32+ ECMA-335 `.dll` probado en **172/172 DLLs reales de .NET 10**.
6. **`csfmt-sema`** (`crates/csfmt-sema/`, 10 tests): Índice híbrido `.cs` + `.dll`, `partial` classes cross-file, inferencia `var`, `remove_unused_usings` (`IDE0005` consciente de `cref` XML docs, extension methods `.dll` y `#if`), `goto_definition`, `find_references`, `hover`.
7. **`csfmt-lsp`** (`crates/csfmt-lsp/`, 21 tests): Servidor LSP 3.17 JSON-RPC 2.0 puro con auto-descubrimiento de `.dll` en `run_stdio()`, URIs Windows/POSIX (`file:///C:/...`), `EditorConfigCache`, diagnósticos combinados (`syntax` + `CSL` + `IDE1006` + `CS8019`) y `textDocument/codeAction`.
8. **`csfmt-cli`** (`crates/csfmt-cli/`, 17 tests): Reemplazo CLI drop-in multi-hilo con auto-descubrimiento de `.dll` (`--no-auto-refs` para desactivar), `.sln`/`.slnx`/`.csproj`/`Directory.Build.props`/`Directory.Build.targets`/`.globalconfig`, soporte `.razor`/`.cshtml` (automático en archivos explícitos/`--stdin --assume-filename` y `--include-razor` en carpetas/workspaces), auto-rename seguro `IDE1006` (`--fix-naming` en `lint` y `style`), `--report <json>`, `--no-restore`, `--folder`, `--severity`, `-v q|m|n|d|diag`, `--remove-unused-usings`, `whitespace`, `style`, `lint`, `parse-check`, `inspect-dll`, `check-sema` y `lsp`.

---

## 3. Distribución, CI y Editores

- **Instaladores 1-comando:** [`scripts/install.sh`](../scripts/install.sh) (macOS/Linux) y [`scripts/install.ps1`](../scripts/install.ps1) (Windows PowerShell) con verificación SHA256.
- **Empaquetado multi-ecosistema:** .NET Global Tool ([`packaging/dotnet-tool/`](../packaging/dotnet-tool/Csfmt.Tool.csproj)), fórmula Homebrew ([`packaging/homebrew/csfmt.rb`](../packaging/homebrew/csfmt.rb)), y metadatos completos de `crates.io` en los 8 crates.
- **CI multiplataforma:** [`.github/workflows/ci.yml`](../.github/workflows/ci.yml) (`ubuntu-latest`, `macos-latest`, `windows-latest`).
- **Release multiplataforma:** [`.github/workflows/release.yml`](../.github/workflows/release.yml) (5 targets Linux/macOS/Windows + `SHA256SUMS.txt`).
- **Hooks `pre-commit`:** [`.pre-commit-hooks.yaml`](../.pre-commit-hooks.yaml).
- **Extensión VS Code y guías Zed/Neovim:** [`editors/vscode/`](../editors/vscode/README.md).
- **Licencia dual:** `MIT OR Apache-2.0` ([`LICENSE-MIT`](../LICENSE-MIT), [`LICENSE-APACHE`](../LICENSE-APACHE)).

Ver métricas completas en [BENCHMARKS.md](BENCHMARKS.md).
