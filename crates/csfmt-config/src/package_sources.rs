//! Sources that NuGet packages add to a project.
//!
//! `dotnet restore` writes `obj/<project file>.nuget.g.props` and `.nuget.g.targets`. MSBuild imports
//! them into the project: they hold a `<Compile>` item for every source in the `contentFiles` of a
//! package, and import the packages' own `build/*.props` / `*.targets`, which can add more. `dotnet
//! format` treats these files like any other document of the project (it reports them, and rewrites them
//! in the package folder).
//!
//! Only `<Compile>` items are taken from these files, not symbols or other settings. An item or import
//! under a condition that cannot be evaluated is left out: formatting rewrites these files, and they are
//! shared by every project of the machine. Without a restore there is nothing to read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::project::{XmlEvent, find_attr, parse_xml};
use crate::symbols::{evaluate_conditions, negate_condition, try_expand};

/// Nesting limit of `<Import>`.
const MAX_IMPORT_DEPTH: usize = 32;

/// A `<Compile Include>` or `<Compile Remove>` of a package, with its properties expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PackageItem {
    Include { include: String, exclude: Option<String> },
    Remove(String),
}

/// The packages' items for one build, split by where MSBuild imports them.
#[derive(Debug, Default)]
pub(crate) struct PackageItems {
    /// After `Directory.Build.props`, before the project.
    pub props: Vec<PackageItem>,
    /// After the project, before `Directory.Build.targets`.
    pub targets: Vec<PackageItem>,
    /// `$(NuGetPackageRoot)`: the project's own `<Compile Remove>` items can use it.
    pub package_root: Option<String>,
}

/// Reads the package items of the project file `project` for the build whose final properties are
/// `build_props`. `extensions_dir` is `$(MSBuildProjectExtensionsPath)`, `obj/` by default.
pub(crate) fn package_items(
    project: &Path,
    extensions_dir: &Path,
    sdk_style: bool,
    build_props: &BTreeMap<String, String>,
) -> PackageItems {
    let props_files = extension_files(project, extensions_dir, ".props");
    let targets_files = extension_files(project, extensions_dir, ".targets");
    if props_files.is_empty() && targets_files.is_empty() {
        return PackageItems::default();
    }
    let mut props = build_props.clone();
    props.insert("language".into(), "C#".into());
    props.entry("outputtype".into()).or_insert_with(|| "Library".into());
    if sdk_style {
        props.insert("usingmicrosoftnetsdk".into(), "true".into());
    }
    // What `dotnet format` (MSBuildWorkspace) sets to load a project.
    props.insert("designtimebuild".into(), "true".into());
    let mut eval = Evaluator {
        project_props: props.keys().cloned().collect(),
        props,
        before_project: true,
        visited: BTreeSet::new(),
        items: Vec::new(),
    };
    for file in &props_files {
        eval.file(file, 0);
    }
    let first_target_item = eval.items.len();
    eval.before_project = false;
    for file in &targets_files {
        eval.file(file, 0);
    }
    // MSBuild evaluates items after every property has its final value.
    let mut out = PackageItems {
        package_root: eval.props.get("nugetpackageroot").cloned(),
        ..PackageItems::default()
    };
    for (i, item) in eval.items.iter().enumerate() {
        if let Some(item) = item.evaluate(&eval.props) {
            if i < first_target_item { &mut out.props } else { &mut out.targets }.push(item);
        }
    }
    out
}

/// `<extensions_dir>/<project file>.*<suffix>`, in name order, like MSBuild's wildcard import.
fn extension_files(project: &Path, extensions_dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let Some(prefix) = project.file_name().and_then(|n| n.to_str()).map(|n| format!("{n}.")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(extensions_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_name().to_str().is_some_and(|n| {
                n.len() >= prefix.len() + suffix.len() && n.starts_with(&prefix) && n.ends_with(suffix)
            })
        })
        .map(|e| std::path::absolute(e.path()).unwrap_or_else(|_| e.path()))
        .collect();
    files.sort();
    files
}

/// A `<Compile>` element as written, with the conditions that guard it.
struct RawItem {
    include: Option<String>,
    exclude: Option<String>,
    remove: Option<String>,
    conditions: Vec<String>,
    /// Directory of the file it is in.
    dir: PathBuf,
}

impl RawItem {
    fn evaluate(&self, props: &BTreeMap<String, String>) -> Option<PackageItem> {
        if evaluate_conditions(&self.conditions, props, &self.dir) != Some(true) {
            return None;
        }
        let mut props = props.clone();
        props.insert("msbuildthisfiledirectory".into(), directory_property(&self.dir));
        // An item list (`@(Other)`) is not known here.
        let expand = |raw: &str| try_expand(raw, &props).filter(|v| !v.contains("@("));
        if let Some(include) = &self.include {
            let exclude = match &self.exclude {
                Some(raw) => Some(expand(raw)?),
                None => None,
            };
            return Some(PackageItem::Include { include: expand(include)?, exclude });
        }
        Some(PackageItem::Remove(expand(self.remove.as_deref()?)?))
    }
}

