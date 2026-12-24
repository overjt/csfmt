//! Zero-dependency CLI argument parser for all `csfmt` subcommands.

use std::path::PathBuf;

use csfmt_lint::LintSeverity;

use crate::walker::FileFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Verbosity {
    Quiet,
    Minimal,
    #[default]
    Normal,
    Detailed,
    Diagnostic,
}

impl Verbosity {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "q" | "quiet" => Ok(Self::Quiet),
            "m" | "minimal" => Ok(Self::Minimal),
            "n" | "normal" => Ok(Self::Normal),
            "d" | "detailed" => Ok(Self::Detailed),
            "diag" | "diagnostic" => Ok(Self::Diagnostic),
            _ => Err(not_one_of(
                value,
                &["q", "quiet", "m", "minimal", "n", "normal", "d", "detailed", "diag", "diagnostic"],
            )),
        }
    }

    pub const fn is_quiet(self) -> bool {
        matches!(self, Self::Quiet)
    }

    pub const fn is_detailed(self) -> bool {
        matches!(self, Self::Detailed | Self::Diagnostic)
    }

    pub const fn is_diagnostic(self) -> bool {
        matches!(self, Self::Diagnostic)
    }
}

/// System.CommandLine's error for a value outside an option's accepted values.
fn not_one_of(value: &str, accepted: &[&str]) -> String {
    let mut message = format!("Argument '{value}' not recognized. Must be one of:");
    for one in accepted {
        message.push_str(&format!("\n\t'{one}'"));
    }
    message
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinSeverity {
    /// `hidden`: `dotnet format style --severity hidden` also fixes `silent` rules.
    Hidden,
    Info,
    Warn,
    Error,
}

impl MinSeverity {
    pub fn parse(value: &str) -> Result<Self, String> {
        // `dotnet format`'s values only (in any case).
        match value.to_ascii_lowercase().as_str() {
            "hidden" => Ok(Self::Hidden),
            "info" => Ok(Self::Info),
            "warn" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            _ => Err(not_one_of(value, &["info", "warn", "error", "hidden"])),
        }
    }

    pub const fn matches_lint_severity(self, sev: LintSeverity) -> bool {
        match self {
            Self::Hidden | Self::Info => true,
            Self::Warn => matches!(sev, LintSeverity::Warning | LintSeverity::Error),
            Self::Error => matches!(sev, LintSeverity::Error),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LintOutputFormat {
    #[default]
    Text,
    Json,
}

impl LintOutputFormat {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            _ => Err(format!(
                "invalid lint format '{value}' (expected text or json)"
            )),
        }
    }
}

/// Which `dotnet format` command a format invocation mirrors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatCommand {
    /// `dotnet format` with no subcommand (and `csfmt format`): whitespace, then code style.
    Root,
    /// `dotnet format whitespace`.
    Whitespace,
    /// `dotnet format style`.
    Style,
    /// `dotnet format analyzers`: third-party analyzers, which csfmt does not run.
    Analyzers,
}

#[derive(Debug, Clone)]
pub struct FormatArgs {
    pub command: FormatCommand,
    pub verify_no_changes: bool,
    pub diff: bool,
    /// `--style`: csfmt's own whitespace + syntactic style pass (not a dotnet command).
    pub style: bool,
    pub fix_naming: bool,
    pub folder: bool,
    pub no_restore: bool,
    pub include_generated: bool,
    pub include_razor: bool,
    pub severity: Option<MinSeverity>,
    pub report: Option<PathBuf>,
    pub remove_unused_usings: bool,
    pub refs: Vec<PathBuf>,
    pub ref_dirs: Vec<PathBuf>,
    pub auto_refs: bool,
    pub stdin: bool,
    pub assume_filename: Option<PathBuf>,
    pub jobs: Option<usize>,
    pub filter: FileFilter,
    pub verbosity: Verbosity,
    pub paths: Vec<PathBuf>,
    /// `--skip-syntax-errors`: leave files with syntax errors untouched (by default they are
    /// formatted around the errors, like `dotnet format`).
    pub skip_syntax_errors: bool,
    /// `--diagnostics`: only fix these diagnostic IDs (empty = all).
    pub diagnostics: Vec<String>,
    /// `--exclude-diagnostics`: never fix these diagnostic IDs.
    pub exclude_diagnostics: Vec<String>,
    /// `--binarylog`: accepted for `dotnet format` compatibility (no MSBuild log is produced).
    pub binarylog: Option<PathBuf>,
    /// `true` when no workspace argument was given (the current directory is searched).
    pub implicit_workspace: bool,
    /// `--define`: extra preprocessor symbols, added to the project's symbols (and the
    /// only symbols for `--stdin`, folders and loose files).
    pub define: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LintArgs {
    pub fix: bool,
    pub fix_naming: bool,
    pub check: bool,
    pub no_naming: bool,
    pub folder: bool,
    pub disable: Vec<String>,
    pub only: Vec<String>,
    pub format: LintOutputFormat,
    pub jobs: Option<usize>,
    pub list_rules: bool,
    pub filter: FileFilter,
    pub verbosity: Verbosity,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ParseCheckArgs {
    pub show_errors: bool,
    pub max_errors: usize,
    pub jobs: Option<usize>,
    pub filter: FileFilter,
    pub verbosity: Verbosity,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct InspectDllArgs {
    pub dll_path: PathBuf,
    pub namespace: Option<String>,
    pub extensions_only: bool,
}

#[derive(Debug, Clone)]
pub struct CheckSemaArgs {
    pub refs: Vec<PathBuf>,
    pub ref_dirs: Vec<PathBuf>,
    pub auto_refs: bool,
    pub var_hints: bool,
    pub check: bool,
    pub jobs: Option<usize>,
    pub filter: FileFilter,
    pub verbosity: Verbosity,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum Command {
    Format(FormatArgs),
    Lint(LintArgs),
    ParseCheck(ParseCheckArgs),
    InspectDll(InspectDllArgs),
    CheckSema(CheckSemaArgs),
    Lsp,
    Help(Option<String>),
    Version,
}

/// Parses raw CLI arguments (excluding `argv[0]`) into a typed [`Command`].
pub fn parse_args(raw: Vec<String>) -> Result<Command, String> {
    let Some(first) = raw.first() else {
        return parse_format_args(&[], FormatCommand::Root);
    };

    match first.as_str() {
        "-h" | "--help" | "-?" => Ok(Command::Help(None)),
        "-V" | "--version" => Ok(Command::Version),
        "help" => Ok(Command::Help(raw.get(1).cloned())),
        "lint" => parse_lint_args(&raw[1..]),
        "parse-check" => parse_parse_check_args(&raw[1..]),
        "inspect-dll" => parse_inspect_dll_args(&raw[1..]),
        "check-sema" => parse_check_sema_args(&raw[1..]),
        "lsp" => parse_lsp_args(&raw[1..]),
        _ => {
            // `dotnet format` reads `@file` response files (System.CommandLine).
            let raw = expand_response_files(raw)?;
            match raw.first().map(String::as_str) {
                Some("whitespace") => parse_format_args(&raw[1..], FormatCommand::Whitespace),
                // `csfmt format` / bare `csfmt` mirror `dotnet format`: whitespace + code style.
                Some("format") => parse_format_args(&raw[1..], FormatCommand::Root),
                Some("style") => parse_format_args(&raw[1..], FormatCommand::Style),
                Some("analyzers") => parse_format_args(&raw[1..], FormatCommand::Analyzers),
                _ => parse_format_args(&raw, FormatCommand::Root),
            }
        }
    }
}

/// Expands `@file` arguments like System.CommandLine's response files: the file's lines,
/// each split on whitespace, `#` lines being comments.
fn expand_response_files(raw: Vec<String>) -> Result<Vec<String>, String> {
    if !raw.iter().any(|a| a.len() > 1 && a.starts_with('@')) {
        return Ok(raw);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut after_dashes = false;
    for arg in raw {
        if after_dashes || arg.len() < 2 || !arg.starts_with('@') {
            after_dashes |= arg == "--";
            out.push(arg);
            continue;
        }
        let path = &arg[1..];
        let text = std::fs::read_to_string(path)
            .map_err(|_| format!("Response file not found '{path}'."))?;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            out.extend(line.split_whitespace().map(str::to_string));
        }
    }
    Ok(out)
}

fn parse_jobs_value(value: &str) -> Result<usize, String> {
    let n: usize = value
        .parse()
        .map_err(|_| format!("invalid --jobs value '{value}' (expected positive integer)"))?;
    if n == 0 {
        return Err("--jobs must be at least 1".to_string());
    }
    Ok(n)
}

fn next_value<'a>(
    args: &'a [String],
    idx: &mut usize,
    flag: &str,
) -> Result<&'a str, String> {
    *idx += 1;
    args.get(*idx)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} requires a value"))
}

/// The value of an option whose value is optional (`--report`, `--binarylog`): the next
/// argument unless it is an option.
fn optional_value(args: &[String], idx: &mut usize) -> String {
    match args.get(*idx + 1) {
        Some(next) if !(next.starts_with('-') && next.len() > 1) => {
            *idx += 1;
            next.clone()
        }
        _ => String::new(),
    }
}

/// Collects the values of a multi-value option (`--include a b c`): every following
/// argument up to the next one that starts with `-`, like `dotnet format`.
fn next_values(args: &[String], idx: &mut usize, flag: &str) -> Result<Vec<String>, String> {
    let mut values = Vec::new();
    while let Some(next) = args.get(*idx + 1) {
        if next.starts_with('-') && next.len() > 1 {
            break;
        }
        values.push(next.clone());
        *idx += 1;
    }
    if values.is_empty() {
        return Err(format!("{flag} requires a value"));
    }
    Ok(values)
}

/// Splits diagnostic ID lists given as separate values and/or comma/space separated text.
fn push_diagnostic_ids(target: &mut Vec<String>, values: &[String]) {
    for value in values {
        for id in value.split([',', ' ', ';']).map(str::trim).filter(|s| !s.is_empty()) {
            target.push(id.to_ascii_uppercase());
        }
    }
}

fn push_comma_list(target: &mut Vec<String>, value: &str) {
    for part in value.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            target.push(trimmed.to_string());
        }
    }
}

