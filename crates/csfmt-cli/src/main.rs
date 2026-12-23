//! `csfmt` — Native multi-threaded Rust C# formatter, linter, metadata inspector,
//! semantic checker, and LSP server.

mod args;
mod commands;
mod parallel;
mod source_io;
mod util;
mod walker;

use std::process::ExitCode;

use crate::args::{Command, parse_args};

fn main() -> ExitCode {
    // Syntax trees of deeply nested code are walked recursively; run on a thread with a
    // large stack (the main thread only has 1 MiB on Windows).
    parallel::run_with_large_stack(run_cli)
}

fn run_cli() -> ExitCode {
    match parse_args(std::env::args().skip(1).collect()) {
        Ok(Command::Format(args)) => commands::format::run(args),
        Ok(Command::Lint(args)) => commands::lint::run(args),
        Ok(Command::ParseCheck(args)) => commands::parse_check::run(args),
        Ok(Command::InspectDll(args)) => commands::inspect_dll::run(args),
        Ok(Command::CheckSema(args)) => commands::check_sema::run(args),
        Ok(Command::Lsp) => match csfmt_lsp::run_stdio() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: LSP server failed: {err}");
                ExitCode::from(1)
            }
        },
        Ok(Command::Help(topic)) => {
            print_help(topic.as_deref());
            ExitCode::SUCCESS
        }
        Ok(Command::Version) => {
            println!("csfmt {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("error: {msg}");
            eprintln!("Run `csfmt --help` for usage.");
            ExitCode::from(1)
        }
    }
}

