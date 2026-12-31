//! What a project's compilation sees besides its own sources, for each target framework: the
//! framework's reference assemblies, the assemblies of its packages, the projects it references, its
//! implicit `using`s and the classes of its Razor components.
//!
//! `obj/project.assets.json` (written by `dotnet restore`) names all of them. Without it, only a
//! project that needs no restore (an SDK framework, no packages) is known.
//!
//! Anything that cannot be found makes the project *unresolved*, with the reason: an analysis that
//! needs every reference (IDE0005) must then not draw conclusions.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::json::Json;
use crate::project::{ProjectBuild, ProjectInfo, ReferenceItem, normalize_path};
use crate::references::{collect_dlls_in_dir, normalize_package_folder, parse_pack_version};
use crate::symbols::{evaluate_conditions, try_expand};

/// The references of one project, all target frameworks together.
#[derive(Debug, Default)]
pub(crate) struct Compilation {
    pub dlls: BTreeSet<PathBuf>,
    pub assets_file: Option<PathBuf>,
    /// The reference pack directory of `Microsoft.NETCore.App`.
    pub core_pack_dir: Option<PathBuf>,
    /// Paths of the projects it references (transitively when restored).
    pub projects: BTreeSet<PathBuf>,
    /// Namespaces of the SDK's implicit `using`s and of `<Using>` items.
    pub global_usings: BTreeSet<String>,
    /// Why csfmt does not know the whole compilation.
    pub unresolved: Option<String>,
}

impl Compilation {
    fn fail(&mut self, reason: impl FnOnce() -> String) {
        if self.unresolved.is_none() {
            self.unresolved = Some(reason());
        }
    }
}

/// Finds what `project` references. `roots` are the .NET installations to search.
pub(crate) fn resolve(project: &ProjectInfo, roots: &[PathBuf]) -> Compilation {
    let mut out = Compilation::default();
    let assets_path = project.extensions_dir.join("project.assets.json");
    let assets = match std::fs::read_to_string(&assets_path) {
        Ok(text) => {
            let assets = Json::parse(&text);
            if assets.is_none() {
                out.fail(|| format!("{} is malformed", assets_path.display()));
            }
            out.assets_file = Some(normalize_path(&assets_path));
            assets
        }
        Err(_) => None,
    };
    if project.target_frameworks.is_empty() {
        out.fail(|| "its target framework is unknown".to_string());
    }
    for build in &project.builds {
        let Some(tfm) = build.target_framework.as_deref() else {
            continue;
        };
        match &assets {
            Some(assets) => resolve_restored(project, build, tfm, assets, roots, &mut out),
            None => resolve_unrestored(project, build, tfm, roots, &mut out),
        }
        add_items(project, build, tfm, &mut out);
        add_implicit_usings(project, build, &mut out);
    }
    out
}

/// A target framework name in one spelling: `net8.0`, `netstandard2.0`, `net472`, with its platform
/// if any (`net8.0-windows7.0`), from a short name or `.NETStandard,Version=v2.0`.
fn normalize_framework(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase();
    let Some((family, version)) = lower.split_once(",version=v") else {
        return lower;
    };
    match family {
        ".netcoreapp" if matches!(version.split('.').next(), Some("1" | "2" | "3")) => {
            format!("netcoreapp{version}")
        }
        ".netcoreapp" => format!("net{version}"),
        ".netframework" => format!("net{}", version.replace('.', "")),
        _ => format!("{}{version}", family.trim_start_matches('.')),
    }
}

/// `4.7.2` for `net472`; `None` for another family.
fn net_framework_version(framework: &str) -> Option<String> {
    let digits = framework.strip_prefix("net")?;
    let is_framework = (2..=3).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    is_framework.then(|| digits.chars().map(String::from).collect::<Vec<_>>().join("."))
}

/// The directory of a targeting pack for exactly this framework: installed with the SDK, or
/// downloaded by a restore as a package.
fn targeting_pack(
    framework_reference: &str,
    framework: &str,
    roots: &[PathBuf],
    package_folders: &[PathBuf],
) -> Option<PathBuf> {
    let name = match framework_reference.to_ascii_lowercase().as_str() {
        "microsoft.netcore.app" => "Microsoft.NETCore.App.Ref",
        "microsoft.aspnetcore.app" => "Microsoft.AspNetCore.App.Ref",
        "microsoft.windowsdesktop.app"
        | "microsoft.windowsdesktop.app.wpf"
        | "microsoft.windowsdesktop.app.windowsforms" => "Microsoft.WindowsDesktop.App.Ref",
        "netstandard.library" => "NETStandard.Library.Ref",
        _ => return None,
    };
    let base = framework.split('-').next().unwrap_or(framework);
    let installed = roots.iter().map(|root| root.join("packs").join(name));
    let downloaded = package_folders.iter().map(|dir| dir.join(name.to_ascii_lowercase()));
    installed.chain(downloaded).find_map(|pack| {
        std::fs::read_dir(pack)
            .ok()?
            .flatten()
            .filter_map(|entry| Some((parse_pack_version(entry.file_name().to_str()?)?, entry.path().join("ref").join(base))))
            .filter(|(_, dir)| dir.is_dir())
            .max()
            .map(|(_, dir)| dir)
    })
}

