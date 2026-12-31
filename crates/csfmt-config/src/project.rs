//! Zero-dependency discovery and parsing for `.sln`, `.slnx`, `.csproj`, and
//! folder-based C# workspaces compatible with `dotnet format`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::glob::GlobPattern;
use crate::package_sources::{PackageFiles, PackageItem, package_items};
use crate::symbols::{
    BuildInput, PropertyAssignment, evaluate_build, evaluate_conditions, negate_condition,
};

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

/// What a `<Compile>` item element does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileOperation {
    Include(CompileItem),
    Remove(String),
}

/// A `<Compile>` item element in evaluation order, with every condition that guards it
/// (its own, its enclosing groups', `<Choose>` branches').
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileStep {
    pub operation: CompileOperation,
    pub conditions: Vec<String>,
    /// Directory of the file the item is in (for relative `Exists(...)` paths).
    pub dir: PathBuf,
}

/// One build of a project as `dotnet format` opens it: one per target framework of a
/// multi-targeted project (`<TargetFrameworks>`), else a single one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectBuild {
    pub target_framework: Option<String>,
    /// Preprocessor symbols of this build (see [`crate::symbols`]).
    pub preprocessor_symbols: Vec<String>,
    /// C# language version of this build (see [`crate::symbols::project_language_version`]):
    /// `dotnet format style` gates code-style analyzers on it, per target framework.
    pub language_version: crate::symbols::LanguageVersion,
    /// The diagnostic ids of `<NoWarn>`: the compilation suppresses them, so `dotnet format
    /// style` neither reports nor fixes them.
    pub no_warn: Vec<String>,
    /// The `.cs` files this build compiles (filled by [`resolve_project_files`]).
    pub files: Vec<PathBuf>,
    /// The `.cs` files NuGet packages add to this build (see [`crate::package_sources`]). They are
    /// outside the project: only `format` commands handle them, like `dotnet format`.
    pub package_files: Vec<PathBuf>,
    /// The build's properties, for item conditions.
    pub(crate) props: BTreeMap<String, String>,
}

/// An item that adds references or `using`s to the compilation (see [`crate::references`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReferenceItem {
    /// `Reference`, `PackageReference`, ... in lower case.
    pub tag: String,
    /// The `Include`, unexpanded.
    pub include: String,
    pub hint_path: Option<String>,
    pub conditions: Vec<String>,
    /// Directory of the file it is in.
    pub dir: PathBuf,
}

/// The item types collected as [`ReferenceItem`]s.
const REFERENCE_ITEMS: [&str; 7] = [
    "reference", "comreference", "packagereference", "globalpackagereference", "projectreference",
    "frameworkreference", "using",
];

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
    /// Preprocessor symbols of the project's first build (see [`crate::symbols`]).
    pub preprocessor_symbols: Vec<String>,
    /// C# language version of the project's first build.
    pub language_version: crate::symbols::LanguageVersion,
    pub default_item_excludes: Vec<String>,
    pub compile_includes: Vec<CompileItem>,
    pub compile_removes: Vec<String>,
    pub compile_updates: Vec<String>,
    pub global_analyzer_config_files: Vec<PathBuf>,
    pub props_files: Vec<PathBuf>,
    /// `<Compile>` items in evaluation order (the SDK's default glob comes before
    /// `compile_steps[default_items_at]`: after `Directory.Build.props`).
    pub compile_steps: Vec<CompileStep>,
    pub default_items_at: usize,
    /// Index in `compile_steps` where the packages' `.targets` items go.
    package_targets_at: usize,
    /// `$(MSBuildProjectExtensionsPath)`: holds the files `dotnet restore` generates.
    pub(crate) extensions_dir: PathBuf,
    /// The builds `dotnet format` opens, in target framework order.
    pub builds: Vec<ProjectBuild>,
    /// The `Sdk` of the project (`Microsoft.NET.Sdk.Web`); empty for an old-style project.
    pub(crate) sdk: String,
    pub(crate) reference_items: Vec<ReferenceItem>,
    /// Union of the builds' files.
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
    /// Problems met while loading the workspace that `dotnet format` reports as warnings
    /// and goes on (a solution's project that is missing or cannot be loaded is skipped).
    pub warnings: Vec<String>,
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
            Some("slnf") => discover_slnf(path),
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
            warnings: Vec::new(),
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

/// Discovers an MSBuild directory build file (such as `Directory.Build.props` or
/// `Directory.Build.targets`) starting from `project_dir` and walking upward until
/// the first directory containing a matching file (case-insensitive on filename),
/// then recursively following any `<Import Project="..." />` chain (including
/// `$([MSBuild]::GetPathOfFileAbove(...))`, `$([MSBuild]::GetDirectoryNameOfFileAbove(...))`,
/// `$(MSBuildThisFileDirectory)`, and relative paths) with cycle protection.
///
/// Returned paths are normalized and ordered in evaluation order: highest/earliest
/// imported ancestors first, down to the nearest matching file last.
pub fn find_directory_build_files(project_dir: &Path, file_name: &str) -> Vec<PathBuf> {
    let norm_proj_dir = normalize_path(project_dir);
    let Some(nearest) = find_nearest_file_above(&norm_proj_dir, file_name) else {
        return Vec::new();
    };
    let mut visited = BTreeSet::new();
    let mut out = Vec::new();
    collect_import_chain(&nearest, &norm_proj_dir, &mut visited, &mut out);
    out
}

/// Parses a `.csproj` XML document into [`ProjectInfo`] metadata without scanning disk.
/// (`files` and `props_files` are empty; call [`resolve_project_files`] or
/// [`WorkspaceTarget::discover`] to apply `Directory.Build.props`/`.targets` inheritance
/// and scan source files on disk.)
pub fn parse_csproj(path: &Path, content: &str) -> Result<ProjectInfo, ProjectError> {
    let mut eval = ProjectEvaluator::new(path);
    let csproj_path = eval.path.clone();
    eval.evaluate_xml_str(&csproj_path, content, true, false)?;
    Ok(eval.finish())
}

struct ProjectEvaluator {
    name: String,
    path: PathBuf,
    dir: PathBuf,
    sdk_style: bool,
    sdk: String,
    reference_items: Vec<ReferenceItem>,
    enable_default_compile_items: Option<bool>,
    target_frameworks: Vec<String>,
    nullable: Option<String>,
    implicit_usings: Option<String>,
    define_constants: Vec<String>,
    property_assignments: Vec<PropertyAssignment>,
    /// Index in `property_assignments` where the SDK targets phase starts.
    targets_at: Option<usize>,
    /// `<TargetFrameworks>` / `<TargetFramework>` were assigned.
    saw_target_frameworks: bool,
    saw_target_framework: bool,
    default_item_excludes: Vec<String>,
    compile_includes: Vec<CompileItem>,
    compile_removes: Vec<String>,
    compile_updates: Vec<String>,
    compile_steps: Vec<CompileStep>,
    default_items_at: usize,
    /// Index in `compile_steps` where `Directory.Build.targets` starts.
    package_targets_at: Option<usize>,
    /// `$(MSBuildProjectExtensionsPath)`.
    extensions_dir: PathBuf,
    global_analyzer_config_files: Vec<PathBuf>,
    props_files: Vec<PathBuf>,
    props: BTreeMap<String, String>,
    visited_imports: BTreeSet<PathBuf>,
}

