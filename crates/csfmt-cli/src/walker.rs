//! Workspace and recursive `.cs` file discovery supporting `.sln`, `.slnx`,
//! `.csproj`, `.globalconfig`, folder mode (`--folder`), and glob filters.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use csfmt_config::{
    ProjectError, WorkspaceDiscovery, WorkspaceKind, WorkspaceTarget, glob_match,
};

const IGNORED_DIRS: &[&str] = &[".git", "bin", "obj", "target", "node_modules"];

/// Filter configuration applied to discovered `.cs` files.
#[derive(Debug, Clone, Default)]
pub struct FileFilter {
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
}

impl FileFilter {
    /// Returns `true` if `path` satisfies the configured include/exclude filters.
    ///
    /// Like `dotnet format --include/--exclude`, each entry may be a glob pattern or a
    /// plain relative (or absolute) file or folder path; a folder matches every file
    /// beneath it.
    pub fn matches(&self, path: &Path) -> bool {
        let normalized = normalize_for_glob(path);
        let absolute = absolute_for_filter(path);

        if !self.includes.is_empty()
            && !self
                .includes
                .iter()
                .any(|pattern| filter_entry_matches(pattern, &normalized, &absolute))
        {
            return false;
        }

        if self
            .excludes
            .iter()
            .any(|pattern| filter_entry_matches(pattern, &normalized, &absolute))
        {
            return false;
        }

        true
    }

    /// Whether the filters let through a file a NuGet package adds. Like in `dotnet format`, any
    /// filter leaves out the files outside the current directory, where the package folder is.
    fn matches_package_file(&self, path: &Path) -> bool {
        (self.includes.is_empty() && self.excludes.is_empty())
            || (self.matches(path)
                && filter_entry_matches(".", "", &absolute_for_filter(path)))
    }
}

fn filter_entry_matches(pattern: &str, normalized: &str, absolute: &str) -> bool {
    if glob_match(pattern, normalized) {
        return true;
    }
    if pattern.contains(['*', '?', '[', '{']) {
        return false;
    }
    // Plain path: compare against the absolute file path (relative entries are resolved
    // against the current directory, like `dotnet format`).
    let entry = absolute_for_filter(Path::new(pattern));
    let entry = entry.trim_end_matches('/');
    if entry.is_empty() {
        return false;
    }
    absolute == entry
        || absolute
            .strip_prefix(entry)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn absolute_for_filter(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut parts: Vec<String> = Vec::new();
    let mut prefix = String::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => prefix = p.as_os_str().to_string_lossy().replace('\\', "/"),
            Component::RootDir => {}
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(n) => parts.push(n.to_string_lossy().to_string()),
        }
    }
    format!("{prefix}/{}", parts.join("/"))
}

/// A discovered C# source file paired with any `.globalconfig` files from its owning project(s).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredFile {
    pub path: PathBuf,
    pub global_configs: Vec<PathBuf>,
    /// Preprocessor symbols of the first owning project (its first target framework in
    /// `Debug`), or empty for folder workspaces and loose files, like `dotnet format`.
    pub preprocessor_symbols: Vec<String>,
    /// C# language version of the same project; `None` for folder workspaces and loose
    /// files (the latest version).
    pub language_version: Option<u16>,
    /// Symbols and C# version of the other target frameworks of the owning projects
    /// (distinct from the first): `dotnet format style` also fixes what their analyzers
    /// report.
    pub other_targets: Vec<(Vec<String>, u16)>,
    /// The `<NoWarn>` ids of the same project build: diagnostics `dotnet format` does not
    /// report, so it does not fix them.
    pub suppressed_diagnostics: Vec<String>,
    /// The files and symbols of that first project build, shared by its files: what
    /// `dotnet format style` sees of the rest of the compilation (IDE0040 takes a partial
    /// type's accessibility from all its parts). `None` for folders and loose files.
    pub project_build: Option<Arc<ProjectBuildFiles>>,
    /// The project of that first build (`None` for folders and loose files): `dotnet
    /// format` names it after each issue it logs.
    pub project_path: Option<PathBuf>,
    /// A NuGet package adds the file to the project; it is not one of the project's own.
    pub from_package: bool,
}

/// The `.cs` files of one project build and its preprocessor symbols.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBuildFiles {
    pub files: Vec<PathBuf>,
    pub preprocessor_symbols: Vec<String>,
}

