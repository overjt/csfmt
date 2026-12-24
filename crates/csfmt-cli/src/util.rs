//! Shared helper utilities across `csfmt-cli` subcommands.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use csfmt_config::{
    ReferenceDiscovery, WorkspaceDiscovery, WorkspaceKind, discover_project_references,
    discover_workspace_references, normalize_path,
};
use csfmt_metadata::{AssemblyMetadata, MetadataError};

use crate::args::Verbosity;
use crate::parallel::parallel_map;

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

/// Summary of automatically discovered `.NET` SDK and NuGet (`obj/project.assets.json`)
/// reference `.dll` files.
#[derive(Debug, Clone, Default)]
pub struct AutoDiscoveredRefs {
    pub dll_paths: Vec<PathBuf>,
    pub sdk_dll_count: usize,
    pub assets_dll_count: usize,
    pub ref_pack_dirs: Vec<PathBuf>,
    pub assets_files: Vec<PathBuf>,
}

/// Discovers `.NET` SDK and NuGet (`obj/project.assets.json`) reference `.dll`s for the
/// given workspace discoveries (or falls back to single-file parent `.csproj` / installed SDK
/// discovery when individual `.cs` files or `--stdin` are passed).
pub fn discover_auto_refs(
    discoveries: &[WorkspaceDiscovery],
    fallback_paths: &[PathBuf],
    verbosity: Verbosity,
) -> AutoDiscoveredRefs {
    let mut dlls = BTreeSet::new();
    let mut sdk_dlls = BTreeSet::new();
    let mut assets_dlls = BTreeSet::new();
    let mut ref_pack_dirs = BTreeSet::new();
    let mut assets_files = BTreeSet::new();

    let mut absorb = |disc: ReferenceDiscovery| {
        let ref_pack_dir = disc.ref_pack_dir.clone();
        let sdk_root = disc.sdk_root.clone();
        if let Some(dir) = &ref_pack_dir {
            ref_pack_dirs.insert(dir.clone());
        }
        for assets in disc.assets_files {
            assets_files.insert(assets);
        }
        for dll in disc.dll_paths {
            let is_sdk = ref_pack_dir
                .as_ref()
                .is_some_and(|dir| dll.starts_with(dir))
                || sdk_root
                    .as_ref()
                    .is_some_and(|root| dll.starts_with(root));
            if is_sdk {
                sdk_dlls.insert(dll.clone());
            } else {
                assets_dlls.insert(dll.clone());
            }
            dlls.insert(dll);
        }
    };

    if !discoveries.is_empty() {
        for discovery in discoveries {
            absorb(discover_workspace_references(discovery));
        }
    } else {
        let mut found_csproj = false;
        let mut checked_dirs = HashSet::new();
        for path in fallback_paths {
            let Some(parent) = path.parent() else {
                continue;
            };
            let dir = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            if !checked_dirs.insert(dir.to_path_buf()) {
                continue;
            }
            if let Some(csproj) = find_single_csproj_in_dir(dir) {
                found_csproj = true;
                absorb(discover_project_references(&csproj));
            }
        }
        if !found_csproj {
            let empty_folder = WorkspaceDiscovery {
                kind: WorkspaceKind::Folder,
                root: PathBuf::new(),
                projects: Vec::new(),
                files: Vec::new(),
                global_configs: Vec::new(),
                warnings: Vec::new(),
            };
            absorb(discover_workspace_references(&empty_folder));
        }
    }

    let summary = AutoDiscoveredRefs {
        dll_paths: dlls.into_iter().collect(),
        sdk_dll_count: sdk_dlls.len(),
        assets_dll_count: assets_dlls.len(),
        ref_pack_dirs: ref_pack_dirs.into_iter().collect(),
        assets_files: assets_files.into_iter().collect(),
    };

    if verbosity.is_detailed() {
        eprintln!(
            "auto-discovered {} reference DLL(s) ({} SDK, {} from {} project.assets.json file(s))",
            summary.dll_paths.len(),
            summary.sdk_dll_count,
            summary.assets_dll_count,
            summary.assets_files.len(),
        );
        if verbosity.is_diagnostic() {
            for dir in &summary.ref_pack_dirs {
                eprintln!("diagnostic: auto-ref SDK dir -> {}", dir.display());
            }
            for assets in &summary.assets_files {
                eprintln!("diagnostic: auto-ref assets -> {}", assets.display());
            }
        }
    }

    summary
}

fn find_single_csproj_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut found: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"))
        {
            if found.is_some() {
                return None;
            }
            found = Some(path);
        }
    }
    found
}

/// Result of loading explicit (`--ref`, `--ref-dir`) and auto-discovered `.NET` assemblies.
pub struct LoadedAssemblies {
    pub assemblies: Vec<AssemblyMetadata>,
    pub skipped_native_dlls: usize,
}

/// Loads explicit `--ref` DLLs (errors are fatal), `--ref-dir` DLLs, and auto-discovered
/// SDK/NuGet DLLs (non-CLI native DLLs are gracefully skipped) in parallel with deduplication.
pub fn load_assemblies(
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
