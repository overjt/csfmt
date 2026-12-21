# Benchmarks and differential verification — `csfmt`

> **Environment:** Apple Silicon (`osx-arm64`), `rustc 1.95.0` (`--release`), `.NET SDK 10.0.401`.
> **Binary:** a single `csfmt` executable (~3 MiB), no external Rust crates, `unsafe_code = "forbid"`.

## How parity is measured

For every repository, the original sources (without `bin/`, `obj/`, `.git/`) are copied twice:

1. `dotnet format whitespace --folder` formats the first copy (the oracle);
2. `csfmt whitespace --folder` formats the second copy;
3. the two trees are compared **byte for byte**, file by file.

A file counts as matching only if both outputs are identical, including line endings, BOM and
trailing whitespace. The same harness checks that `csfmt` is idempotent (formatting its own
output changes nothing) and counts how many files `csfmt --verify-no-changes` would flag in the
tree that `dotnet format` produced (false positives in CI).

**Honesty note:** all ten repositories below were used while developing the formatter, so these
are in-sample numbers. The Roslyn repository was used only to measure parser coverage.

## 1. Whitespace parity and speed (12,335 files)

| Repository | Files | Byte-identical to `dotnet format` | Flagged by `--check` on dotnet output | Idempotent | `csfmt` | `dotnet format` | Speedup |
| :--- | ---: | ---: | ---: | :---: | ---: | ---: | ---: |
| Polly | 803 | 803 (100.0%) | 0 | yes | 105 ms | 2,631 ms | 25x |
| Humanizer *(C# 14)* | 737 | 737 (100.0%) | 0 | yes | 152 ms | 4,205 ms | 28x |
| Newtonsoft.Json | 951 | 951 (100.0%) | 0 | yes | 129 ms | 2,867 ms | 22x |
| Serilog | 823 | 823 (100.0%) | 0 | yes | 69 ms | 1,936 ms | 28x |
| Dapper | 165 | 165 (100.0%) | 0 | yes | 59 ms | 1,420 ms | 24x |
| FluentValidation | 219 | 218 (99.5%) | 1 | yes | 38 ms | 1,331 ms | 35x |
| MediatR | 160 | 160 (100.0%) | 0 | yes | 34 ms | 1,102 ms | 32x |
| AutoMapper | 520 | 520 (100.0%) | 0 | yes | 71 ms | 2,081 ms | 29x |
| ILSpy | 1,961 | 1,961 (100.0%) | 0 | yes | 244 ms | 7,111 ms | 29x |
| EF Core | 5,996 | 5,996 (100.0%) | 0 | yes | 1,048 ms | 15,435 ms | 15x |
| **Total** | **12,335** | **12,334 (99.99%)** | **1 (0.01%)** | **yes** | **1.95 s** | **40.1 s** | **21x** |

Times are wall-clock for `--verify-no-changes` on the formatted tree (best of three runs for
`csfmt`, one run for `dotnet format`). Peak memory (`/usr/bin/time -l`): Serilog 25 MiB vs
271 MiB, EF Core 348 MiB vs 2,003 MiB.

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

### Known difference

1 FluentValidation test (`indent_size = tab`, `tab_width = 2`, K&R braces joined onto nested
lambdas). When braces move onto the previous line, Roslyn's anchor phase and its propagation
of indentation changes through relative operations shift the innermost
`.DependentRules(...)` line by the method's delta instead of its statement's, so it ends up
left of the statement it continues. Reproducing it would mean reimplementing those phases of
Roslyn's formatting engine, so `csfmt` keeps the regular result.

Line endings follow Roslyn: without `end_of_line`, the whitespace both tools rewrite gets the
platform newline, so results on a CRLF file depend on the operating system for both. Set
`end_of_line` in `.editorconfig` to get identical results on every platform.

## 2. Parser coverage (`csfmt parse-check`)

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

## 3. Reference discovery (`.dll` metadata)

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
