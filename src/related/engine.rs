//! The workspace source graph and the walk from a change to the tests that
//! can observe it.

use super::annotations;
use super::cache::FactsCache;
use super::consumers::{self, Consume};
use super::dispatch::{DispatchRule, Rules};
use super::facts::{DefKind, Family, FileFacts, LineClass};
use super::pnpm_lock;
use super::resolve::{Resolvers, Workspace};
use super::{elixir, go, js, python, rust};
use crate::discovery::DiscoveredProject;
use crate::graph::ProjectGraph;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// Directories never worth reading, tracked or not.
const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "_build",
    "deps",
    "target",
    "vendor",
    ".git",
    ".aster",
];
/// Larger files are generated or bundled; they are treated as opaque.
pub(super) const MAX_SOURCE_BYTES: u64 = 1_500_000;
/// Reasons listed per test before the rest are counted.
const MAX_REASONS: usize = 1;

/// One changed file, relative to the workspace root.
#[derive(Debug, Clone, Default)]
pub struct Change {
    pub path: PathBuf,
    pub deleted: bool,
    /// Changed line spans (1-based, inclusive) in the new file; `None` when
    /// unknown, which counts as the whole file.
    pub new_lines: Option<Vec<(usize, usize)>>,
    /// Changed line spans in the old file.
    pub old_lines: Option<Vec<(usize, usize)>>,
    pub old_source: Option<String>,
    /// The new content when it is not what the working tree holds.
    pub new_source: Option<String>,
}

/// Which tests of a file to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestSelection {
    /// Run the whole file rather than `names`.
    pub whole: bool,
    pub names: BTreeSet<String>,
    /// Why the file was selected.
    pub reasons: Vec<String>,
    /// Under explain mode, the shortest chain of graph edges from a changed
    /// definition to a selected test of the file, change first.
    pub chain: Vec<Hop>,
}

/// One step of a chain from a change to a selected test.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Hop {
    /// The definition (`name`), or the file for code outside every
    /// definition.
    pub node: String,
    pub file: PathBuf,
    /// `0` for the code of a file outside every definition.
    pub line: usize,
    /// For the first hop, what changed. For the others, how the hop before
    /// it reaches this one.
    pub edge: String,
}

/// What a change means for one project.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// The project's language is analysed at source level.
    pub analysed: bool,
    /// The project owns a changed file.
    pub changed: bool,
    /// Run every test, and why.
    pub full: Option<String>,
    /// Some definition in the project is affected.
    pub touched: bool,
    /// The declared project graph reaches the project from a changed one,
    /// as `--dependents` would.
    pub declared: bool,
    /// Selected test files, relative to the project.
    pub tests: BTreeMap<PathBuf, TestSelection>,
    /// Selected test files in a language other than the project's own,
    /// which its test runner cannot be narrowed to: whatever runs them
    /// runs as written.
    pub outside: BTreeMap<PathBuf, TestSelection>,
    /// `full` comes from the project's own files rather than from a
    /// dependency.
    pub full_own: bool,
    /// Dependencies (project addresses) whose change this project cannot
    /// follow at source level, which is why it runs in full.
    pub full_via: BTreeSet<String>,
    /// The project holds analysed source files.
    pub has_sources: bool,
    /// Something other than test code is affected: what the project builds
    /// or provides may differ. Dependents that cannot be followed at source
    /// level only need to run when this is set.
    pub product: bool,
    /// Dependencies this project consumes without importing them, for which
    /// only the definitions that use them run, and how each was found.
    pub narrowed: Vec<String>,
    /// Targets whose definition in the project's `aster.toml` changed, with
    /// why. They run as written; the project's other targets keep their
    /// narrowing.
    pub changed_targets: BTreeMap<String, String>,
    /// The reason in `full` says nothing about what dependents observe.
    blind: bool,
}

impl Outcome {
    /// Whether anything in the project needs to run. A project only the
    /// source graph found, outside the declared graph, counts for the tests
    /// it contributes and nothing else.
    pub fn affected(&self) -> bool {
        self.changed
            || self.full.is_some()
            || !self.tests.is_empty()
            || (self.touched && self.declared)
    }
}

/// The result of analysing a change.
#[derive(Debug, Default)]
pub struct Related {
    /// Outcome by project address (`//path`).
    pub projects: HashMap<String, Outcome>,
    pub files_analysed: usize,
    /// How many of them came from the persistent facts cache.
    pub facts_reused: usize,
    /// Where the analysis spent its time, for `--verbose`.
    pub timings: String,
    /// Every definition the change reaches, ordered by file and line.
    pub graph: Vec<GraphNode>,
}

/// One definition the change reaches, and the definition it was first
/// reached through.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GraphNode {
    pub file: PathBuf,
    /// `None` for the code of a file outside every definition.
    pub name: Option<String>,
    pub kind: &'static str,
    pub line: usize,
    /// Address of the project that owns the file.
    pub project: Option<String>,
    /// The definition is test code.
    pub test: bool,
    /// Why the change itself touches this definition; `None` when it is
    /// only reached through another one.
    pub changed: Option<String>,
    /// Index of the definition this one uses, which is how the change
    /// reaches it.
    pub via: Option<usize>,
    /// Under explain mode, how the definition it was reached through
    /// reaches this one.
    pub edge: Option<String>,
}

const TOP: u32 = u32::MAX;
/// `(file, definition)`; `TOP` stands for the code outside every definition.
type DefId = (u32, u32);
const NO_DEF: DefId = (u32::MAX, u32::MAX);
/// In the first half of a [`DefId`]: not a definition but the users of a
/// unit, taken together. The second half is the unit doubled, plus one when
/// only test files count.
const USERS: u32 = u32::MAX - 1;
/// Functions that start a process, or hand a module to one that will.
const STARTERS: &[&str] = &[
    "start",
    "start_link",
    "start_child",
    "start_supervised",
    "start_supervised!",
    "start_link_supervised!",
    "child_spec",
    "init",
];
/// Modules whose start functions run another module's `init`.
const STARTING_MODULES: &[&str] = &[
    "GenServer",
    ":gen_server",
    ":gen_statem",
    "GenStateMachine",
    "Supervisor",
    "DynamicSupervisor",
    "Task.Supervisor",
    "Agent",
    ":proc_lib",
];
/// The `GenServer` callbacks that take a message.
const MESSAGE_CALLBACKS: &[&str] = &[
    "handle_call",
    "handle_cast",
    "handle_info",
    "handle_continue",
];
/// Callbacks of a process's life: started once, not by a message.
const LIFECYCLE: &[&str] = &[
    "init",
    "terminate",
    "code_change",
    "start_link",
    "start",
    "child_spec",
];

struct Source {
    path: PathBuf,
    facts: FileFacts,
    unit: u32,
    project: Option<usize>,
    /// Deleted by the change; present so that its users still resolve.
    ghost: bool,
    /// Units each definition uses; the last entry is the top-level code.
    uses: Vec<Vec<u32>>,
    /// Units whose users reach each definition (see `Def::via`).
    via: Vec<Vec<u32>>,
    /// Units of the protocol a definition implements, when it is in the
    /// workspace: its callers name it rather than the type.
    protocol: Vec<Vec<u32>>,
    /// Qualified calls of each definition, resolved to units; the last
    /// entry is the top-level code.
    calls: Vec<Vec<(u32, String)>>,
    /// Units whose names the whole file can use unqualified.
    imports: Vec<u32>,
    /// Member names of each definition that only linking could tell from
    /// qualified calls (Go's `value.Name` against `pkg.Name`); the last
    /// entry is the top-level code.
    loose: Vec<Vec<String>>,
    /// Loads code the index could not follow.
    opaque: bool,
    /// Units this runner configuration has loaded before every test.
    preloaded: Vec<u32>,
    /// Typed member accesses of each definition that only linking could
    /// tell (`Type::name` in a Rust path), as `(type, name)`; the last
    /// entry is the top-level code.
    late: Vec<Vec<(String, String)>>,
    /// Units the file loads without any definition naming them.
    brought: Vec<u32>,
}

struct Index<'a> {
    projects: &'a [DiscoveredProject],
    sources: Vec<Source>,
    by_path: HashMap<PathBuf, u32>,
    /// Library roots (`src/lib.rs`, or `[lib] path`) and the package
    /// directories that compile them. A change runs those packages in full.
    lib_roots: HashMap<PathBuf, Vec<PathBuf>>,
    /// Files of each unit: one file, or every Go file of a directory.
    unit_files: Vec<Vec<u32>>,
    /// Record why each definition is reached (see [`Hop`]).
    explain: bool,
    /// Definitions that use each unit.
    users: Vec<Vec<DefId>>,
    /// Definitions that load each unit through `import()` or `require()`
    /// and therefore hold its module object. Static imports are not here:
    /// they name what they use, and file-top `loaded` also records them.
    dynamic_users: Vec<Vec<DefId>>,
    /// Units each unit's files use.
    unit_uses: Vec<Vec<u32>>,
    /// For each project, the units its test runner loads before every
    /// test: what its configuration names (`setupFiles`).
    preloads: Vec<BTreeSet<u32>>,
    /// Units that load code the index could not follow: a computed name,
    /// or a relative import of a source file that is not there.
    unit_opaque: Vec<bool>,
    /// Definitions that may call each method name, each with the type of
    /// the value it calls it on when that is known.
    method_refs: HashMap<String, Vec<(DefId, Option<String>)>>,
    /// Whether each type declared in a unit is concrete, by `(unit, name)`.
    unit_types: HashMap<(u32, String), bool>,
    /// By type name: whether every type of that name is concrete, and the
    /// types it takes methods from and gives methods to.
    types: HashMap<(Family, String), TypeLinks>,
    /// Declared type names, numbered.
    type_ids: HashMap<(Family, String), u32>,
    /// For each type, the types whose values can yield one of it: through
    /// a field, or what a method returns.
    held_by: Vec<Vec<u32>>,
    /// For each source with static types, the types each definition can
    /// start from: those it mentions and those in the signatures of what
    /// it calls. The last entry is the top-level code.
    mentions: Vec<Vec<Vec<u32>>>,
    /// Definitions that hold a URL path literal.
    path_defs: Vec<DefId>,
    /// For each project, itself and every project that depends on it.
    downstream: Vec<HashSet<usize>>,
    /// For each project, the projects that depend on it directly.
    dependents: Vec<Vec<usize>>,
    /// `(dependent, dependency)` project pairs where the dependent's source
    /// uses a file of the dependency.
    imports: HashSet<(usize, usize)>,
    /// The pairs among them where the file used is in the dependency's own
    /// language: the dependent holds code that builds on the dependency's,
    /// whatever language its own project is in.
    native_imports: HashSet<(usize, usize)>,
    /// Each project's `[consumes]` entries by dependency.
    consumes: Vec<HashMap<usize, Consume>>,
    /// How frameworks reach callbacks nothing names (see `dispatch`).
    dispatch: Vec<DispatchRule>,
    /// For each rule, the definitions that make one of its `runners` calls.
    runners: Vec<Vec<DefId>>,
    /// For each source, the boundary reason when it is a boundary.
    boundary: Vec<Option<std::sync::Arc<str>>>,
    /// The reason of the `[[affected.related.reads]]` rule that gave a
    /// source's top-level code a path.
    read_rules: HashMap<(u32, String), std::sync::Arc<str>>,
    /// Modules whose `use` calls nothing of the using module.
    inert_uses: HashSet<String>,
    /// Module attributes a library reads at compile time, without `@`.
    compile_attributes: HashSet<String>,
}

#[derive(Default)]
struct TypeLinks {
    /// The workspace declares a type of this name; otherwise the name is
    /// only known as something another type builds on.
    declared: bool,
    concrete: bool,
    supers: BTreeSet<String>,
    subs: BTreeSet<String>,
}

#[derive(Clone)]
enum Why {
    Changed(String),
    Via(DefId),
}

struct Run<'a, 'b> {
    ix: &'b Index<'a>,
    affected: HashMap<DefId, Why>,
    queue: VecDeque<DefId>,
    symbols_seen: HashSet<(u32, DefId, u32, String, Option<String>)>,
    users_seen: HashSet<(u32, bool)>,
    stop_at_test: bool,
    hit_test: bool,
    /// Every way one definition was reached from another, not only the
    /// first: from a definition to those that use it.
    out: HashMap<DefId, Vec<DefId>>,
    /// Where the change enters the graph, each with the changed file whose
    /// seeding put it there.
    roots: Vec<(DefId, Option<u32>)>,
    /// Definitions reached by a request rather than a call, which need not
    /// run in the same process as what they reach.
    free: HashSet<DefId>,
    /// The changed file being seeded.
    seeding: Option<u32>,
    /// Changed files whose seeding marked anything.
    seeded: HashSet<u32>,
    /// Definitions in test files that no chain reaches through code the
    /// test's own process loads (see [`Run::validate`]).
    barred: HashSet<DefId>,
    /// Changed files that reach a test through such a chain.
    covered: HashSet<u32>,
    /// Units loaded before every test that the change reaches through code
    /// they load.
    entered: HashSet<u32>,
    /// The size of the graph when it was last validated.
    validated: Option<(usize, usize)>,
    /// What each unit uses, however indirectly, itself included.
    closures: HashMap<u32, HashSet<u32>>,
    edges: usize,
    /// Under explain mode, how each reach came about, by `(from, to)`.
    kinds: HashMap<(DefId, DefId), std::sync::Arc<str>>,
    /// How the reaches marked next come about; read by [`Run::mark`].
    label: Option<std::sync::Arc<str>>,
}

/// Analyse `changes` against the workspace at `root`.
///
/// `cache_dir` is where parsed facts persist between runs (`None` parses
/// every file); see the `cache` module.
pub fn analyse(
    root: &Path,
    projects: &[DiscoveredProject],
    graph: &ProjectGraph,
    changes: &[Change],
    cache_dir: Option<&Path>,
) -> Related {
    analyse_with(
        root,
        projects,
        graph,
        changes,
        cache_dir,
        false,
        &Rules::default(),
    )
}

/// [`analyse`], recording under `explain` how each selected test and each
/// graph node was reached (see [`Hop`]). That costs memory proportional to
/// the edges walked, so it is off unless asked for. `dispatch` says how
/// frameworks reach callbacks nothing names (see [`DispatchRule`]).
pub fn analyse_with(
    root: &Path,
    projects: &[DiscoveredProject],
    graph: &ProjectGraph,
    changes: &[Change],
    cache_dir: Option<&Path>,
    explain: bool,
    rules: &Rules,
) -> Related {
    let started = std::time::Instant::now();
    let (paths, mut facts, reused) = scan(root, cache_dir.map(FactsCache::open));
    let scanned = started.elapsed();
    for change in changes {
        let Some(family) = Family::of(&change.path) else {
            continue;
        };
        if let Some(source) = &change.new_source {
            facts.insert(change.path.clone(), extract(family, &change.path, source));
        }
    }
    let mut ghosts = HashSet::new();
    for change in changes {
        if !change.deleted || facts.contains_key(&change.path) {
            continue;
        }
        if let (Some(family), Some(old)) = (Family::of(&change.path), &change.old_source) {
            facts.insert(change.path.clone(), extract(family, &change.path, old));
            ghosts.insert(change.path.clone());
        }
    }
    mark_rust_test_files(root, &mut facts);
    let files_analysed = facts.len();
    let mut index = Index::build(root, projects, graph, &paths, facts, &ghosts);
    index.explain = explain;
    index.set_dispatch(&rules.dispatch);
    index.set_boundaries(&rules.boundaries);
    index.set_reads(&rules.reads);
    index.inert_uses = super::elixir::INERT_USES
        .iter()
        .map(|m| m.to_string())
        .chain(rules.inert_uses.iter().cloned())
        .collect();
    index.compile_attributes = rules.compile_attributes.iter().cloned().collect();
    let indexed = started.elapsed();
    let mut related = index.select(changes);
    related.files_analysed = files_analysed;
    related.facts_reused = reused;
    related.timings = format!(
        "parse {:.1?}, link {:.1?}, select {:.1?}",
        scanned,
        indexed - scanned,
        started.elapsed() - indexed
    );
    related
}

/// Mark the Rust files that are test code. That is decided by the module
/// that declares a file, not by the file, so it needs every file's facts.
pub(super) fn mark_rust_test_files(root: &Path, facts: &mut HashMap<PathBuf, FileFacts>) {
    let rust = super::resolve::RustIndex::build(
        root,
        facts
            .iter()
            .filter(|(_, facts)| facts.family == Family::Rust)
            .map(|(path, _)| path),
    );
    for file in rust.test_files(facts) {
        if let Some(facts) = facts.get_mut(&file) {
            facts.is_test_file = true;
        }
    }
    // Only a test runs the package's binary to see what it does; product
    // code that mentions the same names does not.
    for facts in facts.values_mut().filter(|f| f.family == Family::Rust) {
        let test_file = facts.is_test_file;
        for def in facts.defs.iter_mut().chain([&mut facts.top]) {
            if !test_file && !def.in_test {
                def.reflects = None;
            }
        }
    }
}

/// The facts of a changed file before the change, when lines were removed.
fn changed_old_facts(change: &Change, now: &Source) -> Option<FileFacts> {
    change.old_lines.as_ref().filter(|l| !l.is_empty())?;
    let old = change.old_source.as_deref()?;
    Some(extract(now.facts.family, &change.path, old))
}

pub(super) fn extract(family: Family, path: &Path, source: &str) -> FileFacts {
    match family {
        Family::Elixir => elixir::extract(path, source),
        Family::Js => js::extract(path, source),
        Family::Go => go::extract(path, source),
        Family::Python => python::extract(path, source),
        Family::Rust => rust::extract(path, source),
    }
}

/// Every file of the workspace, the facts of every source file and how many
/// of those the cache held.
pub(super) fn scan(
    root: &Path,
    cache: Option<FactsCache>,
) -> (HashSet<PathBuf>, HashMap<PathBuf, FileFacts>, usize) {
    scan_files(root, cache, false)
}

