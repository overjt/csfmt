//! Automatic `.dll` reference discovery for `.NET` SDK reference assemblies,
//! shared runtime fallbacks, and NuGet `obj/project.assets.json` graphs.
//!
//! Zero external dependencies and `#![forbid(unsafe_code)]`.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::project::{ProjectInfo, WorkspaceDiscovery, normalize_path, parse_csproj};

/// Aggregated `.dll` references and `.NET` SDK locations discovered for a project
/// or workspace.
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
}

/// Discovers `.NET` SDK and NuGet compile-time `.dll` references for a single `.csproj`.
///
/// Looks for `obj/project.assets.json` beside the `.csproj`, parses its `packageFolders`
/// and `targets` compile references, and pairs them with the best matching installed
/// `.NET` reference assembly pack (falling back to the shared runtime when needed).
pub fn discover_project_references(csproj_path: &Path) -> ReferenceDiscovery {
    let tfms = std::fs::read_to_string(csproj_path)
        .ok()
        .and_then(|content| parse_csproj(csproj_path, &content).ok())
        .map(|info| info.target_frameworks);
    let roots = candidate_dotnet_roots();
    discover_project_references_with_roots(csproj_path, tfms.as_deref(), &roots)
}

/// Discovers and aggregates `.NET` SDK and NuGet `.dll` references across an entire
/// [`WorkspaceDiscovery`] (`.sln`, `.slnx`, `.csproj`, or folder mode).
///
/// In folder mode (`discovery.projects.is_empty()`), automatically falls back to
/// discovering the installed `.NET` SDK reference assemblies.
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

/// Parses a NuGet `obj/project.assets.json` document and returns the deduplicated,
/// sorted list of existing compile-time `.dll` paths resolved inside `packageFolders`.
pub fn parse_project_assets_json(content: &str) -> Vec<PathBuf> {
    let Some(parsed) = parse_assets_document(content) else {
        return Vec::new();
    };
    resolve_assets_dlls(&parsed)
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

    let mut dlls = BTreeSet::new();
    let mut assets = BTreeSet::new();
    let mut sdk_root: Option<PathBuf> = None;
    let mut ref_pack_dir: Option<PathBuf> = None;
    let mut sdk_cache: HashMap<Option<String>, ReferenceDiscovery> = HashMap::new();

    for project in &discovery.projects {
        let selected_tfm =
            select_best_target_framework(&project.target_frameworks, roots).map(str::to_string);
        let sdk = sdk_cache
            .entry(selected_tfm.clone())
            .or_insert_with(|| discover_sdk_in_roots(roots, selected_tfm.as_deref()));

        if sdk_root.is_none() {
            sdk_root = sdk.sdk_root.clone();
        }
        if ref_pack_dir.is_none() {
            ref_pack_dir = sdk.ref_pack_dir.clone();
        }
        dlls.extend(sdk.dll_paths.iter().cloned());

        if let Some((assets_path, pkg_dlls)) = load_project_assets_for_csproj(&project.path) {
            assets.insert(assets_path);
            dlls.extend(pkg_dlls);
        }
    }

    if sdk_root.is_none() {
        let fallback = discover_sdk_in_roots(roots, None);
        sdk_root = fallback.sdk_root;
        ref_pack_dir = fallback.ref_pack_dir;
        dlls.extend(fallback.dll_paths);
    }

    ReferenceDiscovery {
        dll_paths: dlls.into_iter().collect(),
        sdk_root,
        ref_pack_dir,
        assets_files: assets.into_iter().collect(),
    }
}

pub(crate) fn discover_project_references_with_roots(
    csproj_path: &Path,
    target_frameworks: Option<&[String]>,
    roots: &[PathBuf],
) -> ReferenceDiscovery {
    let selected_tfm =
        target_frameworks.and_then(|tfms| select_best_target_framework(tfms, roots));
    let mut result = discover_sdk_in_roots(roots, selected_tfm);
    let mut dlls: BTreeSet<PathBuf> = result.dll_paths.into_iter().collect();

    if let Some((assets_path, pkg_dlls)) = load_project_assets_for_csproj(csproj_path) {
        result.assets_files.push(assets_path);
        dlls.extend(pkg_dlls);
    }

    result.dll_paths = dlls.into_iter().collect();
    result.assets_files.sort();
    result.assets_files.dedup();
    result
}

/// What a restored project compiles against.
#[derive(Debug, Clone, Default)]
pub struct RestoredReferences {
    /// The assemblies of its packages and of the .NET reference packs.
    pub assemblies: Vec<PathBuf>,
    /// The projects it references, directly or not.
    pub projects: Vec<PathBuf>,
}