/// Summary of a workspace discovery pass across one or more CLI targets.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceScan {
    pub files: Vec<DiscoveredFile>,
    pub global_configs: Vec<PathBuf>,
    pub projects_count: usize,
    pub workspaces: Vec<(WorkspaceKind, PathBuf)>,
    pub discoveries: Vec<WorkspaceDiscovery>,
    /// Workspace load warnings (projects that could not be loaded and were skipped).
    pub warnings: Vec<String>,
}

/// Discovers C# source files and `.globalconfig` paths from CLI target paths.
///
/// - `.sln`, `.slnx`, and `.csproj` files are parsed with [`WorkspaceTarget::discover`],
///   respecting `<Compile Include/Remove>` and `<GlobalAnalyzerConfigFiles>`.
/// - Directories use [`WorkspaceTarget::discover`] unless `folder_mode` (`--folder`) is set,
///   in which case [`WorkspaceTarget::discover_folder`] is used directly.
/// - Individual `.cs` files are accepted directly.
/// - All discovered files are filtered through `filter`, deduplicated, and sorted deterministically.
pub fn discover_workspace_files(
    paths: &[PathBuf],
    filter: &FileFilter,
    folder_mode: bool,
) -> Result<WorkspaceScan, String> {
    discover_workspace_files_inner(paths, filter, folder_mode, false, false)
}

/// Discovers C# (and optional Razor `.razor`/`.cshtml`) source files for formatting commands.
///
/// Individual `.razor`/`.cshtml` paths passed explicitly are always included; directories and
/// workspaces additionally scan `.razor`/`.cshtml` files when `include_razor` is `true`.
/// Like `dotnet format`, projects also include the sources their NuGet packages add.
pub fn discover_format_files(
    paths: &[PathBuf],
    filter: &FileFilter,
    folder_mode: bool,
    include_razor: bool,
) -> Result<WorkspaceScan, String> {
    discover_workspace_files_inner(paths, filter, folder_mode, include_razor, true)
}

fn discover_workspace_files_inner(
    paths: &[PathBuf],
    filter: &FileFilter,
    folder_mode: bool,
    include_razor: bool,
    for_format: bool,
) -> Result<WorkspaceScan, String> {
    let mut acc = ScanAccumulator::default();
    let mut discoveries: Vec<WorkspaceDiscovery> = Vec::new();

    for path in paths {
        if !path.exists() {
            return Err(format!("path does not exist: {}", path.display()));
        }

        if path.is_file() {
            if is_workspace_file(path) {
                let discovery = WorkspaceTarget::discover(path).map_err(format_project_error)?;
                absorb_discovery(&discovery, filter, include_razor, for_format, &mut acc)?;
                discoveries.push(discovery);
            } else if (is_cs_file(path) || (for_format && is_razor_file(path)))
                && filter.matches(path)
            {
                acc.file_map.entry(path.clone()).or_default();
            }
            continue;
        }

        if path.is_dir() {
            let discovery = if folder_mode {
                WorkspaceTarget::discover_folder(path).map_err(format_project_error)?
            } else {
                WorkspaceTarget::discover(path).map_err(format_project_error)?
            };
            absorb_discovery(&discovery, filter, include_razor, for_format, &mut acc)?;
            discoveries.push(discovery);
        }
    }

    let ScanAccumulator {
        file_map,
        mut symbol_map,
        mut lang_map,
        mut targets_map,
        mut no_warn_map,
        mut build_map,
        mut project_map,
        package_files,
        all_globals,
        projects_count,
        workspaces,
    } = acc;
    let warnings = discoveries
        .iter()
        .flat_map(|d| d.warnings.iter().cloned())
        .collect();
    let files = file_map
        .into_iter()
        .map(|(path, globals)| {
            let preprocessor_symbols = symbol_map.remove(&path).unwrap_or_default();
            let language_version = lang_map.remove(&path);
            let mut other_targets = targets_map.remove(&path).unwrap_or_default();
            if let Some(v) = language_version {
                other_targets.retain(|(syms, lv)| !(syms == &preprocessor_symbols && *lv == v));
            }
            DiscoveredFile {
                suppressed_diagnostics: no_warn_map.remove(&path).unwrap_or_default(),
                project_build: build_map.remove(&path),
                project_path: project_map.remove(&path),
                from_package: package_files.contains(&path),
                preprocessor_symbols,
                language_version,
                other_targets,
                path,
                global_configs: globals.into_iter().collect(),
            }
        })
        .collect();

    Ok(WorkspaceScan {
        files,
        global_configs: all_globals.into_iter().collect(),
        projects_count,
        workspaces,
        discoveries,
        warnings,
    })
}