/// [`scan`]; under `plain`, every file under `root` but `.git` counts,
/// whatever ignore files, git configuration or directory names say, so the
/// result depends only on the files.
pub(super) fn scan_files(
    root: &Path,
    cache: Option<FactsCache>,
    plain: bool,
) -> (HashSet<PathBuf>, HashMap<PathBuf, FileFacts>, usize) {
    let mut paths = HashSet::new();
    let mut sources = Vec::new();
    let mut builder = ignore::WalkBuilder::new(root);
    builder.hidden(false);
    if plain {
        builder.standard_filters(false).hidden(false);
        builder.filter_entry(|entry| entry.file_name() != ".git");
    } else {
        builder.filter_entry(|entry| {
            entry
                .file_name()
                .to_str()
                .is_none_or(|name| !SKIPPED_DIRS.contains(&name))
        });
    }
    let walker = builder.build();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root) else {
            continue;
        };
        if let Some(family) = Family::of(relative) {
            sources.push((relative.to_path_buf(), family));
        }
        paths.insert(relative.to_path_buf());
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(sources.len().max(1));
    let chunk = sources.len().div_ceil(threads).max(1);
    let mut facts = HashMap::with_capacity(sources.len());
    let mut used = HashSet::new();
    let mut reused = 0;
    let cache_ref = cache.as_ref();
    std::thread::scope(|scope| {
        let handles: Vec<_> = sources
            .chunks(chunk)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|(path, family)| {
                            let absolute = root.join(path);
                            let oversized = std::fs::metadata(&absolute)
                                .is_ok_and(|m| m.len() > MAX_SOURCE_BYTES);
                            let source = if oversized {
                                None
                            } else {
                                std::fs::read_to_string(&absolute).ok()
                            };
                            let mut key = None;
                            let mut hit = false;
                            let facts = match source {
                                Some(source) => {
                                    key = cache_ref.map(|_| FactsCache::key(path, &source));
                                    let cached = cache_ref
                                        .zip(key.as_deref())
                                        .and_then(|(cache, key)| cache.get(key))
                                        .filter(|cached| cached.family == *family);
                                    hit = cached.is_some();
                                    cached.unwrap_or_else(|| {
                                        let facts = extract(*family, path, &source);
                                        if let Some((cache, key)) = cache_ref.zip(key.as_deref()) {
                                            cache.put(key, &facts);
                                        }
                                        facts
                                    })
                                }
                                None => {
                                    let mut facts = FileFacts::new(*family);
                                    facts.parse_error = true;
                                    facts
                                }
                            };
                            (path.clone(), facts, key, hit)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for handle in handles {
            if let Ok(chunk) = handle.join() {
                for (path, file_facts, key, hit) in chunk {
                    facts.insert(path, file_facts);
                    used.extend(key);
                    reused += usize::from(hit);
                }
            }
        }
    });
    if let Some(cache) = &cache {
        cache.prune(&used);
    }
    (paths, facts, reused)
}

fn address(project: &DiscoveredProject) -> String {
    format!("//{}", project.relative_path.display())
}

/// The most specific project containing `path`.
pub(super) fn owner(projects: &[DiscoveredProject], path: &Path) -> Option<usize> {
    projects
        .iter()
        .enumerate()
        .filter(|(_, p)| path.starts_with(&p.relative_path))
        .max_by_key(|(_, p)| p.relative_path.as_os_str().len())
        .map(|(i, _)| i)
}

/// What a change to an `aster.toml` means, read as TOML.
#[derive(Debug, PartialEq, Eq)]
enum ConfigChange {
    /// Both sides parse to the same value: comments, whitespace, key order.
    Unchanged,
    /// Only these `targets.<name>` tables differ (added or changed).
    Targets(BTreeSet<String>),
    /// Anything else, or either side unreadable.
    Other,
}

fn config_change(old: Option<&str>, new: Option<&str>) -> ConfigChange {
    let (Some(old), Some(new)) = (old, new) else {
        return ConfigChange::Other;
    };
    let (Ok(mut old), Ok(mut new)) = (old.parse::<toml::Table>(), new.parse::<toml::Table>())
    else {
        return ConfigChange::Other;
    };
    if old == new {
        return ConfigChange::Unchanged;
    }
    let tables = |config: &mut toml::Table| match config.remove("targets") {
        None => Some(toml::Table::new()),
        Some(toml::Value::Table(table)) => Some(table),
        Some(_) => None,
    };
    let (Some(old_targets), Some(new_targets)) = (tables(&mut old), tables(&mut new)) else {
        return ConfigChange::Other;
    };
    // Every key outside `targets` must be identical.
    if old != new {
        return ConfigChange::Other;
    }
    let changed = new_targets
        .iter()
        .filter(|(name, def)| old_targets.get(*name) != Some(def))
        .map(|(name, _)| name.clone())
        .collect();
    ConfigChange::Targets(changed)
}

/// Files whose change says nothing about which code is affected: manifests,
/// lockfiles and tool configuration.
fn is_trigger(project: &DiscoveredProject, relative: &Path) -> bool {
    let name = relative.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let path = relative.to_string_lossy().replace('\\', "/");
    if name == "aster.toml"
        || project.config_path.file_name().and_then(|n| n.to_str()) == Some(name)
            && relative.components().count() == 1
        || matches!(name, ".tool-versions" | ".mise.toml" | "mise.toml")
    {
        return true;
    }
    match project.plugin_name.as_str() {
        "nodejs" => {
            matches!(
                name,
                "package.json"
                    | "package-lock.json"
                    | "pnpm-lock.yaml"
                    | "pnpm-workspace.yaml"
                    | "yarn.lock"
                    | "bun.lock"
                    | "bun.lockb"
                    | "bunfig.toml"
                    | ".npmrc"
                    | "jsconfig.json"
                    | ".babelrc"
            ) || (name.starts_with("tsconfig") && name.ends_with(".json"))
                || [
                    "vitest.",
                    "vite.",
                    "jest.config.",
                    "babel.config.",
                    "playwright.config.",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        }
        "elixir" => {
            matches!(name, "mix.exs" | "mix.lock")
                || path == "test/test_helper.exs"
                || (path.starts_with("config/") && name.ends_with(".exs"))
        }
        "go" => {
            matches!(name, "go.mod" | "go.sum" | "go.work" | "go.work.sum")
                || path.starts_with("vendor/")
        }
        "rust" => {
            matches!(
                name,
                "Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml" | "build.rs"
            ) || path.contains(".cargo/")
        }
        "python" => {
            matches!(
                name,
                "pyproject.toml"
                    | "setup.py"
                    | "setup.cfg"
                    | "pytest.ini"
                    | "tox.ini"
                    | "poetry.lock"
                    | "uv.lock"
                    | ".python-version"
                    | "Pipfile"
                    | "Pipfile.lock"
            ) || (name.starts_with("requirements") && name.ends_with(".txt"))
        }
        _ => false,
    }
}

/// A test runner's configuration, which names the files it loads before
/// every test.
fn is_runner_config(name: &str) -> bool {
    ["vitest.", "jest.config.", "playwright.config."]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn is_document(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    matches!(extension, "md" | "mdx" | "markdown" | "rst" | "adoc")
}

fn is_prose(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    is_document(path)
        || extension == "txt"
        || matches!(
            name,
            "LICENSE" | "NOTICE" | "CODEOWNERS" | "AUTHORS" | "CHANGELOG"
        )
}

/// The plugin whose projects a workspace-level lockfile governs.
fn lockfile_plugin(name: &str) -> Option<&'static str> {
    match name {
        "pnpm-lock.yaml"
        | "pnpm-workspace.yaml"
        | "package-lock.json"
        | "yarn.lock"
        | "bun.lock"
        | "bun.lockb" => Some("nodejs"),
        "go.work" | "go.work.sum" => Some("go"),
        "mix.lock" => Some("elixir"),
        "uv.lock" | "poetry.lock" => Some("python"),
        "Cargo.lock" => Some("rust"),
        _ => None,
    }
}

/// Whether a `pnpm-workspace.yaml` change can reach `candidate`, a Node
/// project under the file's directory `dir`.
///
/// The root is always reached, and so is any project when a side of the file
/// cannot be read. When only the `packages:` list changed, the packages
/// whose membership changed are reached (their lockfile importers are judged
/// separately) and nothing else installs differently. When any other
/// setting changed (overrides, patches, catalogs, the linker, hoisting),
/// every package either version lists is reached, and so is a project the
/// list does not name unless it is installed on its own: a project with no
/// `node_modules` or lockfile of its own resolves modules from the root's by
/// directory walk-up.
fn pnpm_workspace_reaches(change: &Change, candidate: &DiscoveredProject, dir: &Path) -> bool {
    let member = candidate
        .relative_path
        .strip_prefix(dir)
        .unwrap_or(Path::new(""));
    if member.as_os_str().is_empty() {
        return true;
    }
    let (Some(old), Some(new)) = (change.old_source.as_deref(), change.new_source.as_deref())
    else {
        return true;
    };
    let member = member.to_string_lossy().replace('\\', "/");
    let (Some(was), Some(is)) = (
        pnpm_workspace_has(old, &member),
        pnpm_workspace_has(new, &member),
    ) else {
        return true;
    };
    if pnpm_workspace_settings(old) == pnpm_workspace_settings(new) {
        was != is
    } else {
        was || is || !installed_on_its_own(candidate, dir)
    }
}

/// Whether a project, or a directory between it and the workspace root
/// `dir`, holds its own install: a pnpm workspace file, lockfile or
/// `node_modules`.
fn installed_on_its_own(candidate: &DiscoveredProject, dir: &Path) -> bool {
    let depth = candidate
        .relative_path
        .strip_prefix(dir)
        .map_or(0, |rest| rest.components().count());
    candidate.root.ancestors().take(depth).any(|path| {
        ["pnpm-workspace.yaml", "pnpm-lock.yaml", "node_modules"]
            .iter()
            .any(|name| path.join(name).exists())
    })
}

/// Whether a `pnpm-workspace.yaml` lists the package at `member`; `None`
/// when the file has no readable `packages:` list and could list anything.
fn pnpm_workspace_has(text: &str, member: &str) -> Option<bool> {
    use globset::GlobBuilder;
    let patterns = crate::plugins::nodejs::parse_pnpm_workspace_packages(text);
    if patterns.is_empty() {
        return None;
    }
    let matches = |pattern: &str| {
        let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
        GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()
            // A pattern that does not parse might list anything.
            .map_or(true, |glob| glob.compile_matcher().is_match(member))
    };
    let (excluded, included): (Vec<&String>, Vec<&String>) =
        patterns.iter().partition(|p| p.starts_with('!'));
    Some(included.iter().any(|p| matches(p)) && !excluded.iter().any(|p| matches(&p[1..])))
}

/// The lines of a `pnpm-workspace.yaml` outside its `packages:` list,
/// without comments and blank lines.
fn pnpm_workspace_settings(text: &str) -> Vec<String> {
    let mut settings = Vec::new();
    let mut in_packages = false;
    for raw in text.lines() {
        let line = without_yaml_comment(raw).trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with("packages:") {
            in_packages = true;
            continue;
        }
        if in_packages
            && line.starts_with(char::is_whitespace)
            && line.trim_start().starts_with('-')
        {
            continue;
        }
        in_packages = false;
        settings.push(line.to_string());
    }
    settings
}

/// A YAML line without its comment: `#` starts one only at the start of the
/// line or after whitespace, and outside quotes.
fn without_yaml_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut previous = ' ';
    for (index, c) in line.char_indices() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if (c == '\'' || c == '"')
                && (previous.is_whitespace() || ":[,{".contains(previous)) =>
            {
                quote = Some(c)
            }
            None if c == '#' && previous.is_whitespace() => return &line[..index],
            None => {}
        }
        previous = c;
    }
    line
}

fn spans(lines: &Option<Vec<(usize, usize)>>) -> String {
    match lines {
        Some(lines) if !lines.is_empty() => {
            let (start, end) = lines[0];
            let more = if lines.len() > 1 { ", …" } else { "" };
            if start == end {
                format!(":{start}{more}")
            } else {
                format!(":{start}-{end}{more}")
            }
        }
        _ => String::new(),
    }
}