/// The references of `project` from its `project.assets.json`, `None` when it is not restored
/// or the .NET reference assemblies are not installed.
pub fn restored_references(project: &ProjectInfo) -> Option<RestoredReferences> {
    // `Godot.NET.Sdk` moves `obj` in its own props.
    let assets = [project.extensions_dir().to_path_buf(), project.dir.join(".godot/mono/temp/obj")]
        .into_iter()
        .map(|dir| dir.join("project.assets.json"))
        .find(|path| path.is_file())?;
    let document = parse_assets_document(&std::fs::read_to_string(assets).ok()?)?;
    let roots = candidate_dotnet_roots();
    let framework = select_best_target_framework(&project.target_frameworks, &roots);
    let sdk = discover_sdk_in_roots(&roots, framework);
    let mut assemblies = resolve_assets_dlls(&document);
    assemblies.extend(sibling_pack_dlls(sdk.ref_pack_dir.as_ref()?));
    assemblies.extend(sdk.dll_paths);
    let projects = document
        .library_paths
        .values()
        .filter(|path| path.to_ascii_lowercase().ends_with("proj"))
        .map(|path| normalize_path(&project.dir.join(path.replace('\\', "/"))))
        .collect();
    Some(RestoredReferences { assemblies, projects })
}

/// The assemblies of the other shared frameworks (ASP.NET Core, Windows Desktop), beside
/// `packs/Microsoft.NETCore.App.Ref/<version>/ref/<framework>`.
fn sibling_pack_dlls(pack: &Path) -> Vec<PathBuf> {
    let children = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir).map(|entries| entries.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    };
    let (Some(framework), Some(packs)) = (pack.file_name(), pack.ancestors().nth(4)) else {
        return Vec::new();
    };
    children(packs)
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(".App.Ref") && !pack.starts_with(p))
        .flat_map(|p| children(&p))
        .flat_map(|version| children(&version.join("ref").join(framework)))
        .filter(|f| f.extension().is_some_and(|e| e == "dll"))
        .collect()
}

