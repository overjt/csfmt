//! The workspace argument of `csfmt [whitespace|style]`, resolved like `dotnet format`'s
//! `MSBuildWorkspaceFinder`: the same search, the same accepted files and the same errors.
//!
//! csfmt also accepts what dotnet rejects: several paths, C# (and Razor) files, and a
//! directory without a solution or project, which is formatted as a folder.

use std::path::{Component, Path, PathBuf};

/// The workspace to format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkspace {
    /// What to give the file discovery: the solution / project file found for each
    /// argument, or the argument itself (folders, source files).
    pub paths: Vec<PathBuf>,
    /// `dotnet format`'s `WorkspaceFilePath`, for "Formatting code files in workspace '…'"
    /// and, in folder mode, as the project path of every document.
    pub display: String,
}

/// An error `dotnet format` reports as an unhandled `FileNotFoundException`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceError(pub String);

impl std::fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Unhandled exception: System.IO.FileNotFoundException: {}", self.0)
    }
}

const SOLUTION_EXTENSIONS: [&str; 3] = ["sln", "slnf", "slnx"];

/// Resolves the workspace argument(s). `implicit` means none was given (the current
/// directory is searched); `folder` is `--folder`.
pub fn resolve(paths: &[PathBuf], implicit: bool, folder: bool) -> Result<ResolvedWorkspace, WorkspaceError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let cwd_display = with_trailing_separator(&cwd.to_string_lossy());

    if folder {
        // `dotnet format whitespace --folder [path]`: the path as given.
        let display = if implicit {
            cwd_display
        } else {
            paths.first().map(|p| p.to_string_lossy().to_string()).unwrap_or(cwd_display)
        };
        return Ok(ResolvedWorkspace {
            paths: paths.to_vec(),
            display,
        });
    }

    if implicit {
        let found = find_in_directory(&cwd, &cwd_display)?.ok_or_else(|| {
            WorkspaceError(format!(
                "Could not find a MSBuild project file or solution file in '{cwd_display}'. Specify which to use with the <workspace> argument."
            ))
        })?;
        check_language(&found)?;
        return Ok(ResolvedWorkspace {
            display: found.to_string_lossy().to_string(),
            paths: vec![found],
        });
    }

    let mut resolved = Vec::with_capacity(paths.len());
    let mut display = None;
    for path in paths {
        let raw = path.to_string_lossy();
        let full = full_path(&cwd, &raw);
        let target = if Path::new(&full).is_dir() {
            // csfmt: a directory without a solution or project is formatted as a folder.
            find_in_directory(Path::new(&full), &full)?.unwrap_or_else(|| path.clone())
        } else {
            find_file(&full)?.unwrap_or_else(|| path.clone())
        };
        check_language(&target)?;
        display.get_or_insert_with(|| {
            if target.is_dir() {
                full.clone()
            } else {
                target.to_string_lossy().to_string()
            }
        });
        resolved.push(target);
    }
    Ok(ResolvedWorkspace {
        paths: resolved,
        display: display.unwrap_or(cwd_display),
    })
}

/// csfmt formats C# only: a Visual Basic or other project is an error.
fn check_language(target: &Path) -> Result<(), WorkspaceError> {
    let ext = extension_of(&target.to_string_lossy());
    if ext.ends_with("proj") && ext != "csproj" {
        return Err(WorkspaceError(format!(
            "Could not format '{}'. csfmt supports only C# projects.",
            target.display()
        )));
    }
    Ok(())
}