/// Adds the assemblies of the framework references.
fn add_frameworks<'a>(
    names: impl IntoIterator<Item = &'a str>,
    framework: &str,
    roots: &[PathBuf],
    package_folders: &[PathBuf],
    out: &mut Compilation,
) {
    // `net10.0-windows10.0.19041`, `net10.0-android`: assemblies of a platform SDK.
    if let Some((_, platform)) = framework.split_once('-')
        && !matches!(platform, "windows" | "windows7.0")
    {
        out.fail(|| format!("the platform assemblies of {framework} are not supported"));
    }
    for name in names {
        let Some(dir) = targeting_pack(name, framework, roots, package_folders) else {
            out.fail(|| format!("the reference assemblies of {name} for {framework} were not found"));
            continue;
        };
        out.dlls.extend(collect_dlls_in_dir(&dir, false));
        if name.eq_ignore_ascii_case("Microsoft.NETCore.App") {
            out.core_pack_dir.get_or_insert(normalize_path(&dir));
        }
    }
}

fn resolve_restored(
    project: &ProjectInfo,
    build: &ProjectBuild,
    tfm: &str,
    assets: &Json,
    roots: &[PathBuf],
    out: &mut Compilation,
) {
    let package_folders: Vec<PathBuf> = assets
        .get("packageFolders")
        .map_or(&[][..], Json::members)
        .iter()
        .map(|(dir, _)| normalize_package_folder(dir))
        .collect();
    let wanted = normalize_framework(tfm);
    let names = |key: &str, entry: &Json| -> Vec<String> {
        let field = |name| entry.get(name).and_then(Json::as_str).map(normalize_framework);
        [Some(normalize_framework(key)), field("framework"), field("targetAlias")].into_iter().flatten().collect()
    };
    let spec = assets
        .get("project")
        .and_then(|p| p.get("frameworks"))
        .map_or(&[][..], Json::members)
        .iter()
        .map(|(key, entry)| (names(key, entry), entry))
        .find(|(names, _)| names.contains(&wanted));
    let Some((aliases, spec)) = spec else {
        out.fail(|| format!("it is not restored for {tfm}"));
        return;
    };
    // Targets for a runtime (`net8.0/win-x64`) repeat the framework's own.
    let target = assets
        .get("targets")
        .map_or(&[][..], Json::members)
        .iter()
        .find(|(key, _)| !key.contains('/') && aliases.contains(&normalize_framework(key)));
    let Some((target_name, target)) = target else {
        out.fail(|| format!("it is not restored for {tfm}"));
        return;
    };
    let framework = aliases
        .iter()
        .find(|name| name.contains('-'))
        .cloned()
        .unwrap_or_else(|| normalize_framework(target_name));

    let mut framework_references: BTreeSet<&str> = spec
        .get("frameworkReferences")
        .map_or(&[][..], Json::members)
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    let library_path = |key: &str| {
        assets.get("libraries").and_then(|l| l.get(key)).and_then(|l| l.get("path")).and_then(Json::as_str)
    };
    // The folder of a package, in the first package folder that has it.
    let package_dir = |key: &str| {
        let relative = library_path(key).map_or_else(|| key.to_ascii_lowercase(), str::to_string);
        package_folders.iter().map(|folder| normalize_path(&folder.join(&relative))).find(|dir| dir.is_dir())
    };
    let mut package_dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (key, library) in target.members() {
        let name = key.split('/').next().unwrap_or(key).to_ascii_lowercase();
        if library.get("type").and_then(Json::as_str) == Some("project") {
            match library_path(key) {
                Some(path) => {
                    out.projects.insert(normalize_path(&project.dir.join(path.replace('\\', "/"))));
                }
                None => out.fail(|| format!("the path of the referenced project {key} is unknown")),
            }
            continue;
        }
        framework_references
            .extend(library.get("frameworkReferences").map_or(&[][..], Json::items).iter().filter_map(Json::as_str));
        let dir = package_dir(key);
        for (file, _) in library.get("compile").map_or(&[][..], Json::members) {
            // `_._` marks a package without assemblies for this framework.
            if file.ends_with("_._") {
                continue;
            }
            match dir.as_ref().map(|dir| normalize_path(&dir.join(file.replace('\\', "/")))) {
                Some(path) if path.is_file() && file.to_ascii_lowercase().ends_with(".dll") => {
                    out.dlls.insert(path);
                }
                _ => out.fail(|| format!("{file} of the package {key} was not found")),
            }
        }
        if let Some(dir) = dir {
            package_dirs.insert(name, dir);
        }
    }

    if let Some(version) = net_framework_version(&framework) {
        add_net_framework(&framework, &version, &package_dirs, out);
    } else if framework.starts_with("netstandard") && framework != "netstandard2.1" {
        // The package's targets, not its assets, reference netstandard2.0's assemblies; before 2.0,
        // they are assets.
        let dlls = package_dirs
            .get("netstandard.library")
            .map(|dir| collect_dlls_in_dir(&dir.join("build").join(&framework).join("ref"), false))
            .unwrap_or_default();
        if dlls.is_empty() && framework == "netstandard2.0" {
            out.fail(|| "the reference assemblies of netstandard2.0 were not found".to_string());
        }
        out.dlls.extend(dlls);
    } else {
        if framework_references.is_empty() {
            out.fail(|| format!("the framework references of {tfm} are unknown"));
        }
        add_frameworks(framework_references, &framework, roots, &package_folders, out);
    }

    // A package added after the last restore.
    let restored: BTreeSet<String> = spec
        .get("dependencies")
        .map_or(&[][..], Json::members)
        .iter()
        .map(|(name, _)| name.to_ascii_lowercase())
        .collect();
    for (item, known) in items(project, build, "packagereference") {
        for name in expand_list(item, build).unwrap_or_default() {
            if known && !restored.contains(&name.to_ascii_lowercase()) {
                out.fail(|| format!("the package {name} is not restored"));
            }
        }
    }
}

