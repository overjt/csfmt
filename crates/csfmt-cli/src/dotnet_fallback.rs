//! What csfmt leaves to `dotnet format`: the code-style rules it does not fix (those that
//! need semantic analysis, and the ones it does not implement yet) and the other analyzers.
//!
//! Without `--dotnet-fallback`, csfmt names the diagnostics the configuration enables at the
//! `--severity` level that it did not fix. With it, csfmt runs `dotnet format style` and
//! `dotnet format analyzers` on those diagnostics after its own pass, and the run's exit
//! code and `--report` include theirs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::args::{FormatArgs, MinSeverity, Verbosity};

/// The enabled diagnostics csfmt does not fix, split by the `dotnet format` command that
/// fixes them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Unfixed {
    /// Roslyn's `IDExxxx` code-style rules: `dotnet format style`.
    pub style: Vec<String>,
    /// Every other analyzer's diagnostics: `dotnet format analyzers`.
    pub analyzers: Vec<String>,
}

impl Unfixed {
    /// Splits sorted, deduplicated ids.
    pub fn from_ids(ids: impl IntoIterator<Item = String>) -> Self {
        let mut out = Self::default();
        for id in ids {
            let is_ide = id.len() > 3 && id[..3].eq_ignore_ascii_case("IDE") && id[3..].bytes().all(|b| b.is_ascii_digit());
            if is_ide { out.style.push(id) } else { out.analyzers.push(id) }
        }
        for list in [&mut out.style, &mut out.analyzers] {
            list.sort();
            list.dedup();
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.style.is_empty() && self.analyzers.is_empty()
    }
}

/// The warning csfmt prints when it leaves diagnostics to `dotnet format`.
pub fn warning(unfixed: &Unfixed, severity: Option<MinSeverity>) -> String {
    let all: Vec<&str> = unfixed.style.iter().chain(&unfixed.analyzers).map(String::as_str).collect();
    let mut commands = Vec::new();
    if !unfixed.style.is_empty() {
        commands.push(format!("`dotnet format style --diagnostics {}`", unfixed.style.join(" ")));
    }
    if !unfixed.analyzers.is_empty() {
        commands.push(format!("`dotnet format analyzers --diagnostics {}`", unfixed.analyzers.join(" ")));
    }
    format!(
        "warning: csfmt does not fix {}, which the configuration enables at --severity {} or above. \
         Run {} for them, or pass --dotnet-fallback.",
        all.join(", "),
        severity_word(severity),
        commands.join(" and ")
    )
}

/// Runs `dotnet format style` / `dotnet format analyzers` on the unfixed diagnostics, with the
/// options of the csfmt run. Returns the highest exit code, after merging dotnet's reports
/// into `report` (csfmt's report file, already written) when there is one.
pub fn run(unfixed: &Unfixed, args: &FormatArgs, workspace: &[PathBuf], report: Option<&Path>) -> Result<u8, String> {
    if args.folder {
        return Err(
            "--dotnet-fallback needs a project or a solution: `dotnet format style` and \
             `dotnet format analyzers` do not take --folder"
                .to_string(),
        );
    }
    let mut code = 0u8;
    for (command, ids) in [("style", &unfixed.style), ("analyzers", &unfixed.analyzers)] {
        if ids.is_empty() {
            continue;
        }
        let report_dir = report.map(|_| temp_report_dir(command));
        let status = Command::new("dotnet")
            .args(dotnet_args(command, Some(ids), args, workspace, report_dir.as_deref()))
            .status()
            .map_err(|err| format!("--dotnet-fallback: cannot run `dotnet format {command}`: {err}"))?;
        let exit = status.code().map_or(1, |c| u8::try_from(c).unwrap_or(1));
        code = code.max(exit);
        if let (Some(report), Some(dir)) = (report, report_dir) {
            let theirs = dir.join("format-report.json");
            if theirs.exists() {
                merge_reports(report, &theirs).map_err(|err| format!("--dotnet-fallback: report: {err}"))?;
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
    Ok(code)
}

/// `csfmt analyzers --dotnet-fallback`: `dotnet format analyzers` with the run's options.
pub fn run_analyzers(args: &FormatArgs, workspace: &[PathBuf]) -> Result<u8, String> {
    let status = Command::new("dotnet")
        .args(dotnet_args("analyzers", None, args, workspace, args.report.as_deref()))
        .status()
        .map_err(|err| format!("--dotnet-fallback: cannot run `dotnet format analyzers`: {err}"))?;
    Ok(status.code().map_or(1, |c| u8::try_from(c).unwrap_or(1)))
}

/// The `dotnet format <command>` arguments for a csfmt run: its workspace, `--diagnostics`
/// (`ids`, else the run's), and the options both tools share.
fn dotnet_args(
    command: &str,
    ids: Option<&[String]>,
    args: &FormatArgs,
    workspace: &[PathBuf],
    report: Option<&Path>,
) -> Vec<String> {
    let mut out = vec!["format".to_string(), command.to_string()];
    out.extend(workspace.iter().map(|p| p.display().to_string()));
    let diagnostics = ids.unwrap_or(&args.diagnostics);
    if !diagnostics.is_empty() {
        out.push("--diagnostics".to_string());
        out.extend(diagnostics.iter().cloned());
    }
    if ids.is_none() && !args.exclude_diagnostics.is_empty() {
        out.push("--exclude-diagnostics".to_string());
        out.extend(args.exclude_diagnostics.iter().cloned());
    }
    out.push("--severity".to_string());
    out.push(severity_word(args.severity).to_string());
    if args.verify_no_changes {
        out.push("--verify-no-changes".to_string());
    }
    if args.no_restore {
        out.push("--no-restore".to_string());
    }
    if args.include_generated {
        out.push("--include-generated".to_string());
    }
    if !args.filter.includes.is_empty() {
        out.push("--include".to_string());
        out.extend(args.filter.includes.iter().cloned());
    }
    if !args.filter.excludes.is_empty() {
        out.push("--exclude".to_string());
        out.extend(args.filter.excludes.iter().cloned());
    }
    out.push("--verbosity".to_string());
    out.push(
        match args.verbosity {
            Verbosity::Quiet => "quiet",
            Verbosity::Minimal => "minimal",
            Verbosity::Normal => "normal",
            Verbosity::Detailed => "detailed",
            Verbosity::Diagnostic => "diagnostic",
        }
        .to_string(),
    );
    if let Some(report) = report {
        out.push("--report".to_string());
        out.push(report.display().to_string());
    }
    out
}

/// `--severity` as `dotnet format` spells it (default `warn`).
fn severity_word(severity: Option<MinSeverity>) -> &'static str {
    match severity {
        Some(MinSeverity::Hidden) => "hidden",
        Some(MinSeverity::Info) => "info",
        Some(MinSeverity::Error) => "error",
        Some(MinSeverity::Warn) | None => "warn",
    }
}

fn temp_report_dir(command: &str) -> PathBuf {
    std::env::temp_dir().join(format!("csfmt-dotnet-{command}-{}", std::process::id()))
}

/// Appends the entries of dotnet's report (a JSON array) to csfmt's.
fn merge_reports(ours: &Path, theirs: &Path) -> std::io::Result<()> {
    let theirs_text = fs::read_to_string(theirs)?;
    let merged = match fs::read_to_string(ours) {
        Ok(ours_text) => merge_json_arrays(&ours_text, &theirs_text),
        Err(_) => theirs_text,
    };
    fs::write(ours, merged)
}

/// Concatenates two JSON arrays given as text, keeping each element's text.
fn merge_json_arrays(a: &str, b: &str) -> String {
    let inner = |s: &str| {
        let t = s.trim();
        t.strip_prefix('[').and_then(|t| t.strip_suffix(']')).map(str::trim).unwrap_or("").to_string()
    };
    let (a, b) = (inner(a), inner(b));
    match (a.is_empty(), b.is_empty()) {
        (true, true) => "[]".to_string(),
        (false, true) => format!("[\n  {a}\n]"),
        (true, false) => format!("[\n  {b}\n]"),
        (false, false) => format!("[\n  {a},\n  {b}\n]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_split_between_style_and_analyzers() {
        let u = Unfixed::from_ids(["IDE0090", "CA1822", "IDE0003", "IDE0090", "IDEX1"].map(String::from));
        assert_eq!(u.style, ["IDE0003", "IDE0090"]);
        assert_eq!(u.analyzers, ["CA1822", "IDEX1"]);
    }

    #[test]
    fn warning_names_the_dotnet_commands() {
        let u = Unfixed::from_ids(["IDE0090", "CA1822"].map(String::from));
        assert_eq!(
            warning(&u, Some(MinSeverity::Info)),
            "warning: csfmt does not fix IDE0090, CA1822, which the configuration enables at --severity info \
             or above. Run `dotnet format style --diagnostics IDE0090` and `dotnet format analyzers \
             --diagnostics CA1822` for them, or pass --dotnet-fallback."
        );
    }

    #[test]
    fn reports_merge_as_one_array() {
        assert_eq!(merge_json_arrays("[]", "[]"), "[]");
        assert_eq!(merge_json_arrays("[\n  {\"a\": 1}\n]", "[]"), "[\n  {\"a\": 1}\n]");
        assert_eq!(merge_json_arrays("[{\"a\": 1}]", "[ {\"b\": 2} ]"), "[\n  {\"a\": 1},\n  {\"b\": 2}\n]");
    }
}
