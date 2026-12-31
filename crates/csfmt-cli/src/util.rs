//! Shared helper utilities across `csfmt-cli` subcommands.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use csfmt_config::{
    FormatOptions, ProjectInfo, ProjectNames, ReferenceDiscovery, WorkspaceDiscovery, WorkspaceKind, WorkspaceTarget, discover_project_references,
    discover_workspace_references, normalize_path,
};
use csfmt_metadata::{AssemblyMetadata, MetadataError};
use csfmt_sema::WorkspaceIndex;

use crate::args::Verbosity;
use crate::parallel::parallel_map;
use crate::source_io::read_source;

/// Resolves `path` to an absolute path suitable for hierarchical `.editorconfig` lookup
/// and `--report` JSON output.
pub fn absolutize_for_config(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if path.is_absolute() {
        return path.to_path_buf();
    }
    if let Ok(cwd) = std::env::current_dir() {
        return cwd.join(path);
    }
    path.to_path_buf()
}

/// Escapes a string for safe embedding inside a JSON string literal.
pub fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// What the compilations of the given files see besides the files themselves.
#[derive(Debug, Clone, Default)]
pub struct AutoDiscoveredRefs {
    pub dll_paths: BTreeSet<PathBuf>,
    /// Sources of the same compilations that are not among the given files.
    pub other_sources: BTreeSet<PathBuf>,
    /// Files with references csfmt does not know: their unused `using`s cannot be told.
    pub unresolved_files: BTreeSet<PathBuf>,
    pub razor_project_files: BTreeSet<PathBuf>,
    pub razor_components: BTreeSet<(String, String)>,
    pub global_usings: BTreeSet<String>,
}

/// Finds the references of the given workspaces, or of the project around each loose file
/// (`loose_files`), or else the installed SDK's.
pub fn discover_auto_refs(
    discoveries: &[WorkspaceDiscovery],
    loose_files: &[PathBuf],
    verbosity: Verbosity,
) -> AutoDiscoveredRefs {
    let mut out = AutoDiscoveredRefs::default();
    let mut assets_files = BTreeSet::new();
    let mut ref_pack_dirs = BTreeSet::new();
    let mut unresolved_projects = BTreeMap::new();
    let mut absorb = |found: ReferenceDiscovery, out: &mut AutoDiscoveredRefs| {
        out.dll_paths.extend(found.dll_paths);
        out.other_sources.extend(found.referenced_projects.into_iter().flat_map(|p| p.files));
        out.unresolved_files.extend(found.unresolved_files);
        out.razor_project_files.extend(found.razor_project_files);
        out.razor_components.extend(found.razor_components);
        out.global_usings.extend(found.global_usings);
        assets_files.extend(found.assets_files);
        ref_pack_dirs.extend(found.ref_pack_dir);
        unresolved_projects.extend(found.unresolved_projects);
    };

    for discovery in discoveries {
        absorb(discover_workspace_references(discovery), &mut out);
        // `--include` / `--exclude` leave files out that the others need.
        out.other_sources.extend(discovery.files.iter().cloned());
        out.other_sources
            .extend(discovery.projects.iter().flat_map(|p| &p.builds).flat_map(|b| b.package_files.iter().cloned()));
    }
    if discoveries.is_empty() {
        let mut projects: BTreeMap<PathBuf, Vec<&PathBuf>> = BTreeMap::new();
        for file in loose_files {
            if let Some(csproj) = find_project_of(file) {
                projects.entry(csproj).or_default().push(file);
            }
        }
        for (csproj, files) in &projects {
            let found = discover_project_references(csproj);
            // The same files, as they were given.
            if !found.unresolved_projects.is_empty() {
                out.unresolved_files.extend(files.iter().map(|f| f.to_path_buf()));
            }
            if !found.razor_project_files.is_empty() {
                out.razor_project_files.extend(files.iter().map(|f| f.to_path_buf()));
            }
            if let Ok(discovery) = WorkspaceTarget::discover(csproj) {
                let given: HashSet<PathBuf> = files.iter().map(|f| dedup_key(f)).collect();
                out.other_sources.extend(discovery.files.into_iter().filter(|f| !given.contains(&dedup_key(f))));
            }
            absorb(found, &mut out);
        }
        if projects.is_empty() {
            let folder = WorkspaceDiscovery {
                kind: WorkspaceKind::Folder,
                root: PathBuf::new(),
                projects: Vec::new(),
                files: Vec::new(),
                global_configs: Vec::new(),
                warnings: Vec::new(),
            };
            absorb(discover_workspace_references(&folder), &mut out);
        }
    }

    if verbosity.is_detailed() {
        eprintln!(
            "auto-discovered {} reference DLL(s), {} project.assets.json file(s)",
            out.dll_paths.len(),
            assets_files.len(),
        );
        for (project, reason) in &unresolved_projects {
            eprintln!("unused usings of {} are not removed: {reason}", project.display());
        }
        if verbosity.is_diagnostic() {
            for dir in &ref_pack_dirs {
                eprintln!("diagnostic: auto-ref SDK dir -> {}", dir.display());
            }
            for assets in &assets_files {
                eprintln!("diagnostic: auto-ref assets -> {}", assets.display());
            }
        }
    }
    out
}

