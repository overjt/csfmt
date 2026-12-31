//! `csfmt [whitespace|format|style]` subcommand implementation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use csfmt_config::{
    AccessibilityModifierPreference, Charset, DiskConfigFs, EditorConfigCache, EndOfLine,
    ExpressionBodyPreference, FormatOptions, NamespaceDeclarationPreference, ProjectNames, Severity,
    UsingDirectivePlacement, WorkspaceDiscovery,
};
use csfmt_format::{
    APPLIED_CODE_STYLE_RULES, FormatMode, FormatResult, format_razor_str, format_str_with_mode, is_generated_file_name, unified_diff,
    whitespace_text_changes,
};
use csfmt_lint::{
    LintConfig, LintDiagnostic, LintSeverity, lint_and_fix_with_options, lint_naming,
};
use csfmt_sema::{UnusedUsing, WorkspaceIndex};
use csfmt_syntax::LineIndex;

use crate::args::{FormatArgs, FormatCommand, MinSeverity, Verbosity};
use crate::dotnet_fallback;
/// `Environment.NewLine`: what Roslyn writes in rewritten whitespace when `end_of_line` is
/// not configured.
const PLATFORM_NEWLINE: &str = if cfg!(windows) { "\r\n" } else { "\n" };

use crate::naming_projects::NamingProjects;
use crate::parallel::{catch_panic, effective_jobs, parallel_map};
use crate::source_io::{SourceText, encode, read_source, target_encoding, write_atomic};
use crate::util::{IndexOptions, absolutize_for_config, build_index, load_project_names};
use crate::walker::{DiscoveredFile, ProjectBuildFiles, discover_format_files, is_razor_file};
use crate::workspace;

/// The `dotnet format` formatters, in the order they run: each one that changes a document
/// adds an entry for it to the report, and every reported analyzer diagnostic adds its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Whitespace,
    FinalNewline,
    EndOfLine,
    Charset,
    Imports,
    Diagnostics,
}

/// One `FileChange` of the report, and the issue `dotnet format` logs for it.
#[derive(Debug, Clone)]
struct Issue {
    line: usize,
    column: usize,
    id: String,
    /// `error` for formatter changes, the diagnostic's severity for analyzer diagnostics.
    severity: &'static str,
    /// The logged message (`Fix whitespace formatting. Insert '\n'.`, or the diagnostic's).
    message: String,
    /// The report's `FormatDescription`.
    description: String,
}

impl Issue {
    fn formatter(line: usize, column: usize, id: &str, message: String) -> Self {
        Self {
            line,
            column,
            id: id.to_string(),
            severity: "error",
            description: message.clone(),
            message,
        }
    }

    fn diagnostic(line: usize, column: usize, id: &str, severity: &'static str, message: String) -> Self {
        Self {
            line,
            column,
            id: id.to_string(),
            severity,
            description: format!("{severity} {id}: {message}"),
            message,
        }
    }
}

struct FileFormatOutcome {
    path: PathBuf,
    /// The document's path as dotnet shows it (absolute, symbolic links kept).
    display_path: String,
    /// Its project's path (the workspace folder in folder mode).
    project_display: String,
    changed: bool,
    removed_usings: usize,
    skipped_auto_generated: bool,
    diff: Option<String>,
    config_sources: Vec<PathBuf>,
    naming_diagnostics: Vec<LintDiagnostic>,
    /// The report entries of this document, by formatter.
    entries: Vec<(Stage, Vec<Issue>)>,
    error: Option<String>,
    /// Set when the file was left untouched because it has syntax errors.
    syntax_error_skip: Option<String>,
    /// Set when the file has syntax errors and was formatted around them.
    syntax_error_note: Option<String>,
}

impl FileFormatOutcome {
    fn unchanged(path: &Path, display_path: String, project_display: String) -> Self {
        Self {
            path: path.to_path_buf(),
            display_path,
            project_display,
            changed: false,
            removed_usings: 0,
            skipped_auto_generated: false,
            diff: None,
            config_sources: Vec::new(),
            naming_diagnostics: Vec::new(),
            entries: Vec::new(),
            error: None,
            syntax_error_skip: None,
            syntax_error_note: None,
        }
    }
}

/// Per-run settings shared by every file worker.
struct FileSettings {
    mode: FormatMode,
    /// `dotnet format` without a subcommand: the whitespace formatters run first, then
    /// `mode` (the code-style analyzers).
    whitespace_first: bool,
    fix_naming: bool,
    severity_filter: Option<MinSeverity>,
    write_to_disk: bool,
    /// `--verify-no-changes`: whitespace changes are reported one by one, as dotnet does
    /// when it does not save.
    verify: bool,
    capture_diff: bool,
    capture_sources: bool,
    capture_report: bool,
    skip_syntax_errors: bool,
    include_generated: bool,
    remove_unused_usings: bool,
    diagnostics: Vec<String>,
    exclude_diagnostics: Vec<String>,
    define: Vec<String>,
    /// The project path shown for documents outside any project (folder mode).
    workspace_display: String,
    naming_projects: NamingProjects,
}

struct WorkItem {
    file: DiscoveredFile,
    preloaded: Option<Result<SourceText, String>>,
    uri: String,
    /// The accessibility of the partial types of the file's project build (IDE0040).
    partial_types: Option<PartialTypeMap>,
    /// What the file's project build declares and references (IDE0065), if the file needs it.
    project_names: Option<Arc<ProjectNames>>,
}

/// Partial type (qualified name with arities) -> the accessibility keywords a part states.
type PartialTypeMap = Arc<BTreeMap<String, String>>;

/// `csfmt style`: IDE0040's fix gives a partial type part without accessibility the
/// accessibility of the merged symbol, which another file of the project may state. Reads
/// the files of every project build that has a file IDE0040 adds accessibility to, before
/// any file is rewritten.
fn partial_type_maps(
    files: &[DiscoveredFile],
    jobs: usize,
    config_cache: &EditorConfigCache,
    args: &FormatArgs,
) -> HashMap<*const ProjectBuildFiles, PartialTypeMap> {
    let needed = parallel_map(files, jobs, |f| {
        let build = f.project_build.as_ref()?;
        let mut opts = config_cache.resolve_options_with_globals(
            &absolutize_for_config(&f.path),
            &f.global_configs,
            &DiskConfigFs,
        );
        configure_fix_options(&mut opts, args.severity, &args.diagnostics, &args.exclude_diagnostics);
        // Unset, the option has Roslyn's default (`for_non_interface_members`).
        let opts = opts.with_roslyn_style_defaults();
        let adds = matches!(
            opts.require_accessibility_modifiers,
            AccessibilityModifierPreference::Always | AccessibilityModifierPreference::ForNonInterfaceMembers
        ) && !opts.is_rule_disabled("IDE0040", Some("dotnet_style_require_accessibility_modifiers"));
        adds.then(|| Arc::clone(build))
    });
    let mut maps = HashMap::new();
    for build in needed.into_iter().flatten() {
        let key = Arc::as_ptr(&build);
        if maps.contains_key(&key) {
            continue;
        }
        let options = FormatOptions {
            preprocessor_symbols: Some(build.preprocessor_symbols.clone()),
            ..FormatOptions::default()
        };
        let declared = parallel_map(&build.files, jobs, |path| {
            read_source(path)
                .map(|src| csfmt_format::declared_partial_type_accessibilities(&src.text, &options))
                .unwrap_or_default()
        });
        let mut map = BTreeMap::new();
        for (name, keywords) in declared.into_iter().flatten() {
            map.entry(name).or_insert(keywords);
        }
        maps.insert(key, Arc::new(map));
    }
    maps
}

