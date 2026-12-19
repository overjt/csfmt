//! Zero-dependency discovery and parsing for `.sln`, `.slnx`, `.csproj`, and
//! folder-based C# workspaces compatible with `dotnet format`.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::glob::GlobPattern;

/// Visual Studio solution folder type GUID (excluded when enumerating `.csproj` entries).
const SOLUTION_FOLDER_GUID: &str = "{2150E333-8FDC-42A3-9474-1A3956D46DE8}";

/// Kind of workspace target discovered by [`WorkspaceTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkspaceKind {
    Solution,
    SolutionXml,
    Project,
    Folder,
}

/// An entry parsed from a classic `.sln` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlnProjectEntry {
    pub type_guid: String,
    pub name: String,
    pub relative_path: String,
    pub project_guid: String,
}

/// A `<Compile Include="..." Exclude="..." />` item from a `.csproj` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileItem {
    pub include: String,
    pub exclude: Option<String>,
}

/// Parsed metadata and discovered C# source files for a single `.csproj`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInfo {
    pub name: String,
    pub path: PathBuf,
    pub dir: PathBuf,
    pub sdk_style: bool,
    pub enable_default_compile_items: bool,
    pub target_frameworks: Vec<String>,
    pub nullable: Option<String>,
    pub implicit_usings: Option<String>,
    pub define_constants: Vec<String>,
    pub default_item_excludes: Vec<String>,
    pub compile_includes: Vec<CompileItem>,
    pub compile_removes: Vec<String>,
    pub compile_updates: Vec<String>,
    pub global_analyzer_config_files: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
}

/// Result of discovering a `.sln`, `.slnx`, `.csproj`, or folder workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDiscovery {
    pub kind: WorkspaceKind,
    pub root: PathBuf,
    pub projects: Vec<ProjectInfo>,
    pub files: Vec<PathBuf>,
    pub global_configs: Vec<PathBuf>,
}

/// Errors returned during workspace / project discovery and parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectError {
    Io {
        path: PathBuf,
        message: String,
    },
    UnsupportedTarget(PathBuf),
    AmbiguousWorkspace {
        dir: PathBuf,
        candidates: Vec<PathBuf>,
    },
    ParseError {
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(f, "I/O error for '{}': {message}", path.display())
            }
            Self::UnsupportedTarget(path) => {
                write!(
                    f,
                    "unsupported workspace target '{}' (expected .sln, .slnx, .csproj, or directory)",
                    path.display()
                )
            }
            Self::AmbiguousWorkspace { dir, candidates } => {
                let names: Vec<String> = candidates
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                write!(
                    f,
                    "multiple workspace files found in '{}': {}",
                    dir.display(),
                    names.join(", ")
                )
            }
            Self::ParseError { path, message } => {
                write!(f, "failed to parse '{}': {message}", path.display())
            }
        }
    }
}

impl std::error::Error for ProjectError {}

/// Entry point for discovering C# solutions, projects, and folder workspaces.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkspaceTarget;