impl<'a> Index<'a> {
    fn build(
        root: &Path,
        projects: &'a [DiscoveredProject],
        graph: &ProjectGraph,
        paths: &HashSet<PathBuf>,
        facts: HashMap<PathBuf, FileFacts>,
        ghosts: &HashSet<PathBuf>,
    ) -> Self {
        let ws = Workspace {
            root,
            paths,
            sources: &facts,
        };
        let resolvers = Resolvers::build(&ws);

        let mut ordered: Vec<&PathBuf> = facts.keys().collect();
        ordered.sort();
        let by_path: HashMap<PathBuf, u32> = ordered
            .iter()
            .enumerate()
            .map(|(i, path)| ((*path).clone(), i as u32))
            .collect();

        // Units: a Go package is its directory; elsewhere a unit is a file.
        let mut unit_ids: HashMap<PathBuf, u32> = HashMap::new();
        let mut unit_files: Vec<Vec<u32>> = Vec::new();
        let mut file_unit = Vec::with_capacity(ordered.len());
        for (i, path) in ordered.iter().enumerate() {
            let key = if facts[*path].family == Family::Go {
                path.parent().unwrap_or(Path::new("")).to_path_buf()
            } else {
                (*path).clone()
            };
            let unit = *unit_ids.entry(key).or_insert_with(|| {
                unit_files.push(Vec::new());
                (unit_files.len() - 1) as u32
            });
            unit_files[unit as usize].push(i as u32);
            file_unit.push(unit);
        }
        // Go specifiers resolve to a directory, the others to a file; both
        // are unit keys.
        let unit_of = |path: &Path| -> Option<u32> { unit_ids.get(path).copied() };
        let index_of: HashMap<String, usize> = projects
            .iter()
            .enumerate()
            .map(|(i, p)| (address(p), i))
            .collect();
        let downstream: Vec<HashSet<usize>> = projects
            .iter()
            .enumerate()
            .map(|(i, project)| {
                let mut seen = HashSet::from([i]);
                let mut queue = VecDeque::from([address(project)]);
                while let Some(current) = queue.pop_front() {
                    for dependent in graph.dependents(&current) {
                        if let Some(&j) = index_of.get(&dependent) {
                            if seen.insert(j) {
                                queue.push_back(dependent);
                            }
                        }
                    }
                }
                seen
            })
            .collect();

        // A module name can be defined by several projects (two fixture
        // modules of one name). A project calls its own copy, and failing
        // that one in a project it depends on; the copy of a project it does
        // not depend on is not in its program. Where no copy is reachable
        // as declared, every one is kept, as the dependencies may be
        // undeclared.
        let project_of = |path: &Path| owner(projects, path);
        let resolve = |from: &Path, family: Family, spec: &str| -> Vec<u32> {
            let mut targets = resolvers.resolve(&ws, from, family, spec);
            if family == Family::Elixir && targets.len() > 1 {
                if let Some(here) = project_of(from) {
                    let own: Vec<PathBuf> = targets
                        .iter()
                        .filter(|t| project_of(t) == Some(here))
                        .cloned()
                        .collect();
                    let upstream: Vec<PathBuf> = targets
                        .iter()
                        .filter(|t| project_of(t).is_some_and(|p| downstream[p].contains(&here)))
                        .cloned()
                        .collect();
                    if !own.is_empty() {
                        targets = own;
                    } else if !upstream.is_empty() {
                        targets = upstream;
                    }
                }
            }
            targets
                .iter()
                .filter_map(|target| unit_of(target))
                .collect()
        };

        // Units each unit re-exports.
        let mut reexports: HashMap<u32, Vec<u32>> = HashMap::new();
        for (i, path) in ordered.iter().enumerate() {
            let file = &facts[*path];
            for spec in &file.reexports {
                reexports
                    .entry(file_unit[i])
                    .or_default()
                    .extend(resolve(path, file.family, spec));
            }
        }
        let expand = |direct: BTreeSet<u32>| -> Vec<u32> {
            let mut seen = direct.clone();
            let mut stack: Vec<u32> = direct.into_iter().collect();
            while let Some(unit) = stack.pop() {
                for next in reexports.get(&unit).into_iter().flatten() {
                    if seen.insert(*next) {
                        stack.push(*next);
                    }
                }
            }
            seen.into_iter().collect()
        };

        // What each function and method is declared to return, for typing
        // a value by the call that made it.
        type Returns<'f> = Vec<&'f Option<Vec<String>>>;
        let mut function_returns: HashMap<(u32, &str), Returns> = HashMap::new();
        let mut method_returns: HashMap<(Family, &str, &str), Returns> = HashMap::new();
        let mut keeps_type: HashMap<(Family, &str), bool> = HashMap::new();
        for (i, path) in ordered.iter().enumerate() {
            let file = &facts[*path];
            for def in file
                .defs
                .iter()
                .filter(|d| file.static_types && !d.is_test())
            {
                match (def.kind, def.owner.as_deref()) {
                    (DefKind::Function, _) => function_returns
                        .entry((file_unit[i], def.name.as_str()))
                        .or_default()
                        .push(&def.returns),
                    (DefKind::Method, owner) => {
                        // A method keeps the type when all it returns is
                        // its own.
                        let own = owner.is_some_and(|owner| {
                            def.returns
                                .as_ref()
                                .is_some_and(|r| r.iter().all(|name| name == owner))
                        });
                        *keeps_type
                            .entry((file.family, def.name.as_str()))
                            .or_insert(true) &= own;
                        if let Some(owner) = owner {
                            method_returns
                                .entry((file.family, owner, def.name.as_str()))
                                .or_default()
                                .push(&def.returns);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut sources = Vec::with_capacity(ordered.len());
        // Definitions that dynamically load each unit. Filled in the loop
        // below, where `resolve` is in scope; static imports stay out.
        let mut dynamic_users: Vec<Vec<DefId>> = vec![Vec::new(); unit_files.len()];
        for (i, path) in ordered.iter().enumerate() {
            let file = &facts[*path];
            let family = file.family;
            let mut shared: BTreeSet<u32> = BTreeSet::new();
            for spec in &file.uses_all {
                shared.extend(resolve(path, family, spec));
            }
            if family == Family::Python {
                for conftest in resolvers.python_implicit(&ws, path) {
                    shared.extend(unit_of(&conftest));
                }
            }
            let go_imports: Vec<(String, Option<u32>)> = file
                .go_imports
                .iter()
                .map(|(alias, import)| {
                    let unit = resolvers.go_dir(import).and_then(|dir| unit_of(&dir));
                    (resolvers.go_qualifier(import, alias.as_deref()), unit)
                })
                .collect();
            let uses_of = |def: &super::facts::Def, top: bool| -> Vec<u32> {
                // Where calls name their module, a glob import is used by
                // the definitions that mention a name it brings in, not by
                // all of them.
                let mut units = match family {
                    Family::Rust => expand(shared.clone())
                        .into_iter()
                        .filter(|unit| {
                            unit_files[*unit as usize].iter().any(|file| {
                                let declared = &facts[ordered[*file as usize]].defs;
                                declared.iter().any(|d| def.refs.contains(&d.name))
                            })
                        })
                        .collect(),
                    _ => shared.clone(),
                };
                for spec in &def.uses {
                    units.extend(resolve(path, family, spec));
                }
                if family == Family::Rust {
                    for (spec, _) in &def.calls {
                        units.extend(resolve(path, family, spec));
                    }
                }
                for (qualifier, unit) in &go_imports {
                    let Some(unit) = unit else { continue };
                    let used = match qualifier.as_str() {
                        // Imported for its side effects.
                        "_" => top,
                        "." => true,
                        name => def.refs.contains(name),
                    };
                    if used {
                        units.insert(*unit);
                    }
                }
                units.remove(&file_unit[i]);
                expand(units)
            };
            // A relative import of code that resolves to nothing: generated,
            // or laid out in a way the resolver does not know. Each import
            // statement may offer several candidate specifiers.
            let code = |spec: &String| resolvers.internal(path, family, spec);
            let missing = |specs: &[String]| {
                specs.iter().any(code)
                    && specs
                        .iter()
                        .all(|spec| resolve(path, family, spec).is_empty())
            };
            let opaque = file.open_loads
                || file.imports.iter().any(|import| missing(&import.specs))
                || file
                    .reexports
                    .iter()
                    .chain(&file.uses_all)
                    .any(|spec| missing(std::slice::from_ref(spec)));
            let mut uses: Vec<Vec<u32>> = file.defs.iter().map(|d| uses_of(d, false)).collect();
            uses.push(uses_of(&file.top, true));
            // `import()` and `require()` record the specifier on the
            // enclosing definition. The file top's `loaded` set also holds
            // static import specifiers (so a string lint skips them) and
            // top-level mocks; indexing those would select every importer.
            for (d, def) in file.defs.iter().enumerate() {
                if def.loaded.is_empty() {
                    continue;
                }
                let mut units = BTreeSet::new();
                for spec in &def.loaded {
                    units.extend(resolve(path, family, spec));
                }
                units.remove(&file_unit[i]);
                for unit in expand(units) {
                    dynamic_users[unit as usize].push((i as u32, d as u32));
                }
            }
            let via: Vec<Vec<u32>> = file
                .defs
                .iter()
                .map(|def| {
                    def.via
                        .iter()
                        .flat_map(|spec| resolve(path, family, spec))
                        .filter(|unit| *unit != file_unit[i])
                        .collect()
                })
                .collect();
            let protocol: Vec<Vec<u32>> = file
                .defs
                .iter()
                .map(|def| {
                    def.protocol
                        .iter()
                        .flat_map(|spec| resolve(path, family, spec))
                        .filter(|unit| *unit != file_unit[i])
                        .collect()
                })
                .collect();
            // A Go qualifier is one of the file's packages; any other
            // operand is a value, and the name a member of it.
            let package = |module: &str| -> Option<Option<u32>> {
                go_imports
                    .iter()
                    .find(|(qualifier, _)| qualifier == module)
                    .map(|(_, unit)| *unit)
            };
            let calls_of = |def: &super::facts::Def| -> Vec<(u32, String)> {
                def.calls
                    .iter()
                    .flat_map(|(module, function)| {
                        // A Rust path leads to a file and leaves the names
                        // of what it means inside it; any of them may be
                        // the item, and a re-export may hold it.
                        if family == Family::Rust {
                            let mut named: Vec<(u32, String)> = Vec::new();
                            for (file, rest) in resolvers.rust.follow(path, module) {
                                let Some(unit) = unit_of(&file) else { continue };
                                for unit in expand(BTreeSet::from([unit])) {
                                    named.extend(rest.iter().map(|name| (unit, name.clone())));
                                }
                            }
                            return named;
                        }
                        let units = match family {
                            Family::Go => package(module).flatten().into_iter().collect(),
                            _ => resolve(path, family, module),
                        };
                        units
                            .into_iter()
                            .map(|unit| (unit, function.clone()))
                            .collect::<Vec<_>>()
                    })
                    .collect()
            };
            let loose_of = |def: &super::facts::Def| -> Vec<String> {
                let values = def
                    .calls
                    .iter()
                    .filter(|(module, _)| family == Family::Go && package(module).is_none());
                // A member of an import counts unless the import is plainly
                // of something outside the workspace: a bare specifier
                // that resolves to no file here.
                let imported = def.outside.iter().filter(|(spec, _)| {
                    spec.starts_with(['.', '/', '~', '#'])
                        || spec.starts_with("@/")
                        || !resolve(path, family, spec).is_empty()
                });
                values
                    .chain(imported)
                    .map(|(_, member)| member.clone())
                    .collect()
            };
            let mut calls: Vec<Vec<(u32, String)>> = file.defs.iter().map(calls_of).collect();
            calls.push(calls_of(&file.top));
            let mut loose: Vec<Vec<String>> = file.defs.iter().map(loose_of).collect();
            loose.push(loose_of(&file.top));
            // `Type::name` in a Rust path is a member of the type, when the
            // file the path leads to (or one it re-exports, or one this
            // file takes every name from) declares such a type.
            let declares = |units: &[u32], name: &str| {
                units.iter().any(|unit| {
                    unit_files[*unit as usize].iter().any(|file| {
                        facts[ordered[*file as usize]]
                            .defs
                            .iter()
                            .any(|d| d.kind == DefKind::Type && d.name == name)
                    })
                })
            };
            let late_of = |def: &super::facts::Def| -> Vec<(String, String)> {
                let mut typed = Vec::new();
                if family != Family::Rust {
                    return typed;
                }
                for (spec, _) in &def.calls {
                    for (file, rest) in resolvers.rust.follow(path, spec) {
                        let Some(unit) = unit_of(&file) else { continue };
                        let mut units = expand(BTreeSet::from([unit]));
                        if file == **path {
                            units.extend(expand(shared.clone()));
                        }
                        for pair in rest.windows(2) {
                            if declares(&units, &pair[0]) {
                                typed.push((pair[0].clone(), pair[1].clone()));
                            }
                        }
                    }
                }
                typed
            };
            let mut late: Vec<Vec<(String, String)>> = file.defs.iter().map(late_of).collect();
            late.push(late_of(&file.top));
            // A member called on what a call returns is a member of one of
            // the types the callee is declared to return (marked `=`: the
            // type is certain, wherever it is declared). Where the callee
            // or its return type cannot be told, it is a member of
            // anything.
            let results_of = |def: &super::facts::Def| -> (Vec<(String, String)>, Vec<String>) {
                let (mut typed, mut open) = (Vec::new(), Vec::new());
                for (spec, through, member) in &def.results {
                    let kept = through
                        .iter()
                        .all(|name| keeps_type.get(&(family, name.as_str())) != Some(&false));
                    let mut declared: Vec<&Option<Vec<String>>> = Vec::new();
                    for (target, rest) in resolvers.rust.follow(path, spec) {
                        match rest.as_slice() {
                            [.., owner, name] => declared.extend(
                                method_returns
                                    .get(&(family, owner.as_str(), name.as_str()))
                                    .into_iter()
                                    .flatten(),
                            ),
                            [name] => {
                                let Some(unit) = unit_of(&target) else {
                                    continue;
                                };
                                let mut units = expand(BTreeSet::from([unit]));
                                if target == **path {
                                    units.extend(expand(shared.clone()));
                                }
                                for unit in units {
                                    declared.extend(
                                        function_returns
                                            .get(&(unit, name.as_str()))
                                            .into_iter()
                                            .flatten(),
                                    );
                                }
                            }
                            [] => {}
                        }
                    }
                    let known =
                        kept && !declared.is_empty() && declared.iter().all(|r| r.is_some());
                    if !known {
                        open.push(member.clone());
                        continue;
                    }
                    for name in declared.into_iter().flatten().flatten() {
                        typed.push((format!("={name}"), member.clone()));
                    }
                }
                (typed, open)
            };
            for (index, def) in file.defs.iter().chain([&file.top]).enumerate() {
                let (typed, open) = results_of(def);
                late[index].extend(typed);
                loose[index].extend(open);
            }
            // Methods of a trait the workspace does not declare: nothing
            // need name them to call them.
            let implicit: Vec<usize> = file
                .defs
                .iter()
                .enumerate()
                .filter(|(_, def)| {
                    def.implements.as_ref().is_some_and(|spec| {
                        !resolvers
                            .rust
                            .follow(path, spec)
                            .iter()
                            .any(|(target, rest)| {
                                let Some(unit) = unit_of(target) else {
                                    return false;
                                };
                                let mut units = expand(BTreeSet::from([unit]));
                                if target == *path {
                                    units.extend(expand(shared.clone()));
                                }
                                rest.last().is_some_and(|name| declares(&units, name))
                            })
                    })
                })
                .map(|(index, _)| index)
                .collect();
            let brought: Vec<u32> = file
                .brings
                .iter()
                .flat_map(|spec| resolve(path, family, spec))
                .collect();
            let mut imports: Vec<u32> = shared.iter().copied().collect();
            // A dot import brings a package's names in unqualified.
            imports.extend(
                go_imports
                    .iter()
                    .filter(|(qualifier, _)| qualifier == ".")
                    .filter_map(|(_, unit)| *unit),
            );
            let preloaded: Vec<u32> = file
                .preloads
                .iter()
                .filter(|_| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(is_runner_config)
                })
                .flat_map(|spec| resolve(path, family, spec))
                .collect();
            let linked = (calls, loose, opaque, preloaded, late, implicit, brought);
            sources.push((uses, (via, protocol), linked, imports, file_unit[i]));
        }

        let mut facts = facts;
        let sources: Vec<Source> = ordered_owned(&by_path)
            .into_iter()
            .zip(sources)
            .map(
                |(
                    path,
                    (
                        uses,
                        (via, protocol),
                        (calls, loose, opaque, preloaded, late, implicit, brought),
                        imports,
                        unit,
                    ),
                )| {
                    let mut facts = facts.remove(&path).expect("facts for every indexed path");
                    for index in implicit {
                        facts.defs[index].callback = true;
                        // A trait from outside the workspace gives the type
                        // no methods declared here, whatever shares its
                        // name.
                        if facts.defs[index].kind == DefKind::Type {
                            facts.defs[index].supers.clear();
                        }
                    }
                    Source {
                        facts,
                        project: owner(projects, &path),
                        ghost: ghosts.contains(&path),
                        path,
                        unit,
                        uses,
                        via,
                        protocol,
                        calls,
                        imports,
                        loose,
                        opaque,
                        preloaded,
                        late,
                        brought,
                    }
                },
            )
            .collect();

        let mut users: Vec<Vec<DefId>> = vec![Vec::new(); unit_files.len()];
        let mut unit_uses: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); unit_files.len()];
        for source in &sources {
            unit_uses[source.unit as usize].extend(source.uses.iter().flatten().copied());
            // A glob import loads its module whoever uses the names.
            unit_uses[source.unit as usize].extend(source.imports.iter().copied());
            // So does an import made for what it brings into scope.
            unit_uses[source.unit as usize].extend(source.brought.iter().copied());
        }
        let mut preloads: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); projects.len()];
        for source in &sources {
            if let Some(project) = source.project {
                preloads[project].extend(source.preloaded.iter().copied());
            }
        }
        let mut unit_opaque = vec![false; unit_files.len()];
        for source in &sources {
            unit_opaque[source.unit as usize] |= source.opaque;
        }
        // Code a macro expands to runs where the macro is used, so its
        // users load what it does.
        let mut macros: HashMap<&str, Vec<u32>> = HashMap::new();
        for source in sources.iter().filter(|s| s.facts.macros_by_name) {
            for def in source
                .facts
                .defs
                .iter()
                .filter(|d| d.kind == DefKind::Macro)
            {
                macros.entry(&def.name).or_default().push(source.unit);
            }
        }
        for source in sources.iter().filter(|s| s.facts.macros_by_name) {
            let defs = source.facts.defs.iter().chain([&source.facts.top]);
            for name in defs.flat_map(|def| &def.members) {
                let Some(name) = name.strip_suffix('!') else {
                    continue;
                };
                if let Some(units) = macros.get(name) {
                    unit_uses[source.unit as usize].extend(units.iter().copied());
                }
            }
        }
        let unit_uses: Vec<Vec<u32>> = unit_uses
            .into_iter()
            .map(|uses| uses.into_iter().collect())
            .collect();
        let mut methods: HashSet<&str> = HashSet::new();
        let mut macro_uses: HashSet<String> = HashSet::new();
        for source in &sources {
            for def in &source.facts.defs {
                if def.kind == DefKind::Method {
                    methods.insert(&def.name);
                }
                // A macro used by its bare name is looked for as `name!`.
                if def.kind == DefKind::Macro && source.facts.macros_by_name {
                    macro_uses.insert(format!("{}!", def.name));
                }
            }
        }
        let mut path_defs = Vec::new();
        for (f, source) in sources.iter().enumerate() {
            for (d, def) in source.facts.defs.iter().enumerate() {
                if !def.paths.is_empty() {
                    path_defs.push((f as u32, d as u32));
                }
            }
            if !source.facts.top.paths.is_empty() {
                path_defs.push((f as u32, TOP));
            }
        }
        let mut unit_types: HashMap<(u32, String), bool> = HashMap::new();
        let mut types: HashMap<(Family, String), TypeLinks> = HashMap::new();
        for source in &sources {
            for def in source.facts.defs.iter().filter(|d| d.kind == DefKind::Type) {
                *unit_types
                    .entry((source.unit, def.name.clone()))
                    .or_insert(true) &= def.concrete;
                let family = source.facts.family;
                let links = types.entry((family, def.name.clone())).or_default();
                links.concrete = (links.concrete || !links.declared) && def.concrete;
                links.declared = true;
                links.supers.extend(def.supers.iter().cloned());
                for parent in &def.supers {
                    types
                        .entry((family, parent.clone()))
                        .or_default()
                        .subs
                        .insert(def.name.clone());
                }
            }
        }
        // With static types, a definition can hold a value of a type only
        // if the type is reachable from what it names: the types it
        // mentions, the signatures of what it calls, and from each of those
        // the types their fields and method signatures mention.
        let mut type_ids: HashMap<(Family, String), u32> = HashMap::new();
        for (family, name) in types.iter().filter(|(_, l)| l.declared).map(|(k, _)| k) {
            let next = type_ids.len() as u32;
            type_ids.insert((*family, name.clone()), next);
        }
        let named = |def: &super::facts::Def, family: Family, signature: bool| -> Vec<u32> {
            let mut names: Vec<&str> = def.signature.iter().map(String::as_str).collect();
            if !signature {
                names.extend(def.refs.iter().map(String::as_str));
                names.extend(def.typed.iter().map(|(on, _)| on.as_str()));
                names.extend(def.calls.iter().flat_map(|(path, _)| path.split("::")));
            }
            let mut ids: Vec<u32> = names
                .into_iter()
                .filter_map(|name| type_ids.get(&(family, name.to_string())).copied())
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        let mut held_by: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); type_ids.len()];
        let mut signatures: HashMap<(Family, &str), Vec<u32>> = HashMap::new();
        for source in sources.iter().filter(|s| s.facts.static_types) {
            let family = source.facts.family;
            let id = |name: &str| type_ids.get(&(family, name.to_string())).copied();
            for def in &source.facts.defs {
                let holder = match def.kind {
                    DefKind::Type => id(&def.name),
                    DefKind::Method => def.owner.as_deref().and_then(id),
                    _ => None,
                };
                // A type yields what its declaration mentions and what its
                // methods' signatures do.
                if let Some(holder) = holder {
                    for held in named(def, family, def.kind == DefKind::Method) {
                        held_by[held as usize].insert(holder);
                    }
                }
                match def.kind {
                    DefKind::Function | DefKind::Const => signatures
                        .entry((family, def.name.as_str()))
                        .or_default()
                        .extend(named(def, family, true)),
                    DefKind::Macro => signatures
                        .entry((family, def.name.as_str()))
                        .or_default()
                        .extend(named(def, family, false)),
                    _ => {}
                }
            }
        }
        let mentions_of = |source: &Source, def: &super::facts::Def| -> Vec<u32> {
            let family = source.facts.family;
            let mut ids = named(def, family, false);
            if let Some(owner) = &def.owner {
                ids.extend(type_ids.get(&(family, owner.clone())));
            }
            let called = def
                .refs
                .iter()
                .chain(&def.members)
                .map(|name| name.strip_suffix('!').unwrap_or(name))
                .chain(def.calls.iter().flat_map(|(path, _)| path.split("::")));
            for name in called {
                ids.extend(signatures.get(&(family, name)).into_iter().flatten());
            }
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        let mentions: Vec<Vec<Vec<u32>>> = sources
            .iter()
            .map(|source| {
                if !source.facts.static_types {
                    return Vec::new();
                }
                let defs = source.facts.defs.iter().chain([&source.facts.top]);
                defs.map(|def| mentions_of(source, def)).collect()
            })
            .collect();
        let held_by: Vec<Vec<u32>> = held_by
            .into_iter()
            .map(|holders| holders.into_iter().collect())
            .collect();
        let mut method_refs: HashMap<String, Vec<(DefId, Option<String>)>> = HashMap::new();
        for (f, source) in sources.iter().enumerate() {
            for (d, units) in source.uses.iter().enumerate() {
                let id = if d == source.facts.defs.len() {
                    (f as u32, TOP)
                } else {
                    (f as u32, d as u32)
                };
                for unit in units {
                    users[*unit as usize].push(id);
                }
                let def = if id.1 == TOP {
                    &source.facts.top
                } else {
                    &source.facts.defs[d]
                };
                let mut call = |name: &String, on: Option<&String>| {
                    if methods.contains(name.as_str()) || macro_uses.contains(name) {
                        method_refs
                            .entry(name.clone())
                            .or_default()
                            .push((id, on.cloned()));
                    }
                };
                if source.facts.members {
                    for (on, name) in &source.late[d] {
                        // `=Type`: the type is certain if the workspace
                        // declares it concrete; one it does not declare
                        // at all holds none of its methods.
                        let family = source.facts.family;
                        match on.strip_prefix('=') {
                            None => call(name, Some(on)),
                            Some(certain) => match types.get(&(family, certain.to_string())) {
                                Some(links) if links.declared && links.concrete => {
                                    call(name, Some(on))
                                }
                                Some(links) if links.declared => call(name, None),
                                _ => {}
                            },
                        }
                    }
                    source.loose[d].iter().for_each(|name| call(name, None));
                    def.members.iter().for_each(|name| call(name, None));
                    def.typed.iter().for_each(|(on, name)| call(name, Some(on)));
                } else {
                    def.refs.iter().for_each(|name| call(name, None));
                }
            }
        }

        let dependents = projects
            .iter()
            .map(|project| {
                graph
                    .dependents(&address(project))
                    .iter()
                    .filter_map(|dependent| index_of.get(dependent).copied())
                    .collect()
            })
            .collect();

        let mut imports = HashSet::new();
        let mut native_imports = HashSet::new();
        for source in &sources {
            let Some(dependent) = source.project else {
                continue;
            };
            for unit in source.uses.iter().flatten() {
                for &file in &unit_files[*unit as usize] {
                    let used = &sources[file as usize];
                    if let Some(dependency) = used.project {
                        imports.insert((dependent, dependency));
                        if Family::of_plugin(&projects[dependency].plugin_name)
                            == Some(used.facts.family)
                        {
                            native_imports.insert((dependent, dependency));
                        }
                    }
                }
            }
        }

        let lib_roots = resolvers.rust.lib_roots();
        Index {
            explain: false,
            projects,
            consumes: consumers::load(projects),
            imports,
            native_imports,
            dependents,
            sources,
            by_path,
            lib_roots,
            unit_files,
            users,
            dynamic_users,
            unit_uses,
            preloads,
            unit_opaque,
            method_refs,
            unit_types,
            types,
            type_ids,
            held_by,
            mentions,
            path_defs,
            downstream,
            dispatch: Vec::new(),
            inert_uses: HashSet::new(),
            compile_attributes: HashSet::new(),
            runners: Vec::new(),
            boundary: Vec::new(),
            read_rules: HashMap::new(),
        }
    }

