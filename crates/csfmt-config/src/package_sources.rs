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

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::project::{XmlEvent, find_attr, parse_xml};
use crate::symbols::{evaluate_condition_in, try_expand};

/// `$(MSBuildThisFileDirectory)`, as property names are stored.
const THIS_FILE_DIRECTORY: &str = "msbuildthisfiledirectory";

/// Nesting limit of `<Import>`.
const MAX_IMPORT_DEPTH: usize = 32;

/// The parsed files of one workspace discovery: the projects of a solution, and the builds of a
/// project, mostly import the same packages.
#[derive(Default)]
pub(crate) struct PackageFiles(HashMap<PathBuf, Option<Rc<[XmlEvent]>>>);

impl PackageFiles {
    /// The elements of `path` that count here; `None` when it cannot be read.
    fn events(&mut self, path: &Path) -> Option<Rc<[XmlEvent]>> {
        if let Some(events) = self.0.get(path) {
            return events.clone();
        }
        let events = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| parse_xml(&s).ok())
            .map(|events| relevant_events(events).into());
        self.0.insert(path.to_path_buf(), events.clone());
        events
    }
}

/// Drops the content of targets and of other elements that neither set a property nor add an item
/// while MSBuild evaluates the project: most of what packages ship.
fn relevant_events(events: Vec<XmlEvent>) -> Vec<XmlEvent> {
    const SKIPPED: [&str; 4] = ["Target", "UsingTask", "ItemDefinitionGroup", "ProjectExtensions"];
    let skipped = |name: &str| SKIPPED.iter().any(|s| s.eq_ignore_ascii_case(name));
    // The skipped element being read, and how many of the same name are open.
    let mut inside: Option<(String, usize)> = None;
    let mut kept = Vec::new();
    for event in events {
        if let Some((name, open)) = &mut inside {
            match &event {
                XmlEvent::Start { name: n, .. } if n == name => *open += 1,
                XmlEvent::End(n) if n == name => *open -= 1,
                _ => {}
            }
            if *open == 0 {
                inside = None;
            }
            continue;
        }
        match &event {
            XmlEvent::Start { name, .. } if skipped(name) => inside = Some((name.clone(), 1)),
            XmlEvent::Empty { name, .. } if skipped(name) => {}
            _ => kept.push(event),
        }
    }
    kept
}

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
    package_files: &mut PackageFiles,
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
        files: package_files,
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
        eval.props.insert(THIS_FILE_DIRECTORY.into(), directory_property(&item.dir));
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

/// A `<Compile>` element as written, with its condition and its `<ItemGroup>`'s: MSBuild evaluates
/// both after all properties.
struct RawItem {
    include: Option<String>,
    exclude: Option<String>,
    remove: Option<String>,
    conditions: Vec<String>,
    /// Directory of the file it is in.
    dir: PathBuf,
}

impl RawItem {
    /// `props` holds the item's own `$(MSBuildThisFileDirectory)`.
    fn evaluate(&self, props: &BTreeMap<String, String>) -> Option<PackageItem> {
        if !self.conditions.iter().all(|c| holds(c, props, &self.dir)) {
            return None;
        }
        // An item list (`@(Other)`) is not known here.
        let expand = |raw: &str| try_expand(raw, props).filter(|v| !v.contains("@("));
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

struct Evaluator<'a> {
    props: BTreeMap<String, String>,
    /// Names the project sets itself: they win over what the `.props` files set before it.
    project_props: BTreeSet<String>,
    before_project: bool,
    /// MSBuild imports a file once per project.
    visited: BTreeSet<PathBuf>,
    items: Vec<RawItem>,
    files: &'a mut PackageFiles,
}

/// Whether `condition` holds; one that cannot be evaluated does not.
fn holds(condition: &str, props: &BTreeMap<String, String>, dir: &Path) -> bool {
    evaluate_condition_in(condition, props, Some(dir)) == Some(true)
}

/// An open element.
struct Open {
    tag: String,
    /// Its condition, and those of the elements around it, hold.
    active: bool,
    /// The condition of an `<ItemGroup>`, evaluated with its items.
    item_condition: Option<String>,
    /// Of a `<Choose>`: a `<When>` was taken, or could not be evaluated.
    chosen: bool,
}

impl Evaluator<'_> {
    fn file(&mut self, path: &Path, depth: usize) {
        if depth > MAX_IMPORT_DEPTH || !self.visited.insert(path.to_path_buf()) {
            return;
        }
        let Some(events) = self.files.events(path) else {
            return;
        };
        let dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let importer_dir = self.props.insert(THIS_FILE_DIRECTORY.into(), directory_property(&dir));
        let mut stack: Vec<Open> = Vec::new();
        let mut text = String::new();
        for event in events.iter() {
            match event {
                XmlEvent::Start { name, attrs } => {
                    let open = self.open(name, attrs, &mut stack, &dir, depth);
                    stack.push(open);
                    text.clear();
                }
                XmlEvent::Empty { name, attrs } => {
                    let open = self.open(name, attrs, &mut stack, &dir, depth);
                    if open.active && in_property_group(&stack) {
                        self.set_property(name, "");
                    }
                }
                XmlEvent::Text(t) => text.push_str(t),
                XmlEvent::End(name) => {
                    if let Some(open) = stack.pop()
                        && open.active
                        && in_property_group(&stack)
                    {
                        self.set_property(name, text.trim());
                    }
                    text.clear();
                }
            }
        }
        if let Some(dir) = importer_dir {
            self.props.insert(THIS_FILE_DIRECTORY.into(), dir);
        }
    }