/// Splits `--name=value` and `--name:value` (System.CommandLine accepts both) into the
/// option name and its value. Short options take `-v:n` / `-v=n` too.
fn split_inline_value(arg: &str) -> Option<(&str, &str)> {
    if !arg.starts_with('-') {
        return None;
    }
    let at = arg.find(['=', ':'])?;
    Some((&arg[..at], &arg[at + 1..]))
}

fn parse_format_args(args: &[String], command: FormatCommand) -> Result<Command, String> {
    let mut command = command;
    let mut verify_no_changes = false;
    let mut diff = false;
    let mut style = false;
    let mut fix_naming = false;
    let mut folder = false;
    let mut no_restore = false;
    let mut include_generated = false;
    let mut include_razor = false;
    let mut severity = None;
    let mut report = None;
    let mut remove_unused_usings = false;
    let mut refs = Vec::new();
    let mut ref_dirs = Vec::new();
    let mut auto_refs = true;
    let mut stdin = false;
    let mut assume_filename = None;
    let mut jobs = None;
    let mut filter = FileFilter::default();
    let mut verbosity = None;
    let mut paths = Vec::new();
    let mut skip_syntax_errors = false;
    let mut diagnostics = Vec::new();
    let mut exclude_diagnostics = Vec::new();
    let mut binarylog = None;
    let mut define = Vec::new();

    let help_topic = |command: FormatCommand| match command {
        FormatCommand::Root => "format",
        FormatCommand::Whitespace => "whitespace",
        FormatCommand::Style => "style",
        FormatCommand::Analyzers => "analyzers",
    };

    // `--name=value` / `--name:value` become `--name value`.
    let mut expanded: Vec<String> = Vec::with_capacity(args.len());
    let mut rest_are_paths = false;
    for arg in args {
        if !rest_are_paths
            && let Some((name, value)) = split_inline_value(arg)
            && takes_value(name)
        {
            expanded.push(name.to_string());
            expanded.push(value.to_string());
            continue;
        }
        rest_are_paths |= arg == "--";
        expanded.push(arg.clone());
    }
    let args = &expanded[..];

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" | "-?" => return Ok(Command::Help(Some(help_topic(command).to_string()))),
            "--version" if command == FormatCommand::Root => return Ok(Command::Version),
            "-V" => return Ok(Command::Version),
            "--verify-no-changes" | "--check" => verify_no_changes = true,
            "--diff" => diff = true,
            "--style" => style = true,
            "--fix-naming" => fix_naming = true,
            "--folder" => folder = true,
            "--no-restore" => no_restore = true,
            "--include-generated" => include_generated = true,
            "--include-razor" => include_razor = true,
            "--remove-unused-usings" => remove_unused_usings = true,
            "--no-auto-refs" => auto_refs = false,
            "--stdin" => stdin = true,
            "--skip-syntax-errors" => skip_syntax_errors = true,
            // Formatting around syntax errors is the default now; kept for compatibility.
            "--allow-syntax-errors" => {}
            "--diagnostics" => {
                let vals = next_values(args, &mut i, "--diagnostics")?;
                push_diagnostic_ids(&mut diagnostics, &vals);
            }
            "--exclude-diagnostics" => {
                let vals = next_values(args, &mut i, "--exclude-diagnostics")?;
                push_diagnostic_ids(&mut exclude_diagnostics, &vals);
            }
            "--define" | "-d" => {
                let val = next_value(args, &mut i, arg)?;
                push_symbols(&mut define, val);
            }
            "--binarylog" | "--binary-log" | "--bl" => {
                // Like dotnet: the value is optional (default `format.binlog`) and gets the
                // `.binlog` extension.
                let val = optional_value(args, &mut i);
                let mut path = PathBuf::from(if val.is_empty() { "format.binlog" } else { &val });
                if path.extension().is_none_or(|e| e != "binlog") {
                    path.set_extension("binlog");
                }
                binarylog = Some(path);
            }
            "--severity" => {
                let val = next_value(args, &mut i, "--severity")?;
                severity = Some(MinSeverity::parse(val)?);
            }
            "--report" => {
                // Like dotnet: the value is optional; without one no report is written.
                report = Some(PathBuf::from(optional_value(args, &mut i)));
            }
            "--ref" => {
                let val = next_value(args, &mut i, "--ref")?;
                refs.push(PathBuf::from(val));
            }
            "--ref-dir" => {
                let val = next_value(args, &mut i, "--ref-dir")?;
                ref_dirs.push(PathBuf::from(val));
            }
            "--assume-filename" => {
                let val = next_value(args, &mut i, "--assume-filename")?;
                assume_filename = Some(PathBuf::from(val));
            }
            "-j" | "--jobs" => {
                let val = next_value(args, &mut i, arg)?;
                jobs = Some(parse_jobs_value(val)?);
            }
            "--include" => {
                filter.includes.extend(next_values(args, &mut i, "--include")?);
            }
            "--exclude" => {
                filter.excludes.extend(next_values(args, &mut i, "--exclude")?);
            }
            "-v" | "--verbosity" => {
                let val = next_value(args, &mut i, arg)?;
                verbosity = Some(Verbosity::parse(val)?);
            }
            "--" => {
                for rest in &args[i + 1..] {
                    paths.push(PathBuf::from(rest));
                }
                break;
            }
            other if other.starts_with("-j") && other.len() > 2 => {
                jobs = Some(parse_jobs_value(&other[2..])?);
            }
            // Like System.CommandLine, an unknown option fills the workspace argument while it is
            // free (and then fails as a workspace).
            other if other.starts_with('-') && other.len() > 1 && !paths.is_empty() => {
                return Err(format!("Unrecognized command or argument '{other}'."));
            }
            // `dotnet format <workspace> whitespace`: the workspace may come before the
            // subcommand.
            sub @ ("whitespace" | "style" | "analyzers") if command == FormatCommand::Root =>
            {
                command = match sub {
                    "whitespace" => FormatCommand::Whitespace,
                    "style" => FormatCommand::Style,
                    _ => FormatCommand::Analyzers,
                };
            }
            path => paths.push(PathBuf::from(path)),
        }
        i += 1;
    }

    // `dotnet format whitespace` validators.
    if command == FormatCommand::Whitespace && folder {
        if no_restore {
            return Err("Cannot specify the '--folder' option with '--no-restore'.".to_string());
        }
        if binarylog.is_some() {
            return Err(
                "Cannot specify the '--folder' option when writing a binary log.".to_string()
            );
        }
    }

    let implicit_workspace = !stdin && paths.is_empty();
    if implicit_workspace {
        paths.push(PathBuf::from("."));
    }

    Ok(Command::Format(FormatArgs {
        command,
        verify_no_changes,
        diff,
        // `--style`: csfmt's own whitespace + syntactic style pass (not a dotnet command).
        style,
        fix_naming,
        folder,
        no_restore,
        include_generated,
        include_razor,
        severity,
        report,
        remove_unused_usings,
        refs,
        ref_dirs,
        auto_refs,
        stdin,
        assume_filename,
        jobs,
        filter,
        // Like dotnet format: without `-v`, only warnings and errors are logged.
        verbosity: verbosity.unwrap_or(Verbosity::Minimal),
        paths,
        skip_syntax_errors,
        diagnostics,
        exclude_diagnostics,
        binarylog,
        implicit_workspace,
        define,
    }))
}