/// The reference assemblies of .NET Framework: a package, or Visual Studio's targeting packs.
fn add_net_framework(
    framework: &str,
    version: &str,
    package_dirs: &BTreeMap<String, PathBuf>,
    out: &mut Compilation,
) {
    let folder = format!("v{version}");
    let from_package = package_dirs
        .get(&format!("microsoft.netframework.referenceassemblies.{framework}"))
        .map(|dir| dir.join("build").join(".NETFramework").join(&folder));
    let installed = std::env::var_os("ProgramFiles(x86)").map(|dir| {
        PathBuf::from(dir).join("Reference Assemblies/Microsoft/Framework/.NETFramework").join(&folder)
    });
    let Some(dir) = from_package.into_iter().chain(installed).find(|dir| dir.is_dir()) else {
        out.fail(|| format!("the reference assemblies of {framework} were not found"));
        return;
    };
    // All of them, not only those the project names: an unused `using` stays unused with fewer.
    out.dlls.extend(collect_dlls_in_dir(&dir, false));
    out.dlls.extend(collect_dlls_in_dir(&dir.join("Facades"), false));
}

/// A project without `project.assets.json`. The SDK decides its framework references; anything that a
/// restore would bring makes it unresolved.
fn resolve_unrestored(
    project: &ProjectInfo,
    build: &ProjectBuild,
    tfm: &str,
    roots: &[PathBuf],
    out: &mut Compilation,
) {
    let framework = normalize_framework(tfm);
    let mut names: BTreeSet<String> = BTreeSet::from(["Microsoft.NETCore.App".to_string()]);
    match project.sdk.to_ascii_lowercase().as_str() {
        "microsoft.net.sdk" => {}
        "microsoft.net.sdk.web" => {
            names.insert("Microsoft.AspNetCore.App".to_string());
        }
        _ => out.fail(|| "it is not restored".to_string()),
    }
    let is_true = |name: &str| build.props.get(name).is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    if is_true("usewpf") || is_true("usewindowsforms") {
        names.insert("Microsoft.WindowsDesktop.App".to_string());
    }
    for (item, _) in items(project, build, "frameworkreference") {
        match expand_list(item, build) {
            Some(found) => names.extend(found),
            None => out.fail(|| format!("the framework reference {} is unknown", item.include)),
        }
    }
    if items(project, build, "packagereference").chain(items(project, build, "globalpackagereference")).next().is_some()
    {
        out.fail(|| "its packages are not restored".to_string());
    }
    add_frameworks(names.iter().map(String::as_str), &framework, roots, &[], out);
}