impl ProjectEvaluator {
    fn new(path: &Path) -> Self {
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

        let mut props = BTreeMap::new();
        props.insert("msbuildprojectname".to_string(), name.clone());
        if let Some(file_name) = normalized_path.file_name().and_then(|s| s.to_str()) {
            props.insert("msbuildprojectfile".to_string(), file_name.to_string());
        }
        if let Some(ext) = normalized_path.extension().and_then(|s| s.to_str()) {
            props.insert("msbuildprojectextension".to_string(), format!(".{ext}"));
        }

        Self {
            name,
            path: normalized_path,
            dir,
            sdk_style: false,
            sdk: String::new(),
            reference_items: Vec::new(),
            enable_default_compile_items: None,
            target_frameworks: Vec::new(),
            nullable: None,
            implicit_usings: None,
            define_constants: Vec::new(),
            property_assignments: Vec::new(),
            targets_at: None,
            saw_target_frameworks: false,
            saw_target_framework: false,
            default_item_excludes: Vec::new(),
            compile_includes: Vec::new(),
            compile_removes: Vec::new(),
            compile_updates: Vec::new(),
            compile_steps: Vec::new(),
            default_items_at: 0,
            package_targets_at: None,
            extensions_dir: PathBuf::new(),
            global_analyzer_config_files: Vec::new(),
            props_files: Vec::new(),
            props,
            visited_imports: BTreeSet::new(),
        }
    }

    /// `$(MSBuildProjectExtensionsPath)`, where NuGet writes its generated files: `obj/` unless
    /// `Directory.Build.props` moves it (the only file read so far, like in MSBuild).
    fn project_extensions_dir(&self) -> PathBuf {
        let prop = |name: &str| self.props.get(name).map(|v| v.trim()).filter(|v| !v.is_empty());
        if let Some(path) =
            prop("msbuildprojectextensionspath").or_else(|| prop("baseintermediateoutputpath"))
        {
            return join_normalized(&self.dir, &path.replace('\\', "/"));
        }
        if prop("useartifactsoutput").is_some_and(|v| v.eq_ignore_ascii_case("true"))
            || prop("artifactspath").is_some()
        {
            let root = match prop("artifactspath") {
                Some(path) => Some(join_normalized(&self.dir, &path.replace('\\', "/"))),
                None => find_nearest_file_above(&self.dir, "Directory.Build.props")
                    .and_then(|p| p.parent().map(|d| d.join("artifacts"))),
            };
            if let Some(root) = root {
                return root.join("obj").join(&self.name);
            }
        }
        self.dir.join("obj")
    }

    /// Keeps the first SDK's name (`Name/1.0` pins a version; `;` separates several).
    fn set_sdk(&mut self, attrs: &[(String, String)]) {
        if self.sdk.is_empty()
            && let Some(sdk) = find_attr(attrs, "Sdk").or_else(|| find_attr(attrs, "Name"))
        {
            self.sdk = sdk.split('/').next().unwrap_or_default().trim().to_string();
        }
    }

    fn evaluate_imported_file(&mut self, path: &Path) {
        let norm = normalize_path(path);
        if !self.visited_imports.insert(norm.clone()) {
            return;
        }
        let Ok(content) = std::fs::read_to_string(&norm) else {
            return;
        };
        let _ = self.evaluate_xml_str(&norm, &content, false, true);
        self.props_files.push(norm);
    }

    fn evaluate_xml_str(
        &mut self,
        file_path: &Path,
        content: &str,
        is_main_project: bool,
        follow_imports: bool,
    ) -> Result<(), ProjectError> {
        // MSBuild rejects a malformed project file (the project is then not loaded); an
        // imported file that is malformed is ignored, like a missing one.
        let parsed = parse_xml(content).and_then(|events| {
            if is_main_project {
                check_project_xml(&events)?;
            }
            Ok(events)
        });
        let events = match parsed {
            Ok(events) => events,
            Err(message) => {
                if is_main_project {
                    return Err(ProjectError::ParseError {
                        path: file_path.to_path_buf(),
                        message,
                    });
                }
                return Ok(());
            }
        };

        let file_dir = file_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        let mut tag_stack: Vec<String> = Vec::new();
        // Conditions each open element adds, parallel to `tag_stack`: its `Condition`
        // attribute and, for a `<When>` / `<Otherwise>`, the negated conditions of the
        // `<Choose>` branches before it.
        let mut cond_stack: Vec<Vec<String>> = Vec::new();
        // Open `<Choose>` elements: their depth in `tag_stack` and their `<When>` conditions.
        let mut choose_frames: Vec<(usize, Vec<String>)> = Vec::new();
        let mut text_buf = String::new();

        for event in events {
            match event {
                XmlEvent::Start { name: tag, attrs } => {
                    if is_main_project
                        && ((tag.eq_ignore_ascii_case("Project")
                            && tag_stack.is_empty()
                            && find_attr(&attrs, "Sdk").is_some_and(|s| !s.trim().is_empty()))
                            || (tag.eq_ignore_ascii_case("Sdk") && tag_stack.len() == 1))
                    {
                        self.sdk_style = true;
                        self.set_sdk(&attrs);
                    }

                    let in_target = tag_stack.iter().any(|t| t.eq_ignore_ascii_case("Target"));
                    if !in_target {
                        if follow_imports && tag.eq_ignore_ascii_case("Import") {
                            if let Some(proj_attr) = find_attr(&attrs, "Project")
                                && let Some(imported) = resolve_msbuild_import_path(
                                    proj_attr,
                                    file_path,
                                    &file_dir,
                                    &self.dir,
                                    &self.props,
                                )
                            {
                                self.evaluate_imported_file(&imported);
                            }
                        } else {
                            let outer: Vec<String> = cond_stack.iter().flatten().cloned().collect();
                            self.handle_item_tag(&tag, &attrs, &file_dir, &outer);
                        }
                    }

                    let own = find_attr(&attrs, "Condition")
                        .filter(|c| !c.trim().is_empty())
                        .map(str::to_string);
                    let is_when = tag.eq_ignore_ascii_case("When");
                    let conds = match choose_frames
                        .last_mut()
                        .filter(|(depth, _)| depth + 1 == tag_stack.len())
                    {
                        Some((_, whens)) if is_when || tag.eq_ignore_ascii_case("Otherwise") => {
                            let mut conds: Vec<String> =
                                whens.iter().map(|w| negate_condition(w)).collect();
                            if is_when && let Some(own) = own {
                                whens.push(own.clone());
                                conds.push(own);
                            }
                            conds
                        }
                        _ => own.into_iter().collect(),
                    };
                    if tag.eq_ignore_ascii_case("Choose") {
                        choose_frames.push((tag_stack.len(), Vec::new()));
                    }
                    cond_stack.push(conds);
                    tag_stack.push(tag);
                    text_buf.clear();
                }
                XmlEvent::Empty { name: tag, attrs } => {
                    if is_main_project
                        && ((tag.eq_ignore_ascii_case("Project")
                            && tag_stack.is_empty()
                            && find_attr(&attrs, "Sdk").is_some_and(|s| !s.trim().is_empty()))
                            || (tag.eq_ignore_ascii_case("Sdk") && tag_stack.len() == 1))
                    {
                        self.sdk_style = true;
                        self.set_sdk(&attrs);
                    }

                    let in_target = tag_stack.iter().any(|t| t.eq_ignore_ascii_case("Target"));
                    if !in_target {
                        if follow_imports && tag.eq_ignore_ascii_case("Import") {
                            if let Some(proj_attr) = find_attr(&attrs, "Project")
                                && let Some(imported) = resolve_msbuild_import_path(
                                    proj_attr,
                                    file_path,
                                    &file_dir,
                                    &self.dir,
                                    &self.props,
                                )
                            {
                                self.evaluate_imported_file(&imported);
                            }
                        } else {
                            let outer: Vec<String> = cond_stack.iter().flatten().cloned().collect();
                            self.handle_item_tag(&tag, &attrs, &file_dir, &outer);
                        }
                    }
                }
                XmlEvent::Text(t) => {
                    if !tag_stack.is_empty() {
                        text_buf.push_str(&t);
                    }
                }
                XmlEvent::End(tag) => {
                    let value = text_buf.trim();
                    let in_target = tag_stack.iter().any(|t| t.eq_ignore_ascii_case("Target"));
                    let in_property_group = !in_target
                        && tag_stack
                            .iter()
                            .rev()
                            .nth(1)
                            .is_some_and(|parent| parent.eq_ignore_ascii_case("PropertyGroup"));

                    if in_property_group && !value.is_empty() {
                        self.property_assignments.push(PropertyAssignment {
                            name: tag.to_ascii_lowercase(),
                            raw: value.to_string(),
                            conditions: cond_stack.iter().flatten().cloned().collect(),
                            dir: file_dir.clone(),
                        });
                        self.apply_property_tag(&tag, value, &file_dir);
                    }

                    if !in_target
                        && tag.eq_ignore_ascii_case("HintPath")
                        && tag_stack.iter().rev().nth(1).is_some_and(|p| p.eq_ignore_ascii_case("Reference"))
                        && let Some(item) = self.reference_items.last_mut()
                    {
                        item.hint_path = Some(value.to_string());
                    }

                    // Pop matching tag (tolerant to minor nesting issues).
                    if let Some(pos) = tag_stack
                        .iter()
                        .rposition(|open| open.eq_ignore_ascii_case(&tag))
                    {
                        tag_stack.truncate(pos);
                        cond_stack.truncate(pos);
                        choose_frames.retain(|(depth, _)| *depth < pos);
                    }
                    text_buf.clear();
                }
            }
        }

        Ok(())
    }

