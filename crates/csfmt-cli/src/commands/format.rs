//! `csfmt [whitespace|format|style]` subcommand implementation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use csfmt_config::{AccessibilityModifierPreference, DiskConfigFs, EditorConfigCache, FormatOptions, Severity};
use csfmt_format::{
    FormatMode, format_razor_str, format_str_with_mode, is_generated_file_name, unified_diff,
};
use csfmt_lint::{
    LintConfig, LintDiagnostic, LintSeverity, lint_and_fix_with_options, lint_naming,
};
use csfmt_sema::{UnusedUsing, WorkspaceIndex};
use csfmt_syntax::LineIndex;

use crate::args::{FormatArgs, MinSeverity};
/// `Environment.NewLine`: what Roslyn writes in rewritten whitespace when `end_of_line` is
/// not configured.
const PLATFORM_NEWLINE: &str = if cfg!(windows) { "\r\n" } else { "\n" };

use crate::parallel::{catch_panic, effective_jobs, parallel_map};
use crate::source_io::{SourceText, encode, read_source, target_encoding, write_atomic};
use crate::util::{absolutize_for_config, discover_auto_refs, json_escape, load_assemblies};
use crate::walker::{DiscoveredFile, ProjectBuildFiles, discover_format_files, is_razor_file};

struct ReportChange {
    line_number: usize,
    char_number: usize,
    diagnostic_id: String,
    format_description: String,
}

struct FileFormatOutcome {
    path: PathBuf,
    abs_path: PathBuf,
    changed: bool,
    removed_usings: usize,
    skipped_auto_generated: bool,
    diff: Option<String>,
    config_sources: Vec<PathBuf>,
    naming_diagnostics: Vec<LintDiagnostic>,
    report_changes: Vec<ReportChange>,
    error: Option<String>,
    /// Set when the file was left untouched because it has syntax errors.
    syntax_error_skip: Option<String>,
    /// Set when the file has syntax errors and was formatted around them.
    syntax_error_note: Option<String>,
}

impl FileFormatOutcome {
    fn unchanged(path: &Path, abs_path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            abs_path: abs_path.to_path_buf(),
            changed: false,
            removed_usings: 0,
            skipped_auto_generated: false,
            diff: None,
            config_sources: Vec::new(),
            naming_diagnostics: Vec::new(),
            report_changes: Vec::new(),
            error: None,
            syntax_error_skip: None,
            syntax_error_note: None,
        }
    }
}

/// Per-run settings shared by every file worker.
struct FileSettings {
    mode: FormatMode,
    fix_naming: bool,
    severity_filter: Option<MinSeverity>,
    write_to_disk: bool,
    capture_diff: bool,
    capture_sources: bool,
    capture_report: bool,
    skip_syntax_errors: bool,
    include_generated: bool,
    remove_unused_usings: bool,
    diagnostics: Vec<String>,
    exclude_diagnostics: Vec<String>,
    define: Vec<String>,
}