/// The format options that take a value (for `--name=value` / `--name:value`).
fn takes_value(name: &str) -> bool {
    matches!(
        name,
        "--diagnostics"
            | "--exclude-diagnostics"
            | "--define"
            | "-d"
            | "--binarylog"
            | "--binary-log"
            | "--bl"
            | "--severity"
            | "--report"
            | "--ref"
            | "--ref-dir"
            | "--assume-filename"
            | "-j"
            | "--jobs"
            | "--include"
            | "--exclude"
            | "-v"
            | "--verbosity"
    )
}

/// Adds `;`/`,`-separated preprocessor symbols, skipping duplicates.
fn push_symbols(out: &mut Vec<String>, raw: &str) {
    for symbol in raw.split([';', ',']).map(str::trim).filter(|s| !s.is_empty()) {
        if !out.iter().any(|s| s == symbol) {
            out.push(symbol.to_string());
        }
    }
}

fn parse_lint_args(args: &[String]) -> Result<Command, String> {
    let mut fix = false;
    let mut fix_naming = false;
    let mut check = false;
    let mut no_naming = false;
    let mut folder = false;
    let mut disable = Vec::new();
    let mut only = Vec::new();
    let mut format = LintOutputFormat::Text;
    let mut jobs = None;
    let mut list_rules = false;
    let mut filter = FileFilter::default();
    let mut verbosity = Verbosity::Normal;
    let mut paths = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(Command::Help(Some("lint".to_string()))),
            "--fix" => fix = true,
            "--fix-naming" => {
                fix_naming = true;
                fix = true;
            }
            "--check" | "--verify-no-changes" => check = true,
            "--no-naming" => no_naming = true,
            "--folder" => folder = true,
            "--list-rules" => list_rules = true,
            "--disable" => {
                let val = next_value(args, &mut i, "--disable")?;
                push_comma_list(&mut disable, val);
            }
            "--only" => {
                let val = next_value(args, &mut i, "--only")?;
                push_comma_list(&mut only, val);
            }
            "--format" => {
                let val = next_value(args, &mut i, "--format")?;
                format = LintOutputFormat::parse(val)?;
            }
            "-j" | "--jobs" => {
                let val = next_value(args, &mut i, arg)?;
                jobs = Some(parse_jobs_value(val)?);
            }
            "--include" => {
                let val = next_value(args, &mut i, "--include")?;
                filter.includes.push(val.to_string());
            }
            "--exclude" => {
                let val = next_value(args, &mut i, "--exclude")?;
                filter.excludes.push(val.to_string());
            }
            "-v" | "--verbosity" => {
                let val = next_value(args, &mut i, arg)?;
                verbosity = Verbosity::parse(val)?;
            }
            "--" => {
                for rest in &args[i + 1..] {
                    paths.push(PathBuf::from(rest));
                }
                break;
            }
            other if other.starts_with("--disable=") => {
                push_comma_list(&mut disable, &other["--disable=".len()..]);
            }
            other if other.starts_with("--only=") => {
                push_comma_list(&mut only, &other["--only=".len()..]);
            }
            other if other.starts_with("--format=") => {
                format = LintOutputFormat::parse(&other["--format=".len()..])?;
            }
            other if other.starts_with("--jobs=") => {
                jobs = Some(parse_jobs_value(&other["--jobs=".len()..])?);
            }
            other if other.starts_with("-j") && other.len() > 2 => {
                jobs = Some(parse_jobs_value(&other[2..])?);
            }
            other if other.starts_with("--include=") => {
                filter.includes.push(other["--include=".len()..].to_string());
            }
            other if other.starts_with("--exclude=") => {
                filter.excludes.push(other["--exclude=".len()..].to_string());
            }
            other if other.starts_with("--verbosity=") => {
                verbosity = Verbosity::parse(&other["--verbosity=".len()..])?;
            }
            other if other.starts_with("-v=") => {
                verbosity = Verbosity::parse(&other["-v=".len()..])?;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag '{other}' for `lint`"));
            }
            path => paths.push(PathBuf::from(path)),
        }
        i += 1;
    }

    if !list_rules && paths.is_empty() {
        paths.push(PathBuf::from("."));
    }

    Ok(Command::Lint(LintArgs {
        fix,
        fix_naming,
        check,
        no_naming,
        folder,
        disable,
        only,
        format,
        jobs,
        list_rules,
        filter,
        verbosity,
        paths,
    }))
}