    fn apply_property_tag(&mut self, tag: &str, raw_value: &str, file_dir: &Path) {
        let lower_tag = tag.to_ascii_lowercase();
        match lower_tag.as_str() {
            "enabledefaultcompileitems" => {
                let expanded = expand_known_props(raw_value, &self.props);
                let trimmed = expanded.trim();
                if trimmed.eq_ignore_ascii_case("true") {
                    self.enable_default_compile_items = Some(true);
                    self.props.insert(lower_tag, "true".to_string());
                } else if trimmed.eq_ignore_ascii_case("false") {
                    self.enable_default_compile_items = Some(false);
                    self.props.insert(lower_tag, "false".to_string());
                }
            }
            "targetframework" | "targetframeworks" => {
                let lower_raw = raw_value.to_ascii_lowercase();
                let references_prev = lower_raw.contains("$(targetframework)")
                    || lower_raw.contains("$(targetframeworks)");
                let expanded = expand_known_props(raw_value, &self.props);
                let parsed = split_msbuild_list(&expanded);
                if !parsed.is_empty() {
                    if lower_tag == "targetframeworks" {
                        self.saw_target_frameworks = true;
                    } else {
                        self.saw_target_framework = true;
                    }
                    if references_prev {
                        for item in parsed {
                            if !self.target_frameworks.contains(&item) {
                                self.target_frameworks.push(item);
                            }
                        }
                    } else {
                        let mut next = Vec::new();
                        for item in parsed {
                            if !next.contains(&item) {
                                next.push(item);
                            }
                        }
                        self.target_frameworks = next;
                    }
                    let joined = self.target_frameworks.join(";");
                    self.props.insert("targetframework".to_string(), joined.clone());
                    self.props.insert("targetframeworks".to_string(), joined);
                }
            }
            "nullable" => {
                let expanded = expand_known_props(raw_value, &self.props);
                let trimmed = expanded.trim();
                if !trimmed.is_empty() && !contains_msbuild_var(trimmed) {
                    self.nullable = Some(trimmed.to_string());
                    self.props.insert(lower_tag, trimmed.to_string());
                }
            }
            "implicitusings" => {
                let expanded = expand_known_props(raw_value, &self.props);
                let trimmed = expanded.trim();
                if !trimmed.is_empty() && !contains_msbuild_var(trimmed) {
                    self.implicit_usings = Some(trimmed.to_string());
                    self.props.insert(lower_tag, trimmed.to_string());
                }
            }
            "defineconstants" => {
                let expanded = expand_known_props(raw_value, &self.props);
                for item in split_msbuild_list(&expanded) {
                    if !self.define_constants.contains(&item) {
                        self.define_constants.push(item);
                    }
                }
                self.props
                    .insert(lower_tag, self.define_constants.join(";"));
            }
            "defaultitemexcludes" => {
                let expanded = expand_item_pattern(raw_value, file_dir, &self.dir, &self.props);
                for item in split_msbuild_list(&expanded) {
                    let norm = item.replace('\\', "/");
                    if !norm.is_empty() && !self.default_item_excludes.contains(&norm) {
                        self.default_item_excludes.push(norm);
                    }
                }
                self.props
                    .insert(lower_tag, self.default_item_excludes.join(";"));
            }
            _ => {
                let expanded =
                    expand_msbuild_vars_for_path(raw_value, file_dir, &self.dir, &self.props);
                let trimmed = expanded.trim();
                if !trimmed.is_empty() && !contains_msbuild_var(trimmed) {
                    self.props.insert(lower_tag, trimmed.to_string());
                }
            }
        }
    }

    fn handle_item_tag(
        &mut self,
        tag: &str,
        attrs: &[(String, String)],
        file_dir: &Path,
        outer_conditions: &[String],
    ) {
        if tag.eq_ignore_ascii_case("Compile") {
            let mut conditions = outer_conditions.to_vec();
            if let Some(own) = find_attr(attrs, "Condition").filter(|c| !c.trim().is_empty()) {
                conditions.push(own.to_string());
            }
            if let Some(include) = find_attr(attrs, "Include") {
                let expanded_include =
                    expand_item_pattern(include, file_dir, &self.dir, &self.props);
                let exclude = find_attr(attrs, "Exclude")
                    .map(|ex| expand_item_pattern(ex, file_dir, &self.dir, &self.props));
                let item = CompileItem {
                    include: expanded_include,
                    exclude,
                };
                self.compile_steps.push(CompileStep {
                    operation: CompileOperation::Include(item.clone()),
                    conditions: conditions.clone(),
                    dir: file_dir.to_path_buf(),
                });
                self.compile_includes.push(item);
            }
            if let Some(remove) = find_attr(attrs, "Remove") {
                let expanded_remove = expand_item_pattern(remove, file_dir, &self.dir, &self.props);
                self.compile_steps.push(CompileStep {
                    operation: CompileOperation::Remove(expanded_remove.clone()),
                    conditions,
                    dir: file_dir.to_path_buf(),
                });
                self.compile_removes.push(expanded_remove);
            }
            if let Some(update) = find_attr(attrs, "Update") {
                let expanded_update = expand_item_pattern(update, file_dir, &self.dir, &self.props);
                self.compile_updates.push(expanded_update);
            }
        } else if REFERENCE_ITEMS.iter().any(|t| tag.eq_ignore_ascii_case(t)) {
            if let Some(include) = find_attr(attrs, "Include") {
                let own = find_attr(attrs, "Condition").filter(|c| !c.trim().is_empty());
                self.reference_items.push(ReferenceItem {
                    tag: tag.to_ascii_lowercase(),
                    include: include.to_string(),
                    hint_path: find_attr(attrs, "HintPath").map(str::to_string),
                    conditions: outer_conditions.iter().cloned().chain(own.map(str::to_string)).collect(),
                    dir: file_dir.to_path_buf(),
                });
            }
        } else if tag.eq_ignore_ascii_case("GlobalAnalyzerConfigFiles") {
            if let Some(include) = find_attr(attrs, "Include") {
                self.collect_global_config_paths(include, file_dir, false);
            }
        } else if tag.eq_ignore_ascii_case("EditorConfigFiles")
            && let Some(include) = find_attr(attrs, "Include")
        {
            self.collect_global_config_paths(include, file_dir, true);
        }
    }