    /// Mark the sources that `boundaries` name.
    fn set_boundaries(&mut self, boundaries: &[super::dispatch::Boundary]) {
        let sets: Vec<(globset::GlobSet, std::sync::Arc<str>)> = boundaries
            .iter()
            .filter_map(|b| {
                let mut set = globset::GlobSetBuilder::new();
                for glob in &b.files {
                    set.add(globset::Glob::new(glob).ok()?);
                }
                Some((set.build().ok()?, b.reason.as_str().into()))
            })
            .collect();
        self.boundary = self
            .sources
            .iter()
            .map(|source| {
                sets.iter()
                    .find(|(set, _)| set.is_match(&source.path))
                    .map(|(_, reason)| reason.clone())
            })
            .collect();
    }

    /// Give each source that a rule's `files` match the rule's `paths`, as
    /// an `aster: reads` comment in its top-level code would.
    fn set_reads(&mut self, rules: &[super::dispatch::DeclaredReads]) {
        for rule in rules {
            let mut set = globset::GlobSetBuilder::new();
            for glob in &rule.files {
                if let Ok(glob) = globset::Glob::new(glob) {
                    set.add(glob);
                }
            }
            let Ok(set) = set.build() else {
                continue;
            };
            let paths: Vec<String> = rule
                .paths
                .iter()
                .filter_map(|path| annotations::normalise(path))
                .collect();
            let reason: std::sync::Arc<str> = rule.reason.as_str().into();
            for (file, source) in self.sources.iter_mut().enumerate() {
                if source.ghost || !set.is_match(&source.path) {
                    continue;
                }
                for path in &paths {
                    // A path the file's own comment declares stays the
                    // comment's.
                    if !source.facts.top.reads.contains(path) {
                        source.facts.top.reads.push(path.clone());
                        self.read_rules
                            .insert((file as u32, path.clone()), reason.clone());
                    }
                }
            }
        }
    }

    /// Whether the walk stops at the edge `from` → `to`: `from` is in a
    /// boundary file, and `to` is code of another file that is not test code.
    fn stops(&self, from: DefId, to: DefId) -> bool {
        if from == NO_DEF || from.0 == USERS || from.0 == to.0 || to.0 == USERS {
            return false;
        }
        self.boundary
            .get(from.0 as usize)
            .is_some_and(Option::is_some)
            && !self.is_test(to)
            && !self.test_side(&self.sources[to.0 as usize])
    }

    /// Take on `rules`, and find the definitions that make each one's
    /// `runners` calls.
    fn set_dispatch(&mut self, rules: &[DispatchRule]) {
        self.runners = rules
            .iter()
            .map(|rule| {
                let mut found = Vec::new();
                // A `callers` call that names no module is handed one by
                // its own caller (a helper taking the worker, `@worker`):
                // it may run any covered callback, like a runner.
                let runs = |def: &super::facts::Def| {
                    DispatchRule::makes(&rule.runners, def)
                        || (def.bare.is_empty() && DispatchRule::makes(&rule.callers, def))
                };
                for (f, source) in self.sources.iter().enumerate() {
                    for (d, def) in source.facts.defs.iter().enumerate() {
                        if runs(def) {
                            found.push((f as u32, d as u32));
                        }
                    }
                    if runs(&source.facts.top) {
                        found.push((f as u32, TOP));
                    }
                }
                found
            })
            .collect();
        self.dispatch = rules.to_vec();
    }

    /// The first rule that covers definition `def`, a callback nothing
    /// names.
    fn rule_for(&self, def: &super::facts::Def) -> Option<usize> {
        if def.kind == DefKind::Macro {
            return None;
        }
        self.dispatch.iter().position(|rule| rule.covers(def))
    }

    /// Whether `id` is test code: a definition of a test file, or one
    /// marked as test code in a file that holds both.
    fn is_test(&self, id: DefId) -> bool {
        if id == NO_DEF || id.0 == USERS {
            return false;
        }
        let facts = &self.sources[id.0 as usize].facts;
        facts.is_test_file || (id.1 != TOP && facts.defs[id.1 as usize].in_test)
    }

    /// Tests written beside the code they test use it without importing
    /// anything. Rust keeps those in the non-test file. A Go unit is the
    /// package directory, and its tests live in `_test.go` (including an
    /// external `package x_test`), so a callback such as `init` or
    /// `TestMain` never names them. Only the test functions: a helper in
    /// the same file is not a name `go test -run` can take, and marking
    /// it would make that package run in full.
    fn beside(&self, unit: u32) -> Vec<DefId> {
        self.unit_files[unit as usize]
            .iter()
            .flat_map(|&file| {
                let defs = &self.sources[file as usize].facts.defs;
                (0..defs.len() as u32).map(move |def| (file, def))
            })
            .filter(|id| {
                let facts = &self.sources[id.0 as usize].facts;
                if facts.family == Family::Go && facts.is_test_file {
                    return facts.defs[id.1 as usize].is_test();
                }
                !facts.is_test_file && self.is_test(*id)
            })
            .collect()
    }

    /// Whether `candidate`, which uses `unit` or belongs to it, may send a
    /// message tagged `tag` to a process running the unit's callbacks.
    fn may_send(&self, candidate: DefId, unit: u32, tag: Option<&str>) -> bool {
        let def = self.def(candidate);
        // With no tag, any message at all counts.
        if def.sends_any || tag.map_or(!def.sends.is_empty(), |tag| def.sends.contains(tag)) {
            return true;
        }
        if tag.is_some() && !def.sends.is_empty() {
            return false;
        }
        let source = &self.sources[candidate.0 as usize];
        if source.unit == unit {
            return false;
        }
        let index = if candidate.1 == TOP {
            source.facts.defs.len()
        } else {
            candidate.1 as usize
        };
        let files = &self.unit_files[unit as usize];
        let modules = |name: &String| {
            files
                .iter()
                .any(|&f| self.sources[f as usize].facts.modules.contains(name))
        };
        let defines = |function: &String| {
            files.iter().any(|&f| {
                self.sources[f as usize]
                    .facts
                    .defs
                    .iter()
                    .any(|d| d.kind == DefKind::Function && d.name == *function)
            })
        };
        for (called_unit, function) in &source.calls[index] {
            if *called_unit == unit && !defines(function) {
                return true;
            }
        }
        // Naming the module is not sending to it: a child specification, a
        // struct or a start does not. Handing it to a function does, as far
        // as is seen here, and so does an import, which brings send helpers.
        def.hands_over.iter().any(modules) || source.imports.contains(&unit)
    }

    /// Whether a definition may start a process of the module of `unit`,
    /// which is what runs its `init` and `terminate` callbacks.
    ///
    /// A process of a module starts through a call that names the module
    /// (`GenServer.start_link(__MODULE__, ...)`, a child specification
    /// `{Module, arg}`, `Module.start_link/1`). So a definition may start
    /// one when it starts a process in the unit's own code, names the module
    /// other than as the receiver of a call, imports it, calls a start
    /// function or one the unit does not define (a macro expands it), or
    /// does not call the unit at all (it names it some other way). One that
    /// only calls ordinary functions of the unit reaches the callback
    /// through the functions it calls, which are linked by name.
    fn may_start(&self, candidate: DefId, unit: u32) -> bool {
        let def = self.def(candidate);
        let source = &self.sources[candidate.0 as usize];
        if source.unit == unit {
            return def.calls.iter().any(|(module, function)| {
                STARTERS.contains(&function.as_str()) && STARTING_MODULES.contains(&module.as_str())
            });
        }
        let index = if candidate.1 == TOP {
            source.facts.defs.len()
        } else {
            candidate.1 as usize
        };
        let files = &self.unit_files[unit as usize];
        let modules = |name: &String| {
            files
                .iter()
                .any(|&f| self.sources[f as usize].facts.modules.contains(name))
        };
        let defines = |function: &String| {
            files.iter().any(|&f| {
                self.sources[f as usize]
                    .facts
                    .defs
                    .iter()
                    .any(|d| d.kind == DefKind::Function && d.name == *function)
            })
        };
        let mut called = false;
        for (called_unit, function) in &source.calls[index] {
            if *called_unit == unit {
                called = true;
                if STARTERS.contains(&function.as_str()) || !defines(function) {
                    return true;
                }
            }
        }
        def.bare.iter().any(modules) || source.imports.contains(&unit) || !called
    }

    /// Whether `user` names a module of `unit` only as a value (a list,
    /// map, struct or argument) and never calls into it. Only Elixir tells
    /// the two apart.
    fn names_as_data(&self, user: DefId, unit: u32) -> bool {
        let source = &self.sources[user.0 as usize];
        let def = self.def(user);
        if def.bare.is_empty() {
            return false;
        }
        let index = if user.1 == TOP {
            source.facts.defs.len()
        } else {
            user.1 as usize
        };
        let named = self.unit_files[unit as usize].iter().any(|&f| {
            let modules = &self.sources[f as usize].facts.modules;
            def.bare.iter().any(|name| modules.contains(name))
        });
        named
            && !source.calls[index]
                .iter()
                .any(|(called, _)| *called == unit)
    }

    /// Whether definition `id` refers to `name` of `unit`. The caller has
    /// already established that `id` uses `unit` or belongs to it.
    fn refers(&self, id: DefId, unit: u32, name: &str) -> bool {
        let source = &self.sources[id.0 as usize];
        let def = self.def(id);
        if !source.facts.qualified {
            return def.refs.contains(name);
        }
        let index = if id.1 == TOP {
            source.facts.defs.len()
        } else {
            id.1 as usize
        };
        // A qualified call to that module, a name that may be dispatched
        // on at run time, or a bare name where bare names can mean it.
        source.calls[index]
            .iter()
            .any(|(called, function)| *called == unit && function == name)
            || def.atoms.contains(name)
            || (def.refs.contains(name) && (source.unit == unit || source.imports.contains(&unit)))
    }

    /// Whether a member accessed on a value declared as `receiver`, in
    /// `unit`, can be a method of the type `owner`.
    ///
    /// The value is an instance of `receiver` or of a type built on it, and
    /// the method comes from that type or from anything it is built on.
    /// Types are followed by name, so two of the same name count as one. A
    /// type that is not concrete (an interface, one this workspace does not
    /// declare) can stand for any type.
    fn dispatches(&self, candidate: DefId, receiver: &str, owner: &str) -> bool {
        // `=Type` was resolved when the files were linked.
        let (receiver, certain) = match receiver.strip_prefix('=') {
            Some(receiver) => (receiver, true),
            None => (receiver, false),
        };
        match self.known_type(candidate, receiver).filter(|_| !certain) {
            Some(true) => {}
            // A type the workspace declares nowhere and builds nothing on
            // holds none of its methods.
            Some(false) => return false,
            None if certain => {}
            None => return true,
        }
        let family = self.sources[candidate.0 as usize].facts.family;
        let static_types = self.sources[candidate.0 as usize].facts.static_types;
        let mut instances = vec![receiver];
        let mut seen: HashSet<&str> = HashSet::from([receiver]);
        while let Some(instance) = instances.pop() {
            let mut line = vec![instance];
            let mut walked: HashSet<&str> = HashSet::from([instance]);
            while let Some(name) = line.pop() {
                if name == owner {
                    return true;
                }
                match self.types.get(&(family, name.to_string())) {
                    Some(links) if links.declared && links.concrete => {
                        for parent in &links.supers {
                            if walked.insert(parent) {
                                line.push(parent);
                            }
                        }
                    }
                    // An interface, or a base that cannot be named: it may
                    // stand for any type.
                    Some(links) if links.declared => return true,
                    _ if name == super::facts::ANY_TYPE => return true,
                    // With static types, a name the workspace does not
                    // declare is a type from outside it, with no methods
                    // declared here. Elsewhere it may be a workspace type
                    // under another name.
                    _ if static_types => {}
                    _ => return true,
                }
            }
            let links = self.types.get(&(family, instance.to_string()));
            for sub in links.into_iter().flat_map(|l| &l.subs) {
                if seen.insert(sub) {
                    instances.push(sub);
                }
            }
        }
        false
    }

    /// Whether `receiver`, as `candidate` names it, is a concrete type the
    /// workspace declares: in the candidate's own unit or, where types are
    /// imported, in a unit the candidate uses. `Some(false)` when the name
    /// is certainly not a workspace type at all, `None` when it cannot be
    /// told (an interface, a type declared somewhere the candidate does
    /// not visibly use).
    fn known_type(&self, candidate: DefId, receiver: &str) -> Option<bool> {
        let source = &self.sources[candidate.0 as usize];
        let key = |unit: u32| (unit, receiver.to_string());
        if self.unit_types.get(&key(source.unit)) == Some(&true) {
            return Some(true);
        }
        if !source.facts.types_by_import {
            return None;
        }
        let index = if candidate.1 == TOP {
            source.facts.defs.len()
        } else {
            candidate.1 as usize
        };
        let mut found = false;
        for unit in source.uses[index].iter().chain(&source.imports) {
            match self.unit_types.get(&key(*unit)) {
                Some(true) => found = true,
                Some(false) => return None,
                None => {}
            }
        }
        if found {
            return Some(true);
        }
        let family = source.facts.family;
        let anywhere = self
            .types
            .get(&(family, receiver.to_string()))
            .is_some_and(|links| {
                links.declared || !links.subs.is_empty() || !links.supers.is_empty()
            });
        (!anywhere).then_some(false)
    }

    fn def(&self, id: DefId) -> &super::facts::Def {
        let facts = &self.sources[id.0 as usize].facts;
        if id.1 == TOP {
            &facts.top
        } else {
            &facts.defs[id.1 as usize]
        }
    }

    fn describe(&self, id: DefId) -> String {
        let source = &self.sources[id.0 as usize];
        if id.1 == TOP {
            return source.path.display().to_string();
        }
        let def = &source.facts.defs[id.1 as usize];
        format!("{} ({}:{})", def.name, source.path.display(), def.lines.0)
    }

    /// The chain of reasons from `id` back to the change.
    fn explain(&self, run: &Run, id: DefId) -> String {
        let mut parts = Vec::new();
        let mut current = id;
        for _ in 0..64 {
            match run.affected.get(&current) {
                Some(Why::Changed(what)) => {
                    parts.push(what.clone());
                    break;
                }
                Some(Why::Via(parent)) if *parent != NO_DEF => {
                    // The file's own top-level code adds nothing to a chain.
                    if !(parent.1 == TOP && parent.0 == current.0) {
                        parts.push(self.describe(*parent));
                    }
                    current = *parent;
                }
                _ => break,
            }
        }
        parts.dedup();
        if parts.len() > 4 {
            let last = parts.pop().unwrap_or_default();
            parts.truncate(2);
            parts.push("…".to_string());
            parts.push(last);
        }
        parts.join(" ← ")
    }

    /// The chain from the change to `id`, change first, as [`Hop`]s.
    fn chain(&self, run: &Run, id: DefId) -> Vec<Hop> {
        // From `id` back to the change.
        let mut path = vec![id];
        let mut changed = String::new();
        while path.len() < 4096 {
            match run.affected.get(path.last().unwrap_or(&id)) {
                Some(Why::Changed(what)) => {
                    changed.clone_from(what);
                    break;
                }
                Some(Why::Via(parent)) if *parent != NO_DEF => path.push(*parent),
                _ => break,
            }
        }
        path.reverse();
        let mut hops = Vec::with_capacity(path.len());
        for (position, node) in path.iter().enumerate() {
            let source = &self.sources[node.0 as usize];
            let (name, line) = if node.1 == TOP {
                (source.path.display().to_string(), 0)
            } else {
                let def = self.def(*node);
                (def.name.clone(), def.lines.0)
            };
            let edge = match position {
                0 => changed.clone(),
                _ => run
                    .kinds
                    .get(&(path[position - 1], *node))
                    .map(|kind| kind.to_string())
                    .unwrap_or_default(),
            };
            hops.push(Hop {
                node: name,
                file: source.path.clone(),
                line,
                edge,
            });
        }
        hops
    }