fn parse_parse_check_args(args: &[String]) -> Result<Command, String> {
    let mut show_errors = false;
    let mut max_errors = 20usize;
    let mut jobs = None;
    let mut filter = FileFilter::default();
    let mut verbosity = Verbosity::Normal;
    let mut paths = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(Command::Help(Some("parse-check".to_string()))),
            "--show-errors" => show_errors = true,
            "--max-errors" => {
                let val = next_value(args, &mut i, "--max-errors")?;
                max_errors = val
                    .parse()
                    .map_err(|_| format!("invalid --max-errors value '{val}'"))?;
                show_errors = true;
            }
            "-j" | "--jobs" => {
                let val = next_value(args, &mut i, arg)?;
                jobs = Some(parse_jobs_value(val)?);
            }
            "--include" => {
                let val = next_value(args, &mut i, "--include")?;
                filter.includes.push(val.to_string());
            }
            "--exclude" => {
                let val = next_value(args, &mut i, "--exclude")?;
                filter.excludes.push(val.to_string());
            }
            "-v" | "--verbosity" => {
                let val = next_value(args, &mut i, arg)?;
                verbosity = Verbosity::parse(val)?;
            }
            "--" => {
                for rest in &args[i + 1..] {
                    paths.push(PathBuf::from(rest));
                }
                break;
            }
            other if other.starts_with("--max-errors=") => {
                let val = &other["--max-errors=".len()..];
                max_errors = val
                    .parse()
                    .map_err(|_| format!("invalid --max-errors value '{val}'"))?;
                show_errors = true;
            }
            other if other.starts_with("--jobs=") => {
                jobs = Some(parse_jobs_value(&other["--jobs=".len()..])?);
            }
            other if other.starts_with("-j") && other.len() > 2 => {
                jobs = Some(parse_jobs_value(&other[2..])?);
            }
            other if other.starts_with("--include=") => {
                filter.includes.push(other["--include=".len()..].to_string());
            }
            other if other.starts_with("--exclude=") => {
                filter.excludes.push(other["--exclude=".len()..].to_string());
            }
            other if other.starts_with("--verbosity=") => {
                verbosity = Verbosity::parse(&other["--verbosity=".len()..])?;
            }
            other if other.starts_with("-v=") => {
                verbosity = Verbosity::parse(&other["-v=".len()..])?;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag '{other}' for `parse-check`"));
            }
            path => paths.push(PathBuf::from(path)),
        }
        i += 1;
    }

    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }

    Ok(Command::ParseCheck(ParseCheckArgs {
        show_errors,
        max_errors,
        jobs,
        filter,
        verbosity,
        paths,
    }))
}