    fn collect_global_config_paths(&mut self, raw_include: &str, file_dir: &Path, require_ext: bool) {
        for raw in split_msbuild_list_raw(raw_include) {
            let used_this_file_dir = raw
                .to_ascii_lowercase()
                .contains("$(msbuildthisfiledirectory)");
            let used_proj_dir = raw
                .to_ascii_lowercase()
                .contains("$(msbuildprojectdirectory)");
            let expanded = expand_msbuild_vars_for_path(&raw, file_dir, &self.dir, &self.props)
                .replace('\\', "/");
            if expanded.is_empty() || contains_msbuild_var(&expanded) {
                continue;
            }
            if require_ext && !expanded.to_ascii_lowercase().ends_with(".globalconfig") {
                continue;
            }
            let resolved = if used_this_file_dir {
                join_normalized(file_dir, &expanded)
            } else if used_proj_dir || file_dir == self.dir {
                join_normalized(&self.dir, &expanded)
            } else {
                let proj_cand = join_normalized(&self.dir, &expanded);
                let file_cand = join_normalized(file_dir, &expanded);
                if proj_cand.is_file() {
                    proj_cand
                } else if file_cand.is_file() {
                    file_cand
                } else {
                    proj_cand
                }
            };
            self.global_analyzer_config_files.push(resolved);
        }
    }

    fn finish(mut self) -> ProjectInfo {
        self.global_analyzer_config_files.sort();
        self.global_analyzer_config_files.dedup();
        // A project with `<TargetFrameworks>` (and no `<TargetFramework>`) is opened once
        // per framework, with `TargetFramework` as a global property.
        let mut global_tfm = self.saw_target_frameworks && !self.saw_target_framework;
        let targets_at = self.targets_at.unwrap_or(self.property_assignments.len());
        // Target frameworks assigned under conditions (`'$(OS)' == 'Windows_NT'`, ...): the
        // outer build decides which hold.
        if self.property_assignments.iter().any(|a| {
            (a.name == "targetframework" || a.name == "targetframeworks")
                && !a.conditions.is_empty()
        }) {
            let outer = evaluate_build(&BuildInput {
                sdk_style: self.sdk_style,
                tfm: None,
                global_tfm: false,
                assignments: &self.property_assignments,
                project_dir: &self.dir,
                targets_at,
                flat_props: &self.props,
            });
            let list = |name: &str| -> Vec<String> {
                let mut out: Vec<String> = Vec::new();
                for item in split_msbuild_list(outer.props.get(name).map_or("", String::as_str)) {
                    if !out.contains(&item) {
                        out.push(item);
                    }
                }
                out
            };
            // (The flat evaluation stores the merged list under both names.)
            let single = if self.saw_target_framework {
                list("targetframework")
            } else {
                Vec::new()
            };
            let multi = if self.saw_target_frameworks {
                list("targetframeworks")
            } else {
                Vec::new()
            };
            if single.len() == 1 {
                global_tfm = false;
                self.target_frameworks = single;
            } else if single.is_empty() && !multi.is_empty() {
                global_tfm = true;
                self.target_frameworks = multi;
            }
        }
        let tfms: Vec<Option<String>> = if global_tfm && !self.target_frameworks.is_empty() {
            self.target_frameworks.iter().cloned().map(Some).collect()
        } else {
            vec![self.target_frameworks.first().cloned()]
        };
        let builds: Vec<ProjectBuild> = tfms
            .into_iter()
            .map(|tfm| {
                let eval = evaluate_build(&BuildInput {
                    sdk_style: self.sdk_style,
                    tfm: tfm.as_deref(),
                    global_tfm,
                    assignments: &self.property_assignments,
                    project_dir: &self.dir,
                    targets_at,
                    flat_props: &self.props,
                });
                let language_version = crate::symbols::project_language_version(
                    eval.props.get("langversion").or(self.props.get("langversion")).map(String::as_str),
                    tfm.as_deref(),
                );
                let no_warn = eval
                    .props
                    .get("nowarn")
                    .or(self.props.get("nowarn"))
                    .map(|raw| parse_no_warn(raw))
                    .unwrap_or_default();
                ProjectBuild {
                    target_framework: tfm,
                    preprocessor_symbols: eval.symbols,
                    language_version,
                    no_warn,
                    files: Vec::new(),
                    package_files: Vec::new(),
                    props: eval.props,
                }
            })
            .collect();
        let preprocessor_symbols = builds
            .first()
            .map(|b| b.preprocessor_symbols.clone())
            .unwrap_or_default();

        let language_version = builds.first().map_or_else(
            || crate::symbols::project_language_version(self.props.get("langversion").map(String::as_str), None),
            |b| b.language_version,
        );
        let package_targets_at = self.package_targets_at.unwrap_or(self.compile_steps.len());
        ProjectInfo {
            name: self.name,
            path: self.path,
            dir: self.dir,
            sdk_style: self.sdk_style,
            sdk: self.sdk,
            reference_items: self.reference_items,
            enable_default_compile_items: self
                .enable_default_compile_items
                .unwrap_or(self.sdk_style),
            target_frameworks: self.target_frameworks,
            nullable: self.nullable,
            implicit_usings: self.implicit_usings,
            define_constants: self.define_constants,
            preprocessor_symbols,
            language_version,
            default_item_excludes: self.default_item_excludes,
            compile_includes: self.compile_includes,
            compile_removes: self.compile_removes,
            compile_updates: self.compile_updates,
            global_analyzer_config_files: self.global_analyzer_config_files,
            props_files: self.props_files,
            compile_steps: self.compile_steps,
            default_items_at: self.default_items_at,
            package_targets_at,
            extensions_dir: self.extensions_dir,
            builds,
            files: Vec::new(),
        }
    }
}

/// Resolves the actual `.cs` files on disk for a parsed [`ProjectInfo`], per build:
/// the SDK's default glob (`enable_default_compile_items`, minus `default_item_excludes`)
/// and the `<Compile Include/Exclude/Remove>` items, applied in evaluation order with the
/// conditions that hold for the build (an `Include` after a `Remove` adds the file back; a
/// `Remove` in `Directory.Build.props` precedes the default glob and does not affect it).
pub fn resolve_project_files(project: &mut ProjectInfo) -> Result<(), ProjectError> {
    resolve_project_files_with(project, &mut PackageFiles::default())
}