/// `csfmt style`: IDE0065's fix writes the full name of what a moved `using` names, which another
/// file, project or assembly may declare. For each of `files`, what its project build sees, if the
/// file has such a `using`; read before any file is rewritten.
fn project_names_of(
    files: &[DiscoveredFile],
    discoveries: &[WorkspaceDiscovery],
    jobs: usize,
    config_cache: &EditorConfigCache,
    args: &FormatArgs,
) -> Vec<Option<Arc<ProjectNames>>> {
    if !args.auto_refs {
        return vec![None; files.len()];
    }
    let needed = parallel_map(files, jobs, |f| {
        let build = f.project_build.as_ref()?;
        let mut opts = config_cache.resolve_options_with_globals(
            &absolutize_for_config(&f.path),
            &f.global_configs,
            &DiskConfigFs,
        );
        configure_fix_options(&mut opts, args.severity, &args.diagnostics, &args.exclude_diagnostics);
        // Unset, the option has Roslyn's default (`outside_namespace`).
        let mut opts = opts.with_roslyn_style_defaults();
        if opts.using_directive_placement == UsingDirectivePlacement::InsideNamespace
            || opts.is_rule_disabled("IDE0065", Some("csharp_using_directive_placement"))
        {
            return None;
        }
        opts.preprocessor_symbols = Some(build.preprocessor_symbols.iter().chain(&args.define).cloned().collect());
        opts.language_version = f.language_version;
        opts.suppressed_diagnostics = f.suppressed_diagnostics.clone();
        let source = read_source(&f.path).ok()?;
        csfmt_format::needs_project_names(&source.text, &opts).then(|| Arc::clone(build))
    });
    let mut loaded: HashMap<*const ProjectBuildFiles, Option<Arc<ProjectNames>>> = HashMap::new();
    let mut names_of = |file: &DiscoveredFile, build: Arc<ProjectBuildFiles>| {
        loaded
            .entry(Arc::as_ptr(&build))
            .or_insert_with(|| {
                let path = file.project_path.as_ref()?;
                let mut project = discoveries.iter().flat_map(|d| &d.projects).find(|p| &p.path == path)?.clone();
                // The document is fixed as this build compiles it, whatever the others reference.
                project.builds.retain(|b| b.preprocessor_symbols == build.preprocessor_symbols);
                load_project_names(project, &build.files, &build.preprocessor_symbols, jobs, args.verbosity).map(Arc::new)
            })
            .clone()
    };
    files.iter().zip(needed).map(|(file, build)| names_of(file, build?)).collect()
}

/// The csfmt format mode of a command, and whether the whitespace formatters run first.
fn pipeline(args: &FormatArgs) -> (FormatMode, bool) {
    match args.command {
        FormatCommand::Whitespace => (FormatMode::Whitespace, false),
        FormatCommand::Style | FormatCommand::Analyzers => (FormatMode::CodeStyle, false),
        FormatCommand::Root => (FormatMode::CodeStyle, true),
    }
}

/// Formats a Razor document's C# blocks; without a subcommand, the whitespace formatters run
/// first and the code-style fixes on their output, as for a C# document.
fn format_razor(source: &str, options: &FormatOptions, mode: FormatMode, whitespace_first: bool) -> FormatResult {
    if !whitespace_first {
        return format_razor_str(source, options, mode);
    }
    let ws = format_razor_str(source, options, FormatMode::Whitespace);
    if ws.skipped_auto_generated {
        return ws;
    }
    let mut style = format_razor_str(&ws.formatted, options, mode);
    style.changed = style.formatted != source;
    style
}

/// `dotnet format`'s log levels: without `-v`, only warnings and errors.
fn shows_information(args: &FormatArgs) -> bool {
    args.verbosity >= Verbosity::Normal
}

