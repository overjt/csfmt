//! `csfmt lint` subcommand implementation (CSL001–CSL015 + `.editorconfig` `IDE1006`).

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use csfmt_config::{DiskConfigFs, EditorConfigCache};
use csfmt_lint::{
    LintConfig, LintDiagnostic, LintSeverity, all_rules, lint_and_fix, lint_and_fix_with_options,
    lint_str, lint_str_with_options,
};

use crate::args::{LintArgs, LintOutputFormat};
use crate::parallel::{catch_panic, effective_jobs, parallel_map};
use crate::source_io::{encode, read_source, write_atomic};
use crate::util::{absolutize_for_config, json_escape};
use crate::walker::{DiscoveredFile, discover_workspace_files};

struct FileLintOutcome {
    path: PathBuf,
    diagnostics: Vec<LintDiagnostic>,
    applied_fixes: usize,
    error: Option<String>,
}

pub fn run(args: LintArgs) -> ExitCode {
    if args.list_rules {
        print_rules(args.format);
        return ExitCode::SUCCESS;
    }

    let started = Instant::now();
    let scan = match discover_workspace_files(&args.paths, &args.filter, args.folder) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };

    let mut disabled_rules = args.disable.iter().cloned().collect::<HashSet<_>>();
    if args.no_naming {
        disabled_rules.insert("IDE1006".to_string());
    }

    let config = LintConfig {
        disabled_rules,
        enabled_only: if args.only.is_empty() {
            None
        } else {
            Some(args.only.iter().cloned().collect::<HashSet<_>>())
        },
    };

    let jobs = effective_jobs(args.jobs);
    let apply_fix = args.fix || args.fix_naming;
    let fix_naming = args.fix_naming;
    let no_naming = args.no_naming;
    let config_cache = Arc::new(EditorConfigCache::new());

    let outcomes = parallel_map(&scan.files, jobs, |file| {
        let cache_ref = Arc::clone(&config_cache);
        catch_panic(|| lint_file(file, &config, &cache_ref, apply_fix, fix_naming, no_naming))
            .unwrap_or_else(|panic| FileLintOutcome {
                path: file.path.clone(),
                diagnostics: Vec::new(),
                applied_fixes: 0,
                error: Some(format!("internal error while linting (file left unchanged): {panic}")),
            })
    });

    let mut io_errors = 0usize;
    let mut total_diagnostics = 0usize;
    let mut error_count = 0usize;
    let mut warning_count = 0usize;
    let mut info_count = 0usize;
    let mut total_applied_fixes = 0usize;

    for outcome in &outcomes {
        if let Some(err) = &outcome.error {
            io_errors += 1;
            eprintln!("error: {}: {err}", outcome.path.display());
            continue;
        }
        total_applied_fixes += outcome.applied_fixes;
        for diag in &outcome.diagnostics {
            total_diagnostics += 1;
            match diag.severity {
                LintSeverity::Error => error_count += 1,
                LintSeverity::Warning => warning_count += 1,
                LintSeverity::Info => info_count += 1,
            }
        }
    }

    match args.format {
        LintOutputFormat::Text => {
            for outcome in &outcomes {
                if outcome.error.is_some() {
                    continue;
                }
                for diag in &outcome.diagnostics {
                    println!(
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
            if !args.verbosity.is_quiet() {
                let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
                if args.verbosity.is_detailed() {
                    eprintln!(
                        "linted {} file(s) in {:.1} ms ({} thread(s)): {} error(s), {} warning(s), {} info, {} fix(es) applied",
                        scan.files.len(),
                        elapsed_ms,
                        jobs.min(scan.files.len().max(1)),
                        error_count,
                        warning_count,
                        info_count,
                        total_applied_fixes
                    );
                } else if total_diagnostics > 0 || total_applied_fixes > 0 {
                    eprintln!(
                        "{} file(s) linted: {} error(s), {} warning(s), {} info ({} fix(es) applied)",
                        scan.files.len(),
                        error_count,
                        warning_count,
                        info_count,
                        total_applied_fixes
                    );
                }
            }
        }
        LintOutputFormat::Json => {
            print_json_report(
                scan.files.len(),
                total_applied_fixes,
                error_count,
                warning_count,
                info_count,
                &outcomes,
            );
        }
    }

    if io_errors > 0 {
        return ExitCode::from(1);
    }

    if (args.check && total_diagnostics > 0) || error_count > 0 || warning_count > 0 {
        return ExitCode::from(2);
    }

    ExitCode::SUCCESS
}

fn lint_file(
    file: &DiscoveredFile,
    config: &LintConfig,
    config_cache: &EditorConfigCache,
    apply_fix: bool,
    fix_naming: bool,
    no_naming: bool,
) -> FileLintOutcome {
    let (source, encoding) = match read_source(&file.path) {
        Ok(s) => (s.text, s.encoding),
        Err(err) => {
            return FileLintOutcome {
                path: file.path.clone(),
                diagnostics: Vec::new(),
                applied_fixes: 0,
                error: Some(err),
            };
        }
    };

    let format_opts = if !no_naming && config.is_rule_enabled("IDE1006") {
        let abs = absolutize_for_config(&file.path);
        Some(config_cache.resolve_options_with_globals(&abs, &file.global_configs, &DiskConfigFs))
    } else {
        None
    };

    if apply_fix {
        let result = match &format_opts {
            Some(opts) => lint_and_fix_with_options(&source, config, opts, fix_naming),
            None => lint_and_fix(&source, config),
        };
        if result.applied_fixes > 0
            && let Some(fixed) = result.fixed_source
        {
            if let Err(err) = write_atomic(&file.path, &encode(&fixed, encoding)) {
                return FileLintOutcome {
                    path: file.path.clone(),
                    diagnostics: result.diagnostics,
                    applied_fixes: 0,
                    error: Some(format!("failed to write fix: {err}")),
                };
            }
            let remaining = match &format_opts {
                Some(opts) => lint_str_with_options(&fixed, config, opts),
                None => lint_str(&fixed, config),
            };
            return FileLintOutcome {
                path: file.path.clone(),
                diagnostics: remaining,
                applied_fixes: result.applied_fixes,
                error: None,
            };
        }

        return FileLintOutcome {
            path: file.path.clone(),
            diagnostics: result.diagnostics,
            applied_fixes: 0,
            error: None,
        };
    }

    let diagnostics = match &format_opts {
        Some(opts) => lint_str_with_options(&source, config, opts),
        None => lint_str(&source, config),
    };
    FileLintOutcome {
        path: file.path.clone(),
        diagnostics,
        applied_fixes: 0,
        error: None,
    }
}

fn print_rules(format: LintOutputFormat) {
    let rules = all_rules();
    match format {
        LintOutputFormat::Text => {
            println!(
                "{:<8} {:<38} {:<9} {:<7} SUMMARY",
                "ID", "NAME", "SEVERITY", "FIXABLE"
            );
            println!("{}", "-".repeat(100));
            for rule in rules {
                let fixable = if rule.has_fix { "yes" } else { "no" };
                println!(
                    "{:<8} {:<38} {:<9} {:<7} {}",
                    rule.id,
                    rule.name,
                    rule.default_severity.to_string(),
                    fixable,
                    rule.summary
                );
            }
        }
        LintOutputFormat::Json => {
            let mut out = String::from("[\n");
            for (idx, rule) in rules.iter().enumerate() {
                if idx > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&format!(
                    "  {{\"id\":\"{}\",\"name\":\"{}\",\"severity\":\"{}\",\"has_fix\":{},\"summary\":\"{}\"}}",
                    json_escape(rule.id),
                    json_escape(rule.name),
                    rule.default_severity,
                    rule.has_fix,
                    json_escape(rule.summary)
                ));
            }
            out.push_str("\n]");
            println!("{out}");
        }
    }
}

fn print_json_report(
    files_scanned: usize,
    applied_fixes: usize,
    errors: usize,
    warnings: usize,
    info: usize,
    outcomes: &[FileLintOutcome],
) {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"files_scanned\": {files_scanned},\n"));
    out.push_str(&format!("  \"applied_fixes\": {applied_fixes},\n"));
    out.push_str(&format!(
        "  \"summary\": {{\"errors\": {errors}, \"warnings\": {warnings}, \"info\": {info}}},\n"
    ));
    out.push_str("  \"diagnostics\": [");

    let mut first = true;
    for outcome in outcomes {
        if outcome.error.is_some() {
            continue;
        }
        let file_str = outcome.path.to_string_lossy().replace('\\', "/");
        for diag in &outcome.diagnostics {
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str("\n    {");
            out.push_str(&format!("\"file\":\"{}\",", json_escape(&file_str)));
            out.push_str(&format!("\"line\":{},", diag.line));
            out.push_str(&format!("\"column\":{},", diag.column));
            out.push_str(&format!("\"severity\":\"{}\",", diag.severity));
            out.push_str(&format!("\"rule_id\":\"{}\",", json_escape(diag.rule_id)));
            out.push_str(&format!("\"message\":\"{}\",", json_escape(&diag.message)));
            out.push_str(&format!("\"has_fix\":{}", diag.fix.is_some()));
            out.push('}');
        }
    }

    if !first {
        out.push_str("\n  ");
    }
    out.push_str("]\n}");
    println!("{out}");
}
