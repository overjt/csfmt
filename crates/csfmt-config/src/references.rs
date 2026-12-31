//! Automatic `.dll` reference discovery for `.NET` SDK reference assemblies,
//! shared runtime fallbacks, and NuGet `obj/project.assets.json` graphs.
//!
//! Zero external dependencies and `#![forbid(unsafe_code)]`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::compilation::{self, Compilation};
use crate::project::{ProjectInfo, WorkspaceDiscovery, discover_single_csproj, normalize_path};

/// What the compilations of a project or workspace see besides the workspace's sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReferenceDiscovery {
    /// Deduplicated, deterministically sorted list of resolved `.dll` paths.
    pub dll_paths: Vec<PathBuf>,
    /// Discovered `.NET` installation root (e.g. `$HOME/.dotnet`, `/usr/local/share/dotnet`).
    pub sdk_root: Option<PathBuf>,
    /// Selected reference pack or shared runtime directory supplying SDK assemblies.
    pub ref_pack_dir: Option<PathBuf>,
    /// Deduplicated, deterministically sorted `obj/project.assets.json` files loaded.
    pub assets_files: Vec<PathBuf>,
    /// The projects csfmt does not know every reference of, and why.
    pub unresolved_projects: BTreeMap<PathBuf, String>,
    /// The files of those projects: nothing can be concluded from a name they do not use.
    pub unresolved_files: BTreeSet<PathBuf>,
    /// The files of projects with Razor files, which also use the project's `global using`s.
    pub razor_project_files: BTreeSet<PathBuf>,
    /// Namespace and name of the classes generated from `.razor` files.
    pub razor_components: BTreeSet<(String, String)>,
    /// The projects outside the workspace that its projects reference, directly or not.
    pub referenced_projects: Vec<ProjectInfo>,
    /// Namespaces imported by `<ImplicitUsings>` and `<Using>` items.
    pub global_usings: BTreeSet<String>,
}

/// Discovers the references of a single `.csproj`.
pub fn discover_project_references(csproj_path: &Path) -> ReferenceDiscovery {
    let roots = candidate_dotnet_roots();
    match discover_single_csproj(csproj_path) {
        Ok(discovery) => discover_workspace_references_with_roots(&discovery, &roots),
        Err(_) => discover_sdk_in_roots(&roots, None),
    }
}

/// Discovers the references of every project of a [`WorkspaceDiscovery`].
///
/// In folder mode (`discovery.projects.is_empty()`), only the installed `.NET` SDK's reference
/// assemblies are known.
pub fn discover_workspace_references(discovery: &WorkspaceDiscovery) -> ReferenceDiscovery {
    let roots = candidate_dotnet_roots();
    discover_workspace_references_with_roots(discovery, &roots)
}

/// Discovers installed `.NET` SDK reference `.dll`s (preferring `packs/Microsoft.NETCore.App.Ref`
/// and falling back to managed assemblies in `shared/Microsoft.NETCore.App`).
pub fn discover_dotnet_sdk_dlls(target_framework: Option<&str>) -> Vec<PathBuf> {
    let roots = candidate_dotnet_roots();
    discover_sdk_in_roots(&roots, target_framework).dll_paths
}

/// Locates the first usable `.NET` installation root on the current machine.
pub fn find_dotnet_sdk_root() -> Option<PathBuf> {
    let roots = candidate_dotnet_roots();
    find_first_valid_dotnet_root(&roots)
}

/// Returns `true` if `path` is an existing PE binary containing a non-empty .NET CLR
/// metadata header (data directory entry 14 / `IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR`).
pub fn is_managed_dll(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 4096];
    let Ok(n) = file.read(&mut buf) else {
        return false;
    };
    if n < 64 || &buf[0..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes([buf[0x3C], buf[0x3D], buf[0x3E], buf[0x3F]]) as usize;
    let needed = pe_offset.saturating_add(264);
    if needed <= n {
        return is_managed_pe_bytes(&buf[..n]);
    }
    // Unusually large DOS stub: read PE header directly from `pe_offset`.
    if file.seek(SeekFrom::Start(pe_offset as u64)).is_err() {
        return false;
    }
    let mut pe_buf = [0u8; 512];
    let Ok(pe_n) = file.read(&mut pe_buf) else {
        return false;
    };
    has_clr_header_at_pe_start(&pe_buf[..pe_n])
}