fn load_project_assets_for_csproj(csproj_path: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let project_dir = csproj_path.parent()?;
    let assets_path = normalize_path(&project_dir.join("obj").join("project.assets.json"));
    if !assets_path.is_file() {
        return None;
    }
    let content = std::fs::read_to_string(&assets_path).ok()?;
    let dlls = parse_project_assets_json(&content);
    Some((assets_path, dlls))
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
            assets_files: Vec::new(),
        };
    }

    // 2. Fall back to managed assemblies in `<dotnet_root>/shared/Microsoft.NETCore.App/<ver>/*.dll`.
    if let Some((shared_dir, dlls)) = find_shared_runtime_dlls(&sdk_root, target_framework) {
        return ReferenceDiscovery {
            dll_paths: dlls,
            sdk_root: Some(normalize_path(&sdk_root)),
            ref_pack_dir: Some(normalize_path(&shared_dir)),
            assets_files: Vec::new(),
        };
    }

    ReferenceDiscovery {
        dll_paths: Vec::new(),
        sdk_root: Some(normalize_path(&sdk_root)),
        ref_pack_dir: None,
        assets_files: Vec::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PackVersion {
    major: u32,
    minor: u32,
    patch: u32,
    is_stable: bool,
    prerelease: String,
}

fn parse_pack_version(name: &str) -> Option<PackVersion> {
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

fn collect_dlls_in_dir(dir: &Path, managed_only: bool) -> Vec<PathBuf> {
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

// =============================================================================
// Lightweight zero-dependency `project.assets.json` parser & resolver
// =============================================================================

#[derive(Debug, Default)]
struct AssetsDocument {
    package_folders: Vec<String>,
    library_paths: HashMap<String, String>,
    /// Pairs of `(package_key, relative_dll_path)` extracted from `targets`.
    compile_entries: Vec<(String, String)>,
}

fn resolve_assets_dlls(doc: &AssetsDocument) -> Vec<PathBuf> {
    let mut resolved = BTreeSet::new();
    let normalized_folders: Vec<PathBuf> = doc
        .package_folders
        .iter()
        .map(|f| normalize_package_folder(f))
        .collect();

    for (pkg_key, rel_dll) in &doc.compile_entries {
        let dll_norm = rel_dll.replace('\\', "/");
        let dll_rel = dll_norm.trim_start_matches('/');
        if !dll_rel.to_ascii_lowercase().ends_with(".dll") {
            continue;
        }

        let mut pkg_rel_candidates: Vec<String> = Vec::with_capacity(3);
        if let Some(lib_path) = doc.library_paths.get(pkg_key) {
            let norm = lib_path.replace('\\', "/");
            let trimmed = norm.trim_matches('/').to_string();
            if !trimmed.is_empty() {
                pkg_rel_candidates.push(trimmed);
            }
        }
        let lower_key = pkg_key.replace('\\', "/").to_ascii_lowercase();
        let lower_trimmed = lower_key.trim_matches('/').to_string();
        if !lower_trimmed.is_empty() && !pkg_rel_candidates.contains(&lower_trimmed) {
            pkg_rel_candidates.push(lower_trimmed);
        }
        let orig_key = pkg_key.replace('\\', "/");
        let orig_trimmed = orig_key.trim_matches('/').to_string();
        if !orig_trimmed.is_empty() && !pkg_rel_candidates.contains(&orig_trimmed) {
            pkg_rel_candidates.push(orig_trimmed);
        }

        'search: for folder in &normalized_folders {
            for pkg_rel in &pkg_rel_candidates {
                let candidate = normalize_path(&folder.join(pkg_rel).join(dll_rel));
                if candidate.is_file() {
                    resolved.insert(candidate);
                    break 'search;
                }
            }
        }
    }

    resolved.into_iter().collect()
}

fn normalize_package_folder(raw: &str) -> PathBuf {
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

fn parse_assets_document(input: &str) -> Option<AssetsDocument> {
    let s = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut parser = JsonScanner::new(s);
    parser.skip_ws();
    if !parser.eat_byte(b'{') {
        return None;
    }

    let mut doc = AssetsDocument::default();

    loop {
        parser.skip_ws();
        if parser.eat_byte(b'}') {
            break;
        }
        let key = parser.parse_string()?;
        parser.skip_ws();
        if !parser.eat_byte(b':') {
            return None;
        }
        parser.skip_ws();

        match key.as_str() {
            "packageFolders" => {
                parser.parse_package_folders(&mut doc.package_folders)?;
            }
            "libraries" => {
                parser.parse_libraries(&mut doc.library_paths)?;
            }
            "targets" => {
                parser.parse_targets(&mut doc.compile_entries)?;
            }
            _ => {
                parser.skip_value()?;
            }
        }

        parser.skip_ws();
        if parser.eat_byte(b',') {
            continue;
        }
        if parser.eat_byte(b'}') {
            break;
        }
        return None;
    }

    Some(doc)
}

struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat_byte(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_package_folders(&mut self, out: &mut Vec<String>) -> Option<()> {
        if !self.eat_byte(b'{') {
            self.skip_value()?;
            return Some(());
        }
        loop {
            self.skip_ws();
            if self.eat_byte(b'}') {
                return Some(());
            }
            let folder_key = self.parse_string()?;
            self.skip_ws();
            if !self.eat_byte(b':') {
                return None;
            }
            self.skip_ws();
            self.skip_value()?;
            out.push(folder_key);

            self.skip_ws();
            if self.eat_byte(b',') {
                continue;
            }
            if self.eat_byte(b'}') {
                return Some(());
            }
            return None;
        }
    }

    fn parse_libraries(&mut self, out: &mut HashMap<String, String>) -> Option<()> {
        if !self.eat_byte(b'{') {
            self.skip_value()?;
            return Some(());
        }
        loop {
            self.skip_ws();
            if self.eat_byte(b'}') {
                return Some(());
            }
            let pkg_key = self.parse_string()?;
            self.skip_ws();
            if !self.eat_byte(b':') {
                return None;
            }
            self.skip_ws();
            if self.eat_byte(b'{') {
                loop {
                    self.skip_ws();
                    if self.eat_byte(b'}') {
                        break;
                    }
                    let field = self.parse_string()?;
                    self.skip_ws();
                    if !self.eat_byte(b':') {
                        return None;
                    }
                    self.skip_ws();
                    if field == "path" && self.peek() == Some(b'"') {
                        let path_val = self.parse_string()?;
                        out.insert(pkg_key.clone(), path_val);
                    } else {
                        self.skip_value()?;
                    }
                    self.skip_ws();
                    if self.eat_byte(b',') {
                        continue;
                    }
                    if self.eat_byte(b'}') {
                        break;
                    }
                    return None;
                }
            } else {
                self.skip_value()?;
            }

            self.skip_ws();
            if self.eat_byte(b',') {
                continue;
            }
            if self.eat_byte(b'}') {
                return Some(());
            }
            return None;
        }
    }

    fn parse_targets(&mut self, out: &mut Vec<(String, String)>) -> Option<()> {
        if !self.eat_byte(b'{') {
            self.skip_value()?;
            return Some(());
        }
        loop {
            self.skip_ws();
            if self.eat_byte(b'}') {
                return Some(());
            }
            let _target_name = self.parse_string()?;
            self.skip_ws();
            if !self.eat_byte(b':') {
                return None;
            }
            self.skip_ws();
            self.parse_target_packages(out)?;

            self.skip_ws();
            if self.eat_byte(b',') {
                continue;
            }
            if self.eat_byte(b'}') {
                return Some(());
            }
            return None;
        }
    }

    fn parse_target_packages(&mut self, out: &mut Vec<(String, String)>) -> Option<()> {
        if !self.eat_byte(b'{') {
            self.skip_value()?;
            return Some(());
        }
        loop {
            self.skip_ws();
            if self.eat_byte(b'}') {
                return Some(());
            }
            let pkg_key = self.parse_string()?;
            self.skip_ws();
            if !self.eat_byte(b':') {
                return None;
            }
            self.skip_ws();
            self.parse_package_entry(&pkg_key, out)?;

            self.skip_ws();
            if self.eat_byte(b',') {
                continue;
            }
            if self.eat_byte(b'}') {
                return Some(());
            }
            return None;
        }
    }

    fn parse_package_entry(
        &mut self,
        pkg_key: &str,
        out: &mut Vec<(String, String)>,
    ) -> Option<()> {
        if !self.eat_byte(b'{') {
            self.skip_value()?;
            return Some(());
        }
        loop {
            self.skip_ws();
            if self.eat_byte(b'}') {
                return Some(());
            }
            let field = self.parse_string()?;
            self.skip_ws();
            if !self.eat_byte(b':') {
                return None;
            }
            self.skip_ws();
            if field == "compile" || field == "ref" {
                self.parse_dll_map(pkg_key, out)?;
            } else {
                self.skip_value()?;
            }

            self.skip_ws();
            if self.eat_byte(b',') {
                continue;
            }
            if self.eat_byte(b'}') {
                return Some(());
            }
            return None;
        }
    }

    fn parse_dll_map(&mut self, pkg_key: &str, out: &mut Vec<(String, String)>) -> Option<()> {
        if !self.eat_byte(b'{') {
            self.skip_value()?;
            return Some(());
        }
        loop {
            self.skip_ws();
            if self.eat_byte(b'}') {
                return Some(());
            }
            let rel_path = self.parse_string()?;
            self.skip_ws();
            if !self.eat_byte(b':') {
                return None;
            }
            self.skip_ws();
            self.skip_value()?;

            if rel_path.to_ascii_lowercase().ends_with(".dll") {
                out.push((pkg_key.to_string(), rel_path));
            }

            self.skip_ws();
            if self.eat_byte(b',') {
                continue;
            }
            if self.eat_byte(b'}') {
                return Some(());
            }
            return None;
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        if !self.eat_byte(b'"') {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes.get(self.pos) == Some(&b'\\')
                            && self.bytes.get(self.pos + 1) == Some(&b'u')
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                // Multi-byte UTF-8 sequence inside valid `&str`.
                let start = self.pos;
                self.pos += 1;
                while self.pos < self.bytes.len() && (self.bytes[self.pos] & 0xC0) == 0x80 {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
                out.push_str(s);
            }
        }
        None
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let slice = self.bytes.get(self.pos..self.pos + 4)?;
        let s = std::str::from_utf8(slice).ok()?;
        let val = u16::from_str_radix(s, 16).ok()?;
        self.pos += 4;
        Some(val)
    }

    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        let b = self.peek()?;
        match b {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                loop {
                    self.skip_ws();
                    if self.eat_byte(b'}') {
                        return Some(());
                    }
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    if !self.eat_byte(b':') {
                        return None;
                    }
                    self.skip_value()?;
                    self.skip_ws();
                    if self.eat_byte(b',') {
                        continue;
                    }
                    if self.eat_byte(b'}') {
                        return Some(());
                    }
                    return None;
                }
            }
            b'[' => {
                self.pos += 1;
                loop {
                    self.skip_ws();
                    if self.eat_byte(b']') {
                        return Some(());
                    }
                    self.skip_value()?;
                    self.skip_ws();
                    if self.eat_byte(b',') {
                        continue;
                    }
                    if self.eat_byte(b']') {
                        return Some(());
                    }
                    return None;
                }
            }
            b't' => self.eat_literal(b"true"),
            b'f' => self.eat_literal(b"false"),
            b'n' => self.eat_literal(b"null"),
            b'-' | b'0'..=b'9' => {
                self.pos += 1;
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Some(())
            }
            _ => None,
        }
    }

    fn eat_literal(&mut self, lit: &[u8]) -> Option<()> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Some(())
        } else {
            None
        }
    }
}