/// The project a loose file belongs to: the only `.csproj` of the nearest directory above it that
/// has one.
fn find_project_of(file: &Path) -> Option<PathBuf> {
    let file = std::path::absolute(file).ok()?;
    file.ancestors().skip(1).find_map(find_single_csproj_in_dir)
}

/// Where the references of a semantic index come from.
pub struct IndexOptions<'a> {
    pub refs: &'a [PathBuf],
    pub ref_dirs: &'a [PathBuf],
    pub auto_refs: bool,
    pub jobs: usize,
    pub verbosity: Verbosity,
}

/// Builds the semantic index of `sources` (path and text), which come from `discoveries` or are
/// loose files.
pub fn build_index(
    sources: Vec<(PathBuf, String)>,
    discoveries: &[WorkspaceDiscovery],
    options: &IndexOptions<'_>,
) -> Result<(WorkspaceIndex, usize), String> {
    let uri = |path: &Path| path.to_string_lossy().to_string();
    let auto = if options.auto_refs {
        let loose: Vec<PathBuf> = sources.iter().map(|(path, _)| path.clone()).collect();
        discover_auto_refs(discoveries, &loose, options.verbosity)
    } else {
        AutoDiscoveredRefs::default()
    };
    let auto_dlls: Vec<PathBuf> = auto.dll_paths.iter().cloned().collect();
    let loaded =
        load_assemblies(options.refs, options.ref_dirs, &auto_dlls, options.jobs, options.verbosity)?;

    let mut index = WorkspaceIndex::new();
    for assembly in loaded.assemblies {
        index.add_assembly(assembly);
    }
    for (namespace, name) in &auto.razor_components {
        index.add_generated_type(namespace, name);
    }
    for namespace in auto.global_usings {
        index.add_project_using(namespace);
    }
    for file in &auto.unresolved_files {
        index.mark_unresolved(uri(file));
    }
    for file in &auto.razor_project_files {
        index.mark_hidden_global_usages(uri(file));
    }
    if loaded.incomplete {
        for (path, _) in &sources {
            index.mark_unresolved(uri(path));
        }
    }

    let given: HashSet<&PathBuf> = sources.iter().map(|(path, _)| path).collect();
    let others: Vec<PathBuf> = auto.other_sources.into_iter().filter(|path| !given.contains(path)).collect();
    let others = parallel_map(&others, options.jobs, |path| read_source(path).ok().map(|s| (uri(path), s.text)));
    index.add_source_files(
        others.into_iter().flatten().chain(sources.into_iter().map(|(path, text)| (uri(&path), text))),
    );
    Ok((index, loaded.skipped_native_dlls))
}

fn find_single_csproj_in_dir(dir: &Path) -> Option<PathBuf> {
    let mut projects = fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|path| {
        path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csproj")) && path.is_file()
    });
    let found = projects.next()?;
    projects.next().is_none().then_some(found)
}

/// The names the compilation of `project` (one of its builds alone) declares: `own_sources`, and
/// what it references. `None` when a reference is not known or a source cannot be read.
pub fn load_project_names(
    project: ProjectInfo,
    own_sources: &[PathBuf],
    preprocessor_symbols: &[String],
    jobs: usize,
    verbosity: Verbosity,
) -> Option<ProjectNames> {
    let path = project.path.clone();
    let found = discover_workspace_references(&WorkspaceDiscovery {
        kind: WorkspaceKind::Project,
        root: path.clone(),
        files: project.files.clone(),
        projects: vec![project],
        global_configs: Vec::new(),
        warnings: Vec::new(),
    });
    if let Some(reason) = found.unresolved_projects.values().next() {
        if verbosity.is_detailed() {
            eprintln!("misplaced usings of {} may stay: {reason}", path.display());
        }
        return None;
    }
    let loaded = load_assemblies(&[], &[], &found.dll_paths, jobs, verbosity).ok()?;
    if loaded.incomplete {
        return None;
    }

    let options =
        FormatOptions { preprocessor_symbols: Some(preprocessor_symbols.to_vec()), ..FormatOptions::default() };
    let referenced_sources: BTreeSet<&PathBuf> = found.referenced_projects.iter().flat_map(|p| &p.files).collect();
    let sources: Vec<(&PathBuf, bool)> = own_sources
        .iter()
        .map(|path| (path, true))
        .chain(referenced_sources.into_iter().map(|path| (path, false)))
        .collect();
    let mut names = ProjectNames::default();
    for part in parallel_map(&sources, jobs, |(path, own)| {
        let mut part = ProjectNames::default();
        csfmt_format::add_declared_names(&read_source(path).ok()?.text, &options, *own, &mut part)?;
        Some(part)
    }) {
        let part = part?;
        names.own.extend(part.own);
        names.referenced.extend(part.referenced);
        names.uncertain.extend(part.uncertain);
    }

    let mut namespaces: BTreeSet<String> = found.razor_components.iter().map(|(ns, _)| ns.clone()).collect();
    names.referenced.extend(found.razor_components.iter().map(|(ns, name)| format!("{ns}.{name}")));
    for assembly in loaded.assemblies {
        namespaces.extend(assembly.namespaces);
        for ty in assembly.types.into_iter().filter(|ty| !ty.is_nested) {
            let certain = ty.is_public && ty.generic_arity == 0;
            if certain { &mut names.referenced } else { &mut names.uncertain }.insert(ty.full_name);
        }
    }
    for namespace in namespaces {
        let mut prefix = namespace.as_str();
        while !prefix.is_empty() && names.referenced.insert(prefix.to_string()) {
            prefix = prefix.rfind('.').map_or("", |dot| &prefix[..dot]);
        }
    }
    Some(names)
}