impl WorkspaceTarget {
    /// Discovers a workspace from a `.sln`, `.slnx`, `.csproj`, or directory path.
    ///
    /// When `path` is a directory:
    /// - If it contains a single `.sln` / `.slnx` file, that solution is loaded.
    /// - If it contains multiple solution files, [`ProjectError::AmbiguousWorkspace`] is returned.
    /// - Otherwise, if it contains a single `.csproj` file, that project is loaded.
    /// - If it contains multiple `.csproj` files, [`ProjectError::AmbiguousWorkspace`] is returned.
    /// - If it contains no solution or project files, falls back to [`Self::discover_folder`].
    pub fn discover(path: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
        let meta = std::fs::metadata(path).map_err(|e| ProjectError::Io {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;

        if meta.is_dir() {
            return discover_directory(path);
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());

        match ext.as_deref() {
            Some("sln") => discover_sln(path),
            Some("slnx") => discover_slnx(path),
            Some("csproj") => discover_single_csproj(path),
            _ => Err(ProjectError::UnsupportedTarget(path.to_path_buf())),
        }
    }

    /// Discovers all `.cs` files recursively in `path` (equivalent to `dotnet format --folder`),
    /// skipping `bin/`, `obj/`, and `.git/` directories.
    pub fn discover_folder(path: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
        let meta = std::fs::metadata(path).map_err(|e| ProjectError::Io {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        if !meta.is_dir() {
            return Err(ProjectError::UnsupportedTarget(path.to_path_buf()));
        }

        let root = normalize_path(path);
        let mut files = Vec::new();
        collect_cs_files_recursive(&root, true, &mut files)?;
        files.sort();
        files.dedup();

        Ok(WorkspaceDiscovery {
            kind: WorkspaceKind::Folder,
            root,
            projects: Vec::new(),
            files,
            global_configs: Vec::new(),
        })
    }
}

/// Parses `.csproj` entries from a classic `.sln` file, filtering out solution
/// folders (`{2150E333-8FDC-42A3-9474-1A3956D46DE8}`) and normalizing `\` to `/`.
pub fn parse_sln(content: &str) -> Vec<SlnProjectEntry> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut entries = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix("Project(") else {
            continue;
        };
        let Some((type_part, after_eq)) = rest.split_once('=') else {
            continue;
        };
        let Some(type_guid) = extract_quoted_string(type_part.trim().trim_end_matches(')')) else {
            continue;
        };
        if type_guid.eq_ignore_ascii_case(SOLUTION_FOLDER_GUID) {
            continue;
        }

        let fields = parse_quoted_csv(after_eq);
        if fields.len() < 3 {
            continue;
        }
        let name = fields[0].clone();
        let relative_path = normalize_relative_path_str(&fields[1]);
        let project_guid = fields[2].clone();

        if !relative_path.to_ascii_lowercase().ends_with(".csproj") {
            continue;
        }

        entries.push(SlnProjectEntry {
            type_guid,
            name,
            relative_path,
            project_guid,
        });
    }

    entries
}

/// Parses `.csproj` relative paths from a `.NET 9/10` XML `.slnx` solution file,
/// normalizing `\` to `/`.
pub fn parse_slnx(content: &str) -> Result<Vec<String>, String> {
    let events = parse_xml(content)?;
    let mut projects = Vec::new();

    for event in events {
        match event {
            XmlEvent::Start { name, attrs } | XmlEvent::Empty { name, attrs }
                if name.eq_ignore_ascii_case("Project") =>
            {
                if let Some(raw_path) = find_attr(&attrs, "Path") {
                    let normalized = normalize_relative_path_str(raw_path);
                    if normalized.to_ascii_lowercase().ends_with(".csproj") {
                        projects.push(normalized);
                    }
                }
            }
            _ => {}
        }
    }

    Ok(projects)
}

/// Parses a `.csproj` XML document into [`ProjectInfo`] metadata without scanning disk.
/// (`files` is empty; call [`resolve_project_files`] or [`WorkspaceTarget::discover`] to populate it.)
pub fn parse_csproj(path: &Path, content: &str) -> Result<ProjectInfo, ProjectError> {
    let events = parse_xml(content).map_err(|message| ProjectError::ParseError {
        path: path.to_path_buf(),
        message,
    })?;

    let normalized_path = normalize_path(path);
    let dir = normalized_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let name = normalized_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Project")
        .to_string();

    let mut sdk_style = false;
    let mut enable_default_compile_items: Option<bool> = None;
    let mut target_frameworks = Vec::new();
    let mut nullable = None;
    let mut implicit_usings = None;
    let mut define_constants = Vec::new();
    let mut default_item_excludes = Vec::new();
    let mut compile_includes = Vec::new();
    let mut compile_removes = Vec::new();
    let mut compile_updates = Vec::new();
    let mut global_analyzer_config_files = Vec::new();

    let mut tag_stack: Vec<String> = Vec::new();
    let mut text_buf = String::new();

    for event in events {
        match event {
            XmlEvent::Start {
                name: tag,
                attrs,
            } => {
                if (tag.eq_ignore_ascii_case("Project")
                    && tag_stack.is_empty()
                    && find_attr(&attrs, "Sdk").is_some_and(|s| !s.trim().is_empty()))
                    || (tag.eq_ignore_ascii_case("Sdk") && tag_stack.len() == 1)
                {
                    sdk_style = true;
                }

                handle_item_tag(
                    &tag,
                    &attrs,
                    &dir,
                    &mut compile_includes,
                    &mut compile_removes,
                    &mut compile_updates,
                    &mut global_analyzer_config_files,
                );

                tag_stack.push(tag);
                text_buf.clear();
            }
            XmlEvent::Empty {
                name: tag,
                attrs,
            } => {
                if (tag.eq_ignore_ascii_case("Project")
                    && tag_stack.is_empty()
                    && find_attr(&attrs, "Sdk").is_some_and(|s| !s.trim().is_empty()))
                    || (tag.eq_ignore_ascii_case("Sdk") && tag_stack.len() == 1)
                {
                    sdk_style = true;
                }

                handle_item_tag(
                    &tag,
                    &attrs,
                    &dir,
                    &mut compile_includes,
                    &mut compile_removes,
                    &mut compile_updates,
                    &mut global_analyzer_config_files,
                );
            }
            XmlEvent::Text(t) => {
                if !tag_stack.is_empty() {
                    text_buf.push_str(&t);
                }
            }
            XmlEvent::End(tag) => {
                let value = text_buf.trim();
                let in_property_group = tag_stack
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|parent| parent.eq_ignore_ascii_case("PropertyGroup"));

                if in_property_group && !value.is_empty() {
                    match tag.to_ascii_lowercase().as_str() {
                        "enabledefaultcompileitems" => {
                            if value.eq_ignore_ascii_case("true") {
                                enable_default_compile_items = Some(true);
                            } else if value.eq_ignore_ascii_case("false") {
                                enable_default_compile_items = Some(false);
                            }
                        }
                        "targetframework" | "targetframeworks" => {
                            for item in split_msbuild_list(value) {
                                if !target_frameworks.contains(&item) {
                                    target_frameworks.push(item);
                                }
                            }
                        }
                        "nullable" if !contains_msbuild_var(value) => {
                            nullable = Some(value.to_string());
                        }
                        "implicitusings" if !contains_msbuild_var(value) => {
                            implicit_usings = Some(value.to_string());
                        }
                        "defineconstants" => {
                            for item in split_msbuild_list(value) {
                                if !define_constants.contains(&item) {
                                    define_constants.push(item);
                                }
                            }
                        }
                        "defaultitemexcludes" => {
                            for item in split_msbuild_list(value) {
                                let norm = expand_msbuild_dir_vars(&item).replace('\\', "/");
                                if !norm.is_empty() && !default_item_excludes.contains(&norm) {
                                    default_item_excludes.push(norm);
                                }
                            }
                        }
                        _ => {}
                    }
                }

                // Pop matching tag (tolerant to minor nesting issues).
                if let Some(pos) = tag_stack
                    .iter()
                    .rposition(|open| open.eq_ignore_ascii_case(&tag))
                {
                    tag_stack.truncate(pos);
                }
                text_buf.clear();
            }
        }
    }

    global_analyzer_config_files.sort();
    global_analyzer_config_files.dedup();

    Ok(ProjectInfo {
        name,
        path: normalized_path,
        dir,
        sdk_style,
        enable_default_compile_items: enable_default_compile_items.unwrap_or(sdk_style),
        target_frameworks,
        nullable,
        implicit_usings,
        define_constants,
        default_item_excludes,
        compile_includes,
        compile_removes,
        compile_updates,
        global_analyzer_config_files,
        files: Vec::new(),
    })
}

/// Resolves the actual `.cs` files on disk for a parsed [`ProjectInfo`],
/// applying `enable_default_compile_items`, `default_item_excludes`,
/// `<Compile Include>` / `Exclude`, and `<Compile Remove>`.
pub fn resolve_project_files(project: &mut ProjectInfo) -> Result<(), ProjectError> {
    let mut files = BTreeSet::new();

    let default_exclude_matchers: Vec<PathMatcher> = project
        .default_item_excludes
        .iter()
        .filter_map(|pat| PathMatcher::from_msbuild_pattern(&project.dir, pat))
        .collect();

    if project.enable_default_compile_items && project.dir.is_dir() {
        let mut discovered = Vec::new();
        collect_cs_files_recursive(&project.dir, true, &mut discovered)?;
        for file in discovered {
            let norm = normalize_path(&file);
            if !default_exclude_matchers.iter().any(|m| m.matches(&norm)) {
                files.insert(norm);
            }
        }
    }

    for item in &project.compile_includes {
        let exclude_matchers: Vec<PathMatcher> = item
            .exclude
            .as_deref()
            .into_iter()
            .flat_map(split_msbuild_list_raw)
            .filter_map(|pat| PathMatcher::from_msbuild_pattern(&project.dir, &pat))
            .collect();

        for raw_pat in split_msbuild_list_raw(&item.include) {
            let expanded = expand_msbuild_dir_vars(&raw_pat).replace('\\', "/");
            if expanded.is_empty() || contains_msbuild_var(&expanded) {
                continue;
            }
            if has_glob_meta(&expanded) {
                if let Some((base_dir, glob)) = split_base_and_glob(&project.dir, &expanded)
                    && base_dir.is_dir()
                {
                    let mut candidates = Vec::new();
                    collect_files_for_glob(&base_dir, &mut candidates)?;
                    for cand in candidates {
                        let norm = normalize_path(&cand);
                        let Some(rel) = norm.strip_prefix(&base_dir).ok() else {
                            continue;
                        };
                        let rel_str = rel.to_string_lossy().replace('\\', "/");
                        if glob.is_match(&rel_str)
                            && !exclude_matchers.iter().any(|m| m.matches(&norm))
                        {
                            files.insert(norm);
                        }
                    }
                }
            } else {
                let candidate = join_normalized(&project.dir, &expanded);
                if candidate.is_file() && !exclude_matchers.iter().any(|m| m.matches(&candidate)) {
                    files.insert(candidate);
                }
            }
        }
    }

    let remove_matchers: Vec<PathMatcher> = project
        .compile_removes
        .iter()
        .flat_map(|r| split_msbuild_list_raw(r))
        .filter_map(|pat| PathMatcher::from_msbuild_pattern(&project.dir, &pat))
        .collect();

    if !remove_matchers.is_empty() {
        files.retain(|f| !remove_matchers.iter().any(|m| m.matches(f)));
    }

    project.files = files.into_iter().collect();
    Ok(())
}

fn discover_directory(dir: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
    let mut solutions = Vec::new();
    let mut projects = Vec::new();

    let entries = std::fs::read_dir(dir).map_err(|e| ProjectError::Io {
        path: dir.to_path_buf(),
        message: e.to_string(),
    })?;

    for entry in entries {
        let entry = entry.map_err(|e| ProjectError::Io {
            path: dir.to_path_buf(),
            message: e.to_string(),
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("sln" | "slnx") => solutions.push(path),
            Some("csproj") => projects.push(path),
            _ => {}
        }
    }

    solutions.sort();
    projects.sort();

    if solutions.len() == 1 {
        let sln = &solutions[0];
        if sln
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("slnx"))
        {
            return discover_slnx(sln);
        }
        return discover_sln(sln);
    }
    if solutions.len() > 1 {
        return Err(ProjectError::AmbiguousWorkspace {
            dir: dir.to_path_buf(),
            candidates: solutions,
        });
    }

    if projects.len() == 1 {
        return discover_single_csproj(&projects[0]);
    }
    if projects.len() > 1 {
        return Err(ProjectError::AmbiguousWorkspace {
            dir: dir.to_path_buf(),
            candidates: projects,
        });
    }

    WorkspaceTarget::discover_folder(dir)
}

fn discover_sln(sln_path: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
    let content = std::fs::read_to_string(sln_path).map_err(|e| ProjectError::Io {
        path: sln_path.to_path_buf(),
        message: e.to_string(),
    })?;
    let root = normalize_path(sln_path);
    let base_dir = root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let entries = parse_sln(&content);
    let mut project_paths = Vec::with_capacity(entries.len());
    for entry in entries {
        project_paths.push(join_normalized(&base_dir, &entry.relative_path));
    }

    assemble_solution(WorkspaceKind::Solution, root, project_paths)
}

fn discover_slnx(slnx_path: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
    let content = std::fs::read_to_string(slnx_path).map_err(|e| ProjectError::Io {
        path: slnx_path.to_path_buf(),
        message: e.to_string(),
    })?;
    let root = normalize_path(slnx_path);
    let base_dir = root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let rel_paths = parse_slnx(&content).map_err(|message| ProjectError::ParseError {
        path: root.clone(),
        message,
    })?;
    let project_paths = rel_paths
        .into_iter()
        .map(|rel| join_normalized(&base_dir, &rel))
        .collect();

    assemble_solution(WorkspaceKind::SolutionXml, root, project_paths)
}

fn assemble_solution(
    kind: WorkspaceKind,
    root: PathBuf,
    project_paths: Vec<PathBuf>,
) -> Result<WorkspaceDiscovery, ProjectError> {
    let mut projects = Vec::with_capacity(project_paths.len());
    let mut all_files = BTreeSet::new();
    let mut all_globals = BTreeSet::new();

    for proj_path in project_paths {
        let mut info = load_csproj(&proj_path)?;
        resolve_project_files(&mut info)?;
        for f in &info.files {
            all_files.insert(f.clone());
        }
        for g in &info.global_analyzer_config_files {
            all_globals.insert(g.clone());
        }
        projects.push(info);
    }

    Ok(WorkspaceDiscovery {
        kind,
        root,
        projects,
        files: all_files.into_iter().collect(),
        global_configs: all_globals.into_iter().collect(),
    })
}

fn discover_single_csproj(csproj_path: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
    let mut info = load_csproj(csproj_path)?;
    resolve_project_files(&mut info)?;
    let root = info.path.clone();
    let files = info.files.clone();
    let global_configs = info.global_analyzer_config_files.clone();

    Ok(WorkspaceDiscovery {
        kind: WorkspaceKind::Project,
        root,
        projects: vec![info],
        files,
        global_configs,
    })
}

fn load_csproj(path: &Path) -> Result<ProjectInfo, ProjectError> {
    let content = std::fs::read_to_string(path).map_err(|e| ProjectError::Io {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    parse_csproj(path, &content)
}

fn handle_item_tag(
    tag: &str,
    attrs: &[(String, String)],
    project_dir: &Path,
    compile_includes: &mut Vec<CompileItem>,
    compile_removes: &mut Vec<String>,
    compile_updates: &mut Vec<String>,
    global_analyzer_config_files: &mut Vec<PathBuf>,
) {
    if tag.eq_ignore_ascii_case("Compile") {
        if let Some(include) = find_attr(attrs, "Include") {
            let exclude = find_attr(attrs, "Exclude").map(str::to_string);
            compile_includes.push(CompileItem {
                include: include.to_string(),
                exclude,
            });
        }
        if let Some(remove) = find_attr(attrs, "Remove") {
            compile_removes.push(remove.to_string());
        }
        if let Some(update) = find_attr(attrs, "Update") {
            compile_updates.push(update.to_string());
        }
    } else if tag.eq_ignore_ascii_case("GlobalAnalyzerConfigFiles") {
        if let Some(include) = find_attr(attrs, "Include") {
            for raw in split_msbuild_list_raw(include) {
                let expanded = expand_msbuild_dir_vars(&raw).replace('\\', "/");
                if !expanded.is_empty() && !contains_msbuild_var(&expanded) {
                    global_analyzer_config_files.push(join_normalized(project_dir, &expanded));
                }
            }
        }
    } else if tag.eq_ignore_ascii_case("EditorConfigFiles")
        && let Some(include) = find_attr(attrs, "Include")
    {
        for raw in split_msbuild_list_raw(include) {
            let expanded = expand_msbuild_dir_vars(&raw).replace('\\', "/");
            if !expanded.is_empty()
                && !contains_msbuild_var(&expanded)
                && expanded.to_ascii_lowercase().ends_with(".globalconfig")
            {
                global_analyzer_config_files.push(join_normalized(project_dir, &expanded));
            }
        }
    }
}

// =============================================================================
// Path matching & filesystem walking helpers
// =============================================================================

#[derive(Debug, Clone)]
enum PathMatcher {
    Exact(PathBuf),
    DirOrFile(PathBuf),
    Glob { base_dir: PathBuf, pattern: GlobPattern },
}

impl PathMatcher {
    fn from_msbuild_pattern(project_dir: &Path, raw: &str) -> Option<Self> {
        let expanded = expand_msbuild_dir_vars(raw).replace('\\', "/");
        let trimmed = expanded.trim().trim_end_matches('/');
        if trimmed.is_empty() || contains_msbuild_var(trimmed) {
            return None;
        }
        if has_glob_meta(trimmed) {
            let (base_dir, pattern) = split_base_and_glob(project_dir, trimmed)?;
            Some(Self::Glob { base_dir, pattern })
        } else {
            let path = join_normalized(project_dir, trimmed);
            if trimmed.to_ascii_lowercase().ends_with(".cs") {
                Some(Self::Exact(path))
            } else {
                Some(Self::DirOrFile(path))
            }
        }
    }

    fn matches(&self, candidate: &Path) -> bool {
        match self {
            Self::Exact(target) => candidate == target,
            Self::DirOrFile(target) => candidate == target || candidate.starts_with(target),
            Self::Glob { base_dir, pattern } => {
                let Ok(rel) = candidate.strip_prefix(base_dir) else {
                    return false;
                };
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                pattern.is_match(&rel_str)
            }
        }
    }
}

fn split_base_and_glob(project_dir: &Path, pattern: &str) -> Option<(PathBuf, GlobPattern)> {
    let norm = pattern.replace('\\', "/");
    let (mut base, rest) = if is_windows_drive_path(&norm) {
        (PathBuf::from(&norm[..3]), &norm[3..])
    } else if let Some(after_root) = norm.strip_prefix('/') {
        (PathBuf::from("/"), after_root)
    } else {
        (project_dir.to_path_buf(), norm.as_str())
    };

    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }

    let first_glob_idx = segments
        .iter()
        .position(|seg| has_glob_meta(seg))
        .unwrap_or(segments.len());

    for seg in &segments[..first_glob_idx] {
        base.push(seg);
    }
    let base_dir = normalize_path(&base);

    let tail = segments[first_glob_idx..].join("/");
    // Leading `/` anchors the pattern to `base_dir` per MSBuild glob semantics
    // (`*.cs` matches direct children only; `**/*.cs` matches recursively).
    let anchored = format!("/{tail}");
    Some((base_dir, GlobPattern::compile(&anchored)))
}

fn collect_cs_files_recursive(
    dir: &Path,
    skip_default_dirs: bool,
    out: &mut Vec<PathBuf>,
) -> Result<(), ProjectError> {
    let entries = std::fs::read_dir(dir).map_err(|e| ProjectError::Io {
        path: dir.to_path_buf(),
        message: e.to_string(),
    })?;

    for entry in entries {
        let entry = entry.map_err(|e| ProjectError::Io {
            path: dir.to_path_buf(),
            message: e.to_string(),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| ProjectError::Io {
            path: path.clone(),
            message: e.to_string(),
        })?;

        if file_type.is_dir() {
            if skip_default_dirs
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_default_excluded_dir)
            {
                continue;
            }
            collect_cs_files_recursive(&path, skip_default_dirs, out)?;
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cs"))
        {
            out.push(normalize_path(&path));
        }
    }
    Ok(())
}

fn collect_files_for_glob(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), ProjectError> {
    let entries = std::fs::read_dir(dir).map_err(|e| ProjectError::Io {
        path: dir.to_path_buf(),
        message: e.to_string(),
    })?;

    for entry in entries {
        let entry = entry.map_err(|e| ProjectError::Io {
            path: dir.to_path_buf(),
            message: e.to_string(),
        })?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| ProjectError::Io {
            path: path.clone(),
            message: e.to_string(),
        })?;

        if file_type.is_dir() {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == ".git")
            {
                continue;
            }
            collect_files_for_glob(&path, out)?;
        } else if file_type.is_file() {
            out.push(normalize_path(&path));
        }
    }
    Ok(())
}

fn is_default_excluded_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case("bin") || name.eq_ignore_ascii_case("obj") || name == ".git"
}