pub fn run(mut args: FormatArgs) -> ExitCode {
    if args.command == FormatCommand::Analyzers {
        if args.dotnet_fallback {
            let result = workspace::resolve(&args.paths, args.implicit_workspace, args.folder)
                .map_err(|err| err.to_string())
                .and_then(|w| dotnet_fallback::run_analyzers(&args, &w.paths));
            return match result {
                Ok(code) => ExitCode::from(code),
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::from(1)
                }
            };
        }
        eprintln!(
            "csfmt does not run third-party analyzers: pass --dotnet-fallback to run `dotnet format analyzers`. \
             The built-in IDE code-style rules run with `csfmt style` (and `csfmt` without a subcommand)."
        );
        return ExitCode::from(1);
    }
    let (mode, whitespace_first) = pipeline(&args);
    let started = Instant::now();

    if args.verbosity.is_diagnostic() {
        if args.no_restore {
            eprintln!("diagnostic: --no-restore acknowledged (native formatting requires no restore)");
        }
        if args.include_generated {
            eprintln!("diagnostic: --include-generated accepted (auto-generated headers are respected in standard pass)");
        }
    }

    if args.stdin {
        return run_stdin(&args, mode, whitespace_first);
    }

    // `--include -` / `--exclude -`: the list is read from standard input, one per line.
    if let Err(code) = read_filter_from_stdin(&mut args) {
        return code;
    }

    let workspace = match workspace::resolve(&args.paths, args.implicit_workspace, args.folder) {
        Ok(w) => w,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };

    // dotnet writes the MSBuild log silently; csfmt has none to write and says so in detail.
    if let Some(log) = &args.binarylog
        && args.verbosity.is_detailed()
    {
        println!("No binary log written to '{}': csfmt does not run MSBuild.", log.display());
    }

    let mut stdout = io::stdout().lock();
    if shows_information(&args) {
        let _ = writeln!(stdout, "Formatting code files in workspace '{}'.", workspace.display);
    }

    let scan = match discover_format_files(
        &workspace.paths,
        &args.filter,
        args.folder,
        args.include_razor,
    ) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };

    // Like `dotnet format`: projects that cannot be loaded are skipped with a warning, the
    // exit code does not change.
    if args.verbosity.is_diagnostic() {
        for warning in &scan.warnings {
            eprintln!("{warning}");
        }
    } else if !scan.warnings.is_empty() && !args.verbosity.is_quiet() {
        eprintln!(
            "Warnings were encountered while loading the workspace. Set the verbosity option to the 'diagnostic' level to log warnings."
        );
    }

    if args.verbosity.is_diagnostic() {
        for (kind, root) in &scan.workspaces {
            eprintln!("diagnostic: workspace {:?} -> {}", kind, root.display());
        }
        eprintln!(
            "diagnostic: discovered {} file(s) across {} project(s), {} globalconfig(s)",
            scan.files.len(),
            scan.projects_count,
            scan.global_configs.len()
        );
    }

    let jobs = effective_jobs(args.jobs);
    let write_to_disk = !args.verify_no_changes && !args.diff;
    let capture_diff = args.diff;
    let capture_sources = args.verbosity.is_detailed();
    // The issues are told apart in full (formatter stages, each target framework's
    // diagnostics) only when they are shown: `--report`, `--verify-no-changes`, `-v d`.
    // Otherwise the formatted files are still listed.
    let capture_report = args.verify_no_changes
        || args.report.as_ref().is_some_and(|r| !r.as_os_str().is_empty())
        || args.verbosity.is_detailed();
    let severity_filter = args.severity;

    // Thread-safe shared `.editorconfig` + `.globalconfig` cache across the worker pool.
    let config_cache = Arc::new(EditorConfigCache::new());

    // Unused usings are removed with `--remove-unused-usings`, or in style mode when
    // IDE0005 is enabled at or above the `--severity` threshold (like `dotnet format`).
    let ide0005_enabled = mode == FormatMode::CodeStyle
        && parallel_map(&scan.files, jobs, |f| {
            let mut opts = config_cache.resolve_options_with_globals(
                &absolutize_for_config(&f.path),
                &f.global_configs,
                &DiskConfigFs,
            );
            configure_fix_options(&mut opts, args.severity, &args.diagnostics, &args.exclude_diagnostics);
            !opts.is_rule_disabled("IDE0005", None)
        })
        .into_iter()
        .any(|enabled| enabled);

    let settings = FileSettings {
        mode,
        whitespace_first,
        fix_naming: args.fix_naming,
        severity_filter,
        write_to_disk,
        verify: args.verify_no_changes,
        capture_diff,
        capture_sources,
        capture_report,
        skip_syntax_errors: args.skip_syntax_errors,
        include_generated: args.include_generated,
        remove_unused_usings: args.remove_unused_usings,
        diagnostics: args.diagnostics.clone(),
        exclude_diagnostics: args.exclude_diagnostics.clone(),
        define: args.define.clone(),
        workspace_display: workspace.display.clone(),
        naming_projects: NamingProjects::new(jobs),
    };

    // Optional semantic index for unused using removal.
    let (work_items, sema_index): (Vec<WorkItem>, Option<Arc<WorkspaceIndex>>) =
        if args.remove_unused_usings || ide0005_enabled {
            let read_results: Vec<Result<SourceText, String>> =
                parallel_map(&scan.files, jobs, |f| read_source(&f.path));
            let sources = scan
                .files
                .iter()
                .zip(&read_results)
                .filter(|(file, _)| !is_razor_file(&file.path))
                .filter_map(|(file, res)| Some((file.path.clone(), res.as_ref().ok()?.text.clone())))
                .collect();
            let options = IndexOptions {
                refs: &args.refs,
                ref_dirs: &args.ref_dirs,
                auto_refs: args.auto_refs,
                jobs,
                verbosity: args.verbosity,
            };
            let (index, skipped_native_dlls) = match build_index(sources, &scan.discoveries, &options) {
                Ok(built) => built,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::from(1);
                }
            };
            if args.verbosity.is_detailed() && skipped_native_dlls > 0 {
                eprintln!("skipped {skipped_native_dlls} non-CLI native DLL(s)");
            }
            let items = scan
                .files
                .into_iter()
                .zip(read_results)
                .map(|(file, res)| WorkItem {
                    uri: file.path.to_string_lossy().to_string(),
                    file,
                    preloaded: Some(res),
                    partial_types: None,
                    project_names: None,
                })
                .collect();

            (items, Some(Arc::new(index)))
        } else {
            let items = scan
                .files
                .into_iter()
                .map(|file| {
                    let uri = file.path.to_string_lossy().to_string();
                    WorkItem {
                        file,
                        preloaded: None,
                        uri,
                        partial_types: None,
                        project_names: None,
                    }
                })
                .collect();
            (items, None)
        };

    let mut work_items = work_items;
    if mode == FormatMode::CodeStyle {
        let files: Vec<DiscoveredFile> = work_items.iter().map(|i| i.file.clone()).collect();
        let maps = partial_type_maps(&files, jobs, &config_cache, &args);
        let names = project_names_of(&files, &scan.discoveries, jobs, &config_cache, &args);
        for (item, names) in work_items.iter_mut().zip(names) {
            item.project_names = names;
            item.partial_types = item
                .file
                .project_build
                .as_ref()
                .and_then(|b| maps.get(&Arc::as_ptr(b)).cloned());
        }
    }

    // The enabled diagnostics csfmt does not fix: named at the end, or left to `dotnet format`
    // with `--dotnet-fallback`.
    let unfixed = if mode == FormatMode::CodeStyle {
        let analyzers = args.command == FormatCommand::Root;
        let per_file = parallel_map(&work_items, jobs, |item| {
            let mut opts = config_cache.resolve_options_with_globals(
                &absolutize_for_config(&item.file.path),
                &item.file.global_configs,
                &DiskConfigFs,
            );
            configure_fix_options(&mut opts, args.severity, &args.diagnostics, &args.exclude_diagnostics);
            opts.unapplied_enabled_diagnostics(APPLIED_CODE_STYLE_RULES, analyzers)
        });
        dotnet_fallback::Unfixed::from_ids(per_file.into_iter().flatten())
    } else {
        dotnet_fallback::Unfixed::default()
    };

    let outcomes = parallel_map(&work_items, jobs, |item| {
        // A bug triggered by one file must not abort (or silently drop) the whole run.
        catch_panic(|| process_file(item, &settings, &config_cache, sema_index.as_deref()))
            .unwrap_or_else(|panic| {
                let (display, project) = display_paths(&item.file, &settings);
                let mut outcome = FileFormatOutcome::unchanged(&item.file.path, display, project);
                outcome.error = Some(format!(
                    "internal error while formatting (file left unchanged): {panic}"
                ));
                outcome
            })
    });

    let mut changed_count = 0usize;
    let mut skipped_count = 0usize;
    let mut syntax_skipped_count = 0usize;
    let mut error_count = 0usize;
    let mut total_removed_usings = 0usize;
    let mut naming_violations = 0usize;

    for outcome in &outcomes {
        if let Some(err) = &outcome.error {
            error_count += 1;
            eprintln!("error: {}: {err}", outcome.path.display());
            continue;
        }

        if let Some(reason) = &outcome.syntax_error_skip {
            syntax_skipped_count += 1;
            if !args.verbosity.is_quiet() {
                eprintln!(
                    "warning: {}: not formatted, {reason} (--skip-syntax-errors)",
                    outcome.path.display()
                );
            }
            continue;
        }

        // dotnet formats around syntax errors silently.
        if let Some(summary) = &outcome.syntax_error_note
            && args.verbosity.is_detailed()
        {
            eprintln!(
                "warning: {}: {summary}; formatted around them (--skip-syntax-errors leaves such files untouched)",
                outcome.path.display()
            );
        }

        if outcome.skipped_auto_generated {
            skipped_count += 1;
            if args.verbosity.is_detailed() {
                eprintln!("skipped (auto-generated): {}", outcome.path.display());
            }
            continue;
        }

        total_removed_usings += outcome.removed_usings;
        naming_violations += outcome.naming_diagnostics.len();

        if outcome.changed {
            changed_count += 1;
            if let Some(diff_text) = &outcome.diff
                && let Err(err) = stdout.write_all(diff_text.as_bytes())
            {
                eprintln!("error writing stdout: {err}");
                return ExitCode::from(1);
            }
            if args.verbosity.is_diagnostic() {
                let verb = if write_to_disk { "formatted" } else { "would format" };
                eprintln!(
                    "{verb}: {} ({} config file(s), {} unused using(s) removed)",
                    outcome.path.display(),
                    outcome.config_sources.len(),
                    outcome.removed_usings
                );
            }
        }

        if args.verbosity.is_diagnostic() && !outcome.config_sources.is_empty() {
            let srcs: Vec<String> = outcome
                .config_sources
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            eprintln!(
                "diagnostic: {} configs=[{}]",
                outcome.path.display(),
                srcs.join(", ")
            );
        }
    }

    // The report's entries in dotnet's order: formatter by formatter, document by document;
    // then the analyzer diagnostics, one entry each.
    let mut entries: Vec<(&FileFormatOutcome, &[Issue])> = Vec::new();
    for stage in [
        Stage::Whitespace,
        Stage::FinalNewline,
        Stage::EndOfLine,
        Stage::Charset,
        Stage::Imports,
        Stage::Diagnostics,
    ] {
        for outcome in outcomes.iter().filter(|o| o.error.is_none() && o.syntax_error_skip.is_none()) {
            for (s, issues) in &outcome.entries {
                if *s != stage {
                    continue;
                }
                if stage == Stage::Diagnostics {
                    entries.extend(issues.iter().map(|i| (outcome, std::slice::from_ref(i))));
                } else {
                    entries.push((outcome, issues.as_slice()));
                }
            }
        }
    }

    // dotnet logs every change when it does not save (as errors), and at `-v detailed`
    // (as warnings).
    if args.verify_no_changes || args.verbosity == Verbosity::Detailed {
        let shown = args.verify_no_changes || !args.verbosity.is_quiet();
        for (outcome, issues) in &entries {
            for issue in issues.iter() {
                if shown {
                    eprintln!(
                        "{}({},{}): {} {}: {} [{}]",
                        outcome.display_path,
                        issue.line,
                        issue.column,
                        issue.severity,
                        issue.id,
                        issue.message,
                        outcome.project_display
                    );
                }
            }
        }
    }

    // The naming code fix cannot fix a whole solution: dotnet says so when it saves.
    if mode == FormatMode::CodeStyle
        && !args.verify_no_changes
        && !args.verbosity.is_quiet()
        && outcomes.iter().any(|o| !o.naming_diagnostics.is_empty())
    {
        eprintln!("Unable to fix IDE1006. Code fix NamingStyleCodeFixProvider doesn't support Fix All in Solution.");
    }

    let mut formatted_files: Vec<&str> = Vec::new();
    for (outcome, _) in &entries {
        if !formatted_files.contains(&outcome.display_path.as_str()) {
            formatted_files.push(&outcome.display_path);
        }
    }
    if shows_information(&args) {
        for path in &formatted_files {
            let _ = writeln!(stdout, "Formatted code file '{path}'.");
        }
    }

    if let Some(report_arg) = &args.report
        && error_count == 0
        && !report_arg.as_os_str().is_empty()
    {
        let report_path = resolve_report_path(report_arg);
        if shows_information(&args) {
            let _ = writeln!(stdout, "Writing formatting report to: '{}'.", report_path.display());
        }
        if let Err(err) = write_format_report(&report_path, &entries) {
            eprintln!("error: failed to write report {}: {err}", report_path.display());
            return ExitCode::from(1);
        }
    }

    if args.verbosity.is_detailed() {
        let _ = writeln!(
            stdout,
            "Formatted {} of {} files.",
            formatted_files.len(),
            outcomes.len()
        );
    }
    if shows_information(&args) {
        let _ = writeln!(stdout, "Format complete in {}ms.", started.elapsed().as_millis());
    }

    if args.verbosity.is_diagnostic() {
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let total_files = outcomes.len();
        eprintln!(
            "scanned {} file(s), {} changed, {} unused using(s) removed, {} naming diagnostic(s), {} generated skipped, {} with syntax errors skipped in {:.1} ms ({} thread(s), {} cached config dir(s))",
            total_files,
            changed_count,
            total_removed_usings,
            naming_violations,
            skipped_count,
            syntax_skipped_count,
            elapsed_ms,
            jobs.min(total_files.max(1)),
            config_cache.len()
        );
    }

    if error_count > 0 {
        return ExitCode::from(1);
    }

    // Like dotnet: under `--verify-no-changes`, exit 2 when any document was formatted or
    // got a diagnostic at or above the severity (even one without a fix).
    let code: u8 = if args.verify_no_changes && !formatted_files.is_empty() { 2 } else { 0 };

    if unfixed.is_empty() {
        return ExitCode::from(code);
    }
    if !args.dotnet_fallback || args.diff {
        if !args.verbosity.is_quiet() {
            eprintln!("{}", dotnet_fallback::warning(&unfixed, args.severity));
        }
        return ExitCode::from(code);
    }
    let report = args
        .report
        .as_ref()
        .filter(|r| !r.as_os_str().is_empty())
        .map(|r| resolve_report_path(r));
    match dotnet_fallback::run(&unfixed, &args, &workspace.paths, report.as_deref()) {
        Ok(dotnet_code) => ExitCode::from(code.max(dotnet_code)),
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(1)
        }
    }
}

