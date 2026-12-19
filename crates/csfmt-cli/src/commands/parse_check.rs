//! `csfmt parse-check` subcommand implementation (Block 1 benchmark & lossless verifier).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use csfmt_syntax::{LineIndex, parse};

use crate::args::ParseCheckArgs;
use crate::parallel::{effective_jobs, parallel_map};
use crate::walker::collect_cs_files;

struct LocatedSyntaxError {
    line: usize,
    column: usize,
    message: String,
}

struct FileParseOutcome {
    path: PathBuf,
    bytes: usize,
    lossless: bool,
    syntax_error_count: usize,
    errors: Vec<LocatedSyntaxError>,
    io_error: Option<String>,
}

pub fn run(args: ParseCheckArgs) -> ExitCode {
    let files = match collect_cs_files(&args.paths, &args.filter) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(1);
        }
    };

    let jobs = effective_jobs(args.jobs);
    let capture_errors = args.show_errors;

    let started = Instant::now();
    let outcomes = parallel_map(&files, jobs, |file| check_file(file, capture_errors));
    let elapsed = started.elapsed();

    let mut total_files = 0usize;
    let mut total_bytes = 0usize;
    let mut lossless_ok = 0usize;
    let mut lossless_failures = 0usize;
    let mut total_syntax_errors = 0usize;
    let mut files_with_errors = 0usize;
    let mut io_errors = 0usize;

    for outcome in &outcomes {
        if let Some(err) = &outcome.io_error {
            io_errors += 1;
            eprintln!("error: {}: {err}", outcome.path.display());
            continue;
        }
        total_files += 1;
        total_bytes += outcome.bytes;
        if outcome.lossless {
            lossless_ok += 1;
        } else {
            lossless_failures += 1;
            eprintln!("lossless mismatch: {}", outcome.path.display());
        }
        if outcome.syntax_error_count > 0 {
            files_with_errors += 1;
            total_syntax_errors += outcome.syntax_error_count;
        }
    }

    let elapsed_secs = elapsed.as_secs_f64();
    let elapsed_ms = elapsed_secs * 1_000.0;
    let denom = elapsed_secs.max(1e-9);
    let mb_per_sec = (total_bytes as f64 / 1_000_000.0) / denom;
    let files_per_sec = total_files as f64 / denom;
    let lossless_pct = if total_files == 0 {
        100.0
    } else {
        (lossless_ok as f64 * 100.0) / total_files as f64
    };

    if !args.verbosity.is_quiet() {
        println!(
            "parse-check: {} file(s), {} bytes | lossless: {}/{} ({:.1}%) | syntax errors: {} ({} file(s)) | {:.2} ms | {:.2} MB/s | {:.0} files/s",
            total_files,
            total_bytes,
            lossless_ok,
            total_files,
            lossless_pct,
            total_syntax_errors,
            files_with_errors,
            elapsed_ms,
            mb_per_sec,
            files_per_sec
        );
    }

    if args.show_errors && total_syntax_errors > 0 {
        let mut printed = 0usize;
        'outer: for outcome in &outcomes {
            for err in &outcome.errors {
                if printed >= args.max_errors {
                    break 'outer;
                }
                println!(
                    "{}:{}:{}: syntax error: {}",
                    outcome.path.display(),
                    err.line,
                    err.column,
                    err.message
                );
                printed += 1;
            }
        }
        if total_syntax_errors > printed {
            println!(
                "... and {} more syntax error(s) omitted (limit: {}).",
                total_syntax_errors - printed,
                args.max_errors
            );
        }
    }

    if io_errors > 0 {
        return ExitCode::from(1);
    }

    if lossless_failures > 0 || total_syntax_errors > 0 {
        return ExitCode::from(2);
    }

    ExitCode::SUCCESS
}

fn check_file(file: &Path, capture_errors: bool) -> FileParseOutcome {
    let source = match fs::read_to_string(file) {
        Ok(s) => s,
        Err(err) => {
            return FileParseOutcome {
                path: file.to_path_buf(),
                bytes: 0,
                lossless: true,
                syntax_error_count: 0,
                errors: Vec::new(),
                io_error: Some(format!("failed to read: {err}")),
            };
        }
    };

    let parsed = parse(&source);
    let lossless = parsed.syntax().text() == source;
    let syntax_errors = parsed.errors();

    let errors = if capture_errors && !syntax_errors.is_empty() {
        let line_index = LineIndex::new(&source);
        syntax_errors
            .iter()
            .map(|err| {
                let (line, column) = line_index.line_col_one_based(err.range.start);
                LocatedSyntaxError {
                    line,
                    column,
                    message: err.message.clone(),
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    FileParseOutcome {
        path: file.to_path_buf(),
        bytes: source.len(),
        lossless,
        syntax_error_count: syntax_errors.len(),
        errors,
        io_error: None,
    }
}