    fn select(&self, changes: &[Change]) -> Related {
        let mut outcomes: Vec<Outcome> = self
            .projects
            .iter()
            .map(|p| Outcome {
                analysed: Family::of_plugin(&p.plugin_name).is_some(),
                ..Outcome::default()
            })
            .collect();
        let set_full =
            |outcomes: &mut Vec<Outcome>, project: usize, blind: bool, reason: String| {
                let outcome = &mut outcomes[project];
                if outcome.full.is_none() || (blind && !outcome.blind) {
                    outcome.full = Some(reason);
                }
                outcome.blind |= blind;
            };

        let mut run = Run::new(self, false);
        // Changed sources that belong to their project's own language, with
        // the project that owns them.
        let mut own_sources: Vec<(&Change, usize)> = Vec::new();
        let mut data: Vec<(&Change, usize)> = Vec::new();

        for change in changes {
            let project = owner(self.projects, &change.path);
            let name = change
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if let Some(plugin) = lockfile_plugin(name) {
                let dir = change.path.parent().unwrap_or(Path::new(""));
                // A pnpm lockfile edit reaches only the importers it changed,
                // directly or through the packages they resolve. Anything
                // the diff cannot attribute reaches every project.
                let pnpm = (name == "pnpm-lock.yaml")
                    .then(|| {
                        let (old, new) =
                            (change.old_source.as_deref()?, change.new_source.as_deref()?);
                        Some(pnpm_lock::lock_impact(old, new))
                    })
                    .flatten();
                for (i, candidate) in self.projects.iter().enumerate() {
                    if candidate.plugin_name == plugin && candidate.relative_path.starts_with(dir) {
                        // A workspace file governs the root and the packages
                        // it lists. A project it does not list is installed
                        // on its own and cannot see the edit.
                        if name == "pnpm-workspace.yaml"
                            && !pnpm_workspace_reaches(change, candidate, dir)
                        {
                            continue;
                        }
                        let mut reason = format!("{} changed", change.path.display());
                        if let Some(pnpm_lock::LockImpact::Importers(hit)) = &pnpm {
                            let importer = candidate
                                .relative_path
                                .strip_prefix(dir)
                                .unwrap_or(Path::new(""));
                            let importer = if importer.as_os_str().is_empty() {
                                ".".to_string()
                            } else {
                                importer.to_string_lossy().replace('\\', "/")
                            };
                            match hit.get(&importer) {
                                Some(why) => {
                                    reason = format!("{} changed: {why}", change.path.display())
                                }
                                // Not an importer, or an importer the edit left
                                // alone: the lockfile resolved nothing new for it.
                                None => continue,
                            }
                        }
                        outcomes[i].changed = true;
                        outcomes[i].product = true;
                        set_full(&mut outcomes, i, true, reason);
                    }
                }
                // The lockfile's own project was judged above as an importer.
                if matches!(pnpm, Some(pnpm_lock::LockImpact::Importers(_))) {
                    continue;
                }
            }
            if let Some(p) = project {
                let relative = change
                    .path
                    .strip_prefix(&self.projects[p].relative_path)
                    .unwrap_or(&change.path);
                if relative == Path::new("aster.toml") {
                    let root = self.projects[p].relative_path.as_os_str().is_empty();
                    match config_change(change.old_source.as_deref(), change.new_source.as_deref())
                    {
                        // Nothing a test can observe, like prose.
                        ConfigChange::Unchanged => continue,
                        // Only changed targets differ: they run as written
                        // while the rest of the project keeps its selection.
                        // The workspace root config stays all-or-nothing.
                        ConfigChange::Targets(names) if !root => {
                            outcomes[p].changed = true;
                            outcomes[p].product = true;
                            for name in names {
                                let reason =
                                    format!("{} changed target {name}", change.path.display());
                                outcomes[p].changed_targets.insert(name, reason);
                            }
                            continue;
                        }
                        _ => {}
                    }
                }
                outcomes[p].changed = true;
                // Sources count through the definitions they affect; any
                // other file may be part of what the project provides.
                if !self.by_path.contains_key(&change.path) && !is_prose(&change.path) {
                    outcomes[p].product = true;
                }
                if is_trigger(&self.projects[p], relative) {
                    let reason = format!("{} changed", change.path.display());
                    set_full(&mut outcomes, p, true, reason);
                    continue;
                }
            }
            // The library root may live outside the package (`[lib] path`),
            // so the project that compiles it is not always `owner`. Mark
            // those packages full, then still seed: a crate that only names
            // the change in source, with no path edge, keeps the tests that
            // reach it. `full` is not cleared by seeding.
            if let Some(packages) = self.lib_roots.get(&change.path) {
                let reason = format!("{} is the library root", change.path.display());
                for (i, candidate) in self.projects.iter().enumerate() {
                    if candidate.plugin_name == "rust"
                        && packages.contains(&candidate.relative_path)
                    {
                        outcomes[i].changed = true;
                        outcomes[i].product = true;
                        set_full(&mut outcomes, i, true, reason.clone());
                    }
                }
            }
            let indexed = self.by_path.get(&change.path).copied();
            let plugin_family =
                project.and_then(|p| Family::of_plugin(&self.projects[p].plugin_name));
            match indexed {
                Some(file) => {
                    let before = run.affected.len();
                    run.seed(change, file);
                    if run.affected.len() > before {
                        self.seed_reflection(&mut run, change, file);
                    }
                    let family = self.sources[file as usize].facts.family;
                    match project {
                        Some(p) if plugin_family == Some(family) => own_sources.push((change, p)),
                        // A source file of another language is data to the
                        // project that holds it.
                        Some(p) if outcomes[p].analysed => data.push((change, p)),
                        _ => {}
                    }
                }
                None => {
                    if let Some(p) = project.filter(|p| outcomes[*p].analysed) {
                        data.push((change, p));
                    }
                }
            }
        }

        // Files named by string literals, wherever the naming code lives.
        let mentioned = self.seed_mentions(&mut run, changes);
        for (change, project) in data {
            if mentioned.contains(&change.path) {
                continue;
            }
            // Prose that no source names cannot change what a test sees.
            if is_prose(&change.path) {
                continue;
            }
            let reason = format!("{} is not named by any source file", change.path.display());
            set_full(&mut outcomes, project, false, reason);
        }
        run.drain();

        // A file the runner loads before every test is no test's import,
        // so a change that reaches one reaches them all.
        for (project, units) in self.preloads.iter().enumerate() {
            run.validate();
            let reached = run
                .affected
                .keys()
                .map(|id| &self.sources[id.0 as usize])
                .find(|source| {
                    units.contains(&source.unit)
                        && !source.facts.is_test_file
                        && (run.entered.contains(&source.unit) || !source.facts.loads_by_import)
                });
            if let Some(source) = reached {
                let reason = format!(
                    "{} is loaded before every test and the change reaches it",
                    source.path.display()
                );
                set_full(&mut outcomes, project, false, reason);
            }
        }

        for (_, project) in &own_sources {
            if outcomes[*project].full.is_some() {
                continue;
            }
            let dynamic = self
                .sources
                .iter()
                .filter(|s| s.project == Some(*project))
                .find_map(|s| s.facts.dynamic);
            if let Some(dynamic) = dynamic {
                let reason = format!("the project {dynamic}");
                set_full(&mut outcomes, *project, false, reason);
                continue;
            }
            // A change whose reach the index followed completely and that
            // hits no test selects nothing here: nothing can observe it.
            // The cases the index cannot follow (unindexed files, triggers,
            // preloaded files, computed loads, the dynamic check above) are
            // decided from the whole change set, not per file.
        }

        let base_product: Vec<bool> = outcomes.iter().map(|o| o.product).collect();
        self.spread(&mut run, &mut outcomes, &base_product, changes);

        Related {
            projects: self
                .projects
                .iter()
                .zip(outcomes)
                .map(|(project, outcome)| (address(project), outcome))
                .collect(),
            graph: self.graph(&run),
            files_analysed: 0,
            facts_reused: 0,
            timings: String::new(),
        }
    }

    /// Whether a source file only supports tests (`test/support`, fixtures,
    /// `__tests__` helpers): what a project provides to its dependents does
    /// not change with it.
    /// Mark the definitions that list modules at run time. They reach the
    /// changed code without naming it, from the project that holds it or
    /// from any project that depends on that one.
    fn seed_reflection(&self, run: &mut Run, change: &Change, file: u32) {
        let changed = &self.sources[file as usize];
        if changed.facts.is_test_file {
            return;
        }
        let Some(project) = changed.project else {
            return;
        };
        // What the change itself touched in the file. A lister finds the
        // same modules, exporting the same functions, unless the change
        // touches module-level code (where `use` and macros generate
        // functions), a macro, or a function of a name it looks for.
        let seeded: Vec<DefId> = run
            .affected
            .iter()
            .filter(|(id, why)| id.0 == file && matches!(why, Why::Changed(_)))
            .map(|(id, _)| *id)
            .collect();
        let shape = change.deleted
            || seeded.is_empty()
            || seeded.iter().any(|&id| {
                id.1 == TOP || {
                    let def = self.def(id);
                    def.body || def.kind == DefKind::Macro
                }
            });
        let names: Vec<String> = seeded
            .iter()
            .flat_map(|&id| {
                let def = self.def(id);
                std::iter::once(def.name.as_str())
                    .chain(def.aliases.iter().map(String::as_str))
                    // A module attribute is looked for by its bare name
                    // (`__info__(:attributes)`).
                    .map(|name| name.trim_start_matches('@').to_string())
            })
            .collect();
        // The names the removed lines belonged to: a renamed function no
        // longer has the name a lister looks for.
        let mut names = names;
        if let (Some(old), Some(spans)) = (&changed_old_facts(change, changed), &change.old_lines) {
            for def in &old.defs {
                if spans
                    .iter()
                    .any(|&(a, b)| a <= def.lines.1 && def.lines.0 <= b)
                {
                    names.push(def.name.trim_start_matches('@').to_string());
                }
            }
        }
        for (other, source) in self.sources.iter().enumerate() {
            let reaches = source.facts.family == changed.facts.family
                && source
                    .project
                    .is_some_and(|p| self.downstream[project].contains(&p));
            if !reaches {
                continue;
            }
            let looks_for = |probes: &BTreeSet<String>| names.iter().any(|n| probes.contains(n));
            if !shape
                && source.facts.family == Family::Elixir
                && source.facts.probes.as_ref().is_some_and(|p| !looks_for(p))
            {
                continue;
            }
            let defs = source.facts.defs.iter().enumerate();
            let top = std::iter::once((TOP as usize, &source.facts.top));
            for (def, how) in defs.chain(top).filter_map(|(i, d)| Some((i, d.reflects?))) {
                let why = format!("{} changed, and this {how}", change.path.display());
                run.mark((other as u32, def as u32), Why::Changed(why));
            }
        }
    }

    /// Every definition `run` marked, each with the one it was reached
    /// through.
    fn graph(&self, run: &Run) -> Vec<GraphNode> {
        // A test nothing validly reaches is not part of the graph; a helper
        // beside it may still carry the change on to another test.
        let hidden =
            |id: &DefId| run.barred.contains(id) && (id.1 == TOP || self.def(*id).is_test());
        let mut ids: Vec<DefId> = run
            .affected
            .keys()
            .copied()
            .filter(|id| !hidden(id))
            .collect();
        let line = |id: &DefId| {
            if id.1 == TOP {
                0
            } else {
                self.def(*id).lines.0
            }
        };
        ids.sort_by(|a, b| {
            let (left, right) = (&self.sources[a.0 as usize], &self.sources[b.0 as usize]);
            (&left.path, line(a), a.1).cmp(&(&right.path, line(b), b.1))
        });
        let position: HashMap<DefId, usize> =
            ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        ids.iter()
            .map(|id| {
                let source = &self.sources[id.0 as usize];
                let def = self.def(*id);
                // The nearest definition above this one that is shown.
                let mut above = *id;
                let mut steps = 0;
                let mut edge = None;
                let (changed, via) = loop {
                    steps += 1;
                    if steps > 64 {
                        break (Some("reached through hidden tests".to_string()), None);
                    }
                    match &run.affected[&above] {
                        Why::Changed(what) => break (Some(what.clone()), None),
                        Why::Via(parent) => match position.get(parent) {
                            Some(shown) => {
                                edge = run.kinds.get(&(*parent, above)).map(|k| k.to_string());
                                break (None, Some(*shown));
                            }
                            None if run.affected.contains_key(parent) => above = *parent,
                            None => break (Some("names a removed definition".to_string()), None),
                        },
                    }
                };
                let kind = match def.kind {
                    _ if id.1 == TOP => "file",
                    DefKind::Function => "function",
                    DefKind::Method => "method",
                    DefKind::Type => "type",
                    DefKind::Const => "const",
                    DefKind::Macro => "macro",
                    DefKind::Test => "test",
                };
                GraphNode {
                    file: source.path.clone(),
                    name: (id.1 != TOP).then(|| def.name.clone()),
                    kind,
                    line: line(id),
                    project: source.project.map(|p| address(&self.projects[p])),
                    test: self.is_test(*id) && !source.ghost,
                    changed,
                    via,
                    edge,
                }
            })
            .collect()
    }