/// `--include -` / `--exclude -` (or `/dev/stdin`): like dotnet, the paths are read from
/// standard input, one per line, when it is redirected.
fn read_filter_from_stdin(args: &mut FormatArgs) -> Result<(), ExitCode> {
    let is_marker = |list: &[String]| list.len() == 1 && matches!(list[0].as_str(), "-" | "/dev/stdin");
    let include = is_marker(&args.filter.includes);
    let exclude = is_marker(&args.filter.excludes);
    if !include && !exclude || io::stdin().is_terminal() {
        return Ok(());
    }
    if include && exclude {
        eprintln!(
            "Standard input markers ('/dev/stdin', '-') can only be used either with `--include` or `--exclude`, but not both."
        );
        return Err(ExitCode::from(2));
    }
    let mut text = String::new();
    let _ = io::stdin().read_to_string(&mut text);
    let lines: Vec<String> = text.lines().map(str::to_string).collect();
    if include {
        args.filter.includes = lines;
    } else {
        args.filter.excludes = lines;
    }
    Ok(())
}

/// A document's path and its project's path, as dotnet logs them.
fn display_paths(file: &DiscoveredFile, settings: &FileSettings) -> (String, String) {
    let display = lexical_absolute(&file.path);
    let project = file
        .project_path
        .as_deref()
        .map_or_else(|| settings.workspace_display.clone(), lexical_absolute);
    (display, project)
}

/// `path` made absolute without resolving symbolic links (MSBuild's full paths).
fn lexical_absolute(path: &Path) -> String {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| path.to_path_buf(), |cwd| cwd.join(path))
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().to_string()
}

fn run_stdin(args: &FormatArgs, mode: FormatMode, whitespace_first: bool) -> ExitCode {
    let mut input = String::new();
    if let Err(err) = io::stdin().read_to_string(&mut input) {
        eprintln!("error reading stdin: {err}");
        return ExitCode::from(1);
    }

    let target_path = args
        .assume_filename
        .clone()
        .unwrap_or_else(|| PathBuf::from("stdin.cs"));
    let is_razor = is_razor_file(&target_path);
    let resolve_target = absolutize_for_config(&target_path);
    let cache = EditorConfigCache::new();
    let mut options = cache.resolve_options(&resolve_target, &DiskConfigFs);
    configure_fix_options(&mut options, args.severity, &args.diagnostics, &args.exclude_diagnostics);
    options.preprocessor_symbols = Some(args.define.clone());
    options.rewritten_whitespace_newline = Some(PLATFORM_NEWLINE);
    if args.include_generated {
        options.generated_code = Some(false);
    }

    let working = if !is_razor && args.remove_unused_usings && !has_auto_generated_header(&input) {
        let jobs = effective_jobs(args.jobs);
        let options = IndexOptions {
            refs: &args.refs,
            ref_dirs: &args.ref_dirs,
            auto_refs: args.auto_refs,
            jobs,
            verbosity: args.verbosity,
        };
        let index = match build_index(vec![(resolve_target.clone(), input.clone())], &[], &options) {
            Ok((index, _)) => index,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::from(1);
            }
        };
        let uri = resolve_target.to_string_lossy().to_string();
        index
            .remove_unused_usings(&uri)
            .map_or_else(|| input.clone(), |(updated, _)| updated)
    } else {
        input.clone()
    };

    let working = if !is_razor
        && mode == FormatMode::CodeStyle
        && args.fix_naming
        && !has_auto_generated_header(&working)
    {
        let naming_cfg = naming_only_lint_config();
        let rename_res = lint_and_fix_with_options(&working, &naming_cfg, &options, true);
        if rename_res.applied_fixes > 0
            && let Some(renamed) = rename_res.fixed_source
        {
            renamed
        } else {
            working
        }
    } else {
        working
    };

    let working = if whitespace_first && !is_razor {
        let ws = format_str_with_mode(&working, &options, FormatMode::Whitespace);
        if ws.skipped_auto_generated { working } else { ws.formatted }
    } else {
        working
    };
    let result = if is_razor {
        format_razor(&working, &options, mode, whitespace_first)
    } else {
        format_str_with_mode(&working, &options, mode)
    };
    let final_text = if result.skipped_auto_generated {
        input.clone()
    } else {
        result.formatted
    };
    let changed = final_text != input;

    if !is_razor
        && mode == FormatMode::CodeStyle
        && !result.skipped_auto_generated
        && !args.verbosity.is_quiet()
    {
        for diag in filter_naming_diags(lint_naming(&final_text, &options, None), args.severity) {
            eprintln!(
                "{}:{}:{}: {} [{}] {}",
                target_path.display(),
                diag.line,
                diag.column,
                diag.severity,
                diag.rule_id,
                diag.message
            );
        }
    }

    if args.diff {
        if changed {
            let label = target_path.to_string_lossy();
            let diff_text = unified_diff(&label, &input, &final_text);
            if let Err(err) = io::stdout().write_all(diff_text.as_bytes()) {
                eprintln!("error writing stdout: {err}");
                return ExitCode::from(1);
            }
        }
        return if args.verify_no_changes && changed {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        };
    }

    if args.verify_no_changes {
        return if changed {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        };
    }

    if let Err(err) = io::stdout().write_all(final_text.as_bytes()) {
        eprintln!("error writing stdout: {err}");
        return ExitCode::from(1);
    }

    ExitCode::SUCCESS
}

