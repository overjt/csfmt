# Changelog

## 0.1.5 — 2027-01-01

This release fixes most of the differences from `dotnet format` reported in
[#13](https://github.com/overjt/csfmt/issues/13), from a test of v0.1.4 on 20 outside repositories.

### Code style

- **`IDE0005` no longer removes `using`s that are needed.** csfmt now reads what the compiler sees:
  the framework references of the project's SDK, packages and `<FrameworkReference>`s
  (ASP.NET Core, Windows Desktop), for each target framework, .NET Framework and .NET Standard
  reference assemblies, projects outside the solution and Razor components. When a reference is
  missing, or a name in the file is not declared anywhere csfmt can see, the file's `using`s stay
  (`-v detailed` says which reference is missing).
- `IDE0005` counts extension methods the compiler calls by itself (`foreach`, `await`,
  deconstruction, collection initializers, `fixed`) and the members of C# 14 `extension` blocks.
- `IDE0005` keeps comments and blank lines around removed `using`s like `dotnet format`.
- **`IDE0065`** also moves `using`s out of a namespace when they name something another file, project,
  package or framework declares, with its full name (`using Configuration;` -> `using
  App.Configuration;`). When the project has a reference csfmt does not know, they stay.
- **IDE0011** leaves exactly one blank line after a new `}` where the source had more, like `dotnet
  format`, and keeps the line endings of the gaps next to new braces that need no change.
- **IDE0074** (`if (x == null) x = y;` -> `x ??= y;`) also applies in top-level statements, to nullable
  tuples, structs, `decimal?` and `Nullable<T>`, and when another scope declares the same name.

### Naming rules

- **`IDE1006` no longer reports names `dotnet format` accepts:** overrides, interface
  implementations, and partial members that a source generator implements. When an interface cannot
  be found, the members that may implement it are not reported.
- Naming rules are read and ordered like Roslyn: between equally specific rules the rule's name
  decides, not its place in the file, and an empty `applicable_kinds` matches nothing.
- `IDE1006` honors `[SuppressMessage]`, `GlobalSuppressions.cs` and `[GeneratedCode]`. `silent` rules
  are not reported, and `dotnet_diagnostic.IDE1006.severity` replaces a rule's severity, except
  `none`.
- Without a complete naming rule, Roslyn's default rules apply at `info`; `csfmt lint` and the
  language server show them too.

### Whitespace

- With `csharp_space_around_declaration_statements = ignore`, a `{` on its own line inside a
  declaration stays there when `csharp_new_line_before_open_brace` would join it
  (`var p = new P`).
- When indentation changes (`indent_size = 2` on a file indented with 4, for example), collection
  initializer braces in a switch expression arm, and a collection expression after a closing
  delimiter that moved (`}, items: [`), are indented like Roslyn. So are the members of a joined
  initializer (`: new P {`) in a lambda body that moved.
- With `csharp_preserve_single_line_blocks = false`, a one-line initializer assigned to a member or
  a declaration (`Converters = { new J() }`) is not split.

### Projects and parser

- `Godot.NET.Sdk` projects: the restore in `.godot/mono/temp/obj` is found.
- `foreach ((int a, var (b, c)) in x)` is no longer a syntax error.

### Website

- csfmt has a website: <https://csfmt.overjt.com>.

## 0.1.4 — 2026-12-27

This release focuses on making `csfmt` a safe drop-in replacement for `dotnet format`: the same
decisions about *what* to change, the same output, and CI-compatible reporting.

### C# 15

- The parser reads C# 15 (SDK 11): `union` declarations, `closed` types, collection expression
  `with(...)` arguments, extension indexers, labeled `break`/`continue`, and the preview
  `unsafe(expr)`. Output verified with SDK 11.0.101's `dotnet format`, which formats pre-C# 15
  code like SDK 10.0.401 (identical on the 12,335-file corpus).

### Behavior changes

- **Severity semantics match `dotnet format`.** Each rule's effective severity is resolved like
  Roslyn (`dotnet_diagnostic.<id>.severity` > option `:severity` suffix > category > global >
  built-in default), and `style` only fixes rules at or above `--severity` (default `warn`).
  Previously every rule not explicitly set to `none` was applied.
- **Usings are sorted only when** `dotnet_sort_system_directives_first` or
  `dotnet_separate_import_directive_groups` is configured, like `dotnet format`.
- **Bare `csfmt` / `csfmt format` run whitespace + style**, like `dotnet format`;
  `csfmt whitespace` stays whitespace-only. Without a workspace argument, the current directory
  must contain a solution or project (use `--folder` for folder mode).
- **Files with syntax errors are formatted around the errors**, like `dotnet format`: only
  whitespace, never a token, and no style fixes; a warning names the first error.
  `--skip-syntax-errors` leaves them untouched (`--allow-syntax-errors` is still accepted).
- **Sources from NuGet packages are checked**, like `dotnet format`. After a restore, the projects'
  documents include the `<Compile>` items that packages add (`contentFiles` in
  `obj/<project>.nuget.g.props`, and the packages' own `build/*.props` and `*.targets`), so
  `--verify-no-changes` reports them and exits with code 2, and formatting rewrites them in the
  NuGet package folder. As with `dotnet format`, any `--include` or `--exclude` leaves out those
  outside the current directory. Files that a build target generates while the project loads are
  still not seen.
- **`#pragma warning disable format`** (or `IDE0055`) regions are left alone, like Roslyn.
- **Line endings of rewritten whitespace follow Roslyn:** without `end_of_line`, the CLI writes
  the platform newline in the whitespace it rewrites, so a CRLF file formatted on macOS/Linux
  gets LF there, exactly like `dotnet format`. Set `end_of_line` for platform-independent
  output.
- **Generated code is skipped** using Roslyn's heuristics (`*.g.cs`, `*.designer.cs`,
  `<auto-generated>` headers, the `generated_code` property); `--include-generated` formats it.
- **Only active `#if` branches are formatted.** Folder workspaces use no symbols; projects use the
  symbols `dotnet format` uses (first target framework, `Debug|AnyCPU`, `DefineConstants` with
  MSBuild conditions, SDK implicit symbols). `--define` adds symbols.
- **`end_of_line` normalizes every line break**, including inside verbatim/raw strings, comments
  and disabled text, like `dotnet format`'s text-level pass.
- **`--style` is removed**, with csfmt's own style pipeline. Its heuristics for the rules that
  need semantic analysis (`IDE0003`, `IDE0007`/`0008`, `IDE0016`–`0020`, `IDE0028`–`0031`,
  `IDE0033`, `IDE0044`, `IDE0049`, `IDE0056`/`0057`, `IDE0066`, `IDE0083`, `IDE1005`) are gone:
  they could change what the code means. `csfmt` and `csfmt style` apply the syntactic rules.
- **Diagnostics csfmt does not fix are named.** When the configuration enables, at the
  `--severity` level, a code-style rule csfmt does not apply or (without a subcommand) an
  analyzer's diagnostic, csfmt prints a warning with the `dotnet format` command that fixes
  them. `--dotnet-fallback` runs it after csfmt's pass, merging the exit code and `--report`;
  `csfmt analyzers --dotnet-fallback` runs `dotnet format analyzers`.
- `lint --fix` no longer applies `CSL006` (`DateTime.Now` → `UtcNow` changes behavior; it remains
  an editor code action) and never rewrites files with syntax errors.

### Whitespace parity

Byte-for-byte parity with `dotnet format whitespace` across 10 open-source repositories
(12,335 files) went from 89.4% to 100%. On 92 more repositories (138,581 files), all but one file
match (see `docs/BENCHMARKS.md`). On 37 whole solutions, also used during development, all 23,922
`.cs` files match. The closer match costs speed: about 1.4 times the CPU time of
v0.1.3 on the 10 repositories, still about 15x faster than `dotnet format whitespace`. Highlights:

- `csharp_preserve_single_line_statements = false` follows Roslyn (statements and switch
  sections split; accessors, members and single-line blocks kept).
- Case label continuations, property patterns, switch expressions, object initializers and
  anonymous types are indented like Roslyn; multi-line collection initializers and collection
  expressions are left untouched.
- Switch expression and multi-line property pattern braces follow
  `object_collection_array_initializers`.
- Block comment continuation lines, `for (; ; )`, trailing whitespace after directives, the blank
  line after a file-scoped namespace and single-line `if/else` match Roslyn.
- Continuation lines (closing `)`/`]` included) keep their column relative to the line they
  continue, even at column 0; comment lines continuing a trailing comment stay aligned with it.
- Lambda braces moved to their own line align with the line where the lambda starts.
- Whitespace-only lines in inactive `#if` branches are kept.
- `dotnet_separate_import_directive_groups` adds the blank line between using groups in
  whitespace mode, like Roslyn.
- Comment lines before a switch's `}` or a continuation token, `case` sections that start with a
  block, nested K&R property patterns, switch expressions used as lambda bodies, one-line
  object initializers after a multi-line `new`, and collection initializer braces under
  K&R settings are indented like Roslyn.
- `[A][B]` attribute lists, `for (...) ;`, `P(1)` positional patterns, `( >= 5, _)` switch arms
  and complex element initializers are spaced like Roslyn; a one-line query is never split.
- With `csharp_preserve_single_line_statements = false`, a label's statement goes on its own
  line.
- An inserted final newline uses the platform newline when `end_of_line` is not set, and
  whitespace ending the file is trimmed.
- `indent_size = tab`, tabs rendered with `tab_width`, and unknown `end_of_line` values behave like
  Roslyn.
- Expressions inside interpolated string holes are formatted (`{a+b}` → `{a + b}`,
  `{x , 5}` → `{x,5}`), with multi-line holes indented from the line holding the string.
- Indentation is measured like Roslyn: tabs count a full tab width after plain whitespace and
  advance to the next tab stop after comments and directives; indentation that already reaches
  the right column is kept where Roslyn keeps it (below `///` comments, after comments with a
  matching style, `\t\t \t` with tab indentation); U+00A0 and other Unicode spaces count as
  indentation.
- Comment lines before a continuation token stay where Roslyn leaves them: `csfmt` builds
  Roslyn's indent block operations and interval tree and runs its (heuristic) search, which
  can miss the smallest interval and make Roslyn keep a comment it would otherwise align.
- Multi-line nested object initializers (`Data = {\n...}`) are left untouched like collection
  initializers; query continuations (`into g`) keep their column; lambda parameters after an
  attribute list, braces on a line closing an earlier argument (`}, n => new {`), list and
  property patterns nested in subpatterns or after an `is` on a header continuation line are
  indented like Roslyn.
- Spans with a comment line before a continuation token get the platform newline when
  `end_of_line` is not set, like Roslyn's regenerated trivia.

### Code style

- Fixes are laid out like `dotnet format style`: the code a fix writes is formatted the way
  Roslyn's cleanup does, and the rest of the file is left alone. With their own `.editorconfig`,
  9,371 of 9,375 files in 20 repositories are byte-identical (`docs/BENCHMARKS.md` has parity per rule).
- `IDE0053` (lambda expression bodies) is applied where syntax decides it: a block with a single
  `return` or `throw`, and `=> throw`. The conversions that need the delegate type are still named
  as not fixed.
- `IDE0063`: `using(var x = F())`, without a space, no longer becomes `usingvar x = F();`.
- `IDE0040`: partial types get their accessibility when only the rule's severity is set, and explicit
  interface operators no longer get `private`.
- `IDE0011`: a braceless statement at the end of a file with top-level statements gets its braces.
- `IDE0054`: `c = c + 1` becomes `c += 1`, not `c++`, when a type of the file declares `+` without
  `++`.
- `IDE0065` supports `outside_namespace_ignoring_aliases`, and `IDE0036` knows `closed`.
- A documentation comment at the top of a file counts as its banner: it stays there when usings
  are sorted or moved.
- A fix is not applied when it needs syntax newer than the project's C# language version.

- `IDE0005` unused usings are removed in style mode when the rule is enabled at the threshold.

### Reporting and CLI

- `--report` and `--verify-no-changes` attribute every change to the `dotnet format` id
  (`WHITESPACE`, `ENDOFLINE`, `FINALNEWLINE`, `CHARSET`, `IMPORTS`, `IDExxxx`) with
  `dotnet format`-style descriptions and positions in the original file;
  `--verify-no-changes` prints them as MSBuild diagnostics (`file(line,col): error ID: message`).
- New options: `--diagnostics`, `--exclude-diagnostics`, `--define`, `--skip-syntax-errors`;
  `--binarylog` is accepted; `--include`/`--exclude` take several values, paths or globs.
- `csfmt analyzers` explains that third-party analyzers are out of scope.

### Robustness

- Files are decoded like Roslyn (UTF-8/UTF-16 byte order marks, UTF-8, then Windows-1252) and
  written back in their encoding; `charset` also accepts `latin1`, `utf-16le` and `utf-16be`.
- Writes are atomic (temporary file + rename) and keep permissions.
- A panic while processing one file is reported as an error for that file (exit code 1).
- Deeply nested or extremely long expressions no longer overflow the stack.

### Documentation and notices

- `THIRD-PARTY-NOTICES.md` covers the material derived from Roslyn (MIT): test data, the
  indentation lookup and the rule table. The release archives and the NuGet package include it.
- Roslyn's own formatting, code-style and organize-usings tests run as part of csfmt's test suite.
- `docs/BENCHMARKS.md` measures whole solutions: on 37 of them, all 23,922 `.cs` files are
  byte-identical to `dotnet format whitespace <solution>`, in 6.7 s instead of 279 s in total.

### Parser

Constructs that used to make real files be skipped now parse: casts and bitwise operators in
patterns and case labels, tuple-array type patterns, `switch (a, b)`, contextual keywords used as
identifiers, query spreads in collection expressions, nullable-returning lambdas, bodiless enums,
explicit interface operators, function pointer `ref` parameters and more. On ILSpy, EF Core and
Roslyn the number of skipped files dropped from 86 to 3.

### LSP

- Formatting returns minimal edits instead of replacing the whole document.
- `textDocument/rangeFormatting` is supported.
- A malformed message gets a JSON-RPC parse error and the server keeps running.
- Documents are formatted with their project's preprocessor symbols.

### Linter

- `CSL003` only reports `.Result` / `.Wait()` on receivers that are known or very likely to be
  tasks.

## 0.1.3

- Accept `--stdio` in `csfmt lsp` and fix the VS Code LSP launch.