// =============================================================================
// Internal orchestration helpers (parameterized over SDK roots for testability)
// =============================================================================

pub(crate) fn discover_workspace_references_with_roots(
    discovery: &WorkspaceDiscovery,
    roots: &[PathBuf],
) -> ReferenceDiscovery {
    if discovery.projects.is_empty() {
        return discover_sdk_in_roots(roots, None);
    }

    let mut out = ReferenceDiscovery::default();
    let mut dlls = BTreeSet::new();
    let in_workspace: BTreeSet<&PathBuf> = discovery.projects.iter().map(|p| &p.path).collect();

    // The projects, then those they reference that are not in the workspace.
    let mut compilations: BTreeMap<PathBuf, Compilation> = BTreeMap::new();
    let mut pending: Vec<PathBuf> = Vec::new();
    let mut add = |project: &ProjectInfo, pending: &mut Vec<PathBuf>| {
        let compilation = compilation::resolve(project, roots);
        pending.extend(compilation.projects.iter().cloned());
        let razor = compilation::razor_files(project);
        if razor.any {
            out.razor_project_files.extend(project.files.iter().cloned());
        }
        out.razor_components.extend(razor.components);
        if !in_workspace.contains(&project.path) {
            out.referenced_projects.push(project.clone());
        }
        compilations.insert(project.path.clone(), compilation);
    };
    for project in &discovery.projects {
        add(project, &mut pending);
    }
    let mut unloadable: BTreeSet<PathBuf> = BTreeSet::new();
    let mut seen: BTreeSet<PathBuf> = discovery.projects.iter().map(|p| p.path.clone()).collect();
    while let Some(path) = pending.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let is_csharp = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csproj"));
        match discover_single_csproj(&path).ok().and_then(|d| d.projects.into_iter().next()) {
            Some(project) if is_csharp => add(&project, &mut pending),
            _ => {
                unloadable.insert(path);
            }
        }
    }

    for project in &discovery.projects {
        // A restore lists what the referenced projects bring; without one, theirs must be known too.
        let mut reason = None;
        let mut stack = vec![&project.path];
        let mut visited = BTreeSet::new();
        while let Some(path) = stack.pop()
            && reason.is_none()
        {
            if !visited.insert(path) {
                continue;
            }
            if unloadable.contains(path) {
                reason = Some(format!("the sources of {} are unknown", path.display()));
            } else if let Some(compilation) = compilations.get(path) {
                if path == &project.path || compilation.assets_file.is_none() {
                    reason = compilation.unresolved.clone();
                }
                stack.extend(&compilation.projects);
            }
        }
        if let Some(reason) = reason {
            out.unresolved_files.extend(project.files.iter().cloned());
            out.unresolved_files.extend(project.builds.iter().flat_map(|b| b.package_files.iter().cloned()));
            out.unresolved_projects.insert(project.path.clone(), reason);
        }
    }

    let mut assets = BTreeSet::new();
    for compilation in compilations.into_values() {
        dlls.extend(compilation.dlls);
        assets.extend(compilation.assets_file);
        out.global_usings.extend(compilation.global_usings);
        if out.ref_pack_dir.is_none() {
            out.ref_pack_dir = compilation.core_pack_dir;
        }
    }
    out.sdk_root = find_first_valid_dotnet_root(roots).map(|root| normalize_path(&root));
    if out.ref_pack_dir.is_none() {
        // No project's own framework is installed: the nearest one still describes most types.
        let tfm = discovery.projects.iter().find_map(|p| select_best_target_framework(&p.target_frameworks, roots));
        let sdk = discover_sdk_in_roots(roots, tfm);
        out.ref_pack_dir = sdk.ref_pack_dir;
        dlls.extend(sdk.dll_paths);
    }
    out.dll_paths = dlls.into_iter().collect();
    out.assets_files = assets.into_iter().collect();
    out
}