fn process_file(
    item: &WorkItem,
    settings: &FileSettings,
    config_cache: &EditorConfigCache,
    sema_index: Option<&WorkspaceIndex>,
) -> FileFormatOutcome {
    let FileSettings {
        mode,
        whitespace_first,
        fix_naming,
        severity_filter,
        write_to_disk,
        capture_diff,
        capture_sources,
        capture_report,
        ..
    } = *settings;
    let file = &item.file.path;
    let is_razor = is_razor_file(file);
    let abs = absolutize_for_config(file);
    let (display_path, project_display) = display_paths(&item.file, settings);
    let unchanged = || FileFormatOutcome::unchanged(file, display_path.clone(), project_display.clone());

    let original = match &item.preloaded {
        Some(Ok(s)) => s.clone(),
        Some(Err(err)) => {
            let mut outcome = unchanged();
            outcome.error = Some(err.clone());
            return outcome;
        }
        None => match read_source(file) {
            Ok(s) => s,
            Err(err) => {
                let mut outcome = unchanged();
                outcome.error = Some(err);
                return outcome;
            }
        },
    };
    let original_encoding = original.encoding;
    let original_source = original.text;

    let fs_adapter = DiskConfigFs;
    let (options, config_sources) = if capture_sources {
        let resolved = config_cache.resolve_options_with_globals_and_sources(
            &abs,
            &item.file.global_configs,
            &fs_adapter,
        );
        (resolved.options, resolved.sources)
    } else {
        let opts = config_cache.resolve_options_with_globals(
            &abs,
            &item.file.global_configs,
            &fs_adapter,
        );
        (opts, Vec::new())
    };
    let mut options = options;
    configure_fix_options(
        &mut options,
        severity_filter,
        &settings.diagnostics,
        &settings.exclude_diagnostics,
    );
    // Like Roslyn, only the active `#if` branches (for the owning project's symbols) are
    // formatted; inactive branches are left untouched.
    let mut symbols = item.file.preprocessor_symbols.clone();
    for extra in &settings.define {
        if !symbols.contains(extra) {
            symbols.push(extra.clone());
        }
    }
    options.preprocessor_symbols = Some(symbols);
    options.language_version = item.file.language_version;
    options.suppressed_diagnostics = item.file.suppressed_diagnostics.clone();
    options.partial_type_accessibility = item.partial_types.clone();
    options.project_names = item.project_names.clone();
    options.rewritten_whitespace_newline = Some(PLATFORM_NEWLINE);
    if settings.include_generated {
        options.generated_code = Some(false);
    }

    // Generated code (Roslyn heuristics + `generated_code` in `.editorconfig`) is skipped
    // unless `--include-generated` is given, like `dotnet format`.
    let generated_by_config = options.generated_code == Some(true);
    if options.generated_code != Some(false) && (generated_by_config || is_generated_file_name(file)) {
        let mut outcome = unchanged();
        outcome.skipped_auto_generated = true;
        return outcome;
    }
    let style_like = mode == FormatMode::CodeStyle;
    // `--remove-unused-usings` and `--fix-naming` are csfmt's own: they stay in the project's files.
    let remove_unused = (settings.remove_unused_usings && !item.file.from_package) || (style_like && !options.is_rule_disabled("IDE0005", None));

    // Optional `--remove-unused-usings` pre-pass (only confident, non-auto-generated `.cs` files).
    let mut removed_usings = 0usize;
    let mut removed_using_items: Vec<UnusedUsing> = Vec::new();
    let working_source = if !is_razor
        && remove_unused
        && let Some(index) = sema_index
        && (options.generated_code == Some(false) || !has_auto_generated_header(&original_source))
    {
        if capture_report {
            removed_using_items = index
                .unused_usings(&item.uri)
                .into_iter()
                .filter(|u| u.confident)
                .collect();
        }
        match index.remove_unused_usings(&item.uri) {
            Some((updated, count)) => {
                removed_usings = count;
                updated
            }
            None => original_source.clone(),
        }
    } else {
        original_source.clone()
    };

    // Optional `--fix-naming` pre-pass in `style` mode: applies safe intra-file IDE1006 renames
    // while keeping all `CSL*` lint rules disabled.
    let mut renamed: Vec<Issue> = Vec::new();
    let working_source = if !is_razor
        && style_like
        && fix_naming
        && !item.file.from_package
        && !has_auto_generated_header(&working_source)
    {
        let naming_cfg = naming_only_lint_config();
        let rename_res = lint_and_fix_with_options(&working_source, &naming_cfg, &options, true);
        if rename_res.applied_fixes > 0
            && let Some(fixed) = rename_res.fixed_source
        {
            for diag in rename_res.diagnostics.iter().filter(|d| d.fix.is_some()) {
                renamed.push(Issue::diagnostic(
                    diag.line,
                    diag.column,
                    diag.rule_id,
                    lint_severity_word(diag.severity),
                    diag.message.clone(),
                ));
            }
            fixed
        } else {
            working_source
        }
    } else {
        working_source
    };

    // `dotnet format` without a subcommand: the whitespace formatters first, then the code
    // style analyzers on their output.
    let whitespace_result = (whitespace_first && !is_razor)
        .then(|| format_str_with_mode(&working_source, &options, FormatMode::Whitespace));
    let style_input = whitespace_result
        .as_ref()
        .filter(|r| !r.skipped_auto_generated)
        .map_or(working_source.as_str(), |r| r.formatted.as_str());
    let result = if is_razor {
        format_razor(style_input, &options, mode, whitespace_first)
    } else {
        format_str_with_mode(style_input, &options, mode)
    };

    let syntax_error_summary = result.syntax_errors.first().map(|first| {
        let (line, col) = LineIndex::new(style_input).line_col_one_based(first.range.start);
        format!(
            "{} syntax error(s), first at {line}:{col}: {}",
            result.syntax_errors.len(),
            first.message
        )
    });
    if settings.skip_syntax_errors
        && let Some(summary) = syntax_error_summary
    {
        let mut outcome = unchanged();
        outcome.syntax_error_skip = Some(summary);
        return outcome;
    }

    if result.skipped_auto_generated {
        let mut outcome = unchanged();
        outcome.skipped_auto_generated = true;
        outcome.config_sources = config_sources;
        return outcome;
    }

    let mut final_text = result.formatted;
    // `dotnet format style` runs the analyzers of every target framework's project and
    // merges their fixes into the file: code only active for another framework is fixed
    // too (imports are organized for the first framework's document only).
    if mode == FormatMode::CodeStyle && !is_razor {
        let mut fixed_target_symbols = vec![options.preprocessor_symbols.clone().unwrap_or_default()];
        for (symbols, version) in &item.file.other_targets {
            let mut target = target_options(&options, symbols, *version, &settings.define);
            let symbols = target.preprocessor_symbols.clone().unwrap_or_default();
            target.fixed_target_symbols = fixed_target_symbols.clone();
            fixed_target_symbols.push(symbols);
            final_text = csfmt_format::apply_code_style_fixes(&final_text, &target);
        }
    }
    // `charset` may also require re-encoding an otherwise unchanged file.
    // `dotnet format style` has no charset formatter: the file keeps its encoding.
    let output_encoding = if mode == FormatMode::CodeStyle && !whitespace_first {
        original_encoding
    } else {
        target_encoding(original_encoding, options.charset)
    };
    let changed = final_text != original_source || output_encoding != original_encoding;

    let naming_diagnostics = if !is_razor && style_like {
        let symbols = options.preprocessor_symbols.as_deref().unwrap_or_default();
        let project = settings.naming_projects.file(&item.file, symbols);
        filter_naming_diags(lint_naming(&final_text, &options, Some((file, &project))), severity_filter)
    } else {
        Vec::new()
    };

    let mut entries: Vec<(Stage, Vec<Issue>)> = Vec::new();
    {
        // The whitespace formatters: what `dotnet format whitespace` changes (their stages
        // are told apart only when the issues are shown).
        let whitespace_out = match (&whitespace_result, mode) {
            (Some(r), _) => Some(r.formatted.as_str()),
            (None, FormatMode::Whitespace) => Some(final_text.as_str()),
            _ => None,
        };
        if let Some(whitespace_out) = whitespace_out {
            let encoding_changed = output_encoding != original_encoding
                || working_source.starts_with('\u{feff}') != whitespace_out.starts_with('\u{feff}');
            if capture_report {
                entries.extend(whitespace_entries(
                    &working_source,
                    whitespace_out,
                    &options,
                    settings.verify,
                    encoding_changed,
                ));
            } else if encoding_changed || whitespace_out != working_source {
                // The document is formatted by the whitespace formatters (listed first).
                entries.push((
                    Stage::Whitespace,
                    vec![Issue::formatter(1, 1, "WHITESPACE", "Fix whitespace formatting.".to_string())],
                ));
            }
        }

        if mode == FormatMode::CodeStyle {
            let index = LineIndex::new(style_input);
            if result.changes.iter().any(|c| c.diagnostic_id == "IMPORTS") {
                entries.push((
                    Stage::Imports,
                    vec![Issue::formatter(1, 1, "IMPORTS", "Fix imports ordering.".to_string())],
                ));
            }
            let mut diagnostics: Vec<Issue> = std::mem::take(&mut renamed);
            for unused in &removed_using_items {
                diagnostics.push(Issue::diagnostic(
                    unused.line,
                    unused.column,
                    "IDE0005",
                    severity_word(options.effective_rule_severity("IDE0005", None)),
                    "Using directive is unnecessary.".to_string(),
                ));
            }
            let rule_diagnostics = |changes: &[csfmt_format::FormatChange], options: &FormatOptions, out: &mut Vec<Issue>| {
                let mut seen_namespace_fix = false;
                for change in changes.iter().filter(|c| c.diagnostic_id.starts_with("IDE")) {
                    let id = change.diagnostic_id.as_str();
                    // One diagnostic per document: its namespace declaration.
                    if matches!(id, "IDE0160" | "IDE0161") {
                        if seen_namespace_fix {
                            continue;
                        }
                        seen_namespace_fix = true;
                    }
                    let at = diagnostic_offset(id, style_input, change.offset);
                    let (line, column) = utf16_line_col(style_input, &index, at);
                    let (id, message) = diagnostic_message(id, &change.description, options, style_input, change.offset);
                    out.push(Issue::diagnostic(
                        line,
                        column,
                        id,
                        severity_word(options.effective_rule_severity(id, rule_option(id))),
                        message,
                    ));
                }
            };
            let naming_issues = |diags: &[LintDiagnostic], out: &mut Vec<Issue>| {
                for diag in diags {
                    out.push(Issue::diagnostic(
                        diag.line,
                        diag.column,
                        diag.rule_id,
                        lint_severity_word(diag.severity),
                        diag.message.clone(),
                    ));
                }
            };
            rule_diagnostics(&result.changes, &options, &mut diagnostics);
            naming_issues(&naming_diagnostics, &mut diagnostics);
            // dotnet loads a project per target framework, and each one's analyzers report
            // the diagnostics of the code it compiles.
            if !is_razor && capture_report {
                for (symbols, version) in &item.file.other_targets {
                    let target = target_options(&options, symbols, *version, &settings.define);
                    // (No target fixed anything when the merged fixes changed nothing.)
                    if final_text != style_input {
                        let target_result = format_str_with_mode(style_input, &target, FormatMode::CodeStyle);
                        rule_diagnostics(&target_result.changes, &target, &mut diagnostics);
                    }
                    let symbols = target.preprocessor_symbols.as_deref().unwrap_or_default();
                    let project = settings.naming_projects.file(&item.file, symbols);
                    let naming =
                        filter_naming_diags(lint_naming(&final_text, &target, Some((file, &project))), severity_filter);
                    naming_issues(&naming, &mut diagnostics);
                }
            }
            if !diagnostics.is_empty() {
                entries.push((Stage::Diagnostics, diagnostics));
            }
        }
        // A change no formatter accounted for (another target framework's fixes, a
        // `--remove-unused-usings` or `--fix-naming` pre-pass outside style) still makes the
        // document formatted.
        if changed && entries.is_empty() {
            let offset = original_source
                .bytes()
                .zip(final_text.bytes())
                .position(|(a, b)| a != b)
                .unwrap_or(original_source.len().min(final_text.len()));
            let (line, column) = utf16_line_col(&original_source, &LineIndex::new(&original_source), offset);
            let (stage, id, message) = if style_like {
                (Stage::Diagnostics, "STYLE", "Fix code style.")
            } else {
                (Stage::Whitespace, "WHITESPACE", "Fix whitespace formatting.")
            };
            entries.push((stage, vec![Issue::formatter(line, column, id, message.to_string())]));
        }
    }

    let diff = if capture_diff && changed {
        let display_path = file.to_string_lossy().replace('\\', "/");
        Some(unified_diff(&display_path, &original_source, &final_text))
    } else {
        None
    };

    let mut outcome = FileFormatOutcome {
        path: file.clone(),
        display_path,
        project_display,
        changed,
        removed_usings,
        skipped_auto_generated: false,
        diff,
        config_sources,
        naming_diagnostics,
        entries,
        error: None,
        syntax_error_skip: None,
        syntax_error_note: syntax_error_summary,
    };
    if write_to_disk
        && changed
        && let Err(err) = write_atomic(file, &encode(&final_text, output_encoding))
    {
        outcome.error = Some(format!("failed to write: {err}"));
    }
    outcome
}