fn resolve_project_files_with(
    project: &mut ProjectInfo,
    package_xml: &mut PackageFiles,
) -> Result<(), ProjectError> {
    let mut default_files = Vec::new();
    if project.enable_default_compile_items && project.dir.is_dir() {
        let default_exclude_matchers: Vec<PathMatcher> = project
            .default_item_excludes
            .iter()
            .filter_map(|pat| PathMatcher::from_msbuild_pattern(&project.dir, pat))
            .collect();
        let mut discovered = Vec::new();
        collect_cs_files_recursive(&project.dir, true, &mut discovered)?;
        for file in discovered {
            let norm = normalize_path(&file);
            if !default_exclude_matchers.iter().any(|m| m.matches(&norm)) {
                default_files.push(norm);
            }
        }
    }

    enum Resolved {
        Include(Vec<PathBuf>),
        Remove(Vec<PathMatcher>),
    }
    sort_like_msbuild(&mut default_files);

    let mut resolved = Vec::with_capacity(project.compile_steps.len());
    for step in &project.compile_steps {
        resolved.push(match &step.operation {
            CompileOperation::Include(item) => {
                Resolved::Include(resolve_compile_include(&project.dir, item)?)
            }
            CompileOperation::Remove(pattern) => Resolved::Remove(
                split_msbuild_list_raw(pattern)
                    .iter()
                    .filter_map(|pat| PathMatcher::from_msbuild_pattern(&project.dir, pat))
                    .collect(),
            ),
        });
    }

    let mut all_files = BTreeSet::new();
    for build in &mut project.builds {
        let from_packages =
            package_items(&project.path, &project.extensions_dir, project.sdk_style, &build.props, package_xml);
        let mut files = CompileItems::default();
        let mut package_files = BTreeSet::new();
        // The packages' items can go after the last step.
        for (i, step) in project.compile_steps.iter().map(Some).chain([None]).enumerate() {
            if i == project.default_items_at {
                apply_package_items(&project.dir, &from_packages.props, &mut package_files)?;
                files.include(&default_files);
            }
            if i == project.package_targets_at {
                apply_package_items(&project.dir, &from_packages.targets, &mut package_files)?;
            }
            let Some(step) = step else {
                break;
            };
            // Conditions this evaluator does not understand count as true (the items are
            // kept, as without conditions).
            if evaluate_conditions(&step.conditions, &build.props, &step.dir) == Some(false) {
                continue;
            }
            match &resolved[i] {
                Resolved::Include(found) => files.include(found),
                Resolved::Remove(matchers) => {
                    if !matchers.is_empty() {
                        files.remove(|f| matchers.iter().any(|m| m.matches(f)));
                    }
                    if let CompileOperation::Remove(pattern) = &step.operation
                        && !package_files.is_empty()
                    {
                        let root = from_packages.package_root.as_deref().unwrap_or_default();
                        let pattern =
                            replace_ascii_case_insensitive(pattern, "$(NuGetPackageRoot)", root);
                        remove_matching(&project.dir, &pattern, &mut package_files);
                    }
                }
            }
        }
        all_files.extend(files.set.iter().cloned());
        build.package_files = package_files.difference(&files.set).cloned().collect();
        build.files = files.order;
    }

    project.files = all_files.into_iter().collect();
    Ok(())
}

/// The `Compile` items of a build, in the order the compiler gets them.
#[derive(Default)]
struct CompileItems {
    order: Vec<PathBuf>,
    set: BTreeSet<PathBuf>,
}

impl CompileItems {
    fn include(&mut self, files: &[PathBuf]) {
        for file in files {
            if self.set.insert(file.clone()) {
                self.order.push(file.clone());
            }
        }
    }

    fn remove(&mut self, matches: impl Fn(&Path) -> bool) {
        self.order.retain(|f| !matches(f));
        self.set.retain(|f| !matches(f));
    }
}

/// MSBuild returns the matches of a pattern sorted, ignoring case.
fn sort_like_msbuild(files: &mut [PathBuf]) {
    files.sort_by_cached_key(|f| f.to_string_lossy().to_uppercase());
}

/// Applies the `<Compile>` items of NuGet packages to `files`.
fn apply_package_items(
    dir: &Path,
    items: &[PackageItem],
    files: &mut BTreeSet<PathBuf>,
) -> Result<(), ProjectError> {
    for item in items {
        match item {
            PackageItem::Include { include, exclude } => {
                let item = CompileItem { include: include.clone(), exclude: exclude.clone() };
                let found = resolve_compile_include(dir, &item)?;
                files.extend(found.into_iter().filter(|f| {
                    f.extension().is_some_and(|e| e.eq_ignore_ascii_case("cs"))
                }));
            }
            PackageItem::Remove(pattern) => remove_matching(dir, pattern, files),
        }
    }
    Ok(())
}

/// Applies a `<Compile Remove>` pattern list to `files`.
fn remove_matching(dir: &Path, pattern: &str, files: &mut BTreeSet<PathBuf>) {
    let matchers: Vec<PathMatcher> = split_msbuild_list_raw(pattern)
        .iter()
        .filter_map(|pat| PathMatcher::from_msbuild_pattern(dir, pat))
        .collect();
    files.retain(|f| !matchers.iter().any(|m| m.matches(f)));
}

/// The files a `<Compile Include="..." Exclude="..." />` item matches.
fn resolve_compile_include(dir: &Path, item: &CompileItem) -> Result<Vec<PathBuf>, ProjectError> {
    let mut files = Vec::new();
    let exclude_matchers: Vec<PathMatcher> = item
        .exclude
        .as_deref()
        .into_iter()
        .flat_map(split_msbuild_list_raw)
        .filter_map(|pat| PathMatcher::from_msbuild_pattern(dir, &pat))
        .collect();

    for raw_pat in split_msbuild_list_raw(&item.include) {
        let expanded = expand_msbuild_dir_vars(&raw_pat).replace('\\', "/");
        if expanded.is_empty() || contains_msbuild_var(&expanded) {
            continue;
        }
        if has_glob_meta(&expanded) {
            if let Some((base_dir, glob)) = split_base_and_glob(dir, &expanded)
                && base_dir.is_dir()
            {
                let mut candidates = Vec::new();
                let first = files.len();
                collect_files_for_glob(&base_dir, &mut candidates)?;
                for cand in candidates {
                    let norm = normalize_path(&cand);
                    let Some(rel) = norm.strip_prefix(&base_dir).ok() else {
                        continue;
                    };
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    if glob.is_match(&rel_str) && !exclude_matchers.iter().any(|m| m.matches(&norm))
                    {
                        files.push(norm);
                    }
                }
                sort_like_msbuild(&mut files[first..]);
            }
        } else {
            let candidate = join_normalized(dir, &expanded);
            if candidate.is_file() && !exclude_matchers.iter().any(|m| m.matches(&candidate)) {
                files.push(candidate);
            }
        }
    }
    Ok(files)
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

/// A solution filter (`.slnf`): the projects of `solution.path` (relative to the filter)
/// listed in `solution.projects` (relative to the solution), in solution order.
fn discover_slnf(slnf_path: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
    let content = std::fs::read_to_string(slnf_path).map_err(|e| ProjectError::Io {
        path: slnf_path.to_path_buf(),
        message: e.to_string(),
    })?;
    let root = normalize_path(slnf_path);
    let parse_error = |message: &str| ProjectError::ParseError {
        path: root.clone(),
        message: message.to_string(),
    };
    let (solution, filter) = parse_slnf(&content).ok_or_else(|| parse_error("invalid solution filter"))?;
    let filter_dir = root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let solution_path = join_normalized(&filter_dir, &normalize_relative_path_str(&solution));
    let solution_projects = solution_project_paths(&solution_path)?;
    let solution_dir = solution_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let wanted: Vec<String> = filter
        .iter()
        .map(|p| {
            join_normalized(&solution_dir, &normalize_relative_path_str(p))
                .to_string_lossy()
                .to_ascii_lowercase()
        })
        .collect();
    let project_paths: Vec<PathBuf> = solution_projects
        .into_iter()
        .filter(|p| wanted.contains(&p.to_string_lossy().to_ascii_lowercase()))
        .collect();
    assemble_solution(WorkspaceKind::Solution, root, project_paths)
}

/// The project paths of a `.sln` or `.slnx`, in solution order (not loaded).
fn solution_project_paths(path: &Path) -> Result<Vec<PathBuf>, ProjectError> {
    let content = std::fs::read_to_string(path).map_err(|e| ProjectError::Io {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    let root = normalize_path(path);
    let base_dir = root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let is_slnx = root
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("slnx"));
    let rel_paths: Vec<String> = if is_slnx {
        parse_slnx(&content).map_err(|message| ProjectError::ParseError {
            path: root.clone(),
            message,
        })?
    } else {
        parse_sln(&content).into_iter().map(|e| e.relative_path).collect()
    };
    Ok(rel_paths.iter().map(|rel| join_normalized(&base_dir, rel)).collect())
}

/// `{"solution": {"path": "...", "projects": ["...", ...]}}`: the solution path and the
/// project paths of a solution filter.
fn parse_slnf(content: &str) -> Option<(String, Vec<String>)> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let path_at = find_json_key(content, "path")?;
    let (solution, _) = parse_json_string(&content[path_at..])?;
    let projects_at = find_json_key(content, "projects")?;
    let rest = content[projects_at..].trim_start().strip_prefix('[')?;
    let mut projects = Vec::new();
    let mut rest = rest.trim_start();
    while !rest.starts_with(']') {
        let (value, after) = parse_json_string(rest)?;
        projects.push(value);
        rest = after.trim_start();
        rest = rest.strip_prefix(',').unwrap_or(rest).trim_start();
    }
    Some((solution, projects))
}

/// The position after `"key":` in a JSON text.
fn find_json_key(content: &str, key: &str) -> Option<usize> {
    let quoted = format!("\"{key}\"");
    let mut from = 0;
    while let Some(at) = content[from..].find(&quoted) {
        let after = from + at + quoted.len();
        let rest = content[after..].trim_start();
        if let Some(value) = rest.strip_prefix(':') {
            return Some(content.len() - value.len());
        }
        from = after;
    }
    None
}

/// Parses the JSON string at the start of `text` (after whitespace); returns it and the rest.
fn parse_json_string(text: &str) -> Option<(String, &str)> {
    let text = text.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &text[i + 1..])),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'u' => {
                    let hex: String = (0..4).filter_map(|_| chars.next().map(|(_, c)| c)).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

fn assemble_solution(
    kind: WorkspaceKind,
    root: PathBuf,
    project_paths: Vec<PathBuf>,
) -> Result<WorkspaceDiscovery, ProjectError> {
    let mut projects = Vec::with_capacity(project_paths.len());
    let mut all_files = BTreeSet::new();
    let mut all_globals = BTreeSet::new();
    let mut warnings = Vec::new();

    let mut package_xml = PackageFiles::default();
    for proj_path in project_paths {
        let mut info = match load_csproj(&proj_path) {
            Ok(info) => info,
            Err(err) => {
                warnings.push(project_load_warning(&proj_path, &err));
                continue;
            }
        };
        resolve_project_files_with(&mut info, &mut package_xml)?;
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
        warnings,
    })
}