fn parse_inspect_dll_args(args: &[String]) -> Result<Command, String> {
    let mut dll_path: Option<PathBuf> = None;
    let mut namespace: Option<String> = None;
    let mut extensions_only = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(Command::Help(Some("inspect-dll".to_string()))),
            "--namespace" => {
                let val = next_value(args, &mut i, "--namespace")?;
                namespace = Some(val.to_string());
            }
            "--extensions-only" => extensions_only = true,
            other if other.starts_with("--namespace=") => {
                namespace = Some(other["--namespace=".len()..].to_string());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag '{other}' for `inspect-dll`"));
            }
            path => {
                if dll_path.is_some() {
                    return Err(format!(
                        "unexpected extra positional argument '{path}' for `inspect-dll`"
                    ));
                }
                dll_path = Some(PathBuf::from(path));
            }
        }
        i += 1;
    }

    let dll_path = dll_path.ok_or_else(|| "inspect-dll requires a <DLL_PATH>".to_string())?;

    Ok(Command::InspectDll(InspectDllArgs {
        dll_path,
        namespace,
        extensions_only,
    }))
}

fn parse_check_sema_args(args: &[String]) -> Result<Command, String> {
    let mut refs = Vec::new();
    let mut ref_dirs = Vec::new();
    let mut auto_refs = true;
    let mut var_hints = false;
    let mut check = false;
    let mut jobs = None;
    let mut filter = FileFilter::default();
    let mut verbosity = Verbosity::Normal;
    let mut paths = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(Command::Help(Some("check-sema".to_string()))),
            "--ref" => {
                let val = next_value(args, &mut i, "--ref")?;
                refs.push(PathBuf::from(val));
            }
            "--ref-dir" => {
                let val = next_value(args, &mut i, "--ref-dir")?;
                ref_dirs.push(PathBuf::from(val));
            }
            "--no-auto-refs" => auto_refs = false,
            "--var-hints" => var_hints = true,
            "--check" | "--verify-no-changes" => check = true,
            "-j" | "--jobs" => {
                let val = next_value(args, &mut i, arg)?;
                jobs = Some(parse_jobs_value(val)?);
            }
            "--include" => {
                let val = next_value(args, &mut i, "--include")?;
                filter.includes.push(val.to_string());
            }
            "--exclude" => {
                let val = next_value(args, &mut i, "--exclude")?;
                filter.excludes.push(val.to_string());
            }
            "-v" | "--verbosity" => {
                let val = next_value(args, &mut i, arg)?;
                verbosity = Verbosity::parse(val)?;
            }
            "--" => {
                for rest in &args[i + 1..] {
                    paths.push(PathBuf::from(rest));
                }
                break;
            }
            other if other.starts_with("--ref=") => {
                refs.push(PathBuf::from(&other["--ref=".len()..]));
            }
            other if other.starts_with("--ref-dir=") => {
                ref_dirs.push(PathBuf::from(&other["--ref-dir=".len()..]));
            }
            other if other.starts_with("--jobs=") => {
                jobs = Some(parse_jobs_value(&other["--jobs=".len()..])?);
            }
            other if other.starts_with("-j") && other.len() > 2 => {
                jobs = Some(parse_jobs_value(&other[2..])?);
            }
            other if other.starts_with("--include=") => {
                filter.includes.push(other["--include=".len()..].to_string());
            }
            other if other.starts_with("--exclude=") => {
                filter.excludes.push(other["--exclude=".len()..].to_string());
            }
            other if other.starts_with("--verbosity=") => {
                verbosity = Verbosity::parse(&other["--verbosity=".len()..])?;
            }
            other if other.starts_with("-v=") => {
                verbosity = Verbosity::parse(&other["-v=".len()..])?;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown flag '{other}' for `check-sema`"));
            }
            path => paths.push(PathBuf::from(path)),
        }
        i += 1;
    }

    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }

    Ok(Command::CheckSema(CheckSemaArgs {
        refs,
        ref_dirs,
        auto_refs,
        var_hints,
        check,
        jobs,
        filter,
        verbosity,
        paths,
    }))
}