    /// Handles an element's start tag. Conditions are evaluated in place, like MSBuild does, except
    /// those of items and item groups.
    fn open(
        &mut self,
        tag: &str,
        attrs: &[(String, String)],
        stack: &mut [Open],
        dir: &Path,
        depth: usize,
    ) -> Open {
        let is = |name: &str| tag.eq_ignore_ascii_case(name);
        let mut open = Open {
            tag: tag.to_string(),
            active: stack.last().is_none_or(|parent| parent.active),
            item_condition: None,
            chosen: false,
        };
        if !open.active {
            return open;
        }
        let condition = find_attr(attrs, "Condition").filter(|c| !c.trim().is_empty());
        if is("ItemGroup") {
            open.item_condition = condition.map(str::to_string);
        } else if is("Compile") {
            let attr = |name| find_attr(attrs, name).map(str::to_string);
            let group = stack.last().and_then(|group| group.item_condition.clone());
            self.items.push(RawItem {
                include: attr("Include"),
                exclude: attr("Exclude"),
                remove: attr("Remove"),
                conditions: group.into_iter().chain(condition.map(str::to_string)).collect(),
                dir: dir.to_path_buf(),
            });
        } else {
            let value = condition.map_or(Some(true), |c| evaluate_condition_in(c, &self.props, Some(dir)));
            open.active = value == Some(true);
            if let Some(choose) = stack.last_mut()
                && choose.tag.eq_ignore_ascii_case("Choose")
            {
                open.active &= !choose.chosen;
                choose.chosen |= value != Some(false);
            }
            if open.active
                && is("Import")
                && let Some(project) = find_attr(attrs, "Project")
                && let Some(target) = try_expand(project, &self.props)
                && !target.trim().is_empty()
            {
                let target = crate::project::normalize_path(&dir.join(target.trim().replace('\\', "/")));
                self.file(&target, depth + 1);
            }
        }
        open
    }

    fn set_property(&mut self, name: &str, raw: &str) {
        let name = name.to_ascii_lowercase();
        if self.before_project && self.project_props.contains(&name) {
            return;
        }
        if let Some(value) = try_expand(raw, &self.props) {
            self.props.insert(name, value);
        }
    }
}

fn in_property_group(stack: &[Open]) -> bool {
    stack.last().is_some_and(|o| o.tag.eq_ignore_ascii_case("PropertyGroup"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// File names of the items of a project whose `.nuget.g.props` / `.targets` have these bodies.
    fn items(name: &str, props: &str, targets: &str) -> (Vec<String>, Vec<String>) {
        let dir = std::env::temp_dir().join(format!("csfmt_package_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (ext, body) in [("props", props), ("targets", targets)] {
            std::fs::write(dir.join(format!("A.csproj.nuget.g.{ext}")), format!("<Project>{body}</Project>"))
                .unwrap();
        }
        let build = BTreeMap::from([
            ("targetframework".to_string(), "net8.0".to_string()),
            ("mode".to_string(), "project".to_string()),
        ]);
        let found = package_items(&dir.join("A.csproj"), &dir, true, &build, &mut PackageFiles::default());
        std::fs::remove_dir_all(&dir).unwrap();
        let names = |items: Vec<PackageItem>| {
            items
                .into_iter()
                .map(|i| match i {
                    PackageItem::Include { include, .. } => include,
                    PackageItem::Remove(pattern) => format!("-{pattern}"),
                })
                .collect()
        };
        (names(found.props), names(found.targets))
    }

    // Checked with `dotnet format` (SDK 10.0.401), like the next test.
    #[test]
    fn items_see_the_final_properties_and_the_projects_win_over_props_files() {
        let (props, targets) = items(
            "final",
            r#"<PropertyGroup><Mode>package</Mode></PropertyGroup>
               <ItemGroup Condition="'$(Late)' == 'on'"><Compile Include="Late.cs" /></ItemGroup>
               <ItemGroup><Compile Include="$(Mode).cs" /><None Include="Text.cs" /></ItemGroup>"#,
            r#"<PropertyGroup><Late>on</Late></PropertyGroup>
               <ItemGroup><Compile Remove="Late.cs" /></ItemGroup>"#,
        );
        assert_eq!(props, ["Late.cs", "project.cs"]);
        assert_eq!(targets, ["-Late.cs"]);
    }

    #[test]
    fn choose_takes_the_first_branch_and_targets_do_not_count() {
        let (_, targets) = items(
            "choose",
            "",
            r#"<Choose>
                 <When Condition="'$(TargetFramework)' == 'net8.0'"><ItemGroup><Compile Include="W1.cs" /></ItemGroup></When>
                 <When Condition="'$(Mode)' == 'project'"><ItemGroup><Compile Include="W2.cs" /></ItemGroup></When>
                 <Otherwise><ItemGroup><Compile Include="Other.cs" /></ItemGroup></Otherwise>
               </Choose>
               <Target Name="T"><ItemGroup><Compile Include="InTarget.cs" /></ItemGroup></Target>
               <ItemGroup><Compile Include="After.cs" /></ItemGroup>"#,
        );
        assert_eq!(targets, ["W1.cs", "After.cs"]);
    }

    // csfmt's own rule: these files are shared, so it does not guess.
    #[test]
    fn what_cannot_be_evaluated_adds_no_item() {
        let (props, _) = items(
            "unknown",
            r#"<ItemGroup>
                 <Compile Include="A.cs" Condition="$([Some.Type]::Call('x'))" />
                 <Compile Include="@(Other)" />
                 <Compile Include="B.cs" />
               </ItemGroup>"#,
            "",
        );
        assert_eq!(props, ["B.cs"]);
    }
}