    fn test_side(&self, source: &Source) -> bool {
        if source.facts.is_test_file {
            return true;
        }
        let relative = source
            .project
            .and_then(|p| {
                source
                    .path
                    .strip_prefix(&self.projects[p].relative_path)
                    .ok()
            })
            .unwrap_or(&source.path);
        let mut parts = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy());
        parts
            .next()
            .is_some_and(|first| matches!(first.as_ref(), "test" | "tests" | "spec"))
            || relative.components().any(|c| c.as_os_str() == "__tests__")
    }

    /// Derive what the affected definitions mean for each project: whether
    /// it is touched, whether its product changed, and the tests selected.
    fn collect(&self, run: &Run, outcomes: &mut [Outcome], base_product: &[bool], forced: &[bool]) {
        for (i, outcome) in outcomes.iter_mut().enumerate() {
            outcome.touched = false;
            outcome.product = base_product[i] || forced[i];
            outcome.tests.clear();
            outcome.outside.clear();
        }
        let mut ids: Vec<&DefId> = run.affected.keys().collect();
        ids.sort();
        for id in ids {
            let source = &self.sources[id.0 as usize];
            let Some(project) = source.project else {
                continue;
            };
            if source.ghost || run.barred.contains(id) {
                continue;
            }
            outcomes[project].touched = true;
            if !self.is_test(*id) {
                if !self.test_side(source) {
                    outcomes[project].product = true;
                }
                continue;
            }
            let relative = source
                .path
                .strip_prefix(&self.projects[project].relative_path)
                .unwrap_or(&source.path)
                .to_path_buf();
            // A test in another language is not something the project's
            // test runner can be narrowed to.
            let plugin_family = Family::of_plugin(&self.projects[project].plugin_name);
            let outcome = &mut outcomes[project];
            let selection = if plugin_family == Some(source.facts.family) {
                outcome.tests.entry(relative).or_default()
            } else {
                outcome.outside.entry(relative).or_default()
            };
            if id.1 == TOP {
                selection.whole = true;
            } else if self.def(*id).is_test() {
                selection.names.insert(self.def(*id).name.clone());
            }
            let reason = self.explain(run, *id);
            if !reason.is_empty() && !selection.reasons.contains(&reason) {
                selection.reasons.push(reason);
            }
            if run.ix.explain {
                let chain = self.chain(run, *id);
                if selection.chain.is_empty() || chain.len() < selection.chain.len() {
                    selection.chain = chain;
                }
            }
        }
        for outcome in outcomes.iter_mut() {
            for selection in outcome
                .tests
                .values_mut()
                .chain(outcome.outside.values_mut())
            {
                let extra = selection.reasons.len().saturating_sub(MAX_REASONS);
                selection.reasons.truncate(MAX_REASONS);
                if extra > 0 {
                    selection.reasons.push(format!("and {extra} more"));
                }
            }
        }
    }

    /// Carry changes across project edges the source graph cannot see: into
    /// and out of projects that are not analysed, across languages, and from
    /// projects that run in full for a reason that hides what changed.
    ///
    /// A dependent that declares which of its sources consume the
    /// dependency runs those and the tests that reach them instead of
    /// running in full; what they affect carries on to its own dependents.
    fn spread(
        &self,
        run: &mut Run<'a, '_>,
        outcomes: &mut [Outcome],
        base_product: &[bool],
        changes: &[Change],
    ) {
        let family = |i: usize| Family::of_plugin(&self.projects[i].plugin_name);
        // Projects the declared graph reaches from a changed project: what
        // `--dependents` would select. Opaque edges are followed inside this
        // set only; a project the source graph alone found contributes its
        // affected tests and nothing more.
        let declared: HashSet<usize> = outcomes
            .iter()
            .enumerate()
            .filter(|(_, outcome)| outcome.changed)
            .flat_map(|(i, _)| self.downstream[i].iter().copied())
            .collect();
        for &project in &declared {
            outcomes[project].declared = true;
        }
        for (i, outcome) in outcomes.iter_mut().enumerate() {
            outcome.full_own = outcome.full.is_some();
            outcome.has_sources = self
                .sources
                .iter()
                .any(|s| s.project == Some(i) && !s.ghost);
        }
        let mut forced = vec![false; outcomes.len()];
        let mut handled: HashSet<(usize, usize)> = HashSet::new();
        loop {
            run.validate();
            self.collect(run, outcomes, base_product, &forced);
            let mut updates: Vec<(usize, usize, String, String)> = Vec::new();
            for (dependency, outcome) in outcomes.iter().enumerate() {
                // A project whose tests alone are affected builds and
                // behaves as before; nothing downstream can tell.
                if !outcome.affected() || !outcome.declared || !outcome.product {
                    continue;
                }
                let opaque = outcome.blind || !outcome.analysed;
                let name = address(&self.projects[dependency]);
                for &dependent in &self.dependents[dependency] {
                    if dependent == dependency
                        || outcomes[dependent].full_via.contains(&name)
                        || handled.contains(&(dependent, dependency))
                    {
                        continue;
                    }
                    let reason = if opaque {
                        format!("depends on {name}, whose change is not analysed")
                    } else if family(dependent) != family(dependency) {
                        // Sources in the dependency's language that build
                        // on its code are followed like any others, even
                        // when their project is marked as another language.
                        if self.follows_natively(dependent, dependency) {
                            continue;
                        }
                        format!("depends on {name}, which is in another language")
                    } else if !self.imports.contains(&(dependent, dependency)) {
                        // A declared dependency with no import behind it is
                        // on something other than source: a built artifact,
                        // a binary the tests run.
                        format!("depends on {name} without importing it")
                    } else {
                        continue;
                    };
                    updates.push((dependent, dependency, name.clone(), reason));
                }
            }
            if updates.is_empty() {
                break;
            }
            for (dependent, dependency, name, mut reason) in updates {
                handled.insert((dependent, dependency));
                if outcomes[dependent].full.is_none() {
                    match self.consumer_seeds(dependent, dependency, &outcomes[dependency], changes)
                    {
                        Ok((seeds, note)) => {
                            for (id, why) in seeds {
                                run.mark(id, Why::Changed(why));
                            }
                            outcomes[dependent]
                                .narrowed
                                .push(format!("{reason}; {note}"));
                            continue;
                        }
                        Err(missing) => reason.push_str(&missing),
                    }
                }
                let outcome = &mut outcomes[dependent];
                outcome.full_via.insert(name);
                forced[dependent] = true;
                if !outcome.blind {
                    outcome.full = Some(reason);
                    outcome.blind = true;
                }
            }
            run.drain();
        }
    }

    /// Whether the source graph explains how `dependent` uses a dependency
    /// in another language: its tests are all in the dependency's language
    /// and build on the dependency's code, it declares no `[consumes]`
    /// entry for it, and nothing in it names a path inside it. Tests in a
    /// second language, or a path, mean the dependency is also used as
    /// something built or launched.
    fn follows_natively(&self, dependent: usize, dependency: usize) -> bool {
        let family = Family::of_plugin(&self.projects[dependency].plugin_name);
        let mut tests = self
            .sources
            .iter()
            .filter(|s| s.project == Some(dependent) && !s.ghost && s.facts.is_test_file)
            .peekable();
        self.native_imports.contains(&(dependent, dependency))
            && !self.consumes[dependent].contains_key(&dependency)
            && tests.peek().is_some()
            && tests.all(|s| Some(s.facts.family) == family)
            && self.naming_defs(dependent, dependency).is_empty()
    }

    /// The definitions of `dependent` that consume `dependency`, as far as
    /// its `[consumes]` entry and the sources show, with a note saying how
    /// they were found. `Err` carries the reason there is no usable
    /// evidence, to append to why the project runs in full.
    #[allow(clippy::type_complexity)]
    fn consumer_seeds(
        &self,
        dependent: usize,
        dependency: usize,
        upstream: &Outcome,
        changes: &[Change],
    ) -> Result<(Vec<(DefId, String)>, String), String> {
        let name = address(&self.projects[dependency]);
        let state = if upstream.changed {
            "changed"
        } else {
            "is affected"
        };
        let Some(entry) = self.consumes[dependent].get(&dependency) else {
            let named = self.naming_defs(dependent, dependency).len();
            return Err(if named > 0 {
                format!(
                    "; {named} definition(s) of the project name a path in {name}; \
                     `[consumes.\"{name}\"] infer = true` in its aster.toml runs only those"
                )
            } else {
                String::new()
            });
        };
        let mut seeds: Vec<(DefId, String)> = Vec::new();
        let mut how = Vec::new();
        // Definitions naming the dependency that no change reaches.
        let mut uncovered = 0;
        if let Some(patterns) = &entry.files {
            let dir = &self.projects[dependent].relative_path;
            for pattern in patterns {
                let (base, glob) = match pattern.strip_prefix("//") {
                    Some(rest) => (PathBuf::new(), rest),
                    None => (dir.clone(), pattern.as_str()),
                };
                let Ok(glob) = globset::Glob::new(glob) else {
                    continue;
                };
                let matcher = glob.compile_matcher();
                let mut matched = false;
                for (f, source) in self.sources.iter().enumerate() {
                    if source.ghost {
                        continue;
                    }
                    let Ok(relative) = source.path.strip_prefix(&base) else {
                        continue;
                    };
                    if matcher.is_match(relative) {
                        matched = true;
                        seeds.push((
                            (f as u32, TOP),
                            format!(
                                "aster.toml declares {} to consume {name}",
                                source.path.display()
                            ),
                        ));
                    }
                }
                if !matched {
                    return Err(format!(
                        "; `[consumes.\"{name}\"]` lists {pattern}, which matches no source file"
                    ));
                }
            }
            how.push(format!("{} declared source file(s)", seeds.len()));
        }
        if entry.infer {
            let named = self.naming_defs(dependent, dependency);
            // A definition names a path, so it consumes the dependency
            // only when a change equals or lies beneath that path, as with
            // `aster: reads`. When the dependency changed only through its
            // own dependencies, no file of it says which paths matter.
            let dependency_dir = &self.projects[dependency].relative_path;
            let changed_here: Vec<&Path> = changes
                .iter()
                .map(|c| c.path.as_path())
                .filter(|p| p.starts_with(dependency_dir))
                .collect();
            let precise = upstream.changed && !changed_here.is_empty();
            let total = named.len();
            let named: Vec<(DefId, PathBuf)> = named
                .into_iter()
                .filter_map(|(id, paths)| {
                    if !precise {
                        return paths.into_iter().next().map(|p| (id, p));
                    }
                    paths
                        .into_iter()
                        .find(|path| changed_here.iter().any(|c| c.starts_with(path)))
                        .map(|p| (id, p))
                })
                .collect();
            uncovered = total - named.len();
            how.push(format!(
                "{} definition(s) naming a path in {name}",
                named.len()
            ));
            for (id, path) in named {
                seeds.push((
                    id,
                    format!("names {} in {name}, which {state}", path.display()),
                ));
            }
        }
        if seeds.is_empty() {
            if uncovered > 0 {
                return Ok((
                    seeds,
                    format!(
                        "no change in {name} is at a path the {uncovered} definition(s) naming \
                         one in it read"
                    ),
                ));
            }
            if entry.files.is_some() && !entry.infer {
                return Ok((
                    seeds,
                    format!("aster.toml declares that no source consumes {name}"),
                ));
            }
            return Err(format!(
                "; no definition of the project names a path in {name}"
            ));
        }
        // Evidence nothing tests is not understood.
        let mut probe = Run::new(self, false);
        for (id, why) in &seeds {
            probe.mark(*id, Why::Changed(why.clone()));
        }
        probe.drain();
        if !probe.reaches_test() {
            return Err(format!("; the sources that consume {name} reach no test"));
        }
        Ok((
            seeds,
            format!("runs the tests reaching {}", how.join(" and ")),
        ))
    }

    /// Definitions of `dependent` whose string literals name a path that
    /// `dependency` owns, with every such path.
    fn naming_defs(&self, dependent: usize, dependency: usize) -> Vec<(DefId, Vec<PathBuf>)> {
        let target = &self.projects[dependency].relative_path;
        if target.as_os_str().is_empty() {
            return Vec::new();
        }
        let project_dir = &self.projects[dependent].relative_path;
        let mut found = Vec::new();
        for (f, source) in self.sources.iter().enumerate() {
            if source.project != Some(dependent) || source.ghost {
                continue;
            }
            let file_dir = source.path.parent().unwrap_or(Path::new(""));
            let defs = source
                .facts
                .defs
                .iter()
                .enumerate()
                .map(|(d, def)| ((f as u32, d as u32), def))
                .chain(std::iter::once(((f as u32, TOP), &source.facts.top)));
            for (id, def) in defs {
                let mut paths: Vec<PathBuf> = Vec::new();
                for string in &def.strings {
                    for path in consumers::named_paths(string, file_dir, project_dir) {
                        if owner(self.projects, &path) == Some(dependency) && !paths.contains(&path)
                        {
                            paths.push(path);
                        }
                    }
                }
                for pattern in &def.reads {
                    let path = annotations::literal_prefix(pattern);
                    if owner(self.projects, &path) == Some(dependency) && !paths.contains(&path) {
                        paths.push(path);
                    }
                }
                if !paths.is_empty() {
                    found.push((id, paths));
                }
            }
        }
        found
    }

    /// Seed the definitions whose string literals name a changed file.
    /// Returns the changed files something names.
    fn seed_mentions(&self, run: &mut Run, changes: &[Change]) -> HashSet<PathBuf> {
        // A source file in its own project's language is followed by
        // reference; only code in another language can depend on it by path.
        let native = |change: &Change| {
            self.by_path.get(&change.path).and_then(|&file| {
                let family = self.sources[file as usize].facts.family;
                owner(self.projects, &change.path)
                    .is_none_or(|p| {
                        Family::of_plugin(&self.projects[p].plugin_name) == Some(family)
                    })
                    .then_some(family)
            })
        };
        let mut by_name: HashMap<&str, Vec<&Change>> = HashMap::new();
        // Directories inside a project that hold a changed file. A
        // directory that holds a whole project names the project, not files
        // to read.
        let mut beneath: HashMap<&Path, Vec<&Change>> = HashMap::new();
        for change in changes {
            if let Some(name) = change.path.file_name().and_then(|n| n.to_str()) {
                by_name.entry(name).or_default().push(change);
            }
            // A document counts where a source names the file itself: a
            // directory of them is named far more often than it is read.
            let dirs = change.path.ancestors().skip(1);
            for dir in dirs.take_while(|_| !is_document(&change.path)) {
                if dir.as_os_str().is_empty()
                    || self
                        .projects
                        .iter()
                        .any(|p| p.relative_path.starts_with(dir))
                {
                    break;
                }
                beneath.entry(dir).or_default().push(change);
            }
        }
        let dir_names: HashSet<&str> = beneath
            .keys()
            .filter_map(|dir| dir.file_name().and_then(|n| n.to_str()))
            .collect();
        let mut mentioned = HashSet::new();
        if by_name.is_empty() {
            return mentioned;
        }
        for (f, source) in self.sources.iter().enumerate() {
            if source.ghost {
                continue;
            }
            let defs = source
                .facts
                .defs
                .iter()
                .enumerate()
                .map(|(d, def)| ((f as u32, d as u32), def))
                .chain(std::iter::once(((f as u32, TOP), &source.facts.top)));
            for (id, def) in defs {
                // Paths the definition declares it reads, in a comment.
                for pattern in &def.reads {
                    let rule = (id.1 == TOP)
                        .then(|| self.read_rules.get(&(id.0, pattern.clone())))
                        .flatten();
                    for change in changes {
                        if annotations::covers(pattern, &change.path) {
                            // Only the project's own code says how the
                            // project itself reads the file; a reader
                            // elsewhere leaves that project's full run.
                            if source.project == owner(self.projects, &change.path) {
                                mentioned.insert(change.path.clone());
                            }
                            let why = match rule {
                                Some(reason) => format!(
                                    "{} changed ([[affected.related.reads]]: {reason})",
                                    change.path.display()
                                ),
                                None => format!("{} changed", change.path.display()),
                            };
                            run.mark(id, Why::Changed(why));
                        }
                    }
                }
                for string in &def.strings {
                    for token in string.split(|c: char| {
                        !(c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '@' | '+' | '-'))
                    }) {
                        let token = token.trim_end_matches('/');
                        let name = token.rsplit('/').next().unwrap_or(token);
                        let files = by_name.get(name);
                        if files.is_none() && !dir_names.contains(name) {
                            continue;
                        }
                        let named: Vec<&str> = token
                            .split('/')
                            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                            .collect();
                        // A test runs in the workspace, so a path it names
                        // is a path here; other code names paths where it is
                        // deployed. What the test loads by the name it uses
                        // by reference, not as a file to read.
                        let reads = (source.facts.is_test_file || def.in_test)
                            && named.len() >= 2
                            && !token.starts_with('/')
                            && !def.loaded.contains(string);
                        let places = if reads {
                            self.places(source, token, &named)
                        } else {
                            Vec::new()
                        };
                        // A directory named by path: whatever is read from
                        // it, a change beneath it may be what is read.
                        for dir in &places {
                            for change in beneath.get(dir.as_path()).into_iter().flatten() {
                                // Only the project's own code says how the
                                // project itself reads the file.
                                if source.project == owner(self.projects, &change.path) {
                                    mentioned.insert(change.path.clone());
                                }
                                run.mark(
                                    id,
                                    Why::Changed(format!("{} changed", change.path.display())),
                                );
                            }
                        }
                        for change in files.into_iter().flatten() {
                            let actual: Vec<_> = change
                                .path
                                .components()
                                .map(|c| c.as_os_str().to_string_lossy())
                                .collect();
                            // Reading a source file as data takes a path, not
                            // a bare file name.
                            let own_family = native(change);
                            if own_family.is_some() && named.len() < 2 {
                                continue;
                            }
                            // Code of the same language is followed by
                            // reference; it reads a source file as data only
                            // where the path it names is that file's.
                            if own_family == Some(source.facts.family) {
                                if change.path != source.path && places.contains(&change.path) {
                                    run.mark(
                                        id,
                                        Why::Changed(format!("{} changed", change.path.display())),
                                    );
                                }
                                continue;
                            }
                            // A bare file name only means the file beside
                            // the code; other projects name it by path.
                            if named.len() < 2
                                && source.project != owner(self.projects, &change.path)
                            {
                                continue;
                            }
                            // A relative path names a file where it resolves:
                            // from the workspace root, the project or the
                            // file's directory. Only a suffix of the file's
                            // path beyond that is a guess, and it stays inside
                            // the project, its dependencies and unowned files.
                            let resolves = named.len() >= 2
                                && self.places(source, token, &named).contains(&change.path);
                            let matches = resolves
                                || (self.may_name_by_suffix(source, &change.path)
                                    && named.len() <= actual.len()
                                    && named
                                        .iter()
                                        .rev()
                                        .zip(actual.iter().rev())
                                        .all(|(a, b)| *a == b.as_ref()));
                            if matches {
                                mentioned.insert(change.path.clone());
                                run.mark(
                                    id,
                                    Why::Changed(format!("{} changed", change.path.display())),
                                );
                            }
                        }
                    }
                }
            }
        }
        // Conventions that tie a data file to tests without naming it.
        for change in by_name.values().flatten() {
            if native(change).is_some() {
                continue;
            }
            let parts: Vec<String> = change
                .path
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let why = || Why::Changed(format!("{} changed", change.path.display()));
            if let Some(at) = parts.iter().position(|p| p == "testdata") {
                let dir: PathBuf = parts[..at].iter().collect();
                for (f, source) in self.sources.iter().enumerate() {
                    if source.facts.family == Family::Go
                        && source.facts.is_test_file
                        && source.path.parent() == Some(dir.as_path())
                    {
                        mentioned.insert(change.path.clone());
                        run.mark((f as u32, TOP), why());
                    }
                }
            }
            // Files a Go declaration embeds.
            for (f, source) in self.sources.iter().enumerate() {
                let Some(relative) = source
                    .path
                    .parent()
                    .and_then(|dir| change.path.strip_prefix(dir).ok())
                else {
                    continue;
                };
                for (pattern, owner) in &source.facts.embeds {
                    let Ok(glob) = globset::GlobBuilder::new(pattern)
                        .literal_separator(true)
                        .build()
                    else {
                        continue;
                    };
                    let matcher = glob.compile_matcher();
                    // A pattern names a file, or a directory embedded whole.
                    if relative
                        .ancestors()
                        .any(|prefix| !prefix.as_os_str().is_empty() && matcher.is_match(prefix))
                    {
                        mentioned.insert(change.path.clone());
                        let def = match owner {
                            super::facts::Owner::Def(d) => *d as u32,
                            super::facts::Owner::Top => TOP,
                        };
                        run.mark((f as u32, def), why());
                    }
                }
            }
            if let Some(at) = parts.iter().position(|p| p == "__snapshots__") {
                let test = parts.last().and_then(|name| name.strip_suffix(".snap"));
                if let (Some(test), true) = (test, at + 2 == parts.len()) {
                    let path: PathBuf = parts[..at].iter().collect::<PathBuf>().join(test);
                    if let Some(&f) = self.by_path.get(&path) {
                        mentioned.insert(change.path.clone());
                        run.mark((f, TOP), why());
                    }
                }
            }
        }
        mentioned
    }
}

impl Index<'_> {
    /// Whether a path literal in `source` may name `file` by a suffix of its
    /// path alone. The literal then names no base it resolves from, so it
    /// can only be about a file the code can see: one of its own project, of
    /// a project it depends on (directly or not), or outside every project.
    fn may_name_by_suffix(&self, source: &Source, file: &Path) -> bool {
        let (Some(from), Some(to)) = (source.project, owner(self.projects, file)) else {
            return true;
        };
        if from == to {
            return true;
        }
        // `from` depends on `to` when it is among `to`'s transitive dependents.
        let mut seen = HashSet::from([to]);
        let mut queue = vec![to];
        while let Some(project) = queue.pop() {
            for &dependent in &self.dependents[project] {
                if dependent == from {
                    return true;
                }
                if seen.insert(dependent) {
                    queue.push(dependent);
                }
            }
        }
        false
    }

    /// The workspace paths `token` can mean in the test file `source`: from
    /// the workspace root or the project root, where tests run, or from the
    /// file's own directory when it is written relative (`../data`).
    fn places(&self, source: &Source, token: &str, named: &[&str]) -> Vec<PathBuf> {
        let project = source
            .project
            .map(|p| self.projects[p].relative_path.as_path())
            .filter(|root| !root.as_os_str().is_empty());
        let relative = token.split('/').any(|s| s == "." || s == "..");
        let mut places: Vec<PathBuf> = Vec::new();
        if !relative {
            places.push(named.iter().collect());
        }
        let beside = source.path.parent().filter(|_| relative);
        for base in [project, beside].into_iter().flatten() {
            let mut path = base.to_path_buf();
            let mut inside = true;
            for segment in token.split('/') {
                match segment {
                    "" | "." => {}
                    ".." => inside &= path.pop(),
                    segment => path.push(segment),
                }
            }
            if inside && !places.contains(&path) {
                places.push(path);
            }
        }
        places
    }
}