/// The warning `dotnet format` (MSBuildWorkspace) logs for a project it cannot load: it
/// skips the project and formats the rest of the solution.
fn project_load_warning(path: &Path, err: &ProjectError) -> String {
    let path = normalize_path(path);
    if !path.exists() {
        return format!("Project file not found: '{}'", path.display());
    }
    let message = match err {
        ProjectError::ParseError { message, .. } | ProjectError::Io { message, .. } => {
            message.clone()
        }
        other => other.to_string(),
    };
    format!(
        "Msbuild failed when processing the file '{}' with message: {message}",
        path.display()
    )
}

pub(crate) fn discover_single_csproj(csproj_path: &Path) -> Result<WorkspaceDiscovery, ProjectError> {
    let mut info = match load_csproj(csproj_path) {
        Ok(info) => info,
        // An existing project that cannot be loaded: a warning, nothing to format.
        Err(err @ ProjectError::ParseError { .. }) => {
            return Ok(WorkspaceDiscovery {
                kind: WorkspaceKind::Project,
                root: normalize_path(csproj_path),
                projects: Vec::new(),
                files: Vec::new(),
                global_configs: Vec::new(),
                warnings: vec![project_load_warning(csproj_path, &err)],
            });
        }
        Err(err) => return Err(err),
    };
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
        warnings: Vec::new(),
    })
}

fn load_csproj(path: &Path) -> Result<ProjectInfo, ProjectError> {
    let content = std::fs::read_to_string(path).map_err(|e| ProjectError::Io {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;

    let mut eval = ProjectEvaluator::new(path);
    let csproj_path = eval.path.clone();
    let project_dir = eval.dir.clone();

    // MSBuild evaluation order:
    // 1. Directory.Build.props (nearest ancestor + recursive <Import> chain)
    if let Some(props_path) = find_nearest_file_above(&project_dir, "Directory.Build.props") {
        eval.evaluate_imported_file(&props_path);
    }
    // The SDK's default `Compile` glob comes next (`Microsoft.NET.Sdk.DefaultItems.props`).
    eval.default_items_at = eval.compile_steps.len();
    eval.extensions_dir = eval.project_extensions_dir();

    // 2. The .csproj itself (including any local <Import> files)
    eval.visited_imports.insert(csproj_path.clone());
    eval.evaluate_xml_str(&csproj_path, &content, true, true)?;
    // The SDK's own props move `obj`.
    if eval.sdk.eq_ignore_ascii_case("Godot.NET.Sdk") && eval.extensions_dir == eval.dir.join("obj") {
        eval.extensions_dir = eval.dir.join(".godot/mono/temp/obj");
    }

    // 3. Directory.Build.targets (nearest ancestor + recursive <Import> chain), after the
    //    SDK has inferred `TargetFrameworkIdentifier` / `TargetFrameworkVersion`.
    eval.targets_at = Some(eval.property_assignments.len());
    eval.package_targets_at = Some(eval.compile_steps.len());
    if let Some(targets_path) = find_nearest_file_above(&project_dir, "Directory.Build.targets") {
        eval.evaluate_imported_file(&targets_path);
    }

    Ok(eval.finish())
}

// =============================================================================
// Directory.Build.props / Directory.Build.targets & MSBuild <Import> helpers
// =============================================================================

fn find_file_in_dir_ci(dir: &Path, file_name: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut ci_matches: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == file_name {
            let path = entry.path();
            if path.is_file() {
                return Some(normalize_path(&path));
            }
        } else if name_str.eq_ignore_ascii_case(file_name) {
            let path = entry.path();
            if path.is_file() {
                ci_matches.push(normalize_path(&path));
            }
        }
    }
    ci_matches.sort();
    ci_matches.into_iter().next()
}

fn find_nearest_file_above(start_dir: &Path, file_name: &str) -> Option<PathBuf> {
    let mut current = normalize_path(start_dir);
    loop {
        if let Some(found) = find_file_in_dir_ci(&current, file_name) {
            return Some(found);
        }
        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != current => {
                current = parent.to_path_buf();
            }
            Some(parent) if parent.as_os_str().is_empty() && current != Path::new(".") => {
                current = PathBuf::from(".");
            }
            _ => return None,
        }
    }
}

fn resolve_existing_file_ci(path: &Path) -> Option<PathBuf> {
    let norm = normalize_path(path);
    if norm.is_file() {
        return Some(norm);
    }
    let parent = norm.parent().filter(|p| !p.as_os_str().is_empty())?;
    let file_name = norm.file_name()?.to_str()?;
    find_file_in_dir_ci(parent, file_name)
}