/// The options of another target framework of the file's project.
fn target_options(
    options: &FormatOptions,
    symbols: &[String],
    version: u16,
    define: &[String],
) -> FormatOptions {
    let mut target = options.clone();
    let mut symbols = symbols.to_vec();
    for extra in define {
        if !symbols.contains(extra) {
            symbols.push(extra.clone());
        }
    }
    target.preprocessor_symbols = Some(symbols);
    target.language_version = Some(version);
    target
}

/// The report entries of dotnet's whitespace formatters for a document: `WhitespaceFormatter`
/// (Roslyn's formatter), then `FinalNewlineFormatter`, `EndOfLineFormatter` and
/// `CharsetFormatter`, each on the previous one's output.
///
/// When saving, the whitespace formatter's document is a new text, so its one change spans
/// the document (reported at 1,1 without details). Under `--verify-no-changes` it gives
/// Roslyn's changes one by one. The others always give theirs.
fn whitespace_entries(
    original: &str,
    formatted: &str,
    options: &FormatOptions,
    verify: bool,
    encoding_changed: bool,
) -> Vec<(Stage, Vec<Issue>)> {
    let before = original.strip_prefix('\u{feff}').unwrap_or(original);
    let after = formatted.strip_prefix('\u{feff}').unwrap_or(formatted);
    let mut entries = Vec::new();
    if before != after {
        let eol = match options.end_of_line {
            EndOfLine::Lf => Some("\n"),
            EndOfLine::CrLf => Some("\r\n"),
            EndOfLine::Cr => Some("\r"),
            EndOfLine::Preserve => None,
        };
        // csfmt applies the line endings and the final newline with the whitespace; take
        // Roslyn's formatter output alone, then replay dotnet's two formatters on it.
        let mut stages = None;
        if eol.is_some() || options.insert_final_newline.is_some() {
            let mut roslyn_only = options.clone();
            roslyn_only.end_of_line = EndOfLine::Preserve;
            roslyn_only.insert_final_newline = None;
            roslyn_only.charset = Charset::Preserve;
            if let Some(eol) = eol {
                roslyn_only.rewritten_whitespace_newline = Some(eol);
            }
            let t1 = format_str_with_mode(before, &roslyn_only, FormatMode::Whitespace).formatted;
            let t1 = t1.strip_prefix('\u{feff}').unwrap_or(&t1).to_string();
            let t2 = final_newline(&t1, options.insert_final_newline, eol.unwrap_or(PLATFORM_NEWLINE));
            let t3 = eol.map_or_else(|| t2.clone(), |eol| end_of_lines(&t2, eol).0);
            if t3 == after {
                stages = Some((t1, t2));
            }
        }
        let (t1, t2) = stages.unwrap_or_else(|| (after.to_string(), after.to_string()));

        if t1 != before {
            let issues = if verify {
                let index = LineIndex::new(before);
                let changes = whitespace_text_changes(before, &t1);
                let single = changes.len() == 1;
                changes
                    .into_iter()
                    .map(|(offset, old, new)| {
                        let (line, column) = utf16_line_col(before, &index, offset);
                        let detail = if single && new.encode_utf16().count() == t1.encode_utf16().count() {
                            String::new()
                        } else {
                            format!(" {}", change_message(&old, &new))
                        };
                        Issue::formatter(line, column, "WHITESPACE", format!("Fix whitespace formatting.{detail}"))
                    })
                    .collect()
            } else {
                vec![Issue::formatter(1, 1, "WHITESPACE", "Fix whitespace formatting.".to_string())]
            };
            entries.push((Stage::Whitespace, issues));
        }
        if t2 != t1 {
            let index = LineIndex::new(&t1);
            let common = t1.len().min(t2.len());
            let (line, column) = utf16_line_col(&t1, &index, common);
            let message = change_message(&t1[common..], &t2[common..]);
            entries.push((
                Stage::FinalNewline,
                vec![Issue::formatter(line, column, "FINALNEWLINE", format!("Fix final newline. {message}"))],
            ));
        }
        if let Some(eol) = eol
            && t2 != after
        {
            let index = LineIndex::new(&t2);
            let issues = end_of_lines(&t2, eol)
                .1
                .into_iter()
                .map(|(offset, old)| {
                    let (line, column) = utf16_line_col(&t2, &index, offset);
                    Issue::formatter(
                        line,
                        column,
                        "ENDOFLINE",
                        format!("Fix end of line marker. {}", change_message(old, eol)),
                    )
                })
                .collect();
            entries.push((Stage::EndOfLine, issues));
        }
    }
    if encoding_changed {
        entries.push((
            Stage::Charset,
            vec![Issue::formatter(1, 1, "CHARSET", "Fix file encoding.".to_string())],
        ));
    }
    entries
}

/// `FinalNewlineFormatter`: adds `newline` after a last line that has text, or removes the
/// line breaks that end the text.
fn final_newline(text: &str, insert: Option<bool>, newline: &str) -> String {
    let ends_with_break = text.ends_with(['\n', '\r']);
    match insert {
        Some(true) if !ends_with_break => format!("{text}{newline}"),
        Some(false) => text.trim_end_matches(['\n', '\r']).to_string(),
        _ => text.to_string(),
    }
}

/// `EndOfLineFormatter`: every line break becomes `eol`. Returns the text and the line
/// breaks it replaced (offset in `text`, old line break).
fn end_of_lines<'a>(text: &'a str, eol: &str) -> (String, Vec<(usize, &'a str)>) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut replaced = Vec::new();
    let mut last = 0;
    let mut i = 0;
    while i < bytes.len() {
        let len = match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => 2,
            b'\r' | b'\n' => 1,
            _ => {
                i += 1;
                continue;
            }
        };
        let old = &text[i..i + len];
        if old != eol {
            out.push_str(&text[last..i]);
            out.push_str(eol);
            last = i + len;
            replaced.push((i, old));
        }
        i += len;
    }
    out.push_str(&text[last..]);
    (out, replaced)
}

/// `DocumentFormatter.BuildChangeMessage`.
fn change_message(old: &str, new: &str) -> String {
    let escaped = new
        .replace(' ', "\\s")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    if new.is_empty() {
        format!("Delete {} characters.", old.encode_utf16().count())
    } else if old.is_empty() {
        format!("Insert '{escaped}'.")
    } else {
        format!("Replace {} characters with '{escaped}'.", old.encode_utf16().count())
    }
}

/// 1-based line and UTF-16 column (Roslyn's `LinePosition`) of a byte offset.
fn utf16_line_col(text: &str, index: &LineIndex, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let (line, col) = index.line_col_one_based(offset);
    let line_start = offset - (col - 1);
    let column = text
        .get(line_start..offset)
        .map_or(col, |s| s.encode_utf16().count() + 1);
    (line, column)
}