/// State collected across all CLI targets during discovery.
#[derive(Default)]
struct ScanAccumulator {
    /// File -> `.globalconfig` files of its owning projects.
    file_map: BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    /// File -> preprocessor symbols of the first project build that compiles it.
    symbol_map: BTreeMap<PathBuf, Vec<String>>,
    /// File -> C# language version of its first owning project.
    lang_map: BTreeMap<PathBuf, u16>,
    /// File -> other target frameworks of its owning projects.
    targets_map: BTreeMap<PathBuf, Vec<(Vec<String>, u16)>>,
    /// File -> `<NoWarn>` ids of the first project build that compiles it.
    no_warn_map: BTreeMap<PathBuf, Vec<String>>,
    /// File -> the first project build that compiles it.
    build_map: BTreeMap<PathBuf, Arc<ProjectBuildFiles>>,
    /// File -> the project of that build.
    project_map: BTreeMap<PathBuf, PathBuf>,
    /// Files that only NuGet packages add to the projects.
    package_files: BTreeSet<PathBuf>,
    all_globals: BTreeSet<PathBuf>,
    projects_count: usize,
    workspaces: Vec<(WorkspaceKind, PathBuf)>,
}

fn absorb_discovery(
    discovery: &WorkspaceDiscovery,
    filter: &FileFilter,
    include_razor: bool,
    include_package_files: bool,
    acc: &mut ScanAccumulator,
) -> Result<(), String> {
    let ScanAccumulator {
        file_map,
        symbol_map,
        lang_map,
        targets_map,
        no_warn_map,
        build_map,
        project_map,
        package_files,
        all_globals,
        projects_count,
        workspaces,
    } = acc;
    let kind = discovery.kind;
    let root = &discovery.root;
    workspaces.push((kind, root.clone()));
    *projects_count += discovery.projects.len();

    for g in &discovery.global_configs {
        all_globals.insert(g.clone());
    }

    if !discovery.projects.is_empty() {
        for proj in &discovery.projects {
            for g in &proj.global_analyzer_config_files {
                all_globals.insert(g.clone());
            }
            let mut matched: BTreeSet<&PathBuf> =
                proj.files.iter().filter(|f| filter.matches(f)).collect();
            for file in &proj.files {
                package_files.remove(file);
            }
            if include_package_files {
                for file in proj.builds.iter().flat_map(|b| &b.package_files) {
                    if filter.matches_package_file(file) && matched.insert(file) && !file_map.contains_key(file) {
                        package_files.insert(file.clone());
                    }
                }
            }
            // Like `dotnet format`, a document compiled by several projects (or target
            // frameworks) is formatted once, with the parse options of the first build
            // that compiles it, in solution then target framework order.
            for build in &proj.builds {
                let mut compiled = build.files.clone();
                if include_package_files {
                    compiled.extend(build.package_files.iter().cloned());
                }
                let build_files = Arc::new(ProjectBuildFiles {
                    files: compiled,
                    preprocessor_symbols: build.preprocessor_symbols.clone(),
                });
                for file in build_files.files.iter().filter(|f| matched.contains(f)) {
                    if !symbol_map.contains_key(file) {
                        symbol_map.insert(file.clone(), build.preprocessor_symbols.clone());
                        lang_map.insert(file.clone(), build.language_version);
                        no_warn_map.insert(file.clone(), build.no_warn.clone());
                        build_map.insert(file.clone(), Arc::clone(&build_files));
                        project_map.insert(file.clone(), proj.path.clone());
                    }
                    // `dotnet format style` runs the analyzers of every build that compiles
                    // the file and merges their fixes.
                    let target = (build.preprocessor_symbols.clone(), build.language_version);
                    let targets = targets_map.entry(file.clone()).or_default();
                    if !targets.contains(&target) {
                        targets.push(target);
                    }
                }
            }
            for file in matched {
                let entry = file_map.entry(file.clone()).or_default();
                for g in &proj.global_analyzer_config_files {
                    entry.insert(g.clone());
                }
            }
            if include_razor {
                let mut razor_files = Vec::new();
                walk_razor_files(&proj.dir, filter, &mut razor_files)
                    .map_err(|err| format!("error scanning {}: {err}", proj.dir.display()))?;
                for file in razor_files {
                    let entry = file_map.entry(file).or_default();
                    for g in &proj.global_analyzer_config_files {
                        entry.insert(g.clone());
                    }
                }
            }
        }
    } else {
        for file in &discovery.files {
            if kind == WorkspaceKind::Folder && has_ignored_dir_component(root, file) {
                continue;
            }
            if filter.matches(file) {
                let entry = file_map.entry(file.clone()).or_default();
                for g in &discovery.global_configs {
                    entry.insert(g.clone());
                }
            }
        }
        if include_razor {
            let mut razor_files = Vec::new();
            walk_razor_files(root, filter, &mut razor_files)
                .map_err(|err| format!("error scanning {}: {err}", root.display()))?;
            for file in razor_files {
                let entry = file_map.entry(file).or_default();
                for g in &discovery.global_configs {
                    entry.insert(g.clone());
                }
            }
        }
    }

    Ok(())
}

