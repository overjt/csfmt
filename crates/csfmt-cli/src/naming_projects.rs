//! The rest of the compilation for IDE1006 (see [`csfmt_lint::NamingWorkspace`]).
//!
//! Everything is read on demand and once: most runs find no name that breaks a rule, and
//! then no project is read a second time.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use csfmt_config::{WorkspaceTarget, restored_references};
use csfmt_lint::{InterfaceMember, InterfaceName, NamingFacts, NamingProject, NamingWorkspace};
use csfmt_metadata::AssemblyMetadata;

use crate::parallel::parallel_map;
use crate::source_io::read_source;
use crate::walker::{DiscoveredFile, ProjectBuildFiles};

/// Values computed once per key, by the first thread that asks.
struct Memo<K, V>(Mutex<HashMap<K, Arc<OnceLock<V>>>>);

impl<K: Eq + Hash, V: Clone> Memo<K, V> {
    fn get(&self, key: K, compute: impl FnOnce() -> V) -> V {
        let cell = Arc::clone(self.0.lock().unwrap_or_else(PoisonError::into_inner).entry(key).or_default());
        cell.get_or_init(compute).clone()
    }
}

impl<K, V> Default for Memo<K, V> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

/// Interfaces by name; several can share one.
#[derive(Default)]
struct Interfaces {
    members: HashMap<InterfaceName, HashSet<InterfaceMember>>,
    bases: HashMap<InterfaceName, Vec<InterfaceName>>,
}

impl Interfaces {
    fn add(&mut self, name: InterfaceName, members: Vec<InterfaceMember>, bases: Vec<InterfaceName>) {
        self.members.entry(name.clone()).or_default().extend(members);
        self.bases.entry(name).or_default().extend(bases);
    }

    fn extend(&mut self, other: &Self) {
        for (name, members) in &other.members {
            self.members.entry(name.clone()).or_default().extend(members.iter().cloned());
        }
        for (name, bases) in &other.bases {
            self.bases.entry(name.clone()).or_default().extend(bases.iter().cloned());
        }
    }

    /// The interface, or one it inherits from, has the member.
    fn has_member(&self, interface: &InterfaceName, member: &InterfaceMember) -> bool {
        let mut seen = HashSet::new();
        let mut pending = vec![interface];
        while let Some(name) = pending.pop() {
            if seen.insert(name) {
                if self.members.get(name).is_some_and(|m| m.contains(member)) {
                    return true;
                }
                pending.extend(self.bases.get(name).into_iter().flatten());
            }
        }
        false
    }
}

/// The projects of a run.
pub struct NamingProjects {
    jobs: usize,
    /// By build (its address: builds are shared and outlive the run) and preprocessor symbols.
    builds: Memo<(usize, Vec<String>), Arc<NamingProject>>,
    /// The interfaces outside a project; `None` when its references are not known.
    external: Memo<PathBuf, Option<Arc<Interfaces>>>,
    assemblies: Memo<PathBuf, Arc<Interfaces>>,
    referenced: Memo<PathBuf, Option<Arc<Interfaces>>>,
}

impl NamingProjects {
    pub fn new(jobs: usize) -> Self {
        Self {
            jobs,
            builds: Memo::default(),
            external: Memo::default(),
            assemblies: Memo::default(),
            referenced: Memo::default(),
        }
    }

    /// `file` as compiled with `symbols`.
    pub fn file<'a>(&'a self, file: &'a DiscoveredFile, symbols: &'a [String]) -> FileProject<'a> {
        FileProject { projects: self, file, symbols }
    }

    fn build(&self, build: &Arc<ProjectBuildFiles>, symbols: &[String]) -> Arc<NamingProject> {
        self.builds.get((Arc::as_ptr(build) as usize, symbols.to_vec()), || {
            let facts = parallel_map(&build.files, self.jobs, |path| facts(path, symbols));
            Arc::new(NamingProject::new(build.files.iter().cloned().zip(facts)))
        })
    }

    fn external_interfaces(&self, project: &Path) -> Option<Arc<Interfaces>> {
        self.external.get(project.to_path_buf(), || {
            // Assemblies referenced by path are not in the restore graph.
            if fs::read_to_string(project).ok()?.contains("<HintPath") {
                return None;
            }
            let discovery = WorkspaceTarget::discover(project).ok()?;
            let references = restored_references(discovery.projects.first()?)?;
            let mut interfaces = Interfaces::default();
            for assembly in parallel_map(&references.assemblies, self.jobs, |dll| self.assembly(dll)) {
                interfaces.extend(&assembly);
            }
            for reference in &references.projects {
                interfaces.extend(&*self.referenced_project(reference)?);
            }
            Some(Arc::new(interfaces))
        })
    }

    fn assembly(&self, dll: &Path) -> Arc<Interfaces> {
        self.assemblies.get(dll.to_path_buf(), || {
            let mut interfaces = Interfaces::default();
            if let Ok(metadata) = AssemblyMetadata::from_file(dll) {
                for ty in metadata.types.into_iter().filter(|t| t.is_interface) {
                    let members = ty.methods.into_iter().map(|method| {
                        ["get_", "set_", "add_", "remove_"]
                            .iter()
                            .find_map(|accessor| method.name.strip_prefix(accessor))
                            .map(|name| (name.to_string(), None))
                            .unwrap_or((method.name, Some(method.parameter_count as usize)))
                    });
                    let bases = ty.interfaces.into_iter().map(|(name, arity)| (name, usize::from(arity)));
                    interfaces.add((ty.name, usize::from(ty.generic_arity)), members.collect(), bases.collect());
                }
            }
            Arc::new(interfaces)
        })
    }

    fn referenced_project(&self, project: &Path) -> Option<Arc<Interfaces>> {
        self.referenced.get(project.to_path_buf(), || {
            let discovery = WorkspaceTarget::discover(project).ok()?;
            let builds: Vec<_> = discovery.projects.iter().flat_map(|p| &p.builds).collect();
            if builds.is_empty() {
                return None;
            }
            let mut interfaces = Interfaces::default();
            for build in builds {
                for facts in parallel_map(&build.files, self.jobs, |path| facts(path, &build.preprocessor_symbols)) {
                    for (name, members, bases) in facts.interfaces() {
                        interfaces.add(name, members, bases);
                    }
                }
            }
            Some(Arc::new(interfaces))
        })
    }
}

fn facts(path: &Path, symbols: &[String]) -> NamingFacts {
    read_source(path).map_or_else(|_| NamingFacts::default(), |source| NamingFacts::new(&source.text, Some(symbols)))
}

pub struct FileProject<'a> {
    projects: &'a NamingProjects,
    file: &'a DiscoveredFile,
    symbols: &'a [String],
}

impl NamingWorkspace for FileProject<'_> {
    fn project(&self) -> Option<Arc<NamingProject>> {
        self.file.project_build.as_ref().map(|build| self.projects.build(build, self.symbols))
    }

    fn may_have_external_member(&self, interface: Option<&InterfaceName>, member: &InterfaceMember) -> bool {
        self.file
            .project_path
            .as_ref()
            .and_then(|project| self.projects.external_interfaces(project))
            .is_none_or(|interfaces| match interface {
                Some(interface) => interfaces.has_member(interface, member),
                None => interfaces.members.values().any(|members| members.contains(member)),
            })
    }
}
