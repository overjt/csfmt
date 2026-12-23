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
            _ => Err(format!(
                "invalid verbosity '{value}' (expected q|quiet, m|minimal, n|normal, d|detailed, or diag|diagnostic)"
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
        match value.to_ascii_lowercase().as_str() {
            "hidden" | "silent" => Ok(Self::Hidden),
            "info" | "suggestion" => Ok(Self::Info),
            "warn" | "warning" => Ok(Self::Warn),
            "error" => Ok(Self::Error),
            _ => Err(format!(
                "invalid severity '{value}' (expected hidden, info, warn, or error)"
            )),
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

#[derive(Debug, Clone)]
pub struct FormatArgs {
    pub verify_no_changes: bool,
    pub diff: bool,
    pub style: bool,
    /// `csfmt style`: only what `dotnet format style` does (no whitespace formatting).
    pub code_style: bool,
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
        return parse_format_args(&[], false);
    };

    match first.as_str() {
        "-h" | "--help" => Ok(Command::Help(None)),
        "-V" | "--version" => Ok(Command::Version),
        "help" => Ok(Command::Help(raw.get(1).cloned())),
        "whitespace" => parse_format_args(&raw[1..], false),
        // `csfmt format` / bare `csfmt` mirror `dotnet format`: whitespace + code style.
        "format" => parse_format_args(&raw[1..], true),
        "style" => parse_format_args(&raw[1..], true).map(|cmd| match cmd {
            Command::Format(mut args) => {
                args.code_style = true;
                Command::Format(args)
            }
            other => other,
        }),
        "analyzers" => Err(
            "`analyzers` is not supported: csfmt does not execute Roslyn analyzers (CA*, \
             third-party NuGet analyzers). Built-in IDE code-style rules run with `csfmt style`; \
             keep `dotnet format analyzers` or `dotnet build` for analyzer diagnostics."
                .to_string(),
        ),
        "lint" => parse_lint_args(&raw[1..]),
        "parse-check" => parse_parse_check_args(&raw[1..]),
        "inspect-dll" => parse_inspect_dll_args(&raw[1..]),
        "check-sema" => parse_check_sema_args(&raw[1..]),
        "lsp" => parse_lsp_args(&raw[1..]),
        _ => parse_format_args(&raw, true),
    }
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

fn parse_format_args(args: &[String], default_style: bool) -> Result<Command, String> {
    let mut verify_no_changes = false;
    let mut diff = false;
    let mut style = default_style;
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
    let mut verbosity = Verbosity::Normal;
    let mut paths = Vec::new();
    let mut skip_syntax_errors = false;
    let mut diagnostics = Vec::new();
    let mut exclude_diagnostics = Vec::new();
    let mut binarylog = None;
    let mut define = Vec::new();

    let help_topic = if default_style { "style" } else { "format" };

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(Command::Help(Some(help_topic.to_string()))),
            "-V" | "--version" => return Ok(Command::Version),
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
                let val = next_value(args, &mut i, arg)?;
                binarylog = Some(PathBuf::from(val));
            }
            "--severity" => {
                let val = next_value(args, &mut i, "--severity")?;
                severity = Some(MinSeverity::parse(val)?);
            }
            "--report" => {
                let val = next_value(args, &mut i, "--report")?;
                report = Some(PathBuf::from(val));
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
                verbosity = Verbosity::parse(val)?;
            }
            "--" => {
                for rest in &args[i + 1..] {
                    paths.push(PathBuf::from(rest));
                }
                break;
            }
            other if other.starts_with("--diagnostics=") => {
                push_diagnostic_ids(&mut diagnostics, &[other["--diagnostics=".len()..].to_string()]);
            }
            other if other.starts_with("--exclude-diagnostics=") => {
                push_diagnostic_ids(
                    &mut exclude_diagnostics,
                    &[other["--exclude-diagnostics=".len()..].to_string()],
                );
            }
            other if other.starts_with("--define=") => {
                push_symbols(&mut define, &other["--define=".len()..]);
            }
            other if other.starts_with("--binarylog=") => {
                binarylog = Some(PathBuf::from(&other["--binarylog=".len()..]));
            }
            other if other.starts_with("--severity=") => {
                severity = Some(MinSeverity::parse(&other["--severity=".len()..])?);
            }
            other if other.starts_with("--report=") => {
                report = Some(PathBuf::from(&other["--report=".len()..]));
            }
            other if other.starts_with("--ref=") => {
                refs.push(PathBuf::from(&other["--ref=".len()..]));
            }
            other if other.starts_with("--ref-dir=") => {
                ref_dirs.push(PathBuf::from(&other["--ref-dir=".len()..]));
            }
            other if other.starts_with("--assume-filename=") => {
                assume_filename = Some(PathBuf::from(&other["--assume-filename=".len()..]));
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
                return Err(format!("unknown flag '{other}'"));
            }
            path => paths.push(PathBuf::from(path)),
        }
        i += 1;
    }

    let implicit_workspace = !stdin && paths.is_empty();
    if implicit_workspace {
        paths.push(PathBuf::from("."));
    }

    Ok(Command::Format(FormatArgs {
        verify_no_changes,
        diff,
        style,
        code_style: false,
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
        verbosity,
        paths,
        skip_syntax_errors,
        diagnostics,
        exclude_diagnostics,
        binarylog,
        implicit_workspace,
        define,
    }))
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