fn has_glob_meta(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[') || s.contains('{')
}

fn contains_msbuild_var(s: &str) -> bool {
    s.contains("$(")
}

fn expand_msbuild_dir_vars(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for needle in [
        "$(MSBuildThisFileDirectory)\\",
        "$(MSBuildThisFileDirectory)/",
        "$(MSBuildThisFileDirectory)",
        "$(msbuildthisfiledirectory)\\",
        "$(msbuildthisfiledirectory)/",
        "$(msbuildthisfiledirectory)",
        "$(MSBuildProjectDirectory)\\",
        "$(MSBuildProjectDirectory)/",
        "$(MSBuildProjectDirectory)",
        "$(msbuildprojectdirectory)\\",
        "$(msbuildprojectdirectory)/",
        "$(msbuildprojectdirectory)",
    ] {
        s = replace_ascii_case_insensitive(&s, needle, "");
    }
    s
}

fn replace_ascii_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    let lower_h = haystack.to_ascii_lowercase();
    let lower_n = needle.to_ascii_lowercase();
    if lower_n.is_empty() || !lower_h.contains(&lower_n) {
        return haystack.to_string();
    }
    let mut out = String::with_capacity(haystack.len());
    let mut cursor = 0usize;
    while let Some(rel_idx) = lower_h[cursor..].find(&lower_n) {
        let abs_idx = cursor + rel_idx;
        out.push_str(&haystack[cursor..abs_idx]);
        out.push_str(replacement);
        cursor = abs_idx + lower_n.len();
    }
    out.push_str(&haystack[cursor..]);
    out
}

fn split_msbuild_list(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !contains_msbuild_var(s))
        .map(str::to_string)
        .collect()
}