fn format_project_error(err: ProjectError) -> String {
    match err {
        ProjectError::AmbiguousWorkspace { dir, candidates } => {
            let names: Vec<String> = candidates
                .iter()
                .map(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map_or_else(|| p.display().to_string(), str::to_string)
                })
                .collect();
            format!(
                "multiple workspace files found in '{}': {}. Specify a single workspace file or pass --folder to scan as a folder.",
                dir.display(),
                names.join(", ")
            )
        }
        other => other.to_string(),
    }
}

fn is_workspace_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("sln")
                || ext.eq_ignore_ascii_case("slnx")
                || ext.eq_ignore_ascii_case("slnf")
                || ext.eq_ignore_ascii_case("csproj")
        })
}

fn has_ignored_dir_component(root: &Path, file: &Path) -> bool {
    let rel = file.strip_prefix(root).unwrap_or(file);
    let Some(parent) = rel.parent() else {
        return false;
    };
    parent.components().any(|comp| {
        if let Component::Normal(os) = comp
            && let Some(name) = os.to_str()
        {
            IGNORED_DIRS
                .iter()
                .any(|ignored| ignored.eq_ignore_ascii_case(name))
        } else {
            false
        }
    })
}

/// Recursively collects `.cs` files from `paths`, skipping ignored build/VCS directories,
/// filtering by `filter`, deduplicating, and returning them in deterministic sorted order.
pub fn collect_cs_files(paths: &[PathBuf], filter: &FileFilter) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for path in paths {
        if !path.exists() {
            return Err(format!("path does not exist: {}", path.display()));
        }
        walk_path(path, filter, &mut files)
            .map_err(|err| format!("error scanning {}: {err}", path.display()))?;
    }

    files.sort();
    files.dedup();
    Ok(files)
}

fn walk_path(path: &Path, filter: &FileFilter, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if path.is_file() {
        if is_cs_file(path) && filter.matches(path) {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }

    if path.is_dir() {
        let mut entries: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let child = entry.path();
            if child.is_dir()
                && let Some(name) = entry.file_name().to_str()
                && IGNORED_DIRS.contains(&name)
            {
                continue;
            }
            entries.push(child);
        }
        entries.sort();

        for child in entries {
            walk_path(&child, filter, out)?;
        }
    }

    Ok(())
}

fn walk_razor_files(path: &Path, filter: &FileFilter, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if path.is_file() {
        if is_razor_file(path) && filter.matches(path) {
            out.push(path.to_path_buf());
        }
        return Ok(());
    }

    if path.is_dir() {
        let mut entries: Vec<PathBuf> = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let child = entry.path();
            if child.is_dir()
                && let Some(name) = entry.file_name().to_str()
                && IGNORED_DIRS
                    .iter()
                    .any(|ignored| ignored.eq_ignore_ascii_case(name))
            {
                continue;
            }
            entries.push(child);
        }
        entries.sort();

        for child in entries {
            walk_razor_files(&child, filter, out)?;
        }
    }

    Ok(())
}

fn is_cs_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cs"))
}

/// Returns `true` if `path` has a `.razor` or `.cshtml` extension (case-insensitive).
pub fn is_razor_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("razor") || ext.eq_ignore_ascii_case("cshtml"))
}

fn normalize_for_glob(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    raw.strip_prefix("./").unwrap_or(&raw).to_string()
}
