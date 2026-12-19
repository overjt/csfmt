//! `csfmt check-sema` subcommand implementation (Block 4b workspace semantic analysis).

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use csfmt_sema::{UnusedUsing, VarTypeHint, WorkspaceIndex};

use crate::args::CheckSemaArgs;
use crate::parallel::{effective_jobs, parallel_map};
use crate::util::{discover_auto_refs, load_assemblies};
use crate::walker::discover_workspace_files;

pub fn run(args: CheckSemaArgs) -> ExitCode {
    let started = Instant::now();
    let scan = match discover_workspace_files(&args.paths, &args.filter, false) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };

    if args.verbosity.is_diagnostic() {
        for (kind, root) in &scan.workspaces {
            eprintln!("diagnostic: workspace {:?} -> {}", kind, root.display());
        }
        eprintln!(
            "diagnostic: discovered {} file(s) across {} project(s)",
            scan.files.len(),
            scan.projects_count,
        );
    }

    let files: Vec<PathBuf> = scan.files.into_iter().map(|f| f.path).collect();
    let jobs = effective_jobs(args.jobs);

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
    let skipped_native_dlls = loaded.skipped_native_dlls;

    let mut index = WorkspaceIndex::new();
    for meta in loaded.assemblies {
        index.add_assembly(meta);
    }

    // Read all `.cs` source files in parallel, then index into `WorkspaceIndex`.
    let loaded_sources: Vec<(PathBuf, Result<String, std::io::Error>)> =
        parallel_map(&files, jobs, |path| (path.clone(), fs::read_to_string(path)));

    let mut indexed_uris = Vec::with_capacity(files.len());
    for (path, res) in loaded_sources {
        match res {
            Ok(source) => {
                let uri = path.to_string_lossy().to_string();
                index.add_source_file(uri.clone(), source);
                indexed_uris.push(uri);
            }
            Err(err) => {
                eprintln!("error: failed to read {}: {err}", path.display());
                return ExitCode::from(1);
            }
        }
    }

    let stats = index.stats();
    let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;

    if !args.verbosity.is_quiet() {
        println!(
            "Workspace: {} file(s), {} assembly(ies), {} symbol(s), {} DLL type(s), {} extension method(s) ({:.1} ms)",
            stats.file_count,
            stats.assembly_count,
            stats.symbol_count,
            stats.dll_type_count,
            stats.extension_method_count,
            elapsed_ms
        );
        if args.verbosity.is_detailed() && skipped_native_dlls > 0 {
            eprintln!("skipped {skipped_native_dlls} non-CLI native DLL(s)");
        }
    }

    // Compute unused usings across all indexed files in parallel.
    let unused_per_file: Vec<Vec<UnusedUsing>> =
        parallel_map(&indexed_uris, jobs, |uri| index.unused_usings(uri));

    let mut total_unused = 0usize;
    let mut confident_unused = 0usize;
    let mut unverified_unused = 0usize;

    for (uri, unused_list) in indexed_uris.iter().zip(&unused_per_file) {
        for item in unused_list {
            total_unused += 1;
            let tag = if item.confident {
                confident_unused += 1;
                "confident"
            } else {
                unverified_unused += 1;
                "unverified"
            };
            println!(
                "{}:{}:{}: [{tag}] unused using `{}`",
                uri,
                item.line,
                item.column,
                item.directive_text.trim()
            );
        }
    }

    if !args.verbosity.is_quiet() {
        println!(
            "Unused usings: {total_unused} total ({confident_unused} confident, {unverified_unused} unverified)"
        );
    }

    if args.var_hints {
        let hints_per_file: Vec<Vec<VarTypeHint>> =
            parallel_map(&indexed_uris, jobs, |uri| index.var_type_hints(uri));

        let mut total_hints = 0usize;
        for (uri, hints) in indexed_uris.iter().zip(&hints_per_file) {
            for hint in hints {
                total_hints += 1;
                let kind = if hint.is_apparent {
                    "apparent"
                } else {
                    "inferred"
                };
                println!(
                    "{}:{}:{}: var {} : {} [{kind}]",
                    uri, hint.line, hint.column, hint.variable_name, hint.inferred_type
                );
            }
        }
        if !args.verbosity.is_quiet() {
            println!("Var hints: {total_hints} total");
        }
    }

    if args.check && confident_unused > 0 {
        return ExitCode::from(2);
    }

    ExitCode::SUCCESS
}