struct WorkItem {
    file: DiscoveredFile,
    preloaded: Option<Result<SourceText, String>>,
    uri: String,
    /// The accessibility of the partial types of the file's project build (IDE0040).
    partial_types: Option<PartialTypeMap>,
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

pub fn run(args: FormatArgs) -> ExitCode {
    let mode = if args.code_style {
        FormatMode::CodeStyle
    } else if args.style {
        FormatMode::Style
    } else {
        FormatMode::Whitespace
    };

    if args.verbosity.is_diagnostic() {
        if args.no_restore {
            eprintln!("diagnostic: --no-restore acknowledged (native formatting requires no restore)");
        }
        if args.include_generated {
            eprintln!("diagnostic: --include-generated accepted (auto-generated headers are respected in standard pass)");
        }
    }

    if args.stdin {
        return run_stdin(&args, mode);
    }

    if args.implicit_workspace
        && !args.folder
        && let Err(msg) = ensure_workspace_in_current_dir()
    {
        eprintln!("error: {msg}");
        return ExitCode::from(1);
    }

    if let Some(log) = &args.binarylog
        && !args.verbosity.is_quiet()
    {
        eprintln!(
            "warning: --binarylog {} ignored: csfmt does not run MSBuild",
            log.display()
        );
    }

    let started = Instant::now();
    let scan = match discover_format_files(
        &args.paths,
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
            eprintln!("warning: {warning}");
        }
    } else if !scan.warnings.is_empty() && !args.verbosity.is_quiet() {
        eprintln!(
            "warning: Warnings were encountered while loading the workspace. Set the verbosity option to the 'diagnostic' level to log warnings."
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
    // Changes are collected for `--report` and to list them under `--verify-no-changes`.
    let capture_report = args.report.is_some() || args.verify_no_changes;
    let severity_filter = args.severity;

    // Thread-safe shared `.editorconfig` + `.globalconfig` cache across the worker pool.
    let config_cache = Arc::new(EditorConfigCache::new());

    // Unused usings are removed with `--remove-unused-usings`, or in style mode when
    // IDE0005 is enabled at or above the `--severity` threshold (like `dotnet format`).
    let ide0005_enabled = matches!(mode, FormatMode::Style | FormatMode::CodeStyle)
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
        fix_naming: args.fix_naming,
        severity_filter,
        write_to_disk,
        capture_diff,
        capture_sources,
        capture_report,
        skip_syntax_errors: args.skip_syntax_errors,
        include_generated: args.include_generated,
        remove_unused_usings: args.remove_unused_usings,
        diagnostics: args.diagnostics.clone(),
        exclude_diagnostics: args.exclude_diagnostics.clone(),
        define: args.define.clone(),
    };

    // Optional semantic index for unused using removal.
    let (work_items, sema_index): (Vec<WorkItem>, Option<Arc<WorkspaceIndex>>) =
        if args.remove_unused_usings || ide0005_enabled {
            let auto_dlls = if args.auto_refs {
                discover_auto_refs(&scan.discoveries, &args.paths, args.verbosity).dll_paths
            } else {
                Vec::new()
            };
            let loaded = match load_assemblies(
                &args.refs,
                &args.ref_dirs,
                &auto_dlls,
                jobs,
                args.verbosity,
            ) {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::from(1);
                }
            };

            let mut index = WorkspaceIndex::new();
            for meta in loaded.assemblies {
                index.add_assembly(meta);
            }
            if args.verbosity.is_detailed() && loaded.skipped_native_dlls > 0 {
                eprintln!(
                    "skipped {} non-CLI native DLL(s)",
                    loaded.skipped_native_dlls
                );
            }

            let read_results: Vec<Result<SourceText, String>> =
                parallel_map(&scan.files, jobs, |f| read_source(&f.path));

            let mut items = Vec::with_capacity(scan.files.len());
            for (file, res) in scan.files.into_iter().zip(read_results) {
                let uri = file.path.to_string_lossy().to_string();
                if !is_razor_file(&file.path)
                    && let Ok(ref src) = res
                {
                    index.add_source_file(uri.clone(), src.text.as_str());
                }
                items.push(WorkItem {
                    file,
                    preloaded: Some(res),
                    uri,
                    partial_types: None,
                });
            }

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
                    }
                })
                .collect();
            (items, None)
        };

    let mut work_items = work_items;
    if mode == FormatMode::CodeStyle {
        let files: Vec<DiscoveredFile> = work_items.iter().map(|i| i.file.clone()).collect();
        let maps = partial_type_maps(&files, jobs, &config_cache, &args);
        for item in &mut work_items {
            item.partial_types = item
                .file
                .project_build
                .as_ref()
                .and_then(|b| maps.get(&Arc::as_ptr(b)).cloned());
        }
    }

    let outcomes = parallel_map(&work_items, jobs, |item| {
        // A bug triggered by one file must not abort (or silently drop) the whole run.
        catch_panic(|| process_file(item, &settings, &config_cache, sema_index.as_deref()))
            .unwrap_or_else(|panic| {
                let mut outcome =
                    FileFormatOutcome::unchanged(&item.file.path, &absolutize_for_config(&item.file.path));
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
    let mut blocking_naming_violations = 0usize;
    let mut stdout = io::stdout().lock();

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

        if let Some(summary) = &outcome.syntax_error_note
            && !args.verbosity.is_quiet()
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

        if outcome.changed {
            changed_count += 1;
            if let Some(diff_text) = &outcome.diff
                && let Err(err) = stdout.write_all(diff_text.as_bytes())
            {
                eprintln!("error writing stdout: {err}");
                return ExitCode::from(1);
            }

            if args.verify_no_changes && !args.verbosity.is_quiet() {
                // Same shape as `dotnet format --verify-no-changes` (MSBuild diagnostics),
                // so CI problem matchers keep working.
                let shown = outcome.path.display();
                for change in &outcome.report_changes {
                    eprintln!(
                        "{shown}({},{}): error {}: {}",
                        change.line_number,
                        change.char_number,
                        change.diagnostic_id,
                        change.format_description
                    );
                }
                eprintln!("needs formatting: {shown}");
            } else if args.verbosity.is_detailed() {
                let verb = if write_to_disk {
                    "formatted"
                } else {
                    "would format"
                };
                if outcome.removed_usings > 0 {
                    eprintln!(
                        "{verb}: {} ({} config file(s), {} unused using(s) removed)",
                        outcome.path.display(),
                        outcome.config_sources.len(),
                        outcome.removed_usings
                    );
                } else {
                    eprintln!(
                        "{verb}: {} ({} config file(s))",
                        outcome.path.display(),
                        outcome.config_sources.len()
                    );
                }
            }
        } else if args.verbosity.is_detailed() {
            eprintln!("unchanged: {}", outcome.path.display());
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

        for diag in &outcome.naming_diagnostics {
            naming_violations += 1;
            if severity_filter.is_some()
                || matches!(diag.severity, LintSeverity::Warning | LintSeverity::Error)
            {
                blocking_naming_violations += 1;
            }
            if !args.verbosity.is_quiet() {
                eprintln!(
                    "{}:{}:{}: {} [{}] {}",
                    outcome.path.display(),
                    diag.line,
                    diag.column,
                    diag.severity,
                    diag.rule_id,
                    diag.message
                );
            }
        }
    }

    if let Some(report_arg) = &args.report {
        let report_path = resolve_report_path(report_arg);
        if let Err(err) = write_format_report(&report_path, &outcomes) {
            eprintln!("error: failed to write report {}: {err}", report_path.display());
            return ExitCode::from(1);
        }
        if args.verbosity.is_detailed() {
            eprintln!("report written to: {}", report_path.display());
        }
    }

    if args.verbosity.is_detailed() {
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

    if args.verify_no_changes && (changed_count > 0 || blocking_naming_violations > 0) {
        if !args.verbosity.is_quiet() {
            if changed_count > 0 {
                eprintln!("{changed_count} file(s) need formatting.");
            }
            if blocking_naming_violations > 0 {
                eprintln!("{blocking_naming_violations} naming diagnostic(s) found.");
            }
        }
        return ExitCode::from(2);
    }

    ExitCode::SUCCESS
}

fn run_stdin(args: &FormatArgs, mode: FormatMode) -> ExitCode {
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
        let auto_dlls = if args.auto_refs {
            let fallback = vec![resolve_target.clone()];
            discover_auto_refs(&[], &fallback, args.verbosity).dll_paths
        } else {
            Vec::new()
        };
        let loaded = match load_assemblies(
            &args.refs,
            &args.ref_dirs,
            &auto_dlls,
            jobs,
            args.verbosity,
        ) {
            Ok(l) => l,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::from(1);
            }
        };
        let mut index = WorkspaceIndex::new();
        for meta in loaded.assemblies {
            index.add_assembly(meta);
        }
        let uri = target_path.to_string_lossy().to_string();
        index.add_source_file(uri.clone(), input.as_str());
        index
            .remove_unused_usings(&uri)
            .map_or_else(|| input.clone(), |(updated, _)| updated)
    } else {
        input.clone()
    };

    let working = if !is_razor
        && matches!(mode, FormatMode::Style | FormatMode::CodeStyle)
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

    let result = if is_razor {
        format_razor_str(&working, &options, mode)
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
        && matches!(mode, FormatMode::Style | FormatMode::CodeStyle)
        && !result.skipped_auto_generated
        && !args.verbosity.is_quiet()
    {
        for diag in filter_naming_diags(lint_naming(&final_text, &options), args.severity) {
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

#[allow(clippy::too_many_arguments)]
fn process_file(
    item: &WorkItem,
    settings: &FileSettings,
    config_cache: &EditorConfigCache,
    sema_index: Option<&WorkspaceIndex>,
) -> FileFormatOutcome {
    let FileSettings {
        mode,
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

    let original = match &item.preloaded {
        Some(Ok(s)) => s.clone(),
        Some(Err(err)) => {
            return FileFormatOutcome {
                path: file.clone(),
                abs_path: abs,
                changed: false,
                removed_usings: 0,
                skipped_auto_generated: false,
                diff: None,
                config_sources: Vec::new(),
                naming_diagnostics: Vec::new(),
                report_changes: Vec::new(),
                error: Some(err.clone()),
                syntax_error_skip: None,
                syntax_error_note: None,
            };
        }
        None => match read_source(file) {
            Ok(s) => s,
            Err(err) => {
                let mut outcome = FileFormatOutcome::unchanged(file, &abs);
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
    options.rewritten_whitespace_newline = Some(PLATFORM_NEWLINE);
    if settings.include_generated {
        options.generated_code = Some(false);
    }

    // Generated code (Roslyn heuristics + `generated_code` in `.editorconfig`) is skipped
    // unless `--include-generated` is given, like `dotnet format`.
    let generated_by_config = options.generated_code == Some(true);
    if options.generated_code != Some(false) && (generated_by_config || is_generated_file_name(file)) {
        let mut outcome = FileFormatOutcome::unchanged(file, &abs);
        outcome.skipped_auto_generated = true;
        return outcome;
    }
    let remove_unused = settings.remove_unused_usings
        || (matches!(mode, FormatMode::Style | FormatMode::CodeStyle) && !options.is_rule_disabled("IDE0005", None));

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
    let mut renamed_naming_changes: Vec<ReportChange> = Vec::new();
    let working_source = if !is_razor
        && matches!(mode, FormatMode::Style | FormatMode::CodeStyle)
        && fix_naming
        && !has_auto_generated_header(&working_source)
    {
        let naming_cfg = naming_only_lint_config();
        let rename_res = lint_and_fix_with_options(&working_source, &naming_cfg, &options, true);
        if rename_res.applied_fixes > 0
            && let Some(renamed) = rename_res.fixed_source
        {
            if capture_report {
                for diag in &rename_res.diagnostics {
                    if let Some(fix) = &diag.fix {
                        renamed_naming_changes.push(ReportChange {
                            line_number: diag.line,
                            char_number: diag.column,
                            diagnostic_id: diag.rule_id.to_string(),
                            format_description: fix.description.clone(),
                        });
                    }
                }
            }
            renamed
        } else {
            working_source
        }
    } else {
        working_source
    };

    let result = if is_razor {
        format_razor_str(&working_source, &options, mode)
    } else {
        format_str_with_mode(&working_source, &options, mode)
    };

    let syntax_error_summary = result.syntax_errors.first().map(|first| {
        let (line, col) = LineIndex::new(&working_source).line_col_one_based(first.range.start);
        format!(
            "{} syntax error(s), first at {line}:{col}: {}",
            result.syntax_errors.len(),
            first.message
        )
    });
    if settings.skip_syntax_errors
        && let Some(summary) = syntax_error_summary
    {
        let mut outcome = FileFormatOutcome::unchanged(file, &abs);
        outcome.syntax_error_skip = Some(summary);
        return outcome;
    }

    if result.skipped_auto_generated {
        return FileFormatOutcome {
            path: file.clone(),
            abs_path: abs,
            changed: false,
            removed_usings: 0,
            skipped_auto_generated: true,
            diff: None,
            config_sources,
            naming_diagnostics: Vec::new(),
            report_changes: Vec::new(),
            error: None,
            syntax_error_skip: None,
            syntax_error_note: None,
        };
    }

    let mut final_text = result.formatted;
    // `dotnet format style` runs the analyzers of every target framework's project and
    // merges their fixes into the file: code only active for another framework is fixed
    // too (imports are organized for the first framework's document only).
    if mode == FormatMode::CodeStyle && !is_razor {
        let mut fixed_target_symbols = vec![options.preprocessor_symbols.clone().unwrap_or_default()];
        for (symbols, version) in &item.file.other_targets {
            let mut target_options = options.clone();
            let mut symbols = symbols.clone();
            for extra in &settings.define {
                if !symbols.contains(extra) {
                    symbols.push(extra.clone());
                }
            }
            target_options.fixed_target_symbols = fixed_target_symbols.clone();
            fixed_target_symbols.push(symbols.clone());
            target_options.preprocessor_symbols = Some(symbols);
            target_options.language_version = Some(*version);
            final_text = csfmt_format::apply_code_style_fixes(&final_text, &target_options);
        }
    }
    // `charset` may also require re-encoding an otherwise unchanged file.
    // `dotnet format style` has no charset formatter: the file keeps its encoding.
    let output_encoding = if mode == FormatMode::CodeStyle {
        original_encoding
    } else {
        target_encoding(original_encoding, options.charset)
    };
    let changed = final_text != original_source || output_encoding != original_encoding;

    let naming_diagnostics = if !is_razor && matches!(mode, FormatMode::Style | FormatMode::CodeStyle) {
        filter_naming_diags(lint_naming(&final_text, &options), severity_filter)
    } else {
        Vec::new()
    };

    let mut report_changes = Vec::new();
    if capture_report {
        for unused in &removed_using_items {
            report_changes.push(ReportChange {
                line_number: unused.line,
                char_number: unused.column,
                diagnostic_id: "IDE0005".to_string(),
                format_description: format!(
                    "Remove unnecessary using directive '{}'.",
                    unused.namespace
                ),
            });
        }

        report_changes.extend(renamed_naming_changes);

        if output_encoding != original_encoding {
            report_changes.push(ReportChange {
                line_number: 1,
                char_number: 1,
                diagnostic_id: "CHARSET".to_string(),
                format_description: "Fix file encoding.".to_string(),
            });
        }
        if result.changed {
            // Each change carries the `dotnet format` id (WHITESPACE, ENDOFLINE,
            // FINALNEWLINE, CHARSET, IMPORTS or the IDE rule) at its original position.
            let line_index = LineIndex::new(&working_source);
            for change in &result.changes {
                let (line_number, char_number) = line_index.line_col_one_based(change.offset);
                report_changes.push(ReportChange {
                    line_number,
                    char_number,
                    diagnostic_id: change.diagnostic_id.clone(),
                    format_description: change.description.clone(),
                });
            }
        }

        for diag in &naming_diagnostics {
            report_changes.push(ReportChange {
                line_number: diag.line,
                char_number: diag.column,
                diagnostic_id: diag.rule_id.to_string(),
                format_description: diag.message.clone(),
            });
        }
    }

    let diff = if capture_diff && changed {
        let display_path = file.to_string_lossy().replace('\\', "/");
        Some(unified_diff(&display_path, &original_source, &final_text))
    } else {
        None
    };

    if write_to_disk
        && changed
        && let Err(err) = write_atomic(file, &encode(&final_text, output_encoding))
    {
        return FileFormatOutcome {
            path: file.clone(),
            abs_path: abs,
            changed: true,
            removed_usings,
            skipped_auto_generated: false,
            diff,
            config_sources,
            naming_diagnostics,
            report_changes,
            error: Some(format!("failed to write: {err}")),
            syntax_error_skip: None,
            syntax_error_note: None,
        };
    }

    FileFormatOutcome {
        path: file.clone(),
        abs_path: abs,
        changed,
        removed_usings,
        skipped_auto_generated: false,
        diff,
        config_sources,
        naming_diagnostics,
        report_changes,
        error: None,
        syntax_error_skip: None,
        syntax_error_note: syntax_error_summary,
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
    match severity_filter {
        Some(min_sev) => diags
            .into_iter()
            .filter(|d| min_sev.matches_lint_severity(d.severity))
            .collect(),
        None => diags,
    }
}

fn resolve_report_path(raw: &Path) -> PathBuf {
    let raw_str = raw.to_string_lossy();
    let is_dir_hint = raw_str.ends_with('/')
        || raw_str.ends_with('\\')
        || raw.is_dir()
        || raw.extension().is_none();
    if is_dir_hint {
        raw.join("format-report.json")
    } else {
        raw.to_path_buf()
    }
}

fn write_format_report(report_path: &Path, outcomes: &[FileFormatOutcome]) -> io::Result<()> {
    if let Some(parent) = report_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut out = String::from("[");
    let mut first_file = true;

    for outcome in outcomes {
        if outcome.error.is_some() || outcome.report_changes.is_empty() {
            continue;
        }
        if !first_file {
            out.push(',');
        }
        first_file = false;

        let file_name = outcome
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let file_path = outcome.abs_path.to_string_lossy();

        out.push_str("\n  {\n");
        out.push_str(&format!(
            "    \"FileName\": \"{}\",\n",
            json_escape(file_name)
        ));
        out.push_str(&format!(
            "    \"FilePath\": \"{}\",\n",
            json_escape(&file_path)
        ));
        out.push_str("    \"FileChanges\": [");

        for (idx, change) in outcome.report_changes.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("\n      {\n");
            out.push_str(&format!("        \"LineNumber\": {},\n", change.line_number));
            out.push_str(&format!("        \"CharNumber\": {},\n", change.char_number));
            out.push_str(&format!(
                "        \"DiagnosticId\": \"{}\",\n",
                json_escape(&change.diagnostic_id)
            ));
            out.push_str(&format!(
                "        \"FormatDescription\": \"{}\"\n",
                json_escape(&change.format_description)
            ));
            out.push_str("      }");
        }

        out.push_str("\n    ]\n  }");
    }

    if !first_file {
        out.push('\n');
    }
    out.push_str("]\n");

    fs::write(report_path, out)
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
    options.style_fix_threshold = Some(match severity {
        Some(MinSeverity::Hidden) => Severity::Silent,
        Some(MinSeverity::Info) => Severity::Suggestion,
        Some(MinSeverity::Error) => Severity::Error,
        Some(MinSeverity::Warn) | None => Severity::Warning,
    });
    options.fix_only_diagnostics = diagnostics.to_vec();
    options.fix_excluded_diagnostics = exclude_diagnostics.to_vec();
}

/// Mirrors `dotnet format` when no workspace argument is given: the current directory
/// must contain exactly one solution or project file (use `--folder` otherwise).
fn ensure_workspace_in_current_dir() -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?;
    let entries = fs::read_dir(&cwd).map_err(|e| format!("cannot read {}: {e}", cwd.display()))?;
    let found = entries.flatten().any(|entry| {
        entry.path().is_file()
            && entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "sln" | "slnx" | "csproj"))
    });
    if found {
        Ok(())
    } else {
        Err(format!(
            "could not find a solution (.sln/.slnx) or project (.csproj) file in '{}'. \
             Pass a workspace path, a file, or use --folder to format a directory.",
            cwd.display()
        ))
    }
}