fn candidate_dotnet_roots() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    for var in ["DOTNET_ROOT", "DOTNET_ROOT_ARM64"] {
        if let Some(val) = std::env::var_os(var)
            && !val.is_empty()
        {
            candidates.push(PathBuf::from(val));
        }
    }

    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
        && !home.is_empty()
    {
        candidates.push(PathBuf::from(home).join(".dotnet"));
    }

    candidates.push(PathBuf::from("/usr/local/share/dotnet"));
    candidates.push(PathBuf::from("/usr/share/dotnet"));
    candidates.push(PathBuf::from("/usr/lib/dotnet"));
    candidates.push(PathBuf::from(r"C:\Program Files\dotnet"));

    let mut deduped = Vec::with_capacity(candidates.len());
    for root in candidates {
        if !deduped.contains(&root) {
            deduped.push(root);
        }
    }
    deduped
}

fn find_first_valid_dotnet_root(roots: &[PathBuf]) -> Option<PathBuf> {
    roots
        .iter()
        .find(|root| {
            root.is_dir()
                && (root.join("packs").join("Microsoft.NETCore.App.Ref").is_dir()
                    || root.join("shared").join("Microsoft.NETCore.App").is_dir())
        })
        .cloned()
}

fn select_best_target_framework<'a>(tfms: &'a [String], roots: &[PathBuf]) -> Option<&'a str> {
    if tfms.is_empty() {
        return None;
    }
    if tfms.len() == 1 {
        return Some(tfms[0].as_str());
    }

    // Prefer the highest modern .NET TFM that has a matching installed reference pack,
    // otherwise fall back to the highest modern .NET TFM declared by the project.
    let installed_ref_versions: Vec<(u32, u32)> = find_first_valid_dotnet_root(roots)
        .map(|root| collect_installed_ref_versions(&root))
        .unwrap_or_default();

    let mut best_matching: Option<((u32, u32), &str)> = None;
    let mut best_modern: Option<((u32, u32), &str)> = None;

    for tfm in tfms {
        if let Some(ver) = parse_tfm_version(tfm) {
            if installed_ref_versions.contains(&ver)
                && best_matching.is_none_or(|(best_v, _)| ver > best_v)
            {
                best_matching = Some((ver, tfm.as_str()));
            }
            if best_modern.is_none_or(|(best_v, _)| ver > best_v) {
                best_modern = Some((ver, tfm.as_str()));
            }
        }
    }

    best_matching
        .or(best_modern)
        .map(|(_, tfm)| tfm)
        .or_else(|| tfms.first().map(String::as_str))
}

fn collect_installed_ref_versions(root: &Path) -> Vec<(u32, u32)> {
    let packs_dir = root.join("packs").join("Microsoft.NETCore.App.Ref");
    let Ok(entries) = std::fs::read_dir(&packs_dir) else {
        return Vec::new();
    };
    let mut versions = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(ver) = parse_pack_version(name)
        {
            versions.push((ver.major, ver.minor));
        }
    }
    versions
}