fn print_help(topic: Option<&str>) {
    match topic {
        Some("whitespace" | "format") => {
            println!(
                "csfmt [whitespace|format] [OPTIONS] [WORKSPACE_OR_PATH...]\n\
                 \n\
                 Format C# workspaces (.sln/.slnx/.csproj) or files according to .editorconfig/.globalconfig.\n\
                 \n\
                 OPTIONS:\n\
                     --folder                        Treat target path(s) as folders instead of .sln/.csproj workspaces\n\
                     --verify-no-changes, --check    Exit with code 2 if any file needs formatting\n\
                     --diff                          Print unified diff without modifying files\n\
                     --style                         Apply syntactic style passes in addition to whitespace\n\
                     --fix-naming                    Safely rename eligible file-local IDE1006 violations (with --style)\n\
                     --no-restore                    Accepted no-op for drop-in `dotnet format` CI compatibility\n\
                     --include-generated             Also format generated code (skipped by default, like dotnet format)\n\
                     --include-razor                 Also format @code/@functions blocks in .razor and .cshtml files\n\
                     --severity <info|warn|error>    Minimum severity of style/naming fixes (with --style; default warn)\n\
                     --report <PATH>                 Write dotnet-format-compatible JSON report to PATH\n\
                     -d, --define <SYMBOLS>          Extra preprocessor symbols for #if (added to the project's)\n\
                     --skip-syntax-errors            Leave files with syntax errors untouched (default: format around them)\n\
                     --binarylog <PATH>              Accepted for dotnet format compatibility (no MSBuild log)\n\
                     --remove-unused-usings          Safely remove confident unused `using` directives before formatting\n\
                     --ref <DLL_PATH>                Load referenced .NET assembly for --remove-unused-usings (repeatable)\n\
                     --ref-dir <DIR>                 Load .NET assemblies from directory for --remove-unused-usings (repeatable)\n\
                     --no-auto-refs                  Disable automatic .NET SDK and project.assets.json reference discovery\n\
                     --stdin                         Read C# source from stdin\n\
                     --assume-filename <PATH>        Path used to resolve .editorconfig with --stdin\n\
                     -j, --jobs <N>                  Number of worker threads\n\
                     --include <GLOB>                Only process files matching glob (repeatable)\n\
                     --exclude <GLOB>                Skip files matching glob (repeatable)\n\
                     -v, --verbosity <LEVEL>         q|quiet | m|minimal | n|normal | d|detailed | diag|diagnostic\n\
                     -h, --help                      Print help"
            );
        }
        Some("style") => {
            println!(
                "csfmt style [OPTIONS] [WORKSPACE_OR_PATH...]\n\
                 \n\
                 Do what `dotnet format style` does: sort usings (when configured), apply the\n\
                 syntactic code-style fixes enabled at --severity and above, remove unused usings\n\
                 (IDE0005) and report .editorconfig IDE1006 naming violations. No whitespace,\n\
                 line-ending, final-newline or charset formatting; rules that need semantic\n\
                 analysis (var, this., readonly, ...) are not applied.\n\
                 \n\
                 OPTIONS:\n\
                     --folder                        Treat target path(s) as folders instead of .sln/.csproj workspaces\n\
                     --verify-no-changes, --check    Exit with code 2 if any file needs changes or has naming violations\n\
                     --diff                          Print unified diff without modifying files\n\
                     --no-restore                    Accepted no-op for drop-in `dotnet format` CI compatibility\n\
                     --include-generated             Also format generated code (skipped by default, like dotnet format)\n\
                     --include-razor                 Also format @code/@functions blocks in .razor and .cshtml files\n\
                     --fix-naming                    Safely rename eligible file-local IDE1006 naming violations\n\
                     --severity <hidden|info|warn|error>  Minimum severity of style/naming fixes (default warn, like dotnet format)\n\
                     --diagnostics <IDS>             Only fix these diagnostic IDs (space or comma separated)\n\
                     --exclude-diagnostics <IDS>     Never fix these diagnostic IDs\n\
                     --report <PATH>                 Write dotnet-format-compatible JSON report to PATH\n\
                     -d, --define <SYMBOLS>          Extra preprocessor symbols for #if (added to the project's)\n\
                     --skip-syntax-errors            Leave files with syntax errors untouched\n\
                     --binarylog <PATH>              Accepted for dotnet format compatibility (no MSBuild log)\n\
                     --remove-unused-usings          Safely remove confident unused `using` directives before formatting\n\
                     --ref <DLL_PATH>                Load referenced .NET assembly for --remove-unused-usings (repeatable)\n\
                     --ref-dir <DIR>                 Load .NET assemblies from directory for --remove-unused-usings (repeatable)\n\
                     --no-auto-refs                  Disable automatic .NET SDK and project.assets.json reference discovery\n\
                     --stdin                         Read C# source from stdin\n\
                     --assume-filename <PATH>        Path used to resolve .editorconfig with --stdin\n\
                     -j, --jobs <N>                  Number of worker threads\n\
                     --include <GLOB>                Only process files matching glob (repeatable)\n\
                     --exclude <GLOB>                Skip files matching glob (repeatable)\n\
                     -v, --verbosity <LEVEL>         q|quiet | m|minimal | n|normal | d|detailed | diag|diagnostic\n\
                     -h, --help                      Print help"
            );
        }
        Some("lint") => {
            println!(
                "csfmt lint [OPTIONS] [WORKSPACE_OR_PATH...]\n\
                 \n\
                 Run syntactic C# lint rules (CSL001-CSL015) and .editorconfig naming rules (IDE1006) in parallel.\n\
                 \n\
                 OPTIONS:\n\
                     --fix                           Apply safe auto-fixes to disk\n\
                     --fix-naming                    Also safely rename eligible file-local IDE1006 violations (implies --fix)\n\
                     --check                         Exit with code 2 if any diagnostics remain\n\
                     --no-naming                     Skip .editorconfig dotnet_naming_rule.* (IDE1006) checks\n\
                     --folder                        Treat target path(s) as folders instead of .sln/.csproj workspaces\n\
                     --disable <RULE_ID>             Disable a rule by ID or name (repeatable)\n\
                     --only <RULE_ID>                Run only specified rule(s) (repeatable)\n\
                     --format <text|json>            Output format (default: text)\n\
                     --list-rules                    Print all built-in lint rules and exit\n\
                     -j, --jobs <N>                  Number of worker threads\n\
                     --include <GLOB>                Only process files matching glob (repeatable)\n\
                     --exclude <GLOB>                Skip files matching glob (repeatable)\n\
                     -v, --verbosity <LEVEL>         q|quiet | m|minimal | n|normal | d|detailed | diag|diagnostic\n\
                     -h, --help                      Print help"
            );
        }
        Some("parse-check") => {
            println!(
                "csfmt parse-check [OPTIONS] [PATH...]\n\
                 \n\
                 Parse C# files in parallel, verify lossless round-trip, and report throughput.\n\
                 \n\
                 OPTIONS:\n\
                     --show-errors                   Print up to 20 syntax errors with file:line:col\n\
                     --max-errors <N>                Maximum syntax errors to display (implies --show-errors)\n\
                     -j, --jobs <N>                  Number of worker threads\n\
                     --include <GLOB>                Only process files matching glob (repeatable)\n\
                     --exclude <GLOB>                Skip files matching glob (repeatable)\n\
                     -v, --verbosity <LEVEL>         q|quiet | m|minimal | n|normal | d|detailed | diag|diagnostic\n\
                     -h, --help                      Print help"
            );
        }
        Some("inspect-dll") => {
            println!(
                "csfmt inspect-dll <DLL_PATH> [OPTIONS]\n\
                 \n\
                 Inspect ECMA-335 metadata inside a .NET assembly (.dll).\n\
                 \n\
                 OPTIONS:\n\
                     --namespace <NS>                Filter types and extension methods by namespace\n\
                     --extensions-only               Show only C# extension methods\n\
                     -h, --help                      Print help"
            );
        }
        Some("check-sema") => {
            println!(
                "csfmt check-sema [OPTIONS] [PATH...]\n\
                 \n\
                 Build a workspace semantic index and report unused usings and type hints.\n\
                 \n\
                 OPTIONS:\n\
                     --ref <DLL_PATH>                Load a referenced .NET assembly (repeatable)\n\
                     --ref-dir <DIR>                 Load all .NET .dll assemblies from directory (repeatable)\n\
                     --no-auto-refs                  Disable automatic .NET SDK and project.assets.json reference discovery\n\
                     --var-hints                     Display inferred types for `var` declarations\n\
                     --check                         Exit with code 2 if confident unused usings are found\n\
                     -j, --jobs <N>                  Number of worker threads\n\
                     --include <GLOB>                Only process files matching glob (repeatable)\n\
                     --exclude <GLOB>                Skip files matching glob (repeatable)\n\
                     -v, --verbosity <LEVEL>         q|quiet | m|minimal | n|normal | d|detailed | diag|diagnostic\n\
                     -h, --help                      Print help"
            );
        }
        Some("lsp") => {
            println!(
                "csfmt lsp [--stdio]\n\
                 \n\
                 Start the JSON-RPC 2.0 Language Server over stdio.\n\
                 \n\
                 OPTIONS:\n\
                     --stdio       Use stdio transport (default; accepted for LSP client compatibility)\n\
                     -h, --help    Print help"
            );
        }
        _ => {
            println!(
                "csfmt {} — Native Rust C# formatter, linter & semantic toolchain\n\
                 \n\
                 USAGE:\n\
                     csfmt [SUBCOMMAND] [OPTIONS] [WORKSPACE_OR_PATH...]\n\
                 \n\
                 SUBCOMMANDS:\n\
                     whitespace, format   Format C# workspaces/files per .editorconfig (default)\n\
                     style                Do what `dotnet format style` does (no whitespace formatting)\n\
                     lint                 Run fast syntactic C# lint rules (CSL*) and naming rules (IDE1006)\n\
                     parse-check          Verify lossless C# parsing and measure throughput\n\
                     inspect-dll          Inspect ECMA-335 metadata of a .NET .dll assembly\n\
                     check-sema           Check workspace unused usings and `var` type inference\n\
                     lsp                  Run JSON-RPC 2.0 LSP server over stdio\n\
                 \n\
                 OPTIONS:\n\
                     -h, --help           Print help (or `csfmt <subcommand> --help`)\n\
                     -V, --version        Print version",
                env!("CARGO_PKG_VERSION")
            );
        }
    }
}