fn ordered_owned(by_path: &HashMap<PathBuf, u32>) -> Vec<PathBuf> {
    let mut ordered: Vec<(&PathBuf, &u32)> = by_path.iter().collect();
    ordered.sort_by_key(|(_, index)| **index);
    ordered.into_iter().map(|(path, _)| path.clone()).collect()
}

impl<'a, 'b> Run<'a, 'b> {
    fn new(ix: &'b Index<'a>, stop_at_test: bool) -> Self {
        Run {
            ix,
            affected: HashMap::new(),
            queue: VecDeque::new(),
            symbols_seen: HashSet::new(),
            users_seen: HashSet::new(),
            stop_at_test,
            hit_test: false,
            out: HashMap::new(),
            roots: Vec::new(),
            free: HashSet::new(),
            seeding: None,
            seeded: HashSet::new(),
            barred: HashSet::new(),
            covered: HashSet::new(),
            entered: HashSet::new(),
            validated: None,
            closures: HashMap::new(),
            edges: 0,
            kinds: HashMap::new(),
            label: None,
        }
    }

    /// Whether what `unit` uses, however indirectly, includes one of
    /// `units`.
    fn leads_to(&mut self, unit: u32, units: &[u32]) -> bool {
        let ix = self.ix;
        let closure = self.closures.entry(unit).or_insert_with(|| {
            let mut seen: HashSet<u32> = HashSet::from([unit]);
            let mut stack = vec![unit];
            while let Some(next) = stack.pop() {
                for used in &ix.unit_uses[next as usize] {
                    if seen.insert(*used) {
                        stack.push(*used);
                    }
                }
            }
            seen
        });
        units.iter().any(|unit| closure.contains(unit))
    }

    fn edge(&mut self, from: DefId, to: DefId) {
        self.out.entry(from).or_default().push(to);
        self.edges += 1;
    }

    fn unit_of(&self, node: DefId) -> u32 {
        if node.0 == USERS {
            node.1 / 2
        } else {
            self.ix.sources[node.0 as usize].unit
        }
    }

    /// Work out which reached tests can run changed code.
    ///
    /// Where code runs only once imported, a test's process holds its
    /// file's imports and nothing else. A chain from the change to the test
    /// is real only if every definition on it is in a file the test loads,
    /// whatever names the definitions share. Tests reached only by other
    /// chains are barred, and a changed file counts as covered when such a
    /// chain leads from it to a test.
    fn validate(&mut self) {
        let stamp = (self.edges, self.roots.len());
        if self.validated == Some(stamp) {
            return;
        }
        self.validated = Some(stamp);
        self.barred.clear();
        self.covered.clear();
        self.entered.clear();
        let ix = self.ix;
        // Where a process starts: a test file, or a file the runner loads
        // before every test.
        let preloaded = |unit: u32| ix.preloads.iter().any(|units| units.contains(&unit));
        let mut entries: BTreeMap<u32, Vec<DefId>> = BTreeMap::new();
        for id in self.affected.keys() {
            let source = &ix.sources[id.0 as usize];
            let starts = ix.is_test(*id) || preloaded(source.unit);
            if starts && !source.ghost && source.facts.loads_by_import {
                entries.entry(source.unit).or_default().push(*id);
            }
        }
        if entries.is_empty() {
            return;
        }
        // The graph as arrays: this runs once for every file that holds a
        // reached test.
        let mut number: HashMap<DefId, u32> = HashMap::new();
        let mut nodes: Vec<DefId> = Vec::new();
        let mut index = |node: DefId, nodes: &mut Vec<DefId>| -> u32 {
            *number.entry(node).or_insert_with(|| {
                nodes.push(node);
                (nodes.len() - 1) as u32
            })
        };
        for id in self.affected.keys() {
            index(*id, &mut nodes);
        }
        let mut edges: Vec<(u32, u32)> = Vec::new();
        for (from, users) in &self.out {
            let known = |node: &DefId| node.0 == USERS || self.affected.contains_key(node);
            if !known(from) {
                continue;
            }
            let from = index(*from, &mut nodes);
            for user in users.iter().filter(|user| known(user)) {
                edges.push((from, index(*user, &mut nodes)));
            }
        }
        let count = nodes.len();
        let mut out: Vec<Vec<u32>> = vec![Vec::new(); count];
        let mut back: Vec<Vec<u32>> = vec![Vec::new(); count];
        for (from, user) in edges {
            out[from as usize].push(user);
            back[user as usize].push(from);
        }
        let unit: Vec<u32> = nodes.iter().map(|node| self.unit_of(*node)).collect();
        let free: Vec<bool> = nodes.iter().map(|node| self.free.contains(node)).collect();
        // A method of an `impl` is at hand wherever its type or its trait
        // is, whichever file the `impl` is in.
        let attached: Vec<&[u32]> = nodes
            .iter()
            .map(|node| match node {
                (USERS, _) | (_, TOP) => &[][..],
                (file, def) => ix.sources[*file as usize].via[*def as usize].as_slice(),
            })
            .collect();
        let roots: Vec<(u32, Option<u32>)> = self
            .roots
            .iter()
            .filter_map(|(root, file)| Some((*number.get(root)?, *file)))
            .collect();

        let mut loads = vec![false; ix.unit_uses.len()];
        let mut loaded: Vec<u32> = Vec::new();
        // Marks of the walk for the entry being checked: reached forwards,
        // then seen backwards.
        let mut reached = vec![0u32; count];
        let mut seen = vec![0u32; count];
        let mut parent = vec![u32::MAX; count];
        let mut round = 0u32;
        let mut rewrites: Vec<(DefId, DefId)> = Vec::new();
        for (entry, tests) in entries {
            round += 1;
            for unit in loaded.drain(..) {
                loads[unit as usize] = false;
            }
            loads[entry as usize] = true;
            loaded.push(entry);
            let mut next = 0;
            while next < loaded.len() {
                for used in &ix.unit_uses[loaded[next] as usize] {
                    if !loads[*used as usize] {
                        loads[*used as usize] = true;
                        loaded.push(*used);
                    }
                }
                next += 1;
            }
            // A test that loads something that cannot be followed may
            // load anything.
            let anything = loaded.iter().any(|unit| ix.unit_opaque[*unit as usize]);
            let open = |node: u32| {
                let node = node as usize;
                anything
                    || free[node]
                    || loads[unit[node] as usize]
                    || attached[node].iter().any(|unit| loads[*unit as usize])
            };
            // Forwards from the change, through loaded code only.
            let mut stack: Vec<u32> = Vec::new();
            for (root, _) in &roots {
                if reached[*root as usize] != round && open(*root) {
                    reached[*root as usize] = round;
                    parent[*root as usize] = u32::MAX;
                    stack.push(*root);
                }
            }
            while let Some(node) = stack.pop() {
                for user in &out[node as usize] {
                    if reached[*user as usize] != round && open(*user) {
                        reached[*user as usize] = round;
                        parent[*user as usize] = node;
                        stack.push(*user);
                    }
                }
            }
            // Backwards from the tests it reached, to the files that count.
            for test in tests {
                let is_test = ix.is_test(test);
                let node = number[&test];
                if reached[node as usize] != round {
                    if is_test {
                        self.barred.insert(test);
                    }
                    continue;
                }
                if !is_test {
                    self.entered.insert(entry);
                    continue;
                }
                if seen[node as usize] != round {
                    seen[node as usize] = round;
                    stack.push(node);
                }
                // Explain the test by the chain that holds.
                let mut via = parent[node as usize];
                while via != u32::MAX && nodes[via as usize].0 == USERS {
                    via = parent[via as usize];
                }
                // Only a test itself: nothing is reached through one, so
                // the chains stay free of loops.
                if via != u32::MAX && test.1 != TOP && ix.def(test).is_test() {
                    rewrites.push((test, nodes[via as usize]));
                }
            }
            while let Some(node) = stack.pop() {
                for from in &back[node as usize] {
                    if reached[*from as usize] == round && seen[*from as usize] != round {
                        seen[*from as usize] = round;
                        stack.push(*from);
                    }
                }
            }
            for (root, file) in &roots {
                if let (true, Some(file)) = (seen[*root as usize] == round, file) {
                    self.covered.insert(*file);
                }
            }
        }
        for (test, via) in rewrites {
            if let Some(Why::Via(_)) = self.affected.get(&test) {
                self.affected.insert(test, Why::Via(via));
            }
        }
    }

    /// Whether the run reached a test that can run what it started from.
    fn reaches_test(&mut self) -> bool {
        self.validate();
        self.affected.keys().any(|id| {
            let source = &self.ix.sources[id.0 as usize];
            self.ix.is_test(*id) && !source.ghost && !self.barred.contains(id)
        })
    }

    /// Say how the reaches marked from here on come about. Costs nothing
    /// unless the run explains.
    fn because(&mut self, label: impl FnOnce() -> String) {
        if self.ix.explain {
            self.label = Some(label().into());
        }
    }

    fn mark(&mut self, id: DefId, why: Why) {
        if let Why::Via(from) = &why {
            if self.ix.stops(*from, id) {
                return;
            }
        }
        match &why {
            Why::Via(from) if *from != NO_DEF => {
                if let Some(label) = &self.label {
                    self.kinds
                        .entry((*from, id))
                        .or_insert_with(|| label.clone());
                }
                self.edge(*from, id)
            }
            _ => {
                self.roots.push((id, self.seeding));
                self.seeded.extend(self.seeding);
            }
        }
        if self.affected.contains_key(&id) {
            return;
        }
        let source = &self.ix.sources[id.0 as usize];
        if self.ix.is_test(id) && !source.ghost {
            self.hit_test = true;
        }
        self.affected.insert(id, why);
        self.queue.push_back(id);
    }

    /// Seed the definitions `change` touches in `file`.
    fn seed(&mut self, change: &Change, file: u32) {
        self.seeding = Some(file);
        self.seed_lines(change, file);
        self.seeding = None;
    }