/// The `.editorconfig` option of a code-style rule (for its severity).
fn rule_option(id: &str) -> Option<&'static str> {
    Some(match id {
        "IDE0011" => "csharp_prefer_braces",
        "IDE0021" => "csharp_style_expression_bodied_constructors",
        "IDE0022" => "csharp_style_expression_bodied_methods",
        "IDE0023" | "IDE0024" => "csharp_style_expression_bodied_operators",
        "IDE0025" => "csharp_style_expression_bodied_properties",
        "IDE0026" => "csharp_style_expression_bodied_indexers",
        "IDE0027" => "csharp_style_expression_bodied_accessors",
        "IDE0053" => "csharp_style_expression_bodied_lambdas",
        "IDE0061" => "csharp_style_expression_bodied_local_functions",
        "IDE0036" => "csharp_preferred_modifier_order",
        "IDE0040" => "dotnet_style_require_accessibility_modifiers",
        "IDE0054" | "IDE0074" => "dotnet_style_prefer_compound_assignment",
        "IDE0063" => "csharp_prefer_simple_using_statement",
        "IDE0065" => "csharp_using_directive_placement",
        "IDE0160" | "IDE0161" => "csharp_style_namespace_declarations",
        "IDE0003" => "dotnet_style_qualification_for_field",
        _ => return None,
    })
}

/// The message of the diagnostic a code-style fix answers (Roslyn's resources), and its id.
fn diagnostic_message<'a>(
    id: &'a str,
    fallback: &str,
    options: &FormatOptions,
    source: &str,
    offset: usize,
) -> (&'a str, String) {
    let body = |kind: &str, pref: ExpressionBodyPreference| {
        if pref == ExpressionBodyPreference::False {
            format!("Use block body for {kind}")
        } else {
            format!("Use expression body for {kind}")
        }
    };
    let message = match id {
        "IDE0040" => {
            if options.require_accessibility_modifiers == AccessibilityModifierPreference::OmitIfDefault {
                "Accessibility modifiers unnecessary".to_string()
            } else {
                "Accessibility modifiers required".to_string()
            }
        }
        "IDE0036" => "Modifiers are not ordered".to_string(),
        "IDE0054" | "IDE0074" => "Use compound assignment".to_string(),
        "IDE0063" => "'using' statement can be simplified".to_string(),
        "IDE0005" => "Using directive is unnecessary.".to_string(),
        "IDE0160" | "IDE0161" => {
            return if options.namespace_declarations == NamespaceDeclarationPreference::BlockScoped {
                ("IDE0160", "Convert to block scoped namespace".to_string())
            } else {
                ("IDE0161", "Convert to file-scoped namespace".to_string())
            };
        }
        "IDE0065" => {
            if options.using_directive_placement == UsingDirectivePlacement::InsideNamespace {
                "Using directives must be placed inside of a namespace declaration".to_string()
            } else {
                "Using directives must be placed outside of a namespace declaration".to_string()
            }
        }
        "IDE0011" => format!("Add braces to '{}' statement.", statement_keyword_before(source, offset)),
        "IDE0021" => body("constructor", options.expression_bodied_constructors),
        "IDE0022" => body("method", options.expression_bodied_methods),
        "IDE0023" => body("conversion operator", options.expression_bodied_operators),
        "IDE0024" => body("operator", options.expression_bodied_operators),
        "IDE0025" => body("property", options.expression_bodied_properties),
        "IDE0026" => body("indexer", options.expression_bodied_indexers),
        "IDE0027" => body("accessor", options.expression_bodied_accessors),
        "IDE0061" => body("local function", options.expression_bodied_local_functions),
        _ => fallback.trim_end_matches('.').to_string(),
    };
    (id, message)
}

/// Where the analyzer reports the diagnostic a fix at `offset` answers: the declared name
/// (IDE0040, IDE0036), the namespace name (IDE0160, IDE0161), the statement keyword
/// (IDE0011); elsewhere the first token of the changed line.
fn diagnostic_offset(id: &str, source: &str, offset: usize) -> usize {
    let offset = offset.min(source.len());
    let skip_ws = |from: usize| {
        from + source[from..]
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(source.len() - from)
    };
    match id {
        "IDE0160" | "IDE0161" => {
            let mut from = 0;
            while let Some(at) = source[from..].find("namespace") {
                let at = from + at;
                let before_ok = at == 0 || source[..at].ends_with(['\n', '\r', ' ', '\t', '\u{feff}']);
                let after = &source[at + "namespace".len()..];
                if before_ok && after.starts_with(|c: char| c.is_whitespace()) {
                    return skip_ws(at + "namespace".len());
                }
                from = at + 1;
            }
            offset
        }
        "IDE0040" | "IDE0036" => declared_name_offset(source, skip_ws(offset)).unwrap_or(offset),
        "IDE0011" => statement_keyword_offset(source, offset).map_or(offset, |(at, _)| at),
        _ => skip_ws(offset),
    }
}

/// The name a member or type declaration starting at `start` declares: the last identifier
/// before its parameter list, type parameters, body, initializer or base list.
fn declared_name_offset(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut i = start;
    let mut last_identifier = None;
    let mut bracket_depth = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'[' if last_identifier.is_none() || bracket_depth > 0 => bracket_depth += 1,
            b']' if bracket_depth > 0 => bracket_depth -= 1,
            _ if bracket_depth > 0 => {}
            b'(' | b'{' | b';' | b'=' | b'<' | b'[' | b':' | b',' => return last_identifier,
            b'/' if bytes.get(i + 1).is_some_and(|n| *n == b'/' || *n == b'*') => return last_identifier,
            c if c == b'_' || c == b'@' || c.is_ascii_alphabetic() || c >= 0x80 => {
                let end = source[i..]
                    .find(|ch: char| !(ch == '_' || ch == '@' || ch.is_alphanumeric()))
                    .map_or(source.len(), |n| i + n);
                last_identifier = Some(i);
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    last_identifier
}

/// The statement keyword nearest before `offset` (IDE0011's message names it).
fn statement_keyword_before(source: &str, offset: usize) -> &'static str {
    statement_keyword_offset(source, offset).map_or("if", |(_, k)| k)
}

fn statement_keyword_offset(source: &str, offset: usize) -> Option<(usize, &'static str)> {
    const KEYWORDS: [&str; 9] = ["if", "else", "foreach", "for", "while", "do", "using", "lock", "fixed"];
    let head = &source[..offset.min(source.len())];
    let mut best: Option<(usize, &'static str)> = None;
    for keyword in KEYWORDS {
        let mut search = head;
        while let Some(at) = search.rfind(keyword) {
            let before_ok = at == 0 || !search[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
            let after = &head[at + keyword.len()..];
            let after_ok = !after.starts_with(|c: char| c.is_alphanumeric() || c == '_');
            if before_ok && after_ok {
                if best.is_none_or(|(b, _)| at > b) {
                    best = Some((at, keyword));
                }
                break;
            }
            search = &search[..at];
        }
    }
    best
}

fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Suggestion => "info",
        Severity::Silent | Severity::None => "hidden",
    }
}

fn lint_severity_word(severity: LintSeverity) -> &'static str {
    match severity {
        LintSeverity::Error => "error",
        LintSeverity::Warning => "warning",
        LintSeverity::Info => "info",
    }
}

fn naming_only_lint_config() -> LintConfig {
    let mut only = HashSet::new();
    only.insert("IDE1006".to_string());
    LintConfig {
        disabled_rules: HashSet::new(),
        enabled_only: Some(only),
    }
}

fn filter_naming_diags(
    diags: Vec<LintDiagnostic>,
    severity_filter: Option<MinSeverity>,
) -> Vec<LintDiagnostic> {
    // Like dotnet, only diagnostics at or above `--severity` (default `warn`) are reported.
    let min_sev = severity_filter.unwrap_or(MinSeverity::Warn);
    diags
        .into_iter()
        .filter(|d| min_sev.matches_lint_severity(d.severity))
        .collect()
}

/// `ReportWriter.GetReportFilePath`: a path ending in `.json` is the file, `.` is
/// `format-report.json` in the current directory, anything else a directory to put it in.
fn resolve_report_path(raw: &Path) -> PathBuf {
    let raw_str = raw.to_string_lossy();
    if raw_str.ends_with(".json") {
        raw.to_path_buf()
    } else if raw_str == "." {
        std::env::current_dir()
            .map_or_else(|_| PathBuf::from("format-report.json"), |cwd| cwd.join("format-report.json"))
    } else {
        raw.join("format-report.json")
    }
}