/// `$(MSBuildThisFileDirectory)` of a file in `dir`: ends with a separator.
fn directory_property(dir: &Path) -> String {
    format!("{}/", dir.display().to_string().trim_end_matches(['/', '\\']))
}

struct Evaluator {
    props: BTreeMap<String, String>,
    /// Names the project sets itself: they win over what the `.props` files set before it.
    project_props: BTreeSet<String>,
    before_project: bool,
    /// MSBuild imports a file once per project.
    visited: BTreeSet<PathBuf>,
    items: Vec<RawItem>,
}

/// An open element: its name, the conditions it adds, and for a `<Choose>` the conditions of the
/// `<When>` branches seen so far.
struct Open {
    tag: String,
    conditions: Vec<String>,
    whens: Vec<String>,
}

impl Evaluator {
    fn file(&mut self, path: &Path, depth: usize) {
        if depth > MAX_IMPORT_DEPTH || !self.visited.insert(path.to_path_buf()) {
            return;
        }
        let Ok(events) = std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|s| parse_xml(&s))
        else {
            return;
        };
        let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let mut stack: Vec<Open> = Vec::new();
        let mut text = String::new();
        for event in events {
            match event {
                XmlEvent::Start { name, attrs } => {
                    let conditions = self.open(&name, &attrs, &mut stack, &dir, depth);
                    stack.push(Open { tag: name, conditions, whens: Vec::new() });
                    text.clear();
                }
                XmlEvent::Empty { name, attrs } => {
                    self.open(&name, &attrs, &mut stack, &dir, depth);
                }
                XmlEvent::Text(t) => text.push_str(&t),
                XmlEvent::End(name) => {
                    let in_group = stack.len() >= 2
                        && stack[stack.len() - 2].tag.eq_ignore_ascii_case("PropertyGroup");
                    if in_group && !in_target(&stack) {
                        self.set_property(&name, text.trim(), &conditions_of(&stack), &dir);
                    }
                    if let Some(pos) = stack.iter().rposition(|o| o.tag.eq_ignore_ascii_case(&name)) {
                        stack.truncate(pos);
                    }
                    text.clear();
                }
            }
        }
    }

    /// Handles an element's start tag; returns the conditions it adds to its content.
    fn open(
        &mut self,
        tag: &str,
        attrs: &[(String, String)],
        stack: &mut [Open],
        dir: &Path,
        depth: usize,
    ) -> Vec<String> {
        let own = find_attr(attrs, "Condition").filter(|c| !c.trim().is_empty()).map(str::to_string);
        let is_when = tag.eq_ignore_ascii_case("When");
        let added: Vec<String> = match stack.last_mut() {
            Some(choose)
                if choose.tag.eq_ignore_ascii_case("Choose")
                    && (is_when || tag.eq_ignore_ascii_case("Otherwise")) =>
            {
                let mut added: Vec<String> = choose.whens.iter().map(|w| negate_condition(w)).collect();
                if let Some(own) = own {
                    choose.whens.push(own.clone());
                    added.push(own);
                }
                added
            }
            _ => own.into_iter().collect(),
        };
        if in_target(stack) {
            return added;
        }
        let mut conditions = conditions_of(stack);
        conditions.extend(added.iter().cloned());
        if tag.eq_ignore_ascii_case("Import") {
            if evaluate_conditions(&conditions, &self.props, dir) == Some(true)
                && let Some(project) = find_attr(attrs, "Project")
                && let Some(target) = self.expand_in(project, dir)
                && !target.trim().is_empty()
            {
                let target = crate::project::normalize_path(&dir.join(target.trim().replace('\\', "/")));
                self.file(&target, depth + 1);
            }
        } else if tag.eq_ignore_ascii_case("Compile") {
            let attr = |name| find_attr(attrs, name).map(str::to_string);
            self.items.push(RawItem {
                include: attr("Include"),
                exclude: attr("Exclude"),
                remove: attr("Remove"),
                conditions,
                dir: dir.to_path_buf(),
            });
        }
        added
    }

    fn set_property(&mut self, name: &str, raw: &str, conditions: &[String], dir: &Path) {
        let name = name.to_ascii_lowercase();
        if (self.before_project && self.project_props.contains(&name))
            || evaluate_conditions(conditions, &self.props, dir) != Some(true)
        {
            return;
        }
        if let Some(value) = self.expand_in(raw, dir) {
            self.props.insert(name, value);
        }
    }

    /// Expands the properties of `raw`, written in a file of `dir`.
    fn expand_in(&self, raw: &str, dir: &Path) -> Option<String> {
        let mut props = self.props.clone();
        props.insert("msbuildthisfiledirectory".into(), directory_property(dir));
        try_expand(raw, &props)
    }
}

fn in_target(stack: &[Open]) -> bool {
    stack.iter().any(|o| o.tag.eq_ignore_ascii_case("Target"))
}

fn conditions_of(stack: &[Open]) -> Vec<String> {
    stack.iter().flat_map(|o| o.conditions.iter().cloned()).collect()
}