/// The items `tag` of the project whose conditions do not rule them out for this build, and whether
/// the conditions are known to hold.
fn items<'a>(
    project: &'a ProjectInfo,
    build: &'a ProjectBuild,
    tag: &'a str,
) -> impl Iterator<Item = (&'a ReferenceItem, bool)> {
    project.reference_items.iter().filter(move |item| item.tag == tag).filter_map(|item| {
        match evaluate_conditions(&item.conditions, &build.props, &item.dir) {
            Some(false) => None,
            holds => Some((item, holds == Some(true))),
        }
    })
}

fn expand(raw: &str, item: &ReferenceItem, build: &ProjectBuild) -> Option<String> {
    let mut props = build.props.clone();
    props.insert("msbuildthisfiledirectory".into(), format!("{}/", item.dir.display()));
    try_expand(raw, &props).filter(|value| !value.contains("@(") && !value.contains("$("))
}

fn expand_list(item: &ReferenceItem, build: &ProjectBuild) -> Option<Vec<String>> {
    let value = expand(&item.include, item, build)?;
    Some(value.split(';').map(str::trim).filter(|v| !v.is_empty()).map(str::to_string).collect())
}

/// Adds the project's own `<Reference>`, `<ProjectReference>` and `<Using>` items.
fn add_items(project: &ProjectInfo, build: &ProjectBuild, tfm: &str, out: &mut Compilation) {
    let in_project = |path: &str| normalize_path(&project.dir.join(path.replace('\\', "/")));
    for (item, _) in items(project, build, "reference") {
        let raw = item.hint_path.as_ref().unwrap_or(&item.include);
        let Some(value) = expand(raw, item, build) else {
            out.fail(|| format!("the reference {} is unknown", item.include));
            continue;
        };
        let path = in_project(&value);
        if path.is_file() {
            out.dlls.insert(path);
            continue;
        }
        // An assembly of the framework, by name (`System.Web`, `System.Xml, Version=...`).
        let name = value.split(',').next().unwrap_or_default().trim();
        let is_framework_assembly = item.hint_path.is_none()
            && (net_framework_version(&normalize_framework(tfm)).is_some()
                || out.dlls.iter().any(|dll| {
                    dll.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case(name))
                }));
        if !is_framework_assembly {
            out.fail(|| format!("the reference {} was not found", item.include));
        }
    }
    if let Some((item, _)) = items(project, build, "comreference").next() {
        out.fail(|| format!("the COM reference {} is not supported", item.include));
    }
    for (item, known) in items(project, build, "projectreference") {
        match expand_list(item, build) {
            Some(paths) => {
                for path in paths.iter().map(|p| in_project(p)) {
                    if path.is_file() {
                        out.projects.insert(path);
                    } else if known {
                        out.fail(|| format!("the project {} was not found", path.display()));
                    }
                }
            }
            None => out.fail(|| format!("the project reference {} is unknown", item.include)),
        }
    }
    for (item, _) in items(project, build, "using") {
        out.global_usings.extend(expand_list(item, build).unwrap_or_default());
    }
}

/// The namespaces `<ImplicitUsings>` imports.
fn add_implicit_usings(project: &ProjectInfo, build: &ProjectBuild, out: &mut Compilation) {
    let enabled = build
        .props
        .get("implicitusings")
        .or(project.implicit_usings.as_ref())
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "enable" | "true"));
    if !enabled {
        return;
    }
    const BASE: [&str; 7] = [
        "System", "System.Collections.Generic", "System.IO", "System.Linq", "System.Net.Http",
        "System.Threading", "System.Threading.Tasks",
    ];
    const HOSTING: [&str; 4] = [
        "Microsoft.Extensions.Configuration", "Microsoft.Extensions.DependencyInjection",
        "Microsoft.Extensions.Hosting", "Microsoft.Extensions.Logging",
    ];
    const WEB: [&str; 5] = [
        "System.Net.Http.Json", "Microsoft.AspNetCore.Builder", "Microsoft.AspNetCore.Hosting",
        "Microsoft.AspNetCore.Http", "Microsoft.AspNetCore.Routing",
    ];
    let sdk = project.sdk.to_ascii_lowercase();
    let mut add = |names: &[&str]| out.global_usings.extend(names.iter().map(|n| n.to_string()));
    add(&BASE);
    if matches!(sdk.as_str(), "microsoft.net.sdk.web" | "microsoft.net.sdk.worker") {
        add(&HOSTING);
    }
    if sdk == "microsoft.net.sdk.web" {
        add(&WEB);
    }
    if build.props.get("usewindowsforms").is_some_and(|v| v.trim().eq_ignore_ascii_case("true")) {
        add(&["System.Drawing", "System.Windows.Forms"]);
    }
}