fn collect_import_chain(
    file_path: &Path,
    project_dir: &Path,
    visited: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let norm = normalize_path(file_path);
    if !visited.insert(norm.clone()) {
        return;
    }
    let Ok(content) = std::fs::read_to_string(&norm) else {
        return;
    };
    let file_dir = norm
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let empty_props = BTreeMap::new();

    if let Ok(events) = parse_xml(&content) {
        let mut tag_stack: Vec<String> = Vec::new();
        for event in events {
            match event {
                XmlEvent::Start { name: tag, attrs } => {
                    let in_target = tag_stack.iter().any(|t| t.eq_ignore_ascii_case("Target"));
                    if !in_target
                        && tag.eq_ignore_ascii_case("Import")
                        && let Some(proj_attr) = find_attr(&attrs, "Project")
                        && let Some(imported) = resolve_msbuild_import_path(
                            proj_attr,
                            &norm,
                            &file_dir,
                            project_dir,
                            &empty_props,
                        )
                    {
                        collect_import_chain(&imported, project_dir, visited, out);
                    }
                    tag_stack.push(tag);
                }
                XmlEvent::Empty { name: tag, attrs } => {
                    let in_target = tag_stack.iter().any(|t| t.eq_ignore_ascii_case("Target"));
                    if !in_target
                        && tag.eq_ignore_ascii_case("Import")
                        && let Some(proj_attr) = find_attr(&attrs, "Project")
                        && let Some(imported) = resolve_msbuild_import_path(
                            proj_attr,
                            &norm,
                            &file_dir,
                            project_dir,
                            &empty_props,
                        )
                    {
                        collect_import_chain(&imported, project_dir, visited, out);
                    }
                }
                XmlEvent::End(tag) => {
                    if let Some(pos) = tag_stack
                        .iter()
                        .rposition(|open| open.eq_ignore_ascii_case(&tag))
                    {
                        tag_stack.truncate(pos);
                    }
                }
                XmlEvent::Text(_) => {}
            }
        }
    }

    out.push(norm);
}

fn resolve_msbuild_import_path(
    raw_project: &str,
    file_path: &Path,
    file_dir: &Path,
    project_dir: &Path,
    props: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let mut current = raw_project.trim().to_string();
    if current.is_empty() {
        return None;
    }

    for _ in 0..8 {
        if let Some((start, end, inner_args)) =
            extract_msbuild_func_call(&current, "getpathoffileabove")
        {
            let args = split_msbuild_func_args(&inner_args);
            let target_file = args.first().map(String::as_str)?.trim();
            if target_file.is_empty() {
                return None;
            }
            let start_dir = if let Some(raw_dir) = args.get(1) {
                let expanded_dir =
                    expand_msbuild_vars_for_path(raw_dir, file_dir, project_dir, props);
                if contains_msbuild_var(&expanded_dir) {
                    return None;
                }
                join_normalized(file_dir, &expanded_dir)
            } else if file_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(target_file))
            {
                file_dir
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)?
            } else {
                file_dir.to_path_buf()
            };
            let found = find_nearest_file_above(&start_dir, target_file)?;
            let found_str = found.to_string_lossy().replace('\\', "/");
            current.replace_range(start..end, &found_str);
            continue;
        }

        if let Some((start, end, inner_args)) =
            extract_msbuild_func_call(&current, "getdirectorynameoffileabove")
        {
            let args = split_msbuild_func_args(&inner_args);
            if args.len() < 2 {
                return None;
            }
            let expanded_dir = expand_msbuild_vars_for_path(&args[0], file_dir, project_dir, props);
            if contains_msbuild_var(&expanded_dir) {
                return None;
            }
            let target_file = args[1].trim();
            if target_file.is_empty() {
                return None;
            }
            let start_dir = join_normalized(file_dir, &expanded_dir);
            let found = find_nearest_file_above(&start_dir, target_file)?;
            let found_dir = found
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)?;
            let found_dir_str = found_dir.to_string_lossy().replace('\\', "/");
            current.replace_range(start..end, &found_dir_str);
            continue;
        }

        break;
    }

    let expanded = expand_msbuild_vars_for_path(&current, file_dir, project_dir, props);
    let trimmed = expanded.trim();
    if trimmed.is_empty() || contains_msbuild_var(trimmed) {
        return None;
    }

    let candidate = join_normalized(file_dir, trimmed);
    resolve_existing_file_ci(&candidate)
}

fn extract_msbuild_func_call(s: &str, func_name_lower: &str) -> Option<(usize, usize, String)> {
    let lower = s.to_ascii_lowercase();
    let needle = format!("$([msbuild]::{func_name_lower}(");
    let start = lower.find(&needle)?;
    let args_start = start + needle.len();
    let bytes = s.as_bytes();
    let mut i = args_start;
    let mut depth = 1usize;

    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    let close_call = i;
                    let mut after = close_call + 1;
                    while after < bytes.len() && bytes[after].is_ascii_whitespace() {
                        after += 1;
                    }
                    if after < bytes.len() && bytes[after] == b')' {
                        return Some((start, after + 1, s[args_start..close_call].to_string()));
                    }
                    return None;
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_msbuild_func_args(args: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;

    for ch in args.chars() {
        match in_quote {
            Some(q) => {
                if ch == q {
                    in_quote = None;
                }
                current.push(ch);
            }
            None => match ch {
                '\'' | '"' => {
                    in_quote = Some(ch);
                    current.push(ch);
                }
                '(' => {
                    depth += 1;
                    current.push(ch);
                }
                ')' => {
                    depth = depth.saturating_sub(1);
                    current.push(ch);
                }
                ',' if depth == 0 => {
                    out.push(unquote_msbuild_arg(&current));
                    current.clear();
                }
                _ => current.push(ch),
            },
        }
    }

    if !current.trim().is_empty() || !out.is_empty() {
        out.push(unquote_msbuild_arg(&current));
    }
    out
}

fn unquote_msbuild_arg(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('\'') && trimmed.ends_with('\''))
            || (trimmed.starts_with('"') && trimmed.ends_with('"')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn dir_with_trailing_slash(dir: &Path) -> String {
    let s = dir.to_string_lossy().replace('\\', "/");
    if s.is_empty() || s == "." {
        String::new()
    } else if s.ends_with('/') {
        s
    } else {
        format!("{s}/")
    }
}

fn is_absolute_or_drive_path(path: &Path) -> bool {
    let s = path.to_string_lossy().replace('\\', "/");
    s.starts_with('/') || is_windows_drive_path(&s)
}

fn relative_dir_prefix(from_dir: &Path, to_dir: &Path) -> String {
    let from_norm = normalize_path(from_dir);
    let to_norm = normalize_path(to_dir);

    let from_segs: Vec<String> = from_norm
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_string()),
            _ => None,
        })
        .collect();
    let to_segs: Vec<String> = to_norm
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            Component::ParentDir => Some("..".to_string()),
            _ => None,
        })
        .collect();

    let common = from_segs
        .iter()
        .zip(to_segs.iter())
        .take_while(|(a, b)| a == b)
        .count();

    let mut parts = Vec::new();
    for _ in common..from_segs.len() {
        parts.push("..".to_string());
    }
    for seg in &to_segs[common..] {
        parts.push(seg.clone());
    }

    if parts.is_empty() {
        String::new()
    } else {
        format!("{}/", parts.join("/"))
    }
}

fn this_file_dir_prefix(file_dir: &Path, project_dir: &Path) -> String {
    if file_dir == project_dir {
        String::new()
    } else if is_absolute_or_drive_path(file_dir) {
        dir_with_trailing_slash(file_dir)
    } else {
        relative_dir_prefix(project_dir, file_dir)
    }
}