    fn seed_lines(&mut self, change: &Change, file: u32) {
        let ix = self.ix;
        let source = &ix.sources[file as usize];
        let facts = &source.facts;
        let changed = |lines: &Option<Vec<(usize, usize)>>| {
            Why::Changed(format!("{}{} changed", change.path.display(), spans(lines)))
        };
        let whole = change.deleted || change.new_lines.is_none() || facts.parse_error;
        if whole {
            self.mark((file, TOP), changed(&None));
            return;
        }
        for &(start, end) in change.new_lines.iter().flatten() {
            for line in start..=end {
                let span = Some(vec![(line, line)]);
                match facts.class_of(line) {
                    LineClass::Inert => {}
                    LineClass::Top => self.mark((file, TOP), changed(&span)),
                    // `class_of` keeps one definition. A line can hold two,
                    // and each of them changed. A comment classified as a
                    // definition whose span does not contain it stays that
                    // definition.
                    LineClass::Def(def) => {
                        for id in facts.seeded_defs(line, def) {
                            self.mark((file, id), changed(&span));
                        }
                    }
                    LineClass::Import(import) => {
                        self.seed_import(file, &facts.imports[import as usize], changed(&span));
                    }
                }
            }
        }
        // Lines the change removed, read against the old file.
        let Some(old_lines) = change.old_lines.as_ref().filter(|l| !l.is_empty()) else {
            return;
        };
        let Some(old) = change
            .old_source
            .as_ref()
            .map(|old| extract(facts.family, &change.path, old))
        else {
            self.mark((file, TOP), changed(&None));
            return;
        };
        for &(start, end) in old_lines {
            for line in start..=end {
                match old.class_of(line) {
                    LineClass::Inert => {}
                    LineClass::Top => self.mark((file, TOP), changed(&None)),
                    LineClass::Import(import) => {
                        self.seed_import(file, &old.imports[import as usize], changed(&None));
                    }
                    LineClass::Def(def) => {
                        // The sibling `class_of` dropped is gone with this
                        // line too. A comment classified as a definition
                        // outside that span is still that definition.
                        for id in old.seeded_defs(line, def) {
                            let removed = &old.defs[id as usize];
                            let mut survives = false;
                            // Two types may each have a method of the name. A
                            // message clause is told from its siblings by the
                            // tag it accepts, when one of them still has it.
                            let same = |current: &super::facts::Def| {
                                current.name == removed.name && current.owner == removed.owner
                            };
                            let kept_tag = removed.accepts.is_some()
                                && facts
                                    .defs
                                    .iter()
                                    .any(|c| same(c) && c.accepts == removed.accepts);
                            for (d, current) in facts.defs.iter().enumerate() {
                                if same(current)
                                    && (!kept_tag || current.accepts == removed.accepts)
                                {
                                    survives = true;
                                    self.mark((file, d as u32), changed(&None));
                                }
                            }
                            if !survives {
                                // The definition is gone; whoever still names
                                // it is affected.
                                let member = (removed.kind == DefKind::Method)
                                    .then_some(removed.owner.as_deref());
                                self.symbol(source.unit, &removed.name, member, NO_DEF, file);
                                if removed.callback || removed.kind == DefKind::Macro {
                                    self.users(source.unit, NO_DEF);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Seed the definitions of `file` that use what a changed import
    /// brings in. An import nothing uses is there for its side effects, so
    /// it counts as file-level code.
    fn seed_import(&mut self, file: u32, import: &super::facts::ImportLine, why: Why) {
        if import.structural {
            return;
        }
        let ix = self.ix;
        let facts = &ix.sources[file as usize].facts;
        let uses = |def: &super::facts::Def| {
            import.names.iter().any(|name| def.refs.contains(name))
                || import.specs.iter().any(|spec| def.uses.contains(spec))
        };
        let mut users: Vec<u32> = facts
            .defs
            .iter()
            .enumerate()
            .filter(|(_, def)| uses(def))
            .map(|(d, _)| d as u32)
            .collect();
        if users.is_empty() || uses(&facts.top) {
            users = vec![TOP];
        }
        for def in users {
            self.mark((file, def), why.clone());
        }
    }

    fn drain(&mut self) {
        while let Some(id) = self.queue.pop_front() {
            if self.stop_at_test && self.hit_test {
                self.queue.clear();
                return;
            }
            let ix = self.ix;
            let source = &ix.sources[id.0 as usize];
            if id.1 == TOP {
                self.because(|| {
                    "code outside any definition may run in each of its file's definitions"
                        .to_string()
                });
                for d in 0..source.facts.defs.len() {
                    self.mark((id.0, d as u32), Why::Via(id));
                }
                self.users(source.unit, id);
                continue;
            }
            let def = &source.facts.defs[id.1 as usize];
            if def.attribute {
                // A module attribute reaches what reads it. Read by nothing
                // in the module's code, or named as one a library reads, it
                // is read at compile time by a macro: code of the whole file.
                let library = ix
                    .compile_attributes
                    .contains(def.name.trim_start_matches('@'));
                if library || !self.symbol(source.unit, &def.name, None, id, id.0) {
                    self.because(|| "a macro may read the module attribute".to_string());
                    // The body of the module it is in: the innermost
                    // module body around it, or the file's top.
                    let (first, last) = def.lines;
                    let body = source
                        .facts
                        .defs
                        .iter()
                        .enumerate()
                        .filter(|(_, d)| d.body && d.lines.0 <= first && last <= d.lines.1)
                        .min_by_key(|(_, d)| d.lines.1 - d.lines.0)
                        .map_or(TOP, |(d, _)| d as u32);
                    self.mark((id.0, body), Why::Via(id));
                }
                continue;
            }
            if def.body {
                // A module body that shares its file: it runs in each
                // definition of the module, and what names the module
                // reaches it.
                self.because(|| {
                    "code of a module body may run in each of the module's definitions".to_string()
                });
                let (first, last) = def.lines;
                for (d, inner) in source.facts.defs.iter().enumerate() {
                    if d as u32 != id.1 && first <= inner.lines.0 && inner.lines.1 <= last {
                        self.mark((id.0, d as u32), Why::Via(id));
                    }
                }
                self.module_users(source.unit, id, &def.name);
                continue;
            }
            if let Some(route) = &def.route {
                // A route is reached by requests for its path. When no code
                // names the path, anything that goes through the router
                // may reach it.
                if !self.requests(route, id) {
                    self.users(source.unit, id);
                }
                continue;
            }
            let member = (def.kind == DefKind::Method).then_some(def.owner.as_deref());
            let mut referenced = self.symbol(source.unit, &def.name, member, id, id.0);
            if def.kind == DefKind::Macro && source.facts.macros_by_name {
                // In scope by its bare name, wherever that is.
                let used_as = format!("{}!", def.name);
                referenced |= self.symbol(source.unit, &used_as, Some(None), id, id.0);
            }
            for alias in &def.aliases {
                referenced |= self.symbol(source.unit, alias, member, id, id.0);
            }
            // A dynamic loader holds the module object, so any member is
            // reachable even when another file already names this one.
            self.dynamic_users(source.unit, id);
            // Nothing names it, so something reaches it another way: a
            // framework callback, a macro expansion, reflection.
            // A function that is itself the edit keeps this rule, so that a
            // change nothing calls still selects its module's users rather
            // than reaching no test. One that only calls what changed, and
            // that nothing calls, runs in no test.
            let edited = matches!(self.affected.get(&id), Some(Why::Changed(_)));
            let dead = source.facts.unnamed_is_dead
                && source.facts.uses.iter().all(|m| ix.inert_uses.contains(m))
                && !edited;
            let unnamed = !referenced && !def.is_test() && !ix.is_test(id) && !dead;
            // A function of an implementation is reached by calls to the
            // protocol's function of that name, not by every user of the
            // type it is for. Where nothing calls the protocol that way, or
            // the protocol is not in the workspace, it keeps the wider rule.
            let mut dispatched = false;
            if def.callback {
                for unit in &source.protocol[id.1 as usize] {
                    dispatched |= self.symbol(*unit, &def.name, None, id, id.0);
                }
            }
            let rule = (def.callback || unnamed)
                .then(|| ix.rule_for(def))
                .flatten();
            if let Some(rule) = rule.filter(|_| !dispatched) {
                // A rule says which calls run the callback.
                self.dispatched(source.unit, id, rule);
            } else if !dispatched && (def.callback || def.kind == DefKind::Macro || unnamed) {
                match def.accepts.as_deref().filter(|_| def.callback) {
                    // A message clause is reached by what can send its message.
                    Some(tag) => self.senders(source.unit, id, Some(tag)),
                    // A lifecycle callback runs once the process is started.
                    None if def.callback
                        && source.facts.family == Family::Elixir
                        && LIFECYCLE.contains(&def.name.as_str()) =>
                    {
                        self.starters(source.unit, id)
                    }
                    // A clause that matches any message is reached by
                    // whatever sends one, and by what starts the process,
                    // which then gets the runtime's own messages.
                    None if def.callback
                        && source.facts.family == Family::Elixir
                        && MESSAGE_CALLBACKS.contains(&def.name.as_str()) =>
                    {
                        self.senders(source.unit, id, None)
                    }
                    None => self.users(source.unit, id),
                }
            }
            // Users of a type or trait reach its implementation without
            // naming it. With static types that takes a call nothing
            // names; a named call is matched as one.
            if !dispatched && (!source.facts.static_types || def.callback) {
                for unit in &source.via[id.1 as usize] {
                    self.users(*unit, id);
                }
            }
        }
    }

    /// Mark every definition holding a path literal that `route` could
    /// serve, in the route's project and the projects downstream of it.
    /// Returns whether any definition does.
    fn requests(&mut self, route: &str, from: DefId) -> bool {
        let ix = self.ix;
        self.because(|| format!("holds a path literal that requests route `{route}`"));
        let origin = &ix.sources[from.0 as usize];
        let reach = origin.project.map(|p| &ix.downstream[p]);
        let mut found = false;
        for &candidate in &ix.path_defs {
            let other = &ix.sources[candidate.0 as usize];
            let in_reach = match (reach, other.project) {
                (Some(reach), Some(project)) => reach.contains(&project),
                _ => true,
            };
            if candidate == from || other.facts.family != origin.facts.family || !in_reach {
                continue;
            }
            if ix
                .def(candidate)
                .paths
                .iter()
                .any(|literal| super::facts::path_reaches(literal, route))
            {
                found = true;
                self.free.insert(candidate);
                self.roots.push((candidate, None));
                self.mark(candidate, Why::Via(from));
            }
        }
        found
    }

    /// Mark the definitions that may send `tag` to the message clause
    /// `from` of `unit`, instead of every user of the unit.
    ///
    /// A definition sends the clause's message when it sends that tag or
    /// one it cannot tell. One that sends only other tags does not. One
    /// with no send of its own reaches the clause through the functions it
    /// calls, which are linked by name, unless it hands the unit's module to
    /// a function, imports it, or calls something it does not define (a
    /// macro): it may send in a way not seen here. Naming the module in a
    /// struct, a list or a child specification sends nothing.
    fn senders(&mut self, unit: u32, from: DefId, tag: Option<&str>) {
        let ix = self.ix;
        self.because(|| match tag {
            Some(tag) => format!("may send the message `{tag}` this clause accepts"),
            None => "may send a message this clause accepts".to_string(),
        });
        let from_test = ix.is_test(from);
        let local = ix.unit_files[unit as usize].iter().flat_map(|&f| {
            let defs = ix.sources[f as usize].facts.defs.len() as u32;
            (0..defs).map(move |d| (f, d))
        });
        let candidates: Vec<DefId> = ix.users[unit as usize]
            .iter()
            .copied()
            .chain(local)
            .chain(ix.beside(unit))
            .collect();
        let mut seen: HashSet<DefId> = HashSet::new();
        for user in candidates {
            if user == from || (from_test && !ix.is_test(user)) || !seen.insert(user) {
                continue;
            }
            if ix.may_send(user, unit, tag) || (tag.is_none() && ix.may_start(user, unit)) {
                self.mark(user, Why::Via(from));
            }
        }
    }

    /// Mark the definitions that run callback `from` of `unit` as dispatch
    /// rule `rule` says, instead of every user of the unit: those that use
    /// the unit and make a `callers` call, and those that make a `runners`
    /// call in the projects that can load the callback.
    fn dispatched(&mut self, unit: u32, from: DefId, rule: usize) {
        let ix = self.ix;
        let rule_of = &ix.dispatch[rule];
        let from_test = ix.is_test(from);
        if !rule_of.callers.is_empty() {
            self.because(|| {
                format!(
                    "hands the module to {}, which runs its `{}`",
                    rule_of.callers.join(" or "),
                    ix.def(from).name
                )
            });
            let local = ix.unit_files[unit as usize].iter().flat_map(|&f| {
                let defs = ix.sources[f as usize].facts.defs.len() as u32;
                (0..defs).map(move |d| (f, d))
            });
            let candidates: Vec<DefId> = ix.users[unit as usize]
                .iter()
                .copied()
                .chain(local)
                .chain(ix.beside(unit))
                .collect();
            let mut seen: HashSet<DefId> = HashSet::new();
            for user in candidates {
                if user == from || (from_test && !ix.is_test(user)) || !seen.insert(user) {
                    continue;
                }
                if DispatchRule::makes(&rule_of.callers, ix.def(user)) {
                    self.mark(user, Why::Via(from));
                }
            }
        }
        if !ix.runners[rule].is_empty() {
            self.because(|| {
                format!(
                    "calls {}, which runs any `{}` callback",
                    rule_of.runners.join(" or "),
                    rule_of.behaviour
                )
            });
            let reach = ix.sources[from.0 as usize]
                .project
                .map(|p| &ix.downstream[p]);
            for &runner in &ix.runners[rule] {
                let in_reach = match (reach, ix.sources[runner.0 as usize].project) {
                    (Some(reach), Some(project)) => reach.contains(&project),
                    _ => true,
                };
                if runner != from && in_reach && (!from_test || ix.is_test(runner)) {
                    self.mark(runner, Why::Via(from));
                }
            }
        }
    }

    /// Mark the definitions that name `module`, one of the modules of
    /// `unit`: its users that name it, and the definitions of its own files
    /// that do.
    fn module_users(&mut self, unit: u32, from: DefId, module: &str) {
        let ix = self.ix;
        self.because(|| format!("names `{module}`, whose module body changed"));
        let from_test = ix.is_test(from);
        let short = module.rsplit('.').next().unwrap_or(module);
        let local = ix.unit_files[unit as usize].iter().flat_map(|&f| {
            let defs = ix.sources[f as usize].facts.defs.len() as u32;
            (0..defs).map(move |d| (f, d)).chain([(f, TOP)])
        });
        let candidates: Vec<DefId> = ix.users[unit as usize]
            .iter()
            .copied()
            .chain(ix.beside(unit))
            .collect();
        let names = |def: &super::facts::Def, name: &str| {
            def.uses.contains(name)
                || def.bare.contains(name)
                || def.calls.iter().any(|(m, _)| m == name)
        };
        let mut seen: HashSet<DefId> = HashSet::new();
        for user in candidates {
            if user != from
                && (!from_test || ix.is_test(user))
                && seen.insert(user)
                && names(ix.def(user), module)
            {
                self.mark(user, Why::Via(from));
            }
        }
        // Inside the outer module, the nested one goes by its last segment.
        for user in local {
            if user != from
                && (!from_test || ix.is_test(user))
                && seen.insert(user)
                && (names(ix.def(user), module) || names(ix.def(user), short))
            {
                self.mark(user, Why::Via(from));
            }
        }
    }

    /// Mark the definitions that may start a process of `unit`, instead of
    /// every user of it (see [`Index::may_start`]).
    fn starters(&mut self, unit: u32, from: DefId) {
        let ix = self.ix;
        self.because(|| "may start a process of this module".to_string());
        let from_test = ix.is_test(from);
        let local = ix.unit_files[unit as usize].iter().flat_map(|&f| {
            let defs = ix.sources[f as usize].facts.defs.len() as u32;
            (0..defs).map(move |d| (f, d))
        });
        let candidates: Vec<DefId> = ix.users[unit as usize]
            .iter()
            .copied()
            .chain(local)
            .chain(ix.beside(unit))
            .collect();
        let mut seen: HashSet<DefId> = HashSet::new();
        for user in candidates {
            if user == from || (from_test && !ix.is_test(user)) || !seen.insert(user) {
                continue;
            }
            if ix.may_start(user, unit) {
                self.mark(user, Why::Via(from));
            }
        }
    }

    /// Mark every definition that loads `unit` through `import()` or
    /// `require()`. Unlike [`Self::users`], this runs even when something
    /// already names the definition: the loader does not have to.
    fn dynamic_users(&mut self, unit: u32, from: DefId) {
        let ix = self.ix;
        self.because(|| "loads the module dynamically".to_string());
        let from_test = ix.is_test(from);
        for &user in &ix.dynamic_users[unit as usize] {
            if user != from && (!from_test || ix.is_test(user)) {
                self.mark(user, Why::Via(from));
            }
        }
    }

    /// Mark every definition that uses `unit`.
    fn users(&mut self, unit: u32, from: DefId) {
        let ix = self.ix;
        let from_test = ix.is_test(from);
        // One node stands for the users, so that each definition of the
        // unit that reaches them is linked without marking them again.
        let node = (USERS, unit * 2 + u32::from(from_test));
        self.edge(from, node);
        if !self.users_seen.insert((unit, from_test)) {
            return;
        }
        let beside = ix.beside(unit);
        for &user in ix.users[unit as usize].iter().chain(&beside) {
            if user != from && (!from_test || ix.is_test(user)) {
                self.edge(node, user);
                self.because(|| {
                    if ix.names_as_data(user, unit) {
                        "names the module as data (a list, map, struct or argument), not a call"
                            .to_string()
                    } else {
                        "uses the module, and nothing names what changed, so every user is reached"
                            .to_string()
                    }
                });
                self.mark(user, Why::Via(from));
            }
        }
    }

    /// Mark every definition that refers to `name` of `unit`. Returns
    /// whether any definition does. `member` is set for a method, holding
    /// the type it belongs to when that is known.
    fn symbol(
        &mut self,
        unit: u32,
        name: &str,
        member: Option<Option<&str>>,
        from: DefId,
        file: u32,
    ) -> bool {
        let owner = member.flatten();
        let key = (
            unit,
            from,
            file,
            format!("{name}{}", if member.is_some() { "()" } else { "" }),
            owner.map(str::to_string),
        );
        if !self.symbols_seen.insert(key) {
            return true;
        }
        let ix = self.ix;
        self.because(|| match member {
            Some(_) => format!("calls the method `{name}`"),
            None => format!("refers to `{name}`"),
        });
        let origin = &ix.sources[file as usize];
        let mut found = false;
        // Nothing but other tests builds on a test file.
        let from_test = origin.facts.is_test_file || ix.is_test(from);
        // Where member accesses are told apart from other names, only they
        // can reach a method.
        if member.is_none() || !origin.facts.members {
            let local = ix.unit_files[unit as usize].iter().flat_map(|&f| {
                let defs = ix.sources[f as usize].facts.defs.len() as u32;
                (0..defs).map(move |d| (f, d)).chain([(f, TOP)])
            });
            let candidates: Vec<DefId> = ix.users[unit as usize]
                .iter()
                .copied()
                .chain(local)
                .collect();
            for candidate in candidates {
                if from_test && !ix.is_test(candidate) {
                    continue;
                }
                if candidate == from {
                    continue;
                }
                if ix.refers(candidate, unit, name) {
                    found = true;
                    self.mark(candidate, Why::Via(from));
                }
            }
        }
        if member.is_some() {
            // A method is reached through a value, so its callers need not
            // import its file. Any same-language code downstream may call
            // it, unless the value it calls on is known to be of a type
            // that cannot hold this method.
            let reach = origin.project.map(|p| &ix.downstream[p]);
            // With static types, the caller's file leads to the file of
            // the method's type or of its trait. Not so for a method some
            // outside trait calls, or for a macro, which is expanded where
            // it is used.
            let method = (from != NO_DEF && from.1 != TOP)
                .then(|| ix.def(from))
                .filter(|def| origin.facts.static_types && def.kind == DefKind::Method);
            let typed_at: Option<Vec<u32>> = method.map(|_| {
                let mut units = origin.via[from.1 as usize].clone();
                units.push(origin.unit);
                units
            });
            // A method an outside trait calls is reached through that
            // trait by code that is generic over its value.
            let implicit = method.is_some_and(|def| def.callback);
            // The types a caller must be able to hold a value of: the
            // method's own, or the trait it is called through.
            let family = origin.facts.family;
            let holders: Option<HashSet<u32>> = method.and_then(|def| {
                let implemented = def
                    .implements
                    .as_deref()
                    .and_then(|path| path.rsplit("::").next());
                let targets: Vec<u32> = [def.owner.as_deref(), implemented]
                    .into_iter()
                    .flatten()
                    .filter_map(|name| ix.type_ids.get(&(family, name.to_string())).copied())
                    .collect();
                if targets.is_empty() {
                    return None;
                }
                let mut seen: HashSet<u32> = targets.iter().copied().collect();
                let mut stack = targets;
                while let Some(next) = stack.pop() {
                    for holder in &ix.held_by[next as usize] {
                        if seen.insert(*holder) {
                            stack.push(*holder);
                        }
                    }
                }
                Some(seen)
            });
            for (candidate, receiver) in ix.method_refs.get(name).into_iter().flatten() {
                let candidate = *candidate;
                let other = &ix.sources[candidate.0 as usize];
                if let Some(units) = &typed_at {
                    let caller = (candidate.1 != TOP).then(|| ix.def(candidate));
                    let expands = caller.is_some_and(|def| def.kind == DefKind::Macro);
                    let open = implicit && caller.is_some_and(|def| def.generic);
                    if !expands && !open && !self.leads_to(other.unit, units) {
                        continue;
                    }
                    let index = match candidate.1 {
                        TOP => other.facts.defs.len(),
                        def => def as usize,
                    };
                    let held = holders.as_ref().is_none_or(|holders| {
                        ix.mentions[candidate.0 as usize]
                            .get(index)
                            .is_none_or(|types| types.iter().any(|t| holders.contains(t)))
                    });
                    if !expands && !open && !held {
                        continue;
                    }
                }
                let in_reach = match (reach, other.project) {
                    (Some(reach), Some(project)) => reach.contains(&project),
                    _ => true,
                };
                if from_test && !ix.is_test(candidate) {
                    continue;
                }
                if from_test && origin.facts.tests_private && other.unit != unit {
                    continue;
                }
                if candidate == from || other.facts.family != origin.facts.family || !in_reach {
                    continue;
                }
                if let (Some(receiver), Some(owner)) = (receiver, owner) {
                    if !ix.dispatches(candidate, receiver, owner) {
                        continue;
                    }
                }
                found = true;
                self.mark(candidate, Why::Via(from));
            }
        }
        found
    }
}

#[cfg(test)]
mod config_change_tests {
    use super::{config_change, ConfigChange};

    const BASE: &str = "depends_on = [\"//a\"]\n[targets.test]\ncommand = \"mix test\"\n[targets.build]\ncommand = \"mix compile\"\n";

    fn change(new: &str) -> ConfigChange {
        config_change(Some(BASE), Some(new))
    }

    #[test]
    fn comments_whitespace_and_order_are_unchanged() {
        let reordered = "# note\ndepends_on = [\"//a\"]\n\n[targets.build]\ncommand = \"mix compile\"\n\n[targets.test]\ncommand = \"mix test\"\n";
        assert_eq!(change(reordered), ConfigChange::Unchanged);
    }

    #[test]
    fn a_target_table_difference_names_the_target() {
        let edited = BASE.replace("mix test", "mix test --cover");
        assert_eq!(
            change(&edited),
            ConfigChange::Targets(["test".to_string()].into())
        );
        let added = format!("{BASE}[targets.lint]\ncommand = \"true\"\n");
        assert_eq!(
            change(&added),
            ConfigChange::Targets(["lint".to_string()].into())
        );
        // A removed target needs nothing.
        let removed = "depends_on = [\"//a\"]\n[targets.test]\ncommand = \"mix test\"\n";
        assert_eq!(change(removed), ConfigChange::Targets(Default::default()));
    }

    #[test]
    fn anything_else_is_other() {
        assert_eq!(change(&BASE.replace("//a", "//b")), ConfigChange::Other);
        assert_eq!(change(&format!("[consumes]\n{BASE}")), ConfigChange::Other);
        assert_eq!(change(&format!("unknown = 1\n{BASE}")), ConfigChange::Other);
        assert_eq!(change("[targets.test"), ConfigChange::Other);
        assert_eq!(
            config_change(Some("[oops"), Some(BASE)),
            ConfigChange::Other
        );
        assert_eq!(config_change(None, Some(BASE)), ConfigChange::Other);
        assert_eq!(config_change(Some(BASE), None), ConfigChange::Other);
        assert_eq!(change("targets = 1\n"), ConfigChange::Other);
    }
}

#[cfg(test)]
mod pnpm_workspace_tests {
    use super::{pnpm_workspace_settings, without_yaml_comment};

    #[test]
    fn yaml_comments_start_only_after_whitespace_outside_quotes() {
        assert_eq!(without_yaml_comment("a: b # note"), "a: b ");
        assert_eq!(without_yaml_comment("# whole line"), "");
        assert_eq!(without_yaml_comment("a: b#c"), "a: b#c");
        assert_eq!(without_yaml_comment("a: 'b # c'"), "a: 'b # c'");
        assert_eq!(without_yaml_comment("a: \"b # c\" # d"), "a: \"b # c\" ");
        assert_eq!(without_yaml_comment("a: don't # d"), "a: don't ");
    }

    #[test]
    fn a_hash_inside_a_value_is_still_a_settings_change() {
        let old = "packages:\n  - 'a'\nregistry: https://x/#one\n";
        let new = "packages:\n  - 'a'\nregistry: https://x/#two\n";
        assert_ne!(pnpm_workspace_settings(old), pnpm_workspace_settings(new));
        let commented = "packages:\n  - 'a'\n# note\nregistry: https://x/#one # why\n";
        assert_eq!(
            pnpm_workspace_settings(old),
            pnpm_workspace_settings(commented)
        );
    }
}