fn split_msbuild_list_raw(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Normalizes a path cross-platform (Windows, Linux, macOS):
/// converts Windows `\` separators to `/` (preserving `\\?\` verbatim prefixes),
/// collapses `.` and `..` segments cleanly, and never pops past a root or Windows drive prefix.
pub fn normalize_path(path: &Path) -> PathBuf {
    let owned_converted: Option<PathBuf> = path.to_str().and_then(|s| {
        if !s.starts_with(r"\\?\") && s.contains('\\') {
            Some(PathBuf::from(s.replace('\\', "/")))
        } else {
            None
        }
    });
    let effective = owned_converted.as_deref().unwrap_or(path);

    let mut out = PathBuf::new();
    for comp in effective.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let last_is_poppable = match out.components().next_back() {
                    Some(Component::Normal(s)) => !is_windows_drive_component(s),
                    _ => false,
                };
                if last_is_poppable {
                    out.pop();
                } else {
                    let anchored_at_drive = matches!(
                        out.components().next_back(),
                        Some(Component::Normal(s)) if is_windows_drive_component(s)
                    );
                    if !out.has_root() && !anchored_at_drive {
                        out.push(comp.as_os_str());
                    }
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn is_windows_drive_component(s: &std::ffi::OsStr) -> bool {
    let Some(text) = s.to_str() else {
        return false;
    };
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_windows_drive_path(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn join_normalized(base: &Path, rel_or_abs: &str) -> PathBuf {
    let trimmed = rel_or_abs.trim();
    if trimmed.starts_with(r"\\?\") {
        return PathBuf::from(trimmed);
    }
    let norm = trimmed.replace('\\', "/");
    if norm.starts_with('/') || is_windows_drive_path(&norm) {
        normalize_path(Path::new(&norm))
    } else {
        normalize_path(&base.join(&norm))
    }
}

fn normalize_relative_path_str(raw: &str) -> String {
    let norm = normalize_path(Path::new(raw.trim()));
    norm.to_string_lossy().replace('\\', "/")
}

// =============================================================================
// `.sln` line helpers
// =============================================================================

fn extract_quoted_string(s: &str) -> Option<String> {
    let start = s.find('"')?;
    let rest = &s[start + 1..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn parse_quoted_csv(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            let mut buf = String::new();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                buf.push(c);
            }
            out.push(buf);
        }
    }
    out
}

// =============================================================================
// Lightweight zero-dependency XML tokenizer for `.slnx` and `.csproj`
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum XmlEvent {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
    },
    Empty {
        name: String,
        attrs: Vec<(String, String)>,
    },
    End(String),
    Text(String),
}

fn find_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn parse_xml(input: &str) -> Result<Vec<XmlEvent>, String> {
    let s = input.strip_prefix('\u{feff}').unwrap_or(input);
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut events = Vec::new();

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Comment: <!-- ... -->
            if s[i..].starts_with("<!--") {
                let Some(end_rel) = s[i + 4..].find("-->") else {
                    return Err("unterminated XML comment".to_string());
                };
                i = i + 4 + end_rel + 3;
                continue;
            }
            // CDATA: <![CDATA[ ... ]]>
            if s[i..].starts_with("<![CDATA[") {
                let Some(end_rel) = s[i + 9..].find("]]>") else {
                    return Err("unterminated CDATA section".to_string());
                };
                let text = &s[i + 9..i + 9 + end_rel];
                events.push(XmlEvent::Text(text.to_string()));
                i = i + 9 + end_rel + 3;
                continue;
            }
            // Processing instruction: <? ... ?>
            if s[i..].starts_with("<?") {
                let Some(end_rel) = s[i + 2..].find("?>") else {
                    return Err("unterminated XML processing instruction".to_string());
                };
                i = i + 2 + end_rel + 2;
                continue;
            }
            // DOCTYPE / declaration: <! ... >
            if s[i..].starts_with("<!") {
                let Some(end_rel) = s[i + 2..].find('>') else {
                    return Err("unterminated XML declaration".to_string());
                };
                i = i + 2 + end_rel + 1;
                continue;
            }
            // Closing tag: </Name>
            if s[i..].starts_with("</") {
                let Some(end_rel) = s[i + 2..].find('>') else {
                    return Err("unterminated closing XML tag".to_string());
                };
                let tag_name = s[i + 2..i + 2 + end_rel].trim().to_string();
                events.push(XmlEvent::End(tag_name));
                i = i + 2 + end_rel + 1;
                continue;
            }

            // Start or Empty tag: <Name attr="val" ... [/]>
            i += 1; // skip '<'
            skip_xml_ws(bytes, &mut i);
            let name_start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            if i == name_start {
                return Err("expected XML tag name after '<'".to_string());
            }
            let tag_name = s[name_start..i].to_string();
            let mut attrs = Vec::new();
            let mut is_empty = false;

            loop {
                skip_xml_ws(bytes, &mut i);
                if i >= bytes.len() {
                    return Err(format!("unterminated XML tag '<{tag_name}'"));
                }
                if bytes[i] == b'/' {
                    i += 1;
                    skip_xml_ws(bytes, &mut i);
                    if i < bytes.len() && bytes[i] == b'>' {
                        i += 1;
                        is_empty = true;
                        break;
                    }
                    return Err(format!("expected '>' after '/' in '<{tag_name}'"));
                }
                if bytes[i] == b'>' {
                    i += 1;
                    break;
                }

                // Attribute name
                let attr_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'='
                    && bytes[i] != b'>'
                    && bytes[i] != b'/'
                {
                    i += 1;
                }
                if i == attr_start {
                    return Err(format!("unexpected character in tag '<{tag_name}'"));
                }
                let attr_name = s[attr_start..i].to_string();

                skip_xml_ws(bytes, &mut i);
                if i >= bytes.len() || bytes[i] != b'=' {
                    return Err(format!(
                        "expected '=' after attribute '{attr_name}' in '<{tag_name}'"
                    ));
                }
                i += 1; // skip '='
                skip_xml_ws(bytes, &mut i);

                if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
                    return Err(format!(
                        "expected quoted value for attribute '{attr_name}' in '<{tag_name}'"
                    ));
                }
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(format!(
                        "unterminated attribute value for '{attr_name}' in '<{tag_name}'"
                    ));
                }
                let raw_val = &s[val_start..i];
                i += 1; // skip closing quote
                attrs.push((attr_name, unescape_xml(raw_val)));
            }

            if is_empty {
                events.push(XmlEvent::Empty {
                    name: tag_name,
                    attrs,
                });
            } else {
                events.push(XmlEvent::Start {
                    name: tag_name,
                    attrs,
                });
            }
        } else {
            let text_start = i;
            while i < bytes.len() && bytes[i] != b'<' {
                i += 1;
            }
            let text = unescape_xml(&s[text_start..i]);
            events.push(XmlEvent::Text(text));
        }
    }

    Ok(events)
}

fn skip_xml_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            match entity {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    if let Ok(code) = u32::from_str_radix(&entity[2..], 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    } else {
                        out.push('&');
                        out.push_str(entity);
                        out.push(';');
                    }
                }
                _ if entity.starts_with('#') => {
                    if let Ok(code) = entity[1..].parse::<u32>()
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    } else {
                        out.push('&');
                        out.push_str(entity);
                        out.push(';');
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            rest = &after_amp[semi + 1..];
        } else {
            out.push('&');
            rest = after_amp;
        }
    }
    out.push_str(rest);
    out
}