fn parse_lsp_args(args: &[String]) -> Result<Command, String> {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Command::Help(Some("lsp".to_string()))),
            "--stdio" => {}
            "--clientProcessId" => {
                // Standard LSP client option passed by some editors; advance past the PID value.
                if i + 1 < args.len() {
                    i += 1;
                }
            }
            arg if arg.starts_with("--clientProcessId=") => {}
            other => return Err(format!("unknown argument '{other}' for `lsp`")),
        }
        i += 1;
    }
    Ok(Command::Lsp)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format_args(args: &[&str]) -> Result<FormatArgs, String> {
        match parse_args(args.iter().map(|a| (*a).to_string()).collect())? {
            Command::Format(f) => Ok(f),
            _ => Err("not a format command".to_string()),
        }
    }

    // Expectations from `dotnet format` (SDK 10.0.401).

    #[test]
    fn commands_and_workspace_position_follow_dotnet_format() {
        let f = format_args(&[]).unwrap();
        assert_eq!(f.command, FormatCommand::Root);
        assert!(f.implicit_workspace);
        // `dotnet format P.csproj whitespace`: the workspace may come first.
        let f = format_args(&["P.csproj", "whitespace", "--verify-no-changes"]).unwrap();
        assert_eq!(f.command, FormatCommand::Whitespace);
        assert_eq!(f.paths, vec![PathBuf::from("P.csproj")]);
        assert!(f.verify_no_changes);
        assert_eq!(format_args(&["style"]).unwrap().command, FormatCommand::Style);
        assert_eq!(format_args(&["analyzers"]).unwrap().command, FormatCommand::Analyzers);
        assert_eq!(format_args(&["format"]).unwrap().command, FormatCommand::Root);
    }

    #[test]
    fn option_values_follow_system_command_line() {
        let f = format_args(&["whitespace", "--include", "A.cs", "sub/D.cs", "--exclude=x", "--report:r.json"]).unwrap();
        assert_eq!(f.filter.includes, vec!["A.cs", "sub/D.cs"]);
        assert_eq!(f.filter.excludes, vec!["x"]);
        assert_eq!(f.report, Some(PathBuf::from("r.json")));
        // `--report` without a value: no report.
        assert_eq!(format_args(&["--report", "--verify-no-changes"]).unwrap().report, Some(PathBuf::new()));
        // `--binarylog` defaults to `format.binlog` and forces the extension.
        assert_eq!(format_args(&["--binarylog"]).unwrap().binarylog, Some(PathBuf::from("format.binlog")));
        assert_eq!(format_args(&["--binarylog", "b"]).unwrap().binarylog, Some(PathBuf::from("b.binlog")));
        assert_eq!(format_args(&["-v", "diag"]).unwrap().verbosity, Verbosity::Diagnostic);
        assert_eq!(format_args(&[]).unwrap().verbosity, Verbosity::Minimal);
    }

    #[test]
    fn errors_are_dotnet_formats() {
        assert_eq!(
            format_args(&["style", "--severity", "silent"]).unwrap_err(),
            "Argument 'silent' not recognized. Must be one of:\n\t'info'\n\t'warn'\n\t'error'\n\t'hidden'"
        );
        assert_eq!(
            format_args(&["whitespace", "-v", "loud"]).unwrap_err(),
            "Argument 'loud' not recognized. Must be one of:\n\t'q'\n\t'quiet'\n\t'm'\n\t'minimal'\n\t'n'\n\t'normal'\n\t'd'\n\t'detailed'\n\t'diag'\n\t'diagnostic'"
        );
        assert_eq!(
            format_args(&["whitespace", "--folder", "--no-restore"]).unwrap_err(),
            "Cannot specify the '--folder' option with '--no-restore'."
        );
        assert_eq!(
            format_args(&["whitespace", "--folder", "--binarylog", "x.binlog"]).unwrap_err(),
            "Cannot specify the '--folder' option when writing a binary log."
        );
        // An unknown option fills the free workspace argument (and fails as a workspace)...
        assert_eq!(format_args(&["whitespace", "--frobnicate"]).unwrap().paths, vec![PathBuf::from("--frobnicate")]);
        // ...and is an error once the workspace is given.
        assert_eq!(
            format_args(&["whitespace", "P.csproj", "--frobnicate"]).unwrap_err(),
            "Unrecognized command or argument '--frobnicate'."
        );
    }
}