/// Result of loading explicit (`--ref`, `--ref-dir`) and auto-discovered `.NET` assemblies.
struct LoadedAssemblies {
    pub assemblies: Vec<AssemblyMetadata>,
    pub skipped_native_dlls: usize,
    /// A .NET assembly could not be read.
    pub incomplete: bool,
}

/// Loads explicit `--ref` DLLs (errors are fatal), `--ref-dir` DLLs, and auto-discovered
/// SDK/NuGet DLLs (non-CLI native DLLs are gracefully skipped) in parallel with deduplication.
fn load_assemblies(
    refs: &[PathBuf],
    ref_dirs: &[PathBuf],
    auto_dlls: &[PathBuf],
    jobs: usize,
    verbosity: Verbosity,
) -> Result<LoadedAssemblies, String> {
    let mut seen_keys: HashSet<PathBuf> = HashSet::new();
    let mut explicit_refs = Vec::with_capacity(refs.len());
    for path in refs {
        if seen_keys.insert(dedup_key(path)) {
            explicit_refs.push(path.clone());
        }
    }

    let mut raw_dir_dlls = Vec::new();
    for dir in ref_dirs {
        match collect_dlls_in_dir(dir) {
            Ok(found) => raw_dir_dlls.extend(found),
            Err(err) => {
                return Err(format!("failed to read --ref-dir {}: {err}", dir.display()));
            }
        }
    }
    raw_dir_dlls.sort();

    // Tuple: `(dll_path, is_auto_discovered)`.
    let mut extra_dlls: Vec<(PathBuf, bool)> =
        Vec::with_capacity(raw_dir_dlls.len() + auto_dlls.len());
    for path in raw_dir_dlls {
        if seen_keys.insert(dedup_key(&path)) {
            extra_dlls.push((path, false));
        }
    }
    for path in auto_dlls {
        if seen_keys.insert(dedup_key(path)) {
            extra_dlls.push((path.clone(), true));
        }
    }

    let explicit_assemblies: Vec<(PathBuf, Result<AssemblyMetadata, MetadataError>)> =
        parallel_map(&explicit_refs, jobs, |path| {
            (path.clone(), AssemblyMetadata::from_file(path))
        });

    let mut assemblies = Vec::with_capacity(explicit_refs.len() + extra_dlls.len());
    for (path, res) in explicit_assemblies {
        match res {
            Ok(meta) => assemblies.push(meta),
            Err(err) => {
                return Err(format!("failed to load reference {}: {err}", path.display()));
            }
        }
    }

    let extra_assemblies: Vec<(PathBuf, bool, Result<AssemblyMetadata, MetadataError>)> =
        parallel_map(&extra_dlls, jobs, |(path, is_auto)| {
            (path.clone(), *is_auto, AssemblyMetadata::from_file(path))
        });

    let mut skipped_native_dlls = 0usize;
    let mut incomplete = false;
    for (path, is_auto, res) in extra_assemblies {
        match res {
            Ok(meta) => assemblies.push(meta),
            Err(err) if is_non_cli_binary(&err) => {
                skipped_native_dlls += 1;
                if verbosity.is_detailed() {
                    eprintln!("skipped non-CLI DLL: {} ({err})", path.display());
                }
            }
            Err(err) => {
                incomplete = true;
                if !is_auto || verbosity.is_detailed() {
                    let origin = if is_auto { "auto-refs" } else { "--ref-dir" };
                    eprintln!(
                        "warning: failed to load {} from {origin}: {err}",
                        path.display()
                    );
                }
            }
        }
    }

    Ok(LoadedAssemblies {
        assemblies,
        skipped_native_dlls,
        incomplete,
    })
}

fn dedup_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| normalize_path(path))
}

fn collect_dlls_in_dir(dir: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let mut dlls = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            dlls.push(path);
        }
    }
    Ok(dlls)
}

fn is_non_cli_binary(err: &MetadataError) -> bool {
    matches!(
        err,
        MetadataError::NotCliAssembly
            | MetadataError::InvalidDosSignature
            | MetadataError::InvalidPeSignature
            | MetadataError::InvalidOptionalHeader { .. }
    )
}