pub(crate) fn discover_sdk_in_roots(
    roots: &[PathBuf],
    target_framework: Option<&str>,
) -> ReferenceDiscovery {
    let Some(sdk_root) = find_first_valid_dotnet_root(roots) else {
        return ReferenceDiscovery::default();
    };

    // 1. Prefer reference assemblies in `<dotnet_root>/packs/Microsoft.NETCore.App.Ref/<ver>/ref/<tfm>/*.dll`.
    if let Some((ref_dir, dlls)) = find_ref_pack_dlls(&sdk_root, target_framework) {
        return ReferenceDiscovery {
            dll_paths: dlls,
            sdk_root: Some(normalize_path(&sdk_root)),
            ref_pack_dir: Some(normalize_path(&ref_dir)),
            ..ReferenceDiscovery::default()
        };
    }

    // 2. Fall back to managed assemblies in `<dotnet_root>/shared/Microsoft.NETCore.App/<ver>/*.dll`.
    if let Some((shared_dir, dlls)) = find_shared_runtime_dlls(&sdk_root, target_framework) {
        return ReferenceDiscovery {
            dll_paths: dlls,
            sdk_root: Some(normalize_path(&sdk_root)),
            ref_pack_dir: Some(normalize_path(&shared_dir)),
            ..ReferenceDiscovery::default()
        };
    }

    ReferenceDiscovery {
        dll_paths: Vec::new(),
        sdk_root: Some(normalize_path(&sdk_root)),
        ..ReferenceDiscovery::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PackVersion {
    major: u32,
    minor: u32,
    patch: u32,
    is_stable: bool,
    prerelease: String,
}

pub(crate) fn parse_pack_version(name: &str) -> Option<PackVersion> {
    let (core, pre) = match name.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (name, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    Some(PackVersion {
        major,
        minor,
        patch,
        is_stable: pre.is_none(),
        prerelease: pre.unwrap_or("").to_string(),
    })
}

fn parse_tfm_version(tfm: &str) -> Option<(u32, u32)> {
    let lower = tfm.trim().to_ascii_lowercase();
    let base = lower.split('-').next().unwrap_or(&lower);
    let rest = if let Some(r) = base.strip_prefix("netcoreapp") {
        r
    } else {
        let r = base.strip_prefix("net")?;
        // Only modern `net5.0`+ has a dot; legacy `net472`/`net48` does not.
        if !r.contains('.') {
            return None;
        }
        r
    };
    let (maj_s, min_s) = rest.split_once('.')?;
    let major = maj_s.parse::<u32>().ok()?;
    let minor = min_s.parse::<u32>().ok()?;
    Some((major, minor))
}

fn normalize_tfm_base(tfm: &str) -> String {
    let lower = tfm.trim().to_ascii_lowercase();
    lower.split('-').next().unwrap_or(&lower).to_string()
}

fn find_ref_pack_dlls(
    sdk_root: &Path,
    target_framework: Option<&str>,
) -> Option<(PathBuf, Vec<PathBuf>)> {
    let packs_dir = sdk_root.join("packs").join("Microsoft.NETCore.App.Ref");
    let entries = std::fs::read_dir(&packs_dir).ok()?;

    let mut candidates: Vec<(PackVersion, String, PathBuf, Vec<PathBuf>)> = Vec::new();

    for entry in entries.flatten() {
        let ver_dir = entry.path();
        if !ver_dir.is_dir() {
            continue;
        }
        let Some(ver_name) = ver_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(pack_ver) = parse_pack_version(ver_name) else {
            continue;
        };

        let ref_root = ver_dir.join("ref");
        let Ok(tfm_entries) = std::fs::read_dir(&ref_root) else {
            continue;
        };

        for tfm_entry in tfm_entries.flatten() {
            let tfm_dir = tfm_entry.path();
            if !tfm_dir.is_dir() {
                continue;
            }
            let Some(tfm_name) = tfm_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let dlls = collect_dlls_in_dir(&tfm_dir, false);
            if !dlls.is_empty() {
                candidates.push((pack_ver.clone(), tfm_name.to_ascii_lowercase(), tfm_dir, dlls));
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }

    // Sort ascending by (PackVersion, tfm_name) so `.last()` is always the highest version.
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    if let Some(req_tfm) = target_framework {
        let req_base = normalize_tfm_base(req_tfm);
        let req_ver = parse_tfm_version(req_tfm);

        // 1. Exact TFM name or (major, minor) match -> highest patch version.
        if let Some((_, _, dir, dlls)) = candidates
            .iter()
            .rev()
            .find(|(ver, tfm_name, _, _)| {
                tfm_name == &req_base
                    || req_ver.is_some_and(|(maj, min)| ver.major == maj && ver.minor == min)
            })
        {
            return Some((dir.clone(), dlls.clone()));
        }

        // 2. Compatible newer version if available -> highest installed >= requested.
        if let Some((req_maj, req_min)) = req_ver
            && let Some((_, _, dir, dlls)) = candidates
                .iter()
                .rev()
                .find(|(ver, _, _, _)| (ver.major, ver.minor) >= (req_maj, req_min))
        {
            return Some((dir.clone(), dlls.clone()));
        }
    }

    // 3. Fall back to the latest installed reference pack.
    let (_, _, dir, dlls) = candidates.pop()?;
    Some((dir, dlls))
}

fn find_shared_runtime_dlls(
    sdk_root: &Path,
    target_framework: Option<&str>,
) -> Option<(PathBuf, Vec<PathBuf>)> {
    let shared_dir = sdk_root.join("shared").join("Microsoft.NETCore.App");
    let entries = std::fs::read_dir(&shared_dir).ok()?;

    let mut candidates: Vec<(PackVersion, PathBuf, Vec<PathBuf>)> = Vec::new();

    for entry in entries.flatten() {
        let ver_dir = entry.path();
        if !ver_dir.is_dir() {
            continue;
        }
        let Some(ver_name) = ver_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(pack_ver) = parse_pack_version(ver_name) else {
            continue;
        };
        let dlls = collect_dlls_in_dir(&ver_dir, true);
        if !dlls.is_empty() {
            candidates.push((pack_ver, ver_dir, dlls));
        }
    }

    if candidates.is_empty() {
        return None;
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0));

    if let Some(req_tfm) = target_framework
        && let Some((req_maj, req_min)) = parse_tfm_version(req_tfm)
    {
        if let Some((_, dir, dlls)) = candidates
            .iter()
            .rev()
            .find(|(ver, _, _)| ver.major == req_maj && ver.minor == req_min)
        {
            return Some((dir.clone(), dlls.clone()));
        }
        if let Some((_, dir, dlls)) = candidates
            .iter()
            .rev()
            .find(|(ver, _, _)| (ver.major, ver.minor) >= (req_maj, req_min))
        {
            return Some((dir.clone(), dlls.clone()));
        }
    }

    let (_, dir, dlls) = candidates.pop()?;
    Some((dir, dlls))
}

pub(crate) fn collect_dlls_in_dir(dir: &Path, managed_only: bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dlls = BTreeSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_dll = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("dll"));
        if !is_dll {
            continue;
        }
        if managed_only && !is_managed_dll(&path) {
            continue;
        }
        dlls.insert(normalize_path(&path));
    }
    dlls.into_iter().collect()
}

// =============================================================================
// PE/COFF CLR header detection (pure safe Rust)
// =============================================================================

fn is_managed_pe_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 64 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    if pe_offset >= bytes.len() {
        return false;
    }
    has_clr_header_at_pe_start(&bytes[pe_offset..])
}

fn has_clr_header_at_pe_start(pe: &[u8]) -> bool {
    if pe.len() < 26 || &pe[0..4] != b"PE\0\0" {
        return false;
    }
    let size_of_opt = u16::from_le_bytes([pe[20], pe[21]]) as usize;
    let opt = &pe[24..];
    if opt.len() < 2 || size_of_opt < 2 {
        return false;
    }
    let magic = u16::from_le_bytes([opt[0], opt[1]]);
    let (num_rva_off, dd_off) = match magic {
        0x010B => (92usize, 96usize),  // PE32
        0x020B => (108usize, 112usize), // PE32+
        _ => return false,
    };
    if opt.len() < num_rva_off + 4 {
        return false;
    }
    let num_rva = u32::from_le_bytes([
        opt[num_rva_off],
        opt[num_rva_off + 1],
        opt[num_rva_off + 2],
        opt[num_rva_off + 3],
    ]);
    if num_rva <= 14 {
        return false;
    }
    let clr_off = dd_off + 14 * 8;
    if clr_off + 8 > opt.len() || clr_off + 8 > size_of_opt {
        return false;
    }
    let clr_rva = u32::from_le_bytes([
        opt[clr_off],
        opt[clr_off + 1],
        opt[clr_off + 2],
        opt[clr_off + 3],
    ]);
    let clr_size = u32::from_le_bytes([
        opt[clr_off + 4],
        opt[clr_off + 5],
        opt[clr_off + 6],
        opt[clr_off + 7],
    ]);
    clr_rva != 0 && clr_size != 0
}

pub(crate) fn normalize_package_folder(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.starts_with(r"\\?\") {
        let stripped = trimmed.trim_end_matches(['\\', '/']);
        return PathBuf::from(stripped);
    }
    let forward = trimmed.replace('\\', "/");
    let stripped = forward.trim_end_matches('/');
    if stripped.is_empty() && forward.starts_with('/') {
        PathBuf::from("/")
    } else {
        normalize_path(Path::new(stripped))
    }
}