/// Writes the report like dotnet's `ReportWriter`: `System.Text.Json` with indentation, one
/// `FormattedFile` per entry (`DocumentId`, `FileName`, `FilePath`, `FileChanges`).
fn write_format_report(report_path: &Path, entries: &[(&FileFormatOutcome, &[Issue])]) -> io::Result<()> {
    if let Some(parent) = report_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut out = String::from("[");
    for (n, (outcome, issues)) in entries.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        let file_name = outcome
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        out.push_str("\n  {\n    \"DocumentId\": {\n      \"ProjectId\": {\n");
        out.push_str(&format!("        \"Id\": \"{}\"\n      }},\n", stable_guid(&outcome.project_display)));
        out.push_str(&format!("      \"Id\": \"{}\"\n    }},\n", stable_guid(&outcome.display_path)));
        out.push_str(&format!("    \"FileName\": \"{}\",\n", dotnet_json_escape(file_name)));
        out.push_str(&format!("    \"FilePath\": \"{}\",\n", dotnet_json_escape(&outcome.display_path)));
        out.push_str("    \"FileChanges\": [");
        for (idx, issue) in issues.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("\n      {\n");
            out.push_str(&format!("        \"LineNumber\": {},\n", issue.line));
            out.push_str(&format!("        \"CharNumber\": {},\n", issue.column));
            out.push_str(&format!("        \"DiagnosticId\": \"{}\",\n", dotnet_json_escape(&issue.id)));
            out.push_str(&format!(
                "        \"FormatDescription\": \"{}\"\n",
                dotnet_json_escape(&issue.description)
            ));
            out.push_str("      }");
        }
        out.push_str("\n    ]\n  }");
    }
    if !entries.is_empty() {
        out.push('\n');
    }
    out.push(']');

    fs::write(report_path, out)
}

/// A GUID derived from `key` (dotnet's `DocumentId`s are random per run; csfmt's are stable).
fn stable_guid(key: &str) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let half = |seed: u64| {
        let mut h = DefaultHasher::new();
        seed.hash(&mut h);
        key.hash(&mut h);
        h.finish()
    };
    let (a, b) = (half(0x6373_666d_7401), half(0x6373_666d_7402));
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        a >> 32,
        (a >> 16) & 0xffff,
        a & 0xfff,
        0x8000 | ((b >> 48) & 0x3fff),
        b & 0xffff_ffff_ffff
    )
}

/// `System.Text.Json`'s default escaping (`JavaScriptEncoder.Default`): HTML-sensitive
/// characters and everything outside printable ASCII become `\uXXXX`.
fn dotnet_json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' if !matches!(ch, '"' | '&' | '\'' | '+' | '<' | '>' | '`') => out.push(ch),
            _ => {
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04X}"));
                }
            }
        }
    }
    out
}

/// Fast leading-header check matching Roslyn's `<auto-generated>` / `<autogenerated>`
/// detection before running `--remove-unused-usings`.
fn has_auto_generated_header(source: &str) -> bool {
    let mut rest = source.strip_prefix('\u{feff}').unwrap_or(source);
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("//") {
            let line_end = after.find('\n').unwrap_or(after.len());
            let comment = &after[..line_end];
            let lower = comment.to_ascii_lowercase();
            if lower.contains("<auto-generated") || lower.contains("<autogenerated") {
                return true;
            }
            rest = &after[line_end..];
        } else if let Some(after) = rest.strip_prefix("/*") {
            let end = after.find("*/").map_or(after.len(), |i| i + 2);
            let comment = &after[..end];
            let lower = comment.to_ascii_lowercase();
            if lower.contains("<auto-generated") || lower.contains("<autogenerated") {
                return true;
            }
            rest = &after[end..];
        } else if let Some(after) = rest.strip_prefix('#') {
            let line_end = after.find('\n').unwrap_or(after.len());
            rest = &after[line_end..];
        } else {
            return false;
        }
    }
}

/// Applies the `--severity` threshold (default `warn`, like `dotnet format`) and the
/// `--diagnostics` / `--exclude-diagnostics` filters that decide which fixes run.
fn configure_fix_options(
    options: &mut FormatOptions,
    severity: Option<MinSeverity>,
    diagnostics: &[String],
    exclude_diagnostics: &[String],
) {
    options.style_fix_threshold = match severity {
        Some(MinSeverity::Hidden) => Severity::Silent,
        Some(MinSeverity::Info) => Severity::Suggestion,
        Some(MinSeverity::Error) => Severity::Error,
        Some(MinSeverity::Warn) | None => Severity::Warning,
    };
    options.fix_only_diagnostics = diagnostics.to_vec();
    options.fix_excluded_diagnostics = exclude_diagnostics.to_vec();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_messages_are_dotnet_formats() {
        // `DocumentFormatter.BuildChangeMessage`, as dotnet format (SDK 10.0.401) prints it.
        assert_eq!(change_message("   ", "\n    "), "Replace 3 characters with '\\n\\s\\s\\s\\s'.");
        assert_eq!(change_message("", "\t\r\n"), "Insert '\\t\\r\\n'.");
        assert_eq!(change_message("  ", ""), "Delete 2 characters.");
    }

    #[test]
    fn final_newline_and_end_of_line_replay_dotnet_formatters() {
        assert_eq!(final_newline("a\nb", Some(true), "\r\n"), "a\nb\r\n");
        assert_eq!(final_newline("a\n\n", Some(false), "\n"), "a");
        assert_eq!(final_newline("a", None, "\n"), "a");
        let (text, replaced) = end_of_lines("a\nb\r\nc\rd", "\r\n");
        assert_eq!(text, "a\r\nb\r\nc\r\nd");
        assert_eq!(replaced, vec![(1, "\n"), (6, "\r")]);
    }

    #[test]
    fn utf16_columns_like_roslyn() {
        let text = "// é😀x\nab";
        let index = LineIndex::new(text);
        // `x` is after 3 + 1 + 2 UTF-16 units.
        assert_eq!(utf16_line_col(text, &index, text.find('x').unwrap()), (1, 7));
        assert_eq!(utf16_line_col(text, &index, text.find('b').unwrap()), (2, 2));
    }

    #[test]
    fn report_json_escapes_like_system_text_json() {
        assert_eq!(
            dotnet_json_escape("Insert '\\s'. <a & \"b\"> +`é😀\n"),
            "Insert \\u0027\\\\s\\u0027. \\u003Ca \\u0026 \\u0022b\\u0022\\u003E \\u002B\\u0060\\u00E9\\uD83D\\uDE00\\n"
        );
    }

    #[test]
    fn report_paths_follow_report_writer() {
        assert_eq!(resolve_report_path(Path::new("out/r.json")), PathBuf::from("out/r.json"));
        assert_eq!(resolve_report_path(Path::new("out")), PathBuf::from("out/format-report.json"));
        assert!(resolve_report_path(Path::new(".")).ends_with("format-report.json"));
    }

    #[test]
    fn report_has_dotnet_layout() {
        let dir = std::env::temp_dir().join(format!("csfmt-report-{}", std::process::id()));
        let path = dir.join("r.json");
        let mut outcome = FileFormatOutcome::unchanged(Path::new("A.cs"), "/w/A.cs".to_string(), "/w/P.csproj".to_string());
        outcome.changed = true;
        let issues = vec![Issue::formatter(1, 1, "WHITESPACE", "Fix whitespace formatting.".to_string())];
        write_format_report(&path, &[(&outcome, &issues)]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let guid = |key: &str| stable_guid(key);
        assert_eq!(
            text,
            format!(
                "[\n  {{\n    \"DocumentId\": {{\n      \"ProjectId\": {{\n        \"Id\": \"{}\"\n      }},\n      \"Id\": \"{}\"\n    }},\n    \"FileName\": \"A.cs\",\n    \"FilePath\": \"/w/A.cs\",\n    \"FileChanges\": [\n      {{\n        \"LineNumber\": 1,\n        \"CharNumber\": 1,\n        \"DiagnosticId\": \"WHITESPACE\",\n        \"FormatDescription\": \"Fix whitespace formatting.\"\n      }}\n    ]\n  }}\n]",
                guid("/w/P.csproj"),
                guid("/w/A.cs")
            )
        );
        assert_eq!(guid("x").len(), 36);
        assert_eq!(&guid("x")[14..15], "4");
    }

    #[test]
    fn diagnostics_are_located_like_the_analyzers() {
        let source = "namespace N\n{\n    class C   {\n  int M()   { return 1; }\n    }\n}\n";
        // dotnet format style: IDE0161 at (1,11), IDE0040 at (3,11) and (4,7).
        assert_eq!(diagnostic_offset("IDE0161", source, 0), 10);
        let line3 = source.find("class").unwrap();
        assert_eq!(diagnostic_offset("IDE0040", source, line3), source.find("C   {").unwrap());
        let line4 = source.find("int").unwrap();
        assert_eq!(diagnostic_offset("IDE0040", source, line4), source.find("M()").unwrap());
        assert_eq!(statement_keyword_before("if (a) b(); else c();", 17), "else");
    }
}