fn expand_msbuild_vars_for_path(
    raw: &str,
    file_dir: &Path,
    project_dir: &Path,
    props: &BTreeMap<String, String>,
) -> String {
    // MSBuild's directory properties are absolute. Expanding them to a relative directory
    // (a workspace given as a relative path) would make callers join the importing file's
    // directory twice (`samples/samples/../Directory.Build.props`).
    let absolute = |dir: &Path| {
        if is_absolute_or_drive_path(dir) {
            dir.to_path_buf()
        } else {
            std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf())
        }
    };
    let file_dir = absolute(file_dir);
    let project_dir = absolute(project_dir);
    let file_dir_slash = dir_with_trailing_slash(&file_dir);
    let project_dir_str = project_dir.to_string_lossy().replace('\\', "/");
    let project_dir_slash = dir_with_trailing_slash(&project_dir);

    let mut s = raw.trim().to_string();
    for needle in [
        "$(MSBuildThisFileDirectory)\\",
        "$(MSBuildThisFileDirectory)/",
        "$(MSBuildThisFileDirectory)",
    ] {
        s = replace_ascii_case_insensitive(&s, needle, &file_dir_slash);
    }
    for needle in [
        "$(MSBuildProjectDirectory)\\",
        "$(MSBuildProjectDirectory)/",
    ] {
        s = replace_ascii_case_insensitive(&s, needle, &project_dir_slash);
    }
    s = replace_ascii_case_insensitive(&s, "$(MSBuildProjectDirectory)", &project_dir_str);

    expand_known_props(&s, props)
}

fn expand_item_pattern(
    raw: &str,
    file_dir: &Path,
    project_dir: &Path,
    props: &BTreeMap<String, String>,
) -> String {
    let this_prefix = this_file_dir_prefix(file_dir, project_dir);
    let mut s = raw.trim().to_string();

    for needle in [
        "$(MSBuildThisFileDirectory)\\",
        "$(MSBuildThisFileDirectory)/",
        "$(MSBuildThisFileDirectory)",
    ] {
        s = replace_ascii_case_insensitive(&s, needle, &this_prefix);
    }
    for needle in [
        "$(MSBuildProjectDirectory)\\",
        "$(MSBuildProjectDirectory)/",
        "$(MSBuildProjectDirectory)",
    ] {
        s = replace_ascii_case_insensitive(&s, needle, "");
    }

    expand_known_props(&s, props)
}

fn expand_known_props(raw: &str, props: &BTreeMap<String, String>) -> String {
    if props.is_empty() || !raw.contains("$(") {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'(' {
            let name_start = i + 2;
            let mut j = name_start;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if j > name_start && j < bytes.len() && bytes[j] == b')' {
                let key = raw[name_start..j].to_ascii_lowercase();
                if let Some(val) = props.get(&key) {
                    out.push_str(val);
                    i = j + 1;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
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

/// The diagnostic ids of a `<NoWarn>` value (`;` or `,` separated; a bare number is a
/// compiler warning, `CS` + number).
fn parse_no_warn(raw: &str) -> Vec<String> {
    raw.split([';', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty() && !contains_msbuild_var(s))
        .map(|s| {
            if s.bytes().all(|b| b.is_ascii_digit()) {
                format!("CS{s:0>4}")
            } else {
                s.to_ascii_uppercase()
            }
        })
        .collect()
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
pub(crate) enum XmlEvent {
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

pub(crate) fn find_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Checks what MSBuild requires of a project file before evaluating it: well-formed XML
/// with a single `<Project>` root whose children are MSBuild elements (names are
/// case-sensitive).
fn check_project_xml(events: &[XmlEvent]) -> Result<(), String> {
    const PROJECT_CHILDREN: &[&str] = &[
        "PropertyGroup",
        "ItemGroup",
        "Import",
        "ImportGroup",
        "Target",
        "Choose",
        "UsingTask",
        "ProjectExtensions",
        "ItemDefinitionGroup",
        "Sdk",
    ];
    let mut stack: Vec<&str> = Vec::new();
    let mut roots = 0;
    let mut check_element = |name: &str, stack: &[&str]| -> Result<(), String> {
        match stack {
            [] => {
                roots += 1;
                if roots > 1 {
                    return Err("The project file could not be loaded. \
                                There are multiple root elements."
                        .into());
                }
                if name != "Project" {
                    return Err(format!(
                        "The element <{name}> is unrecognized, or not supported in this context."
                    ));
                }
            }
            [parent] if !PROJECT_CHILDREN.contains(&name) => {
                return Err(format!(
                    "The element <{name}> beneath element <{parent}> is unrecognized."
                ));
            }
            _ => {}
        }
        Ok(())
    };
    for event in events {
        match event {
            XmlEvent::Start { name, .. } => {
                check_element(name, &stack)?;
                stack.push(name);
            }
            XmlEvent::Empty { name, .. } => check_element(name, &stack)?,
            XmlEvent::End(name) => {
                if stack.pop() != Some(name.as_str()) {
                    return Err(format!(
                        "The project file could not be loaded. Unexpected end tag '{name}'."
                    ));
                }
            }
            XmlEvent::Text(_) => {}
        }
    }
    if let Some(open) = stack.last() {
        return Err(format!(
            "The project file could not be loaded. The '{open}' start tag is not closed."
        ));
    }
    if roots == 0 {
        return Err("The project file could not be loaded. Root element is missing.".into());
    }
    Ok(())
}

pub(crate) fn parse_xml(input: &str) -> Result<Vec<XmlEvent>, String> {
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

#[cfg(test)]
mod slnf_tests {
    use super::*;

    #[test]
    fn solution_filters_keep_their_projects_in_solution_order() {
        // `dotnet format whitespace S.slnf` formats only the filter's projects (paths
        // relative to the solution, which is relative to the filter).
        let dir = std::env::temp_dir().join(format!("csfmt-slnf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let csproj = "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>\n";
        for p in ["a/A.csproj", "b/B.csproj"] {
            let path = dir.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, csproj).unwrap();
        }
        let entry = |name: &str, rel: &str, n: u32| {
            format!(
                "Project(\"{{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}}\") = \"{name}\", \"{rel}\", \"{{00000000-0000-0000-0000-00000000000{n}}}\"\nEndProject\n"
            )
        };
        let sln = format!(
            "Microsoft Visual Studio Solution File, Format Version 12.00\n{}{}",
            entry("A", "a\\A.csproj", 1),
            entry("B", "b\\B.csproj", 2)
        );
        std::fs::write(dir.join("S.sln"), sln).unwrap();
        std::fs::create_dir_all(dir.join("f")).unwrap();
        let filter = dir.join("f/F.slnf");
        std::fs::write(
            &filter,
            "\u{feff}{\n  \"solution\": {\n    \"path\": \"..\\\\S.sln\",\n    \"projects\": [\n      \"b\\\\B.csproj\"\n    ]\n  }\n}\n",
        )
        .unwrap();
        let discovery = WorkspaceTarget::discover(&filter).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(discovery.kind, WorkspaceKind::Solution);
        let names: Vec<&str> = discovery.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["B"]);
    }

    #[test]
    fn parse_slnf_reads_path_and_projects() {
        let (solution, projects) =
            parse_slnf("{\"solution\":{\"path\":\"S.sln\",\"projects\":[\"a\\\\A.csproj\", \"b/B.csproj\"]}}").unwrap();
        assert_eq!(solution, "S.sln");
        assert_eq!(projects, vec!["a\\A.csproj", "b/B.csproj"]);
    }
}