/// The Razor files of a project. The Razor source generator compiles them with the project.
#[derive(Debug, Default)]
pub(crate) struct RazorFiles {
    /// Namespace and name of each component's class.
    pub components: BTreeSet<(String, String)>,
    /// There are components or views (`.cshtml`).
    pub any: bool,
}

/// Finds the Razor files under the project's directory.
pub(crate) fn razor_files(project: &ProjectInfo) -> RazorFiles {
    let mut out = RazorFiles::default();
    let sdk = project.sdk.to_ascii_lowercase();
    if !["web", "razor", "blazorwebassembly"].iter().any(|s| sdk == format!("microsoft.net.sdk.{s}")) {
        return out;
    }
    let root = project
        .builds
        .first()
        .and_then(|b| b.props.get("rootnamespace"))
        .cloned()
        .unwrap_or_else(|| project.name.clone());
    let root = root.split('.').map(identifier).collect::<Vec<_>>().join(".");
    walk_razor(&project.dir, &root, &mut out);
    out
}

/// `namespace` is what a component in `dir` gets without its own `@namespace`.
fn walk_razor(dir: &Path, namespace: &str, out: &mut RazorFiles) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    // `_Imports.razor` sets the namespace of its folder and, with their names added, of those below.
    let namespace = razor_namespace(&dir.join("_Imports.razor")).unwrap_or_else(|| namespace.to_string());
    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if path.is_dir() {
            if !name.starts_with('.') && !matches!(name, "bin" | "obj" | "node_modules") {
                walk_razor(&path, &format!("{namespace}.{}", identifier(name)), out);
            }
        } else if let Some(component) = name.strip_suffix(".razor") {
            out.any = true;
            let namespace = razor_namespace(&path).unwrap_or_else(|| namespace.clone());
            out.components.insert((namespace, identifier(component)));
        } else if name.ends_with(".cshtml") {
            out.any = true;
        }
    }
}

/// The `@namespace` directive of a Razor file.
fn razor_namespace(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines().find_map(|line| {
        let name = line.trim_start_matches('\u{feff}').trim().strip_prefix("@namespace")?;
        name.starts_with([' ', '\t']).then(|| name.trim().trim_end_matches(';').to_string())
    })
}

/// A file or folder name as an identifier, like Razor makes it.
fn identifier(name: &str) -> String {
    let mut out: String = name.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framework_names_have_one_spelling() {
        for (name, expected) in [
            ("net8.0", "net8.0"),
            ("NET8.0-Windows7.0", "net8.0-windows7.0"),
            (".NETCoreApp,Version=v8.0", "net8.0"),
            (".NETCoreApp,Version=v10.0", "net10.0"),
            (".NETCoreApp,Version=v11.0", "net11.0"),
            (".NETCoreApp,Version=v3.1", "netcoreapp3.1"),
            (".NETStandard,Version=v2.0", "netstandard2.0"),
            (".NETFramework,Version=v4.7.2", "net472"),
        ] {
            assert_eq!(normalize_framework(name), expected);
        }
        assert_eq!(net_framework_version("net472").as_deref(), Some("4.7.2"));
        assert_eq!(net_framework_version("net48").as_deref(), Some("4.8"));
        assert_eq!(net_framework_version("net8.0"), None);
        assert_eq!(net_framework_version("netstandard2.0"), None);
    }

    /// The namespace of a component comes from its folder, `_Imports.razor` or its own directive.
    #[test]
    fn razor_components_have_the_namespace_razor_gives_them() {
        let dir = std::env::temp_dir().join(format!("csfmt_razor_{}", std::process::id()));
        for (file, text) in [
            ("Top.razor", "<p/>"),
            ("My-Pages/Home.razor", "<p/>"),
            ("Own.razor", "@page \"/\"\n@namespace Some.Where\n"),
            ("Set/_Imports.razor", "@namespace Other"),
            ("Set/Sub/Deep.razor", "<p/>"),
            ("obj/Skipped.razor", "<p/>"),
        ] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let mut out = RazorFiles::default();
        walk_razor(&dir, "Root", &mut out);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(out.any);
        for (namespace, name) in
            [("Root", "Top"), ("Root.My_Pages", "Home"), ("Some.Where", "Own"), ("Other.Sub", "Deep")]
        {
            assert!(out.components.contains(&(namespace.into(), name.into())), "{namespace}.{name}: {out:?}");
        }
        assert!(!out.components.iter().any(|(_, name)| name == "Skipped"));
    }
}
