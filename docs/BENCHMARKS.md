# Benchmarks and differential verification — `csfmt`

> **Environment:** Apple Silicon (`osx-arm64`), `rustc 1.95.0` (`--release`), `.NET SDK 10.0.401`.
> **Binary:** a single `csfmt` executable (~3 MiB), no external Rust crates, `unsafe_code = "forbid"`.

## How parity is measured

For every repository, the original sources (without `bin/`, `obj/`, `.git/`) are copied twice:

1. `dotnet format whitespace --folder` formats the first copy (the oracle);
2. `csfmt whitespace --folder` formats the second copy;
3. the two trees are compared **byte for byte**, file by file.

A file counts as matching only if both outputs are identical, including line endings, BOM and
trailing whitespace. The same checks cover idempotency (formatting `csfmt`'s own output changes
nothing) and how many files `csfmt --verify-no-changes` flags in the tree that `dotnet format`
produced.

**Honesty note:** the ten repositories in section 1 were used while developing the formatter, so
their numbers are in-sample. Section 2 gives the first-run result on 92 other repositories. The
Roslyn repository was used only to measure parser coverage.

## 1. Whitespace parity and speed (12,335 files)

| Repository | Files | Byte-identical to `dotnet format` | Flagged by `--verify-no-changes` on dotnet output | Idempotent | `csfmt` | `dotnet format` | Speedup |
| :--- | ---: | ---: | ---: | :---: | ---: | ---: | ---: |
| Polly | 803 | 803 (100.0%) | 0 | yes | 93 ms | 2,275 ms | 24x |
| Humanizer *(C# 14)* | 737 | 737 (100.0%) | 0 | yes | 179 ms | 3,028 ms | 17x |
| Newtonsoft.Json | 951 | 951 (100.0%) | 0 | yes | 138 ms | 2,664 ms | 19x |
| Serilog | 823 | 823 (100.0%) | 0 | yes | 67 ms | 1,755 ms | 26x |
| Dapper | 165 | 165 (100.0%) | 0 | yes | 50 ms | 1,339 ms | 27x |
| FluentValidation | 219 | 219 (100.0%) | 1 | as `dotnet format` | 28 ms | 1,272 ms | 45x |
| MediatR | 160 | 160 (100.0%) | 0 | yes | 23 ms | 1,041 ms | 45x |
| AutoMapper | 520 | 520 (100.0%) | 0 | yes | 62 ms | 2,007 ms | 32x |
| ILSpy | 1,961 | 1,961 (100.0%) | 0 | yes | 319 ms | 5,071 ms | 16x |
| EF Core | 5,996 | 5,996 (100.0%) | 0 | yes | 1,523 ms | 15,980 ms | 10x |
| **Total** | **12,335** | **12,335 (100%)** | **1** | **as `dotnet format`** | **2.48 s** | **36.4 s** | **15x** |

Times are wall-clock for `--verify-no-changes` on the formatted tree, best of three runs for both
tools, interleaved, on an 8-core Apple M1 with 8 GB of memory (December 26, 2026, commit
`dd85c33`, no other build or formatter running). Each run starts only once the CPU is back at full
clock speed: this machine slows down for a few seconds after every multi-core burst. Peak memory
(`/usr/bin/time -l`): Serilog 29 MiB vs 270 MiB, EF Core 407 MiB vs 1,901 MiB.

**Slower than v0.1.3:** `csfmt` now uses 0.8 to 1.6 times the CPU time of v0.1.3, depending on the
repository (1.4 times over all ten; EF Core 11.7 s vs 7.3 s), with about the same peak memory. In
the same session v0.1.3 took 1.97 s of wall-clock in total, 18x faster than `dotnet format`; the
21x published earlier compared one `dotnet format` run on another day. The versions since then reproduce more of
Roslyn's behavior, which takes more work per file. Reducing that cost is in progress.

In FluentValidation, one test file (`RuleDependencyTests.cs`) is not idempotent: `dotnet format`
changes its own output again on a second run, and `csfmt` does too. That is the file flagged
above.

### Roslyn's interval tree

Where Roslyn leaves a comment line before a continuation token depends on how it looks up the
indentation that applies at a position. `FormattingContext` keeps its indentation operations
in an AVL interval tree, and `ContextMutableIntervalTree.GetSmallestContainingIntervalWorker`
walks one spine of the tree instead of checking every candidate. Depending on the tree's shape
(every operation in the file), it can return an interval that is not the smallest one: with
six identical members holding a comment before a query clause, Roslyn aligns the comments of
members 1, 3, 5 and 6 and keeps the others where they are.

`csfmt` reproduces this: it builds the same indent block operations as Roslyn's rules
(checked against Roslyn's own operations on all 12,335 files: identical spans on every file
without syntax errors), inserts them into the same tree and runs the same search. The tree is
only built for files with such a comment line.

### Line endings

Line endings follow Roslyn: without `end_of_line`, the whitespace both tools rewrite gets the
platform newline, so results on a CRLF file depend on the operating system for both. Set
`end_of_line` in `.editorconfig` to get identical results on every platform.

## 2. Other repositories and options

### 92 more repositories (138,581 files)

Five more groups of repositories were added one after the other. **First run** is the result of the
`csfmt` version of that day (December 21 to 23, 2026), before any fix for that group: the
out-of-sample number. The differences found were then fixed, so **Current** (commit `8120f29`) is
in-sample too.

| Group | Repositories | Files | First run | Current |
| :--- | ---: | ---: | ---: | ---: |
| 1: Autofac, BenchmarkDotNet, MassTransit, NLog, NUnit, xUnit, Moq, Jellyfin, ... | 20 | 22,109 | 22,052 (99.74%) | 22,109 (100%) |
| 2: Npgsql, Hangfire, MessagePack, Cake, Terminal.Gui, EventStore, Open XML SDK, ... | 18 | 20,147 | 20,070 (99.62%) | 20,146 (99.995%) |
| 3: Orleans, Aspire, PowerShell, Akka.NET, Semantic Kernel, MonoGame, osu!, ... | 18 | 44,315 | 44,225 (99.80%) | 44,315 (100%) |
| 4: ImageSharp, nopCommerce, Noda Time, MailKit, OpenRA, protobuf-net, ... | 18 | 18,125 | 18,108 (99.91%) | 18,125 (100%) |
| 5: Orchard Core, Lean, Marten, Wolverine, ClosedXML, Harmony, language-ext, ... | 18 | 33,885 | 33,880 (99.99%) | 33,885 (100%) |
| **Total** | **92** | **138,581** | **138,335 (99.82%)** | **138,580 (1 file differs)** |

`csfmt` is idempotent on all but two files, one in PowerShell and one in Marten, where its output
is byte-identical to `dotnet format`'s and `dotnet format` is not idempotent either. Those two
are also the only files that `csfmt --verify-no-changes` flags in the trees `dotnet format`
produced.

14 of these files (in NUnit, MessagePack, Orleans and Orchard Core) use C# 15 `union` or `closed`
types, which SDK 10.0.401 cannot parse. They are compared with the output of SDK 11.0.101.

### Known difference

`BclFormatters.cs` in MessagePack ends with `#endif` followed by a lone carriage return (`\r`,
no `\n`), in a file that otherwise uses `\n`. `dotnet format` adds two blank lines above a comment
about 200 lines earlier; `csfmt` leaves that spot alone. Lone `\r` line endings are out of scope.

### Other `.editorconfig` options

The repositories above mostly use similar options, so 52 of them (50,351 files, including some of
the ten in section 1) are also formatted with their configuration replaced by each of these five:

| Configuration | Options changed |
| :--- | :--- |
| tabs | `indent_style = tab` |
| braces | K&R: no new line before `{`, `else`, `catch`, `finally`, initializer members or query clauses |
| spacing | 22 `csharp_space_*` options, away from their defaults |
| indent | `indent_size = 2`, indented braces, flush-left labels, `case` contents and labels not indented |
| wrap | `csharp_preserve_single_line_statements` / `_blocks = false`, binary operator spacing ignored |

All 5 × 50,351 outputs are byte-identical to `dotnet format`'s. These runs guided development too.

## 3. Code-style parity (`csfmt style`)

`dotnet format style <solution>` and `csfmt style <solution>` run on two copies of each repository,
and every `.cs` file is compared byte for byte.

**With each repository's own `.editorconfig`** (20 repositories): 9,371 of 9,375 files are
identical (99.96%). The other 4 are in FluentValidation, where `dotnet format` applies `IDE0003`
(remove `this.`). That rule needs semantic analysis, so `csfmt` leaves it to `dotnet format` by
design (`--dotnet-fallback` runs it). Most of these repositories enable few rules at `warning`:
`dotnet format` changes 282 files in total.

**One rule at a time** (9 repositories, up to 2,011 files): one rule, or one family of rules, is
turned on at `warning` on top of each repository's own configuration.

| Setting | Rules | Files compared | Identical | Parity | Excluded |
| :--- | :--- | ---: | ---: | ---: | ---: |
| `csharp_prefer_braces = when_multiline` | `IDE0011` | 2,011 | 2,007 | 99.80% | 0 |
| `csharp_prefer_braces = true` | `IDE0011` | 2,006 | 1,984 | 98.90% | 5 |
| Expression bodies on | `IDE0021`–`0027`, `0053`, `0061` | 2,005 | 1,955 | 97.51% | 6 |
| Expression bodies off | `IDE0021`–`0027`, `0053`, `0061` | 1,960 | 1,294 | 66.02% | 51 |
| `csharp_preferred_modifier_order` | `IDE0036` | 1,996 | 1,989 | 99.65% | 15 |
| Accessibility modifiers `always` | `IDE0040` | 2,011 | 2,007 | 99.80% | 0 |
| Accessibility modifiers `omit_if_default` | `IDE0040` | 2,006 | 2,001 | 99.75% | 5 |
| Compound assignment | `IDE0054`, `IDE0074` | 2,011 | 1,998 | 99.35% | 0 |
| Simple `using` statement | `IDE0063` | 2,011 | 2,007 | 99.80% | 0 |
| `using` inside the namespace | `IDE0065` | 1,942 | 1,908 | 98.25% | 69 |
| Block-scoped namespaces | `IDE0160` | 2,010 | 2,006 | 99.80% | 1 |
| File-scoped namespaces | `IDE0161` | 1,998 | 1,993 | 99.75% | 13 |
| Sort usings, `System` first, groups separated | import ordering | 2,011 | 1,991 | 99.01% | 0 |
| Sort usings alphabetically | import ordering | 2,011 | 2,007 | 99.80% | 0 |

- Files that `dotnet format` does not change count as identical when `csfmt` leaves them alone
  too, so these percentages say how safe it is to switch, not how many fixes match.
- The 4 FluentValidation `IDE0003` files count as differences in every row.
- **Expression bodies off** is the weak spot. About 640 of its 666 differing files are lambdas
  (`IDE0053`): converting them needs the delegate's type, so `csfmt` converts only the ones where
  the syntax decides and leaves the rest to `--dotnet-fallback`.
- **Excluded files** have no single correct output. The order in which `dotnet format` applies
  overlapping fixes is not deterministic, so each setting was run twice and the files where the
  two runs differ are left out. So are the files where it writes "Unmerged change from project"
  conflict comments into the code of multi-target projects.

## 4. Parser coverage (`csfmt parse-check`)

Every file of every corpus round-trips losslessly (the concrete syntax tree reproduces the
source byte for byte). Like `dotnet format`, files with syntax errors are formatted around the
errors (whitespace only; `--skip-syntax-errors` leaves them untouched).

| Corpus | Files | Lossless | Files with syntax errors (`whitespace --folder`) |
| :--- | ---: | :---: | ---: |
| Polly, Humanizer, Newtonsoft.Json, Serilog, Dapper, FluentValidation, MediatR, AutoMapper | 4,378 | 100% | 0 |
| ILSpy | 1,961 | 100% | 1 (an intentionally invalid IL test case; output identical to `dotnet format`) |
| EF Core | 5,996 | 100% | 2 (a script fragment, and a member whose only active `#if` branch is `#error`; both identical to `dotnet format`) |
| Roslyn (1,782-file subset, parser coverage only) | 1,782 | 100% | 0 |

`parse-check` itself parses every `#if` branch (it has no symbols), so it reports a few more
errors than formatting does in files whose branches are mutually exclusive.

## 5. Reference discovery (`.dll` metadata)

With no `--ref-dir` flag, `csfmt` reads `obj/project.assets.json` and the installed .NET
reference packs:

```text
$ csfmt check-sema --check fixtures/csharp_corpus/Corpus.csproj
Workspace: 10 file(s), 167 assembly(ies), 300 symbol(s), 3981 DLL type(s), 708 extension method(s) (47.5 ms)
Unused usings: 0 total (0 confident, 0 unverified)
```

All 172 assemblies of the .NET 10.0.12 runtime (`System.Private.CoreLib.dll`, `System.Linq.dll`,
...) are read without errors (13,342 types, 1,045 extension methods) in about 56 ms.

## Reproducing

[`scripts/diff_oracle.py`](../scripts/diff_oracle.py) runs both formatters on a repository and
reports byte parity, line parity and idempotence.