/// `MSBuildWorkspaceFinder.FindFile`: a solution (`.sln`, `.slnf`, `.slnx`) or a project
/// (`*proj` but `.xproj`) that exists. `None`: a C# or Razor source file (csfmt).
fn find_file(full: &str) -> Result<Option<PathBuf>, WorkspaceError> {
    let ext = extension_of(full);
    let is_solution = SOLUTION_EXTENSIONS.contains(&ext.as_str());
    let is_project = !is_solution && ext.ends_with("proj") && ext != "xproj";
    if !is_solution && !is_project {
        let is_source = matches!(ext.as_str(), "cs" | "razor" | "cshtml");
        if is_source && Path::new(full).is_file() {
            return Ok(None);
        }
        let name = full.rsplit(['/', std::path::MAIN_SEPARATOR]).next().unwrap_or("");
        return Err(WorkspaceError(format!(
            "The file '{name}' does not appear to be a valid project or solution file."
        )));
    }
    if !Path::new(full).is_file() {
        let kind = if is_solution { "solution" } else { "project" };
        return Err(WorkspaceError(format!("The {kind} file '{full}' does not exist.")));
    }
    Ok(Some(PathBuf::from(full)))
}

/// `MSBuildWorkspaceFinder.FindWorkspace(directory)`: the only solution, else the only
/// project of the directory. `None` when there is neither.
fn find_in_directory(dir: &Path, display: &str) -> Result<Option<PathBuf>, WorkspaceError> {
    let mut solutions = Vec::new();
    let mut projects = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let ext = extension_of(&name);
            if SOLUTION_EXTENSIONS.contains(&ext.as_str()) {
                solutions.push(entry.path());
            } else if ext.ends_with("proj") && ext != "xproj" {
                projects.push(entry.path());
            }
        }
    }
    if solutions.len() > 1 {
        return Err(WorkspaceError(format!(
            "Multiple MSBuild solution files found in '{display}'. Specify which to use with the <workspace> argument."
        )));
    }
    if projects.len() > 1 {
        return Err(WorkspaceError(format!(
            "Multiple MSBuild project files found in '{display}'. Specify which to use with the <workspace> argument."
        )));
    }
    if !solutions.is_empty() && !projects.is_empty() {
        return Err(WorkspaceError(format!(
            "Both a MSBuild project file and solution file found in '{display}'. Specify which to use with the <workspace> argument."
        )));
    }
    Ok(solutions.pop().or_else(|| projects.pop()))
}

/// The extension (after the last `.` of the file name), lowercased.
fn extension_of(path: &str) -> String {
    let name = path.rsplit(['/', std::path::MAIN_SEPARATOR]).next().unwrap_or("");
    name.rfind('.').map(|i| name[i + 1..].to_ascii_lowercase()).unwrap_or_default()
}

fn with_trailing_separator(path: &str) -> String {
    if path.ends_with(std::path::MAIN_SEPARATOR) {
        path.to_string()
    } else {
        format!("{path}{}", std::path::MAIN_SEPARATOR)
    }
}

/// `Path.GetFullPath(path, cwd)`: absolute, `.` and `..` resolved, a trailing separator kept.
fn full_path(cwd: &Path, raw: &str) -> String {
    let joined = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        cwd.join(raw)
    };
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    let text = out.to_string_lossy().to_string();
    if raw.ends_with(['/', std::path::MAIN_SEPARATOR]) {
        with_trailing_separator(&text)
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_and_full_paths_follow_dotnet() {
        assert_eq!(extension_of("/a/b/S.SLNF"), "slnf");
        assert_eq!(extension_of("/a/b/"), "");
        // The platform's separators, like Path.GetFullPath.
        let full = |raw| full_path(Path::new("/w"), raw).replace('\\', "/");
        assert_eq!(full("x/../y/P.csproj"), "/w/y/P.csproj");
        assert_eq!(full("nodir/"), "/w/nodir/");
        assert_eq!(
            find_file("/nowhere/nodir/").unwrap_err().0,
            "The file '' does not appear to be a valid project or solution file."
        );
        assert_eq!(
            find_file("/nowhere/Nope.csproj").unwrap_err().0,
            "The project file '/nowhere/Nope.csproj' does not exist."
        );
        assert_eq!(
            find_file("/nowhere/Nope.slnx").unwrap_err().0,
            "The solution file '/nowhere/Nope.slnx' does not exist."
        );
    }
}
