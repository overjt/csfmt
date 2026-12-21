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
| Humanizer *(C# 14)* | 737 | 736 (99.9%) | 1 | yes | 152 ms | 4,205 ms | 28x |
| Newtonsoft.Json | 951 | 939 (98.7%) | 11 | yes | 129 ms | 2,867 ms | 22x |
| Serilog | 823 | 821 (99.8%) | 0 | yes | 69 ms | 1,936 ms | 28x |
| Dapper | 165 | 142 (86.1%) | 4 | yes | 59 ms | 1,420 ms | 24x |
| FluentValidation | 219 | 212 (96.8%) | 4 | yes | 38 ms | 1,331 ms | 35x |
| MediatR | 160 | 160 (100.0%) | 0 | yes | 34 ms | 1,102 ms | 32x |
| AutoMapper | 520 | 512 (98.5%) | 6 | yes | 71 ms | 2,081 ms | 29x |
| ILSpy | 1,961 | 1,913 (97.6%) | 42 | yes | 244 ms | 7,111 ms | 29x |
| EF Core | 5,996 | 5,942 (99.1%) | 48 | yes | 1,048 ms | 15,435 ms | 15x |
| **Total** | **12,335** | **12,180 (98.74%)** | **116 (0.94%)** | **yes** | **1.95 s** | **40.1 s** | **21x** |

Times are wall-clock for `--verify-no-changes` on the formatted tree (best of three runs for
`csfmt`, one run for `dotnet format`). Peak memory (`/usr/bin/time -l`): Serilog 25 MiB vs
271 MiB, EF Core 348 MiB vs 2,003 MiB.

### Known differences

- **Dapper (CRLF files, no `end_of_line`):** when Roslyn rewrites the whitespace between two
  tokens it emits the platform newline, so on macOS/Linux a CRLF file comes out with a few LF
  line breaks wherever something was reformatted. `csfmt` keeps the file's line endings. Set
  `end_of_line` in `.editorconfig` to get identical results on every platform.
- **Comment alignment and lambda braces:** a handful of files differ in the column of trailing
  comments continued on the next line, and in K&R lambda braces converted to Allman style.
- **Preprocessor directives inside declarations:** Roslyn does not trim trailing whitespace on a
  directive placed between the parts of a declaration (`bool P\n#if X ... #endif`); `csfmt`
  does.

## 2. Parser coverage (`csfmt parse-check`)

Every file of every corpus round-trips losslessly (the concrete syntax tree reproduces the
source byte for byte). Files with syntax errors are not formatted by default (use
`--allow-syntax-errors`), so parser coverage directly limits what gets formatted.

| Corpus | Files | Lossless | Files skipped for syntax errors (`whitespace --folder`) |
| :--- | ---: | :---: | ---: |
| Polly, Humanizer, Newtonsoft.Json, Serilog, Dapper, FluentValidation, MediatR, AutoMapper | 4,378 | 100% | 0 |
| ILSpy | 1,961 | 100% | 1 (an intentionally invalid IL test case) |
| EF Core | 5,996 | 100% | 2 (a script fragment, and a member whose only active `#if` branch is `#error`) |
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
