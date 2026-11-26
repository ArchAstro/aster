//! Project discovery via WalkBuilder
//!
//! Uses the `ignore` crate to traverse the workspace while respecting
//! .gitignore patterns. `.git` and `node_modules` directories are never
//! descended into, even when they are not gitignored. Finds projects by their
//! marker files (e.g., package.json) and merges aster.toml overrides.

use crate::errln;
use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::config::{find_aster_toml, parse_aster_toml, TargetConfig, WorkspaceConfig};
use crate::plugins::{
    LanguagePlugin, LocalDependency, PluginRegistry, ProjectMetadata, Target, TargetContext,
};
use crate::targets::TargetResolver;

#[path = "cargo_workspace.rs"]
mod cargo_workspace;

/// Build a GlobSet from ignore patterns
fn build_ignore_set(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob =
            Glob::new(pattern).with_context(|| format!("Invalid ignore pattern: {pattern}"))?;
        builder.add(glob);
    }
    builder
        .build()
        .context("Failed to build ignore pattern set")
}

/// A project discovered during workspace traversal
#[derive(Debug, Clone)]
pub struct DiscoveredProject {
    /// Absolute path to project directory
    pub root: PathBuf,
    /// Path to the native config file (e.g., package.json)
    pub config_path: PathBuf,
    /// Metadata from native config (possibly overridden by aster.toml)
    pub metadata: ProjectMetadata,
    /// Dependencies from native config + aster.toml depends_on
    pub dependencies: Vec<LocalDependency>,
    /// Resolved targets with commands and dependencies
    pub targets: HashMap<String, Target>,
    /// Which plugin discovered this project
    pub plugin_name: String,
    /// Source languages used by this project (for example, Java and Kotlin)
    pub languages: Vec<String>,
    /// Build system used by this project when distinct from its language
    pub build_system: Option<String>,
    /// Path relative to workspace root (for addressing)
    pub relative_path: PathBuf,
}

/// Intermediate struct for first-pass discovery (before target detection)
struct PartialProject {
    root: PathBuf,
    config_path: PathBuf,
    metadata: ProjectMetadata,
    dependencies: Vec<LocalDependency>,
    custom_targets: HashMap<String, crate::config::TargetConfig>,
    explicit_target_dependencies: Vec<(String, String)>,
    plugin_name: String,
    languages: Vec<String>,
    build_system: Option<String>,
    relative_path: PathBuf,
    cargo: crate::config::project::CargoConfig,
}

/// Discover all projects in the workspace
///
/// Walks the directory tree from workspace_root, respecting .gitignore patterns.
/// Directories named `.git` or `node_modules` are skipped before descent, so a
/// missing `.gitignore` cannot turn their contents into projects. Other
/// directories, including `dist/`, `build/`, `target/`, and `vendor/`, are
/// left to `.gitignore` and the root `ignore` list. For each marker file found
/// (e.g., package.json), the corresponding plugin parses the project. If an
/// aster.toml exists, its overrides are merged.
///
/// Name collisions are resolved by appending the plugin name suffix (e.g., core-nodejs).
pub fn discover_projects(
    workspace_root: &Path,
    registry: &PluginRegistry,
) -> Result<Vec<DiscoveredProject>> {
    // Load workspace config for ignore patterns
    let workspace_config = WorkspaceConfig::load(workspace_root)?;
    let ignore_set = build_ignore_set(&workspace_config.ignore)?;

    let mut partial_projects: Vec<PartialProject> = Vec::new();

    // Phase 1: Walk the directory tree and collect project metadata + dependencies
    let walker = WalkBuilder::new(workspace_root)
        .hidden(false) // Hidden dirs can hold projects; .git is skipped below
        .git_ignore(true) // Honor .gitignore
        .git_exclude(true) // Honor .git/info/exclude
        .git_global(true) // Honor global gitignore
        // .git and node_modules can never be user projects. Skip the
        // directories themselves so the walker does not depend on .gitignore.
        // A file with one of these names is left alone.
        .filter_entry(|entry| {
            let skipped_dir = entry.file_type().is_some_and(|kind| kind.is_dir())
                && matches!(
                    entry.file_name().to_str(),
                    Some(".git") | Some("node_modules")
                );
            !skipped_dir
        })
        .build();

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue, // Skip entries we can't read
        };

        // Only process files
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }

        // Check if this is a marker file
        let file_name = match entry.file_name().to_str() {
            Some(name) => name,
            None => continue,
        };

        // Find the plugin that handles this marker
        let plugin = match registry.find_by_marker(file_name) {
            Some(p) => p,
            None => continue,
        };

        let config_path = entry.path().to_path_buf();
        let project_dir = match config_path.parent() {
            Some(p) => p,
            None => continue,
        };

        // Check if this path should be ignored
        let relative_path = project_dir
            .strip_prefix(workspace_root)
            .unwrap_or(project_dir);
        if ignore_set.is_match(relative_path) {
            continue;
        }

        // Check if the plugin wants to skip this config file
        // (e.g., Elixir umbrella roots aren't buildable projects)
        if plugin.should_skip(&config_path) {
            continue;
        }

        // Parse the project using the plugin. A pyproject.toml that has no
        // project name is tool config (ruff, a uv virtual workspace root),
        // not a project: warn and keep walking. Every other parse failure,
        // including invalid TOML and other plugins, still aborts discovery.
        let mut metadata = match plugin.parse_project(workspace_root, &config_path) {
            Ok(metadata) => metadata,
            Err(error) if crate::plugins::python::is_not_a_project(&error) => {
                errln!(
                    "[aster] Warning: skipping {}: no [project].name or [tool.poetry].name",
                    config_path.display()
                );
                continue;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "Failed to parse {} project at {}",
                        plugin.name(),
                        config_path.display()
                    )
                });
            }
        };

        // Parse dependencies
        let mut dependencies = plugin.parse_dependencies(&config_path).with_context(|| {
            format!(
                "Failed to parse dependencies from {}",
                config_path.display()
            )
        })?;

        let languages = plugin
            .languages(project_dir, &config_path)
            .with_context(|| format!("Failed to detect languages for {}", config_path.display()))?;

        // Collect custom targets from aster.toml (if exists)
        let mut custom_targets = HashMap::new();
        let mut explicit_target_dependencies = Vec::new();
        let mut cargo = crate::config::project::CargoConfig::default();

        // Check for aster.toml and merge overrides
        if let Some(aster_path) = find_aster_toml(project_dir) {
            let aster_config = parse_aster_toml(&aster_path)?;
            cargo = aster_config.cargo;

            // Override name if specified
            if let Some(name) = aster_config.name {
                metadata.name = name;
            }

            // Add depends_on as LocalDependency (with empty path for now, resolved later)
            for dep_addr in aster_config.depends_on {
                let dependency_project = dep_addr.split(':').next().unwrap_or(&dep_addr);
                explicit_target_dependencies.push((
                    format!("project //{}", relative_path.display()),
                    format!("{dependency_project}:build"),
                ));
                dependencies.push(LocalDependency {
                    name: dep_addr.clone(),
                    path: PathBuf::from(dep_addr), // Address string stored as path
                });
            }

            // Collect custom targets for merging with detected
            custom_targets = aster_config.targets;
            let project_address = format!("//{}", relative_path.display());
            for (target_name, target) in &custom_targets {
                if let crate::config::TargetConfig::Alias(alias) = target {
                    if alias.alias.starts_with("//") && !alias.alias.starts_with("//self:") {
                        anyhow::bail!(
                            "target {project_address}:{target_name} has external alias source {}; \
                             aliases must use a local target name or //self:<target>",
                            alias.alias
                        );
                    }
                    let alias_dependency = alias
                        .alias
                        .strip_prefix("//self:")
                        .map(|name| format!("{project_address}:{name}"))
                        .unwrap_or_else(|| format!("{project_address}:{}", alias.alias));
                    explicit_target_dependencies.push((
                        format!("target {project_address}:{target_name}"),
                        alias_dependency,
                    ));
                }
                for dependency in target.depends_on() {
                    let dependency = dependency
                        .strip_prefix("//self:")
                        .map(|name| format!("{project_address}:{name}"))
                        .unwrap_or_else(|| dependency.clone());
                    explicit_target_dependencies.push((
                        format!("target {project_address}:{target_name}"),
                        dependency,
                    ));
                }
            }
        }

        // Compute relative path (needed for target resolution)
        let relative_path = project_dir
            .strip_prefix(workspace_root)
            .unwrap_or(project_dir)
            .to_path_buf();

        partial_projects.push(PartialProject {
            root: project_dir.to_path_buf(),
            config_path,
            metadata,
            dependencies,
            custom_targets,
            explicit_target_dependencies,
            plugin_name: plugin.name().to_string(),
            languages,
            build_system: plugin.build_system().map(str::to_string),
            relative_path,
            cargo,
        });
    }

    // Phase 2: Resolve special dependency references
    // This must happen BEFORE target detection so dependencies are resolved correctly
    resolve_umbrella_dependencies_partial(&mut partial_projects);
    resolve_uv_workspace_dependencies_partial(&mut partial_projects);
    resolve_ruby_workspace_dependencies_partial(&mut partial_projects);
    resolve_go_workspace_dependencies_partial(&mut partial_projects, workspace_root)?;
    let cargo_owners = cargo_workspace::prepare(&mut partial_projects, workspace_root)?;

    // Phase 3: Detect targets with resolved dependencies
    let mut projects: Vec<DiscoveredProject> = Vec::new();
    let mut explicit_target_dependencies = Vec::new();
    let mut alias_configs = HashMap::new();
    for partial in partial_projects {
        let plugin = registry
            .find_by_name(&partial.plugin_name)
            .expect("Plugin should exist");

        // Compute project address for //self: resolution
        let project_address = format!("//{}", partial.relative_path.display());

        // Detect available targets from native config
        let target_ctx = TargetContext {
            config_path: &partial.config_path,
            project_dir: &partial.root,
            workspace_root,
            dependencies: &partial.dependencies,
        };
        let mut detected_targets = plugin.detect_targets(&target_ctx).with_context(|| {
            format!(
                "Failed to detect targets from {}",
                partial.config_path.display()
            )
        })?;
        cargo_workspace::remove_inferred_builds(&partial, &cargo_owners, &mut detected_targets);

        // Resolve targets: detected + aster.toml overrides, resolving //self: references
        let targets = TargetResolver::resolve_definitions(
            &detected_targets,
            &partial.custom_targets,
            &project_address,
        );
        alias_configs.insert(partial.relative_path.clone(), partial.custom_targets);
        explicit_target_dependencies.extend(partial.explicit_target_dependencies);

        projects.push(DiscoveredProject {
            root: partial.root,
            config_path: partial.config_path,
            metadata: partial.metadata,
            dependencies: partial.dependencies,
            targets,
            plugin_name: partial.plugin_name,
            languages: partial.languages,
            build_system: partial.build_system,
            relative_path: partial.relative_path,
        });
    }

    cargo_workspace::apply(&cargo_owners, &mut projects)?;
    for project in &mut projects {
        TargetResolver::resolve_aliases(
            &mut project.targets,
            &alias_configs[&project.relative_path],
            &format!("//{}", project.relative_path.display()),
        );
        let plugin = registry
            .find_by_name(&project.plugin_name)
            .expect("Plugin should exist");
        let ctx = TargetContext {
            config_path: &project.config_path,
            project_dir: &project.root,
            workspace_root,
            dependencies: &project.dependencies,
        };
        apply_default_outputs(&mut project.targets, plugin, &ctx);
    }

    // Phase 4: Handle name collisions
    resolve_name_collisions(&mut projects);

    validate_project_addresses(&projects)?;
    let sparse_root = is_sparse_checkout(workspace_root).then_some(workspace_root);
    // Plugins attach project `depends_on` only to targets they detect. Union
    // the same `<dep>:build` edge onto configured targets after aliases and
    // Cargo ownership have produced the final target set.
    apply_project_level_depends_on(
        &mut projects,
        &alias_configs,
        &explicit_target_dependencies,
        sparse_root,
    );
    normalize_target_dependencies(&mut projects, &explicit_target_dependencies, sparse_root)?;

    // Every command discovers projects before it runs targets. A target
    // cycle, including a self-edge, is an error here so build/test/affected/
    // list/check fail the same way graph and run already do.
    if let Some(cycle) = crate::graph::build_target_graph(&projects).find_cycle() {
        anyhow::bail!("{cycle}");
    }

    // Directory reads are not ordered. Sort after name-collision handling,
    // which keys by name and does not depend on walk order, so list/graph
    // output is byte-stable for an identical tree.
    projects.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));

    Ok(projects)
}

/// Fill plugin default outputs when the user did not set `cache.outputs`.
///
/// A resolved `cache.outputs` of `Some`, including an empty list, is the
/// user's declaration and replaces the default. `None` means the field was
/// omitted, so the plugin's project-relative globs are stored on the target.
/// An empty default leaves the target unchanged.
fn apply_default_outputs(
    targets: &mut HashMap<String, Target>,
    plugin: &dyn LanguagePlugin,
    ctx: &TargetContext,
) {
    for (name, target) in targets.iter_mut() {
        if target
            .cache
            .as_ref()
            .is_some_and(|cache| cache.outputs.is_some())
        {
            continue;
        }
        let defaults = plugin.default_outputs(name, &target.command, ctx);
        if defaults.is_empty() {
            continue;
        }
        let cache = target.cache.get_or_insert_with(Default::default);
        cache.outputs = Some(defaults);
    }
}

impl DiscoveredProject {
    /// Whether this project contains the requested source language.
    pub fn has_language(&self, language: &str) -> bool {
        self.languages.iter().any(|candidate| candidate == language)
    }

    /// Whether this project contains any of the requested source languages.
    pub fn has_any_language(&self, languages: &[String]) -> bool {
        languages.iter().any(|language| self.has_language(language))
    }
}

fn validate_project_addresses(projects: &[DiscoveredProject]) -> Result<()> {
    let mut seen: HashMap<String, &DiscoveredProject> = HashMap::new();

    for project in projects {
        let address = format!("//{}", project.relative_path.display());
        if let Some(existing) = seen.insert(address.clone(), project) {
            anyhow::bail!(
                "Multiple projects resolve to {address}: {} ({}) and {} ({}). \
                 Put each language project in its own directory.",
                existing.config_path.display(),
                existing.plugin_name,
                project.config_path.display(),
                project.plugin_name,
            );
        }
    }

    Ok(())
}

/// Whether the workspace is a Git sparse checkout (`core.sparseCheckout`).
fn is_sparse_checkout(workspace_root: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["config", "--bool", "core.sparseCheckout"])
        .output()
        .map(|out| out.status.success() && out.stdout.trim_ascii() == b"true")
        .unwrap_or(false)
}

/// In a sparse checkout, a dependency whose project directory is not checked
/// out is outside the cone rather than a typo, so its edge is dropped.
fn outside_sparse_cone(sparse_root: Option<&Path>, dependency: &str) -> bool {
    let Some(root) = sparse_root else {
        return false;
    };
    let project = dependency
        .strip_prefix("//")
        .and_then(|rest| rest.split(':').next())
        .unwrap_or_default();
    !project.is_empty() && !root.join(project).exists()
}

/// Project address of a `//project:target` selector, or the address itself.
fn address_project(address: &str) -> &str {
    address.split(':').next().unwrap_or(address)
}

/// Union each project-level `depends_on` (`<dep>:build`) onto the targets it orders.
///
/// Detected `build`, `test`, and `lint` already receive the edge from the
/// language plugin. A target that exists only in aster.toml starts with an
/// empty list, and a rich target with its own `depends_on` replaces the
/// detected list. Put the project edge back on `build`, `test`, `lint`, and
/// every target named in that project's aster.toml, except `deps`. Leave
/// detected-only targets such as `format` and `clean` alone so a project
/// with no target override is unchanged. Skip a target's own address and
/// edges already present. Do not attach an edge outside a sparse cone: a
/// dependency-only target would fail discovery instead of dropping it.
///
/// Do not attach `<dep>:build` to a target that joins `<dep>` through
/// `selected_by`, or to a target that runs that joiner. `selected_by` is not
/// an edge: collecting the joiner would otherwise pull `<dep>:build` into the
/// selector's run, and into the joiner's own run.
fn apply_project_level_depends_on(
    projects: &mut [DiscoveredProject],
    custom_targets: &HashMap<PathBuf, HashMap<String, TargetConfig>>,
    explicit_dependencies: &[(String, String)],
    sparse_root: Option<&Path>,
) {
    for project in projects.iter_mut() {
        let project_address = format!("//{}", project.relative_path.display());
        let source = format!("project {project_address}");
        let edges: Vec<&str> = explicit_dependencies
            .iter()
            .filter(|(from, dependency)| {
                from == &source && !outside_sparse_cone(sparse_root, dependency)
            })
            .map(|(_, dependency)| dependency.as_str())
            .collect();
        if edges.is_empty() {
            continue;
        }

        // Names of targets that join each dependency project. Owned so the
        // later mutable pass can attach edges without overlapping borrows.
        let mut joiners_of: HashMap<String, Vec<String>> = HashMap::new();
        for (name, target) in &project.targets {
            for selector in &target.selected_by {
                joiners_of
                    .entry(address_project(selector).to_string())
                    .or_default()
                    .push(name.clone());
            }
        }

        let configured = custom_targets.get(&project.relative_path);
        let mut names: Vec<String> = project.targets.keys().cloned().collect();
        names.sort();
        for name in names {
            let configured_target = configured.is_some_and(|targets| targets.contains_key(&name));
            let standard = matches!(name.as_str(), "build" | "test" | "lint");
            if name == "deps" || !(standard || configured_target) {
                continue;
            }
            let Some(target) = project.targets.get_mut(&name) else {
                continue;
            };
            let self_address = format!("{project_address}:{name}");
            let own_deps = target.depends_on.clone();
            for edge in &edges {
                if *edge == self_address || own_deps.iter().any(|existing| existing == *edge) {
                    continue;
                }
                let dep_project = address_project(edge);
                let joins_dep = joiners_of
                    .get(dep_project)
                    .is_some_and(|joiners| joiners.iter().any(|joiner| joiner == &name));
                let runs_joiner = joiners_of.get(dep_project).is_some_and(|joiners| {
                    own_deps.iter().any(|dependency| {
                        dependency
                            .strip_prefix(&format!("{project_address}:"))
                            .is_some_and(|dep_name| joiners.iter().any(|joiner| joiner == dep_name))
                    })
                });
                if joins_dep || runs_joiner {
                    continue;
                }
                target.depends_on.push((*edge).to_string());
            }
        }
    }
}

fn normalize_target_dependencies(
    projects: &mut [DiscoveredProject],
    explicit_dependencies: &[(String, String)],
    sparse_root: Option<&Path>,
) -> Result<()> {
    let available: std::collections::HashSet<String> = projects
        .iter()
        .flat_map(|project| {
            let project_address = format!("//{}", project.relative_path.display());
            project
                .targets
                .keys()
                .map(move |target| format!("{project_address}:{target}"))
        })
        .collect();

    for (source, dependency) in explicit_dependencies {
        if !available.contains(dependency) {
            if outside_sparse_cone(sparse_root, dependency) {
                continue;
            }
            // Project `depends_on` is a project address. Discovery checks the
            // project's `:build` target, but that suffix was not written, so
            // the error names the project.
            if source.starts_with("project ") {
                let project = dependency.split(':').next().unwrap_or(dependency);
                anyhow::bail!("{source} depends on missing project {project}");
            }
            anyhow::bail!("{source} depends on missing target {dependency}");
        }
    }

    // `selected_by` names targets whose runs a target joins. A missing one
    // is an error like a missing dependency, except outside a sparse cone.
    for project in projects.iter_mut() {
        let project_address = format!("//{}", project.relative_path.display());
        let mut names: Vec<&String> = project.targets.keys().collect();
        names.sort();
        let mut missing = None;
        for name in names {
            for selector in &project.targets[name].selected_by {
                if !available.contains(selector) && !outside_sparse_cone(sparse_root, selector) {
                    missing = Some(format!(
                        "target {project_address}:{name} is selected_by missing target {selector}"
                    ));
                    break;
                }
            }
        }
        if let Some(message) = missing {
            anyhow::bail!(message);
        }
        for target in project.targets.values_mut() {
            target
                .selected_by
                .retain(|selector| available.contains(selector));
        }
    }

    // Language plugins infer `:build` edges from native path/workspace
    // dependencies. Not every dependency project defines a build target, so
    // discard only those unavailable inferred edges after explicit config has
    // been validated.
    for project in projects {
        for (name, target) in &mut project.targets {
            if target.is_dependency_only() {
                if let Some(missing) = target
                    .depends_on
                    .iter()
                    .find(|dependency| !available.contains(*dependency))
                {
                    anyhow::bail!("Dependency-only target //{}:{name} requires missing prerequisite {missing}; include it in the checkout", project.relative_path.display());
                }
            }
            // A dependency on this target's own address is a self-cycle, not
            // an unavailable edge. Keep it so cycle detection can reject it.
            target
                .depends_on
                .retain(|dependency| available.contains(dependency));
        }
    }

    Ok(())
}

/// Resolve name collisions by appending plugin suffix
///
/// If two projects have the same name, both get renamed to {name}-{plugin}
fn resolve_name_collisions(projects: &mut [DiscoveredProject]) {
    // Build a map of name -> indices
    let mut name_to_indices: HashMap<String, Vec<usize>> = HashMap::new();
    for (idx, project) in projects.iter().enumerate() {
        name_to_indices
            .entry(project.metadata.name.clone())
            .or_default()
            .push(idx);
    }

    // Rename colliding projects
    for (name, indices) in name_to_indices {
        if indices.len() > 1 {
            // Collision detected - rename all with this name
            for idx in indices {
                let project = &mut projects[idx];
                project.metadata.name = format!("{}-{}", name, project.plugin_name);
            }
        }
    }
}

/// Resolve in_umbrella dependencies for Elixir projects (partial discovery phase)
///
/// In Elixir umbrella projects, `{:dep_name, in_umbrella: true}` dependencies
/// use app names that may differ from directory names. This function resolves
/// these by looking up the app name in discovered projects.
fn resolve_umbrella_dependencies_partial(projects: &mut [PartialProject]) {
    // Build a map of Elixir app name -> project address
    let app_to_address: HashMap<String, String> = projects
        .iter()
        .filter(|p| p.plugin_name == "elixir")
        .map(|p| {
            (
                p.metadata.name.clone(),
                format!("//{}", p.relative_path.display()),
            )
        })
        .collect();

    // Resolve in_umbrella: dependencies
    for project in projects.iter_mut() {
        if project.plugin_name != "elixir" {
            continue;
        }

        for dep in &mut project.dependencies {
            let path_str = dep.path.to_string_lossy();
            if let Some(app_name) = path_str.strip_prefix("in_umbrella:") {
                // Look up the app name in discovered projects
                if let Some(address) = app_to_address.get(app_name) {
                    dep.path = PathBuf::from(address.clone());
                }
                // If not found, keep the original path (will fail to resolve later)
            }
        }
    }
}

/// Resolve uv workspace dependencies for Python projects
///
/// In uv workspaces, `[tool.uv.sources]` can reference other workspace members
/// via `{ workspace = true }`. The Python plugin emits these as sentinel paths
/// `uv_workspace:<name>`. This function resolves them to project addresses by
/// matching the dependency name against discovered Python project names.
fn resolve_uv_workspace_dependencies_partial(projects: &mut [PartialProject]) {
    // Build a map of Python project name -> project address
    let name_to_address: HashMap<String, String> = projects
        .iter()
        .filter(|p| p.plugin_name == "python")
        .map(|p| {
            (
                p.metadata.name.clone(),
                format!("//{}", p.relative_path.display()),
            )
        })
        .collect();

    // Resolve uv_workspace: dependencies
    for project in projects.iter_mut() {
        if project.plugin_name != "python" {
            continue;
        }

        for dep in &mut project.dependencies {
            let path_str = dep.path.to_string_lossy();
            if let Some(dep_name) = path_str.strip_prefix("uv_workspace:") {
                if let Some(address) = name_to_address.get(dep_name) {
                    dep.path = PathBuf::from(address.clone());
                }
            }
        }
    }
}

/// Resolve gemspec runtime dependencies to sibling gems in the same workspace.
/// Unmatched names are ordinary remote gems and are removed: LocalDependency
/// represents only relationships Aster can resolve within this checkout.
fn resolve_ruby_workspace_dependencies_partial(projects: &mut [PartialProject]) {
    let name_to_address: HashMap<String, String> = projects
        .iter()
        .filter(|project| project.plugin_name == "ruby")
        .map(|project| {
            (
                project.metadata.name.clone(),
                format!("//{}", project.relative_path.display()),
            )
        })
        .collect();

    for project in projects
        .iter_mut()
        .filter(|project| project.plugin_name == "ruby")
    {
        project.dependencies.retain_mut(|dependency| {
            let path = dependency.path.to_string_lossy();
            let Some(name) = path.strip_prefix("ruby_workspace:") else {
                return true;
            };
            if let Some(address) = name_to_address.get(name) {
                dependency.path = PathBuf::from(address);
                true
            } else {
                false
            }
        });
    }
}

/// A Go module discovered before target detection.
struct GoWorkspaceMember {
    index: usize,
    module: String,
    requires: Vec<String>,
    address: String,
    root: PathBuf,
}

/// Add edges between go.work members when one `require`s another's module path.
///
/// The nearest `go.work` at or above a module, and not above the workspace
/// root, is the only file consulted. Both modules must be in that file's
/// `use` list. The edge is stored as a `//` address: a relative member path
/// is dropped by `strip_prefix` when the workspace root is not canonical.
/// A `replace` that canonicalizes to the same member is rewritten to that
/// address so the member is not depended on twice. A replace that points at
/// a missing or different directory does not hide the use member.
fn resolve_go_workspace_dependencies_partial(
    projects: &mut [PartialProject],
    workspace_root: &Path,
) -> Result<()> {
    let nearest: Vec<Option<PathBuf>> = projects
        .iter()
        .map(|project| {
            if project.plugin_name == "go" {
                nearest_go_work(&project.root, workspace_root)
            } else {
                None
            }
        })
        .collect();
    if nearest.iter().all(Option::is_none) {
        return Ok(());
    }

    let mut members = Vec::new();
    for (index, project) in projects.iter().enumerate() {
        if project.plugin_name != "go" {
            continue;
        }
        let content = std::fs::read_to_string(&project.config_path)
            .with_context(|| format!("Failed to read {}", project.config_path.display()))?;
        let module = crate::plugins::go::module_path(&content).with_context(|| {
            format!(
                "Could not find module declaration in {}",
                project.config_path.display()
            )
        })?;
        members.push(GoWorkspaceMember {
            index,
            requires: crate::plugins::go::parse_go_mod_requires(&content),
            address: format!("//{}", project.relative_path.display()),
            root: project.root.clone(),
            module,
        });
    }

    let mut parsed_uses: HashMap<PathBuf, Vec<String>> = HashMap::new();
    let mut additions = Vec::new();
    for member in &members {
        let Some(go_work) = nearest[member.index].as_ref() else {
            continue;
        };
        if !parsed_uses.contains_key(go_work) {
            let content = std::fs::read_to_string(go_work)
                .with_context(|| format!("Failed to read {}", go_work.display()))?;
            parsed_uses.insert(
                go_work.clone(),
                crate::plugins::go::parse_go_work_uses(&content),
            );
        }
        let uses = &parsed_uses[go_work];
        let Some(go_work_dir) = go_work.parent() else {
            continue;
        };
        let listed: Vec<&GoWorkspaceMember> = members
            .iter()
            .filter(|candidate| {
                uses.iter()
                    .any(|use_path| paths_match(&go_work_dir.join(use_path), &candidate.root))
            })
            .collect();
        if !listed
            .iter()
            .any(|candidate| candidate.index == member.index)
        {
            continue;
        }
        for other in listed {
            if other.index == member.index {
                continue;
            }
            if !member
                .requires
                .iter()
                .any(|required| required == &other.module)
            {
                continue;
            }
            additions.push((
                member.index,
                other.module.clone(),
                other.address.clone(),
                other.root.clone(),
            ));
        }
    }

    for (index, module, address, root) in additions {
        let project_root = projects[index].root.clone();
        ensure_go_member_edge(
            &mut projects[index].dependencies,
            &project_root,
            &module,
            &address,
            &root,
        );
    }
    Ok(())
}

/// Nearest `go.work` at or above `project_dir`, stopping at `workspace_root`.
fn nearest_go_work(project_dir: &Path, workspace_root: &Path) -> Option<PathBuf> {
    let mut current = project_dir.to_path_buf();
    loop {
        if !current.starts_with(workspace_root) {
            return None;
        }
        let candidate = current.join("go.work");
        if candidate.is_file() {
            return Some(candidate);
        }
        if current == workspace_root || !current.pop() {
            return None;
        }
    }
}

fn paths_match(candidate: &Path, project_root: &Path) -> bool {
    if lexical_normalize(candidate) == lexical_normalize(project_root) {
        return true;
    }
    match (candidate.canonicalize(), project_root.canonicalize()) {
        (Ok(candidate), Ok(project_root)) => candidate == project_root,
        _ => false,
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Keep one edge to `address`. Rewrite a replace whose path canonicalizes
/// to that member; leave a missing or different replace in place.
fn ensure_go_member_edge(
    dependencies: &mut Vec<LocalDependency>,
    project_root: &Path,
    module: &str,
    address: &str,
    member_root: &Path,
) {
    if let Some(existing) = dependencies
        .iter_mut()
        .find(|dependency| go_dependency_is_member(dependency, address, project_root, member_root))
    {
        if !existing.path.to_string_lossy().starts_with("//") {
            existing.path = PathBuf::from(address);
        }
        return;
    }
    dependencies.push(LocalDependency {
        name: module.to_string(),
        path: PathBuf::from(address),
    });
}

fn go_dependency_is_member(
    dependency: &LocalDependency,
    address: &str,
    project_root: &Path,
    member_root: &Path,
) -> bool {
    let path = dependency.path.to_string_lossy();
    if path.starts_with("//") {
        return path.split(':').next() == Some(address);
    }
    let resolved = if dependency.path.is_absolute() {
        dependency.path.clone()
    } else {
        project_root.join(&dependency.path)
    };
    match (resolved.canonicalize(), member_root.canonicalize()) {
        (Ok(resolved), Ok(member)) => resolved == member,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CacheConfig;
    use crate::plugins::NodeJsPlugin;

    fn setup_registry() -> PluginRegistry {
        let mut registry = PluginRegistry::new();
        registry.register(Box::new(NodeJsPlugin));
        registry
    }

    #[test]
    fn test_discover_single_project() {
        let tmp = tempfile::tempdir().unwrap();
        let services_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&services_dir).unwrap();

        let pkg_json = services_dir.join("package.json");
        std::fs::write(
            &pkg_json,
            r#"{"name": "api", "version": "1.0.0", "scripts": {"test": "jest", "build": "tsc"}}"#,
        )
        .unwrap();

        // Create .git to mark workspace root (for gitignore handling)
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].metadata.name, "api");
        assert_eq!(projects[0].relative_path, PathBuf::from("services/api"));
        assert_eq!(projects[0].plugin_name, "nodejs");

        // Verify only detected targets are populated (from scripts)
        assert_eq!(
            projects[0].targets.get("test").map(|t| &t.command),
            Some(&"npm test".to_string())
        );
        assert_eq!(
            projects[0].targets.get("build").map(|t| &t.command),
            Some(&"npm run build".to_string())
        );
        // deps is always present
        assert_eq!(
            projects[0].targets.get("deps").map(|t| &t.command),
            Some(&"npm install".to_string())
        );
        // lint is not in scripts, so not present
        assert_eq!(projects[0].targets.get("lint"), None);

        // Check that //self: references are resolved to project address
        let test_target = projects[0].targets.get("test").unwrap();
        assert_eq!(
            test_target.depends_on,
            vec!["//services/api:deps".to_string()]
        );
    }

    #[test]
    fn default_outputs_leave_cache_policy_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(
            app.join("package.json"),
            r#"{"name":"app","scripts":{"build":"mkdir -p dist && tsc --outDir dist","test":"jest"}}"#,
        )
        .unwrap();

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        let targets = &projects[0].targets;

        let build = targets["build"].cache.as_ref().unwrap();
        assert_eq!(build.outputs.as_deref(), Some(&["dist/**".to_string()][..]));
        assert_eq!(
            build,
            &CacheConfig {
                outputs: Some(vec!["dist/**".to_string()]),
                ..Default::default()
            },
            "only outputs are filled; enabled, inputs, env, and runtime stay unset"
        );
        assert!(
            targets["test"].cache.is_none(),
            "a target without default outputs keeps no cache config"
        );
        assert!(targets["deps"].cache.is_none());

        // Output inference uses the final alias name and command. A custom
        // Go target is not a build until another target aliases it as one.
        let go = tmp.path().join("go-app");
        std::fs::create_dir_all(&go).unwrap();
        std::fs::write(go.join("go.mod"), "module example.com/app\n\ngo 1.22\n").unwrap();
        std::fs::write(
            go.join("aster.toml"),
            r#"
[targets]
compile = "go build -o bin/app ./cmd/app"
build = { alias = "compile" }
"#,
        )
        .unwrap();
        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        let project = projects
            .iter()
            .find(|project| project.plugin_name == "go")
            .unwrap();
        assert_eq!(
            project.targets["build"].cache.as_ref().unwrap().outputs,
            Some(vec!["bin/app".to_string()])
        );
    }

    #[test]
    fn test_discover_project_no_scripts() {
        let tmp = tempfile::tempdir().unwrap();
        let services_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&services_dir).unwrap();

        let pkg_json = services_dir.join("package.json");
        std::fs::write(&pkg_json, r#"{"name": "api", "version": "1.0.0"}"#).unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].metadata.name, "api");
        // deps and clean targets are defined (no scripts)
        assert_eq!(projects[0].targets.len(), 2);
        assert!(projects[0].targets.contains_key("deps"));
        assert!(projects[0].targets.contains_key("clean"));
    }

    #[test]
    fn test_discover_multiple_projects() {
        let tmp = tempfile::tempdir().unwrap();

        // Project 1
        let dir1 = tmp.path().join("services/api");
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::write(
            dir1.join("package.json"),
            r#"{"name": "api", "version": "1.0.0"}"#,
        )
        .unwrap();

        // Project 2
        let dir2 = tmp.path().join("services/web");
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(
            dir2.join("package.json"),
            r#"{"name": "web", "version": "2.0.0"}"#,
        )
        .unwrap();

        // Project 3 - nested
        let dir3 = tmp.path().join("libs/shared");
        std::fs::create_dir_all(&dir3).unwrap();
        std::fs::write(
            dir3.join("package.json"),
            r#"{"name": "shared", "version": "0.1.0"}"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 3);
        let names: Vec<&str> = projects.iter().map(|p| p.metadata.name.as_str()).collect();
        assert!(names.contains(&"api"));
        assert!(names.contains(&"web"));
        assert!(names.contains(&"shared"));
    }

    #[test]
    fn discovers_gradle_kotlin_dsl_modules_without_flattening_native_dependencies() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("settings.gradle.kts"),
            r#"rootProject.name = "sample"
include("shared", "app")
"#,
        )
        .unwrap();
        std::fs::write(tmp.path().join("gradlew"), "").unwrap();

        for module in ["shared", "app"] {
            let directory = tmp.path().join(module);
            std::fs::create_dir_all(directory.join("src/main/java")).unwrap();
            std::fs::write(
                directory.join(format!("{module}.gradle.kts")),
                if module == "app" {
                    r#"plugins { java }
dependencies { implementation(project(":shared")) }
"#
                } else {
                    "plugins { java }\n"
                },
            )
            .unwrap();
        }

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        assert_eq!(projects.len(), 2);
        let app = projects
            .iter()
            .find(|project| project.relative_path == Path::new("app"))
            .unwrap();
        assert_eq!(app.plugin_name, "gradle");
        assert_eq!(app.languages, vec!["java"]);
        assert_eq!(app.build_system.as_deref(), Some("gradle"));
        assert_eq!(app.targets["build"].command, "./gradlew :app:build");
        assert!(app.dependencies.is_empty());
        assert_eq!(app.targets["build"].depends_on, vec!["//app:deps"]);
    }

    #[test]
    fn discovers_maven_reactor_modules_without_flattening_native_dependencies() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("pom.xml"),
            r#"<project>
  <artifactId>sample-parent</artifactId>
  <packaging>pom</packaging>
  <modules><module>shared</module><module>app</module></modules>
</project>"#,
        )
        .unwrap();
        std::fs::write(tmp.path().join("mvnw"), "").unwrap();

        for module in ["shared", "app"] {
            let directory = tmp.path().join(module);
            std::fs::create_dir_all(directory.join("src/main/java")).unwrap();
            let dependencies = if module == "app" {
                "<dependencies><dependency><groupId>dev.example</groupId><artifactId>shared</artifactId></dependency></dependencies>"
            } else {
                ""
            };
            std::fs::write(
                directory.join("pom.xml"),
                format!("<project><artifactId>{module}</artifactId>{dependencies}</project>"),
            )
            .unwrap();
        }

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        assert_eq!(projects.len(), 2);
        let app = projects
            .iter()
            .find(|project| project.relative_path == Path::new("app"))
            .unwrap();
        assert_eq!(app.plugin_name, "maven");
        assert_eq!(app.languages, vec!["java"]);
        assert_eq!(app.build_system.as_deref(), Some("maven"));
        assert_eq!(
            app.targets["build"].command,
            "./mvnw -pl :app -am package -DskipTests"
        );
        assert!(app.dependencies.is_empty());
        assert_eq!(app.targets["build"].depends_on, vec!["//app:deps"]);
    }

    #[test]
    fn test_discover_respects_gitignore() {
        let tmp = tempfile::tempdir().unwrap();

        // Regular project
        let dir1 = tmp.path().join("services/api");
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::write(
            dir1.join("package.json"),
            r#"{"name": "api", "version": "1.0.0"}"#,
        )
        .unwrap();

        // Project in ignored directory
        let dir2 = tmp.path().join("node_modules/some-dep");
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(
            dir2.join("package.json"),
            r#"{"name": "some-dep", "version": "1.0.0"}"#,
        )
        .unwrap();

        // Create .git and .gitignore
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(tmp.path().join(".gitignore"), "node_modules/\n").unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        // Only the api project should be found, not the one in node_modules
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].metadata.name, "api");
    }

    #[test]
    fn discover_skips_git_and_node_modules_without_gitignore() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("package.json"), r#"{"name": "app"}"#).unwrap();

        let nested = app.join("node_modules/is-odd");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("package.json"), r#"{"name": "is-odd"}"#).unwrap();
        // A file with a skipped name is not a directory and is not a project.
        std::fs::write(tmp.path().join("node_modules"), "not a directory").unwrap();

        let git_project = tmp.path().join(".git/x");
        std::fs::create_dir_all(&git_project).unwrap();
        std::fs::write(git_project.join("package.json"), r#"{"name": "git-x"}"#).unwrap();

        for (dir, name) in [
            ("vendor/lib", "vendor-lib"),
            ("dist/pkg", "dist-pkg"),
            ("build/out", "build-out"),
        ] {
            let path = tmp.path().join(dir);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(
                path.join("package.json"),
                format!(r#"{{"name": "{name}"}}"#),
            )
            .unwrap();
        }

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        let paths: Vec<String> = projects
            .iter()
            .map(|project| project.relative_path.display().to_string())
            .collect();

        assert!(paths.contains(&"app".to_string()), "{paths:?}");
        assert!(paths.contains(&"vendor/lib".to_string()), "{paths:?}");
        assert!(paths.contains(&"dist/pkg".to_string()), "{paths:?}");
        assert!(paths.contains(&"build/out".to_string()), "{paths:?}");
        assert!(
            !paths
                .iter()
                .any(|path| path.contains("node_modules") || path.starts_with(".git")),
            "{paths:?}"
        );
    }

    #[test]
    fn ignored_project_node_modules_stays_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(tmp.path().join("aster.toml"), "ignore = [\"hidden/**\"]\n").unwrap();

        let hidden = tmp.path().join("hidden/app");
        std::fs::create_dir_all(hidden.join("node_modules/pkg")).unwrap();
        std::fs::write(hidden.join("package.json"), r#"{"name": "hidden-app"}"#).unwrap();
        std::fs::write(
            hidden.join("node_modules/pkg/package.json"),
            r#"{"name": "pkg"}"#,
        )
        .unwrap();

        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("package.json"), r#"{"name": "app"}"#).unwrap();

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].relative_path, PathBuf::from("app"));
    }

    #[test]
    fn test_discover_merges_aster_toml() {
        let tmp = tempfile::tempdir().unwrap();

        let project_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&project_dir).unwrap();

        // package.json with scripts
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name": "api", "version": "1.0.0", "scripts": {"test": "jest", "build": "tsc", "lint": "eslint ."}}"#,
        )
        .unwrap();

        // aster.toml with name override and custom lint target
        std::fs::write(
            project_dir.join("aster.toml"),
            r#"
name = "api-service"
depends_on = ["//libs/shared:build"]

[targets]
lint = "npm run lint:ci"
"#,
        )
        .unwrap();

        let shared_dir = tmp.path().join("libs/shared");
        std::fs::create_dir_all(&shared_dir).unwrap();
        std::fs::write(
            shared_dir.join("package.json"),
            r#"{"name": "shared", "version": "1.0.0", "scripts": {"build": "tsc"}}"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 2);
        let api = projects
            .iter()
            .find(|project| project.metadata.name == "api-service")
            .unwrap();

        // Custom lint target from aster.toml overrides detected
        assert_eq!(
            api.targets.get("lint").map(|t| &t.command),
            Some(&"npm run lint:ci".to_string())
        );
        // Detected targets still present
        assert_eq!(
            api.targets.get("test").map(|t| &t.command),
            Some(&"npm test".to_string())
        );
        assert_eq!(
            api.targets.get("build").map(|t| &t.command),
            Some(&"npm run build".to_string())
        );

        // depends_on should be in dependencies
        assert!(api
            .dependencies
            .iter()
            .any(|d| d.name == "//libs/shared:build"));
    }

    #[test]
    fn test_discover_aster_toml_adds_targets() {
        let tmp = tempfile::tempdir().unwrap();

        let project_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&project_dir).unwrap();

        // package.json with only test script
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name": "api", "scripts": {"test": "jest"}}"#,
        )
        .unwrap();

        // aster.toml adds deploy target
        std::fs::write(
            project_dir.join("aster.toml"),
            r#"
[targets]
deploy = "npm run deploy"
"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 1);

        // Detected test target present
        assert_eq!(
            projects[0].targets.get("test").map(|t| &t.command),
            Some(&"npm test".to_string())
        );
        // Custom deploy target from aster.toml added (with empty depends_on)
        assert_eq!(
            projects[0].targets.get("deploy").map(|t| &t.command),
            Some(&"npm run deploy".to_string())
        );
        assert!(projects[0]
            .targets
            .get("deploy")
            .unwrap()
            .depends_on
            .is_empty());
        // Total: test (detected) + deps (detected) + deploy (custom) + clean (detected) = 4
        assert_eq!(projects[0].targets.len(), 4);
    }

    #[test]
    fn discover_projects_rejects_a_self_dependency() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        let project = tmp.path().join("m");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("package.json"),
            r#"{"name":"m","version":"1.0.0"}"#,
        )
        .unwrap();
        // `//self:build` resolves to `//m:build` and must survive normalization.
        std::fs::write(
            project.join("aster.toml"),
            r#"
[targets.build]
command = "echo m"
depends_on = ["//self:build"]
"#,
        )
        .unwrap();

        let error = discover_projects(tmp.path(), &setup_registry()).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("//m:build -> //m:build"),
            "self-dependency was dropped or not reported: {message}"
        );
    }

    #[test]
    fn test_discover_name_collision() {
        let tmp = tempfile::tempdir().unwrap();

        // Two projects with same name "core"
        let dir1 = tmp.path().join("services/core");
        std::fs::create_dir_all(&dir1).unwrap();
        std::fs::write(
            dir1.join("package.json"),
            r#"{"name": "core", "version": "1.0.0"}"#,
        )
        .unwrap();

        let dir2 = tmp.path().join("libs/core");
        std::fs::create_dir_all(&dir2).unwrap();
        std::fs::write(
            dir2.join("package.json"),
            r#"{"name": "core", "version": "2.0.0"}"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 2);
        // Both should be renamed to core-nodejs
        for project in &projects {
            assert_eq!(project.metadata.name, "core-nodejs");
        }
    }

    #[test]
    fn rejects_colocated_language_projects_with_the_same_address() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("app");
        std::fs::create_dir_all(project_dir.join("src")).unwrap();
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name":"app","scripts":{"build":"echo node"}}"#,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("Cargo.toml"),
            r#"[package]
name = "app-rust"
version = "0.1.0"
edition = "2021"
"#,
        )
        .unwrap();
        std::fs::write(project_dir.join("src/lib.rs"), "").unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = PluginRegistry::with_all_plugins();
        let error = discover_projects(tmp.path(), &registry).unwrap_err();
        assert!(error
            .to_string()
            .contains("Multiple projects resolve to //app"));
    }

    #[test]
    fn rejects_missing_target_dependency() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("app");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name":"app","scripts":{"build":"echo build"}}"#,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("aster.toml"),
            r#"
[targets.deploy]
command = "echo deploy"
depends_on = ["//missing:build"]
"#,
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let error = discover_projects(tmp.path(), &setup_registry()).unwrap_err();
        assert!(error
            .to_string()
            .contains("depends on missing target //missing:build"));
    }

    #[test]
    fn project_depends_on_names_the_missing_project() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("p");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name":"p","scripts":{"build":"echo build"}}"#,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("aster.toml"),
            "depends_on = [\"//nope\"]\n",
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let error = discover_projects(tmp.path(), &setup_registry())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("project //p depends on missing project //nope"),
            "{error}"
        );
        assert!(!error.contains("//nope:build"), "{error}");
    }

    #[test]
    fn sparse_checkout_drops_dependency_outside_cone() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("app");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name":"app","scripts":{"build":"echo build"}}"#,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("aster.toml"),
            r#"
[targets.deploy]
command = "echo deploy"
depends_on = ["//missing:build"]
"#,
        )
        .unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(args)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "core.sparseCheckout", "true"]);

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        let deploy = &projects[0].targets["deploy"];
        assert!(deploy.depends_on.is_empty());

        // A checked-out project with no such target is still a typo.
        std::fs::create_dir(tmp.path().join("missing")).unwrap();
        let error = discover_projects(tmp.path(), &setup_registry()).unwrap_err();
        assert!(error
            .to_string()
            .contains("depends on missing target //missing:build"));
    }

    #[test]
    fn rejects_alias_to_missing_target() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("app");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name":"app","scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("aster.toml"),
            r#"
[targets]
check = { alias = "typo" }
"#,
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let error = discover_projects(tmp.path(), &setup_registry()).unwrap_err();
        assert!(error
            .to_string()
            .contains("target //app:check depends on missing target //app:typo"));
    }

    #[test]
    fn rejects_external_alias_source() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("app");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("package.json"),
            r#"{"name":"app","scripts":{"test":"node --test"}}"#,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("aster.toml"),
            r#"
[targets]
check = { alias = "//other:test" }
"#,
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let error = discover_projects(tmp.path(), &setup_registry()).unwrap_err();
        assert!(error
            .to_string()
            .contains("aliases must use a local target name or //self:<target>"));
    }

    #[test]
    fn inferred_build_dependency_is_omitted_when_dependency_has_no_build_target() {
        let tmp = tempfile::tempdir().unwrap();
        let lib_dir = tmp.path().join("packages/lib");
        let app_dir = tmp.path().join("packages/app");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(
            lib_dir.join("package.json"),
            r#"{"name":"lib","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            app_dir.join("package.json"),
            r#"{
  "name":"app",
  "scripts":{"test":"node --test"},
  "dependencies":{"lib":"file:../lib"}
}"#,
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        let app = projects
            .iter()
            .find(|project| project.relative_path == Path::new("packages/app"))
            .unwrap();
        assert!(!app
            .targets
            .get("test")
            .unwrap()
            .depends_on
            .contains(&"//packages/lib:build".to_string()));
    }

    #[test]
    fn test_discover_empty_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert!(projects.is_empty());
    }

    #[test]
    fn test_discover_with_file_dependencies() {
        let tmp = tempfile::tempdir().unwrap();

        // Shared lib
        let lib_dir = tmp.path().join("libs/shared");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::write(
            lib_dir.join("package.json"),
            r#"{"name": "shared", "version": "1.0.0"}"#,
        )
        .unwrap();

        // Project depending on shared
        let api_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&api_dir).unwrap();
        std::fs::write(
            api_dir.join("package.json"),
            r#"{
                "name": "api",
                "version": "1.0.0",
                "dependencies": {
                    "shared": "file:../../libs/shared"
                }
            }"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 2);

        let api_project = projects.iter().find(|p| p.metadata.name == "api").unwrap();
        assert_eq!(api_project.dependencies.len(), 1);
        assert_eq!(api_project.dependencies[0].name, "shared");
    }

    #[test]
    fn test_discover_target_detection_by_plugin() {
        use crate::plugins::{ElixirPlugin, PythonPlugin};

        let tmp = tempfile::tempdir().unwrap();

        // Node.js project with scripts
        let node_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::write(
            node_dir.join("package.json"),
            r#"{"name": "api", "scripts": {"test": "jest", "build": "tsc"}}"#,
        )
        .unwrap();

        // Elixir project (test and build always available, lint only if credo present)
        let elixir_dir = tmp.path().join("services/backend");
        std::fs::create_dir_all(&elixir_dir).unwrap();
        std::fs::write(
            elixir_dir.join("mix.exs"),
            r#"
defmodule Backend.MixProject do
  use Mix.Project

  def project do
    [app: :backend]
  end

  defp deps do
    [{:credo, "~> 1.7"}]
  end
end
"#,
        )
        .unwrap();

        // Python project with pytest and ruff
        let python_dir = tmp.path().join("libs/ml");
        std::fs::create_dir_all(&python_dir).unwrap();
        std::fs::write(
            python_dir.join("pyproject.toml"),
            r#"
[project]
name = "ml"
version = "1.0.0"

[tool.pytest.ini_options]
testpaths = ["tests"]

[tool.ruff]
line-length = 100
"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        // Register all plugins
        let mut registry = PluginRegistry::new();
        registry.register(Box::new(NodeJsPlugin));
        registry.register(Box::new(ElixirPlugin));
        registry.register(Box::new(PythonPlugin));

        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 3);

        // Verify Node.js targets (detected from scripts)
        let node_project = projects.iter().find(|p| p.plugin_name == "nodejs").unwrap();
        assert_eq!(
            node_project.targets.get("test").map(|t| &t.command),
            Some(&"npm test".to_string())
        );
        assert_eq!(
            node_project.targets.get("build").map(|t| &t.command),
            Some(&"npm run build".to_string())
        );
        assert_eq!(
            node_project.targets.get("deps").map(|t| &t.command),
            Some(&"npm install".to_string())
        );
        // lint not in scripts, so not present
        assert_eq!(node_project.targets.get("lint"), None);

        // Verify Elixir targets (test/build/deps always, lint if credo present)
        let elixir_project = projects.iter().find(|p| p.plugin_name == "elixir").unwrap();
        assert_eq!(
            elixir_project.targets.get("test").map(|t| &t.command),
            Some(&"mix test".to_string())
        );
        assert_eq!(
            elixir_project.targets.get("build").map(|t| &t.command),
            Some(&"mix compile".to_string())
        );
        assert_eq!(
            elixir_project.targets.get("deps").map(|t| &t.command),
            Some(&"mix deps.get".to_string())
        );
        assert_eq!(
            elixir_project.targets.get("lint").map(|t| &t.command),
            Some(&"mix credo".to_string())
        );

        // Verify Python targets (detected from config sections)
        let python_project = projects.iter().find(|p| p.plugin_name == "python").unwrap();
        assert_eq!(
            python_project.targets.get("test").map(|t| &t.command),
            Some(&"pytest".to_string())
        );
        // Python has no auto-detected build target (use aster.toml if needed)
        assert_eq!(python_project.targets.get("build"), None);
        assert_eq!(
            python_project.targets.get("deps").map(|t| &t.command),
            Some(&"pip install -e .".to_string())
        );
        assert_eq!(
            python_project.targets.get("lint").map(|t| &t.command),
            Some(&"ruff check .".to_string())
        );
    }

    #[test]
    fn test_discover_elixir_no_credo() {
        use crate::plugins::ElixirPlugin;

        let tmp = tempfile::tempdir().unwrap();

        // Elixir project without credo
        let elixir_dir = tmp.path().join("services/backend");
        std::fs::create_dir_all(&elixir_dir).unwrap();
        std::fs::write(
            elixir_dir.join("mix.exs"),
            r#"
defmodule Backend.MixProject do
  use Mix.Project

  def project do
    [app: :backend]
  end

  defp deps do
    [{:jason, "~> 1.4"}]
  end
end
"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let mut registry = PluginRegistry::new();
        registry.register(Box::new(ElixirPlugin));

        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 1);
        let project = &projects[0];

        // test, build, and deps always available
        assert_eq!(
            project.targets.get("test").map(|t| &t.command),
            Some(&"mix test".to_string())
        );
        assert_eq!(
            project.targets.get("build").map(|t| &t.command),
            Some(&"mix compile".to_string())
        );
        assert_eq!(
            project.targets.get("deps").map(|t| &t.command),
            Some(&"mix deps.get".to_string())
        );
        // lint NOT available (no credo)
        assert_eq!(project.targets.get("lint"), None);
    }

    #[test]
    fn test_discover_ignores_patterns() {
        let tmp = tempfile::tempdir().unwrap();

        // Create workspace aster.toml with ignore patterns
        std::fs::write(
            tmp.path().join("aster.toml"),
            r#"
ignore = [
    "vendor/**",
    "examples/**",
]
"#,
        )
        .unwrap();

        // Project that should be discovered
        let api_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&api_dir).unwrap();
        std::fs::write(
            api_dir.join("package.json"),
            r#"{"name": "api", "version": "1.0.0"}"#,
        )
        .unwrap();

        // Project in vendor (should be ignored)
        let vendor_dir = tmp.path().join("vendor/some-lib");
        std::fs::create_dir_all(&vendor_dir).unwrap();
        std::fs::write(
            vendor_dir.join("package.json"),
            r#"{"name": "some-lib", "version": "1.0.0"}"#,
        )
        .unwrap();

        // Project in examples (should be ignored)
        let example_dir = tmp.path().join("examples/demo");
        std::fs::create_dir_all(&example_dir).unwrap();
        std::fs::write(
            example_dir.join("package.json"),
            r#"{"name": "demo", "version": "1.0.0"}"#,
        )
        .unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        // Only the api project should be discovered
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].metadata.name, "api");
    }

    #[test]
    fn test_discover_ignores_nested_pattern() {
        let tmp = tempfile::tempdir().unwrap();

        // Ignore all node_modules anywhere
        std::fs::write(
            tmp.path().join("aster.toml"),
            r#"
ignore = ["**/node_modules/**"]
"#,
        )
        .unwrap();

        // Normal project
        let api_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&api_dir).unwrap();
        std::fs::write(
            api_dir.join("package.json"),
            r#"{"name": "api", "version": "1.0.0"}"#,
        )
        .unwrap();

        // Project inside node_modules (should be ignored)
        let nm_dir = tmp.path().join("services/api/node_modules/some-pkg");
        std::fs::create_dir_all(&nm_dir).unwrap();
        std::fs::write(
            nm_dir.join("package.json"),
            r#"{"name": "some-pkg", "version": "1.0.0"}"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        // Only api should be discovered
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].metadata.name, "api");
    }

    #[test]
    fn test_discover_no_ignore_patterns() {
        let tmp = tempfile::tempdir().unwrap();

        // Empty aster.toml (no ignore patterns)
        std::fs::write(tmp.path().join("aster.toml"), "").unwrap();

        let api_dir = tmp.path().join("services/api");
        std::fs::create_dir_all(&api_dir).unwrap();
        std::fs::write(
            api_dir.join("package.json"),
            r#"{"name": "api", "version": "1.0.0"}"#,
        )
        .unwrap();

        let registry = setup_registry();
        let projects = discover_projects(tmp.path(), &registry).unwrap();

        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].metadata.name, "api");
    }

    #[test]
    fn test_discover_skips_elixir_umbrella_root() {
        use crate::plugins::ElixirPlugin;

        let tmp = tempfile::tempdir().unwrap();

        // Umbrella root - should be skipped
        let umbrella_dir = tmp.path().join("src/elixir");
        std::fs::create_dir_all(&umbrella_dir).unwrap();
        std::fs::write(
            umbrella_dir.join("mix.exs"),
            r#"
defmodule ArchAstro.Umbrella.MixProject do
  use Mix.Project

  def project do
    [
      apps_path: ".",
      config_path: "umbrella.config.exs",
      start_permanent: Mix.env() == :prod,
      deps: []
    ]
  end
end
"#,
        )
        .unwrap();

        // Child app 1 - should be discovered
        let core_dir = umbrella_dir.join("core");
        std::fs::create_dir_all(&core_dir).unwrap();
        std::fs::write(
            core_dir.join("mix.exs"),
            r#"
defmodule ArchAstroCore.MixProject do
  use Mix.Project

  def project do
    [
      app: :archastro_core,
      version: "0.1.0",
      deps: deps()
    ]
  end

  defp deps do
    [{:archastro_config, in_umbrella: true}]
  end
end
"#,
        )
        .unwrap();

        // Child app 2 - should be discovered
        let config_dir = umbrella_dir.join("config_app");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("mix.exs"),
            r#"
defmodule ArchAstroConfig.MixProject do
  use Mix.Project

  def project do
    [
      app: :archastro_config,
      version: "0.1.0"
    ]
  end
end
"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let mut registry = PluginRegistry::new();
        registry.register(Box::new(ElixirPlugin));

        let projects = discover_projects(tmp.path(), &registry).unwrap();

        // Should find 3 projects: umbrella root + 2 child apps
        assert_eq!(projects.len(), 3);

        let names: Vec<&str> = projects.iter().map(|p| p.metadata.name.as_str()).collect();
        assert!(names.contains(&"archastro_core"));
        assert!(names.contains(&"archastro_config"));
        // Umbrella root should be in the list with synthetic name
        assert!(names.contains(&"elixir_umbrella"));

        // Umbrella root should only have deps target
        let umbrella = projects
            .iter()
            .find(|p| p.metadata.name == "elixir_umbrella")
            .unwrap();
        assert_eq!(umbrella.targets.len(), 1);
        assert!(umbrella.targets.contains_key("deps"));
    }

    #[test]
    fn test_discover_umbrella_child_dependencies() {
        use crate::plugins::ElixirPlugin;

        let tmp = tempfile::tempdir().unwrap();

        // Umbrella root
        let umbrella_dir = tmp.path().join("src/elixir");
        std::fs::create_dir_all(&umbrella_dir).unwrap();
        std::fs::write(
            umbrella_dir.join("mix.exs"),
            r#"
defmodule MyUmbrella.MixProject do
  use Mix.Project
  def project do
    [apps_path: "."]
  end
end
"#,
        )
        .unwrap();

        // Child app with in_umbrella dependency
        let app_dir = umbrella_dir.join("my_app");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(
            app_dir.join("mix.exs"),
            r#"
defmodule MyApp.MixProject do
  use Mix.Project

  def project do
    [app: :my_app, version: "0.1.0", deps: deps()]
  end

  defp deps do
    [{:my_lib, in_umbrella: true}]
  end
end
"#,
        )
        .unwrap();

        // Dependency app
        let lib_dir = umbrella_dir.join("my_lib");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::write(
            lib_dir.join("mix.exs"),
            r#"
defmodule MyLib.MixProject do
  use Mix.Project

  def project do
    [app: :my_lib, version: "0.1.0"]
  end
end
"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let mut registry = PluginRegistry::new();
        registry.register(Box::new(ElixirPlugin));

        let projects = discover_projects(tmp.path(), &registry).unwrap();

        // 3 projects: umbrella root + 2 child apps
        assert_eq!(projects.len(), 3);

        // Find the app that depends on the lib
        let my_app = projects
            .iter()
            .find(|p| p.metadata.name == "my_app")
            .unwrap();

        // Verify it has the in_umbrella dependency resolved to the project address
        assert_eq!(my_app.dependencies.len(), 1);
        assert_eq!(my_app.dependencies[0].name, "my_lib");
        // in_umbrella dependencies are resolved to project addresses (//path)
        assert_eq!(
            my_app.dependencies[0].path,
            std::path::PathBuf::from("//src/elixir/my_lib")
        );
    }

    #[test]
    fn test_discover_umbrella_mismatched_names() {
        use crate::plugins::ElixirPlugin;

        let tmp = tempfile::tempdir().unwrap();

        // Umbrella root
        let umbrella_dir = tmp.path().join("src/elixir");
        std::fs::create_dir_all(&umbrella_dir).unwrap();
        std::fs::write(
            umbrella_dir.join("mix.exs"),
            r#"
defmodule MyUmbrella.MixProject do
  use Mix.Project
  def project do
    [apps_path: "."]
  end
end
"#,
        )
        .unwrap();

        // Child app depending on app with different directory name
        let app_dir = umbrella_dir.join("core");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(
            app_dir.join("mix.exs"),
            r#"
defmodule Core.MixProject do
  use Mix.Project

  def project do
    [app: :archastro_core, version: "0.1.0", deps: deps()]
  end

  defp deps do
    [{:archastro_config, in_umbrella: true}]
  end
end
"#,
        )
        .unwrap();

        // Dependency app with different directory name than app name
        // Directory: "config" but app: :archastro_config
        let config_dir = umbrella_dir.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("mix.exs"),
            r#"
defmodule Config.MixProject do
  use Mix.Project

  def project do
    [app: :archastro_config, version: "0.1.0"]
  end
end
"#,
        )
        .unwrap();

        std::fs::create_dir(tmp.path().join(".git")).unwrap();

        let mut registry = PluginRegistry::new();
        registry.register(Box::new(ElixirPlugin));

        let projects = discover_projects(tmp.path(), &registry).unwrap();

        // 3 projects: umbrella root + 2 child apps
        assert_eq!(projects.len(), 3);

        // Find the core app
        let core = projects
            .iter()
            .find(|p| p.metadata.name == "archastro_core")
            .unwrap();

        // Verify in_umbrella dependency is resolved by app name, not directory name
        assert_eq!(core.dependencies.len(), 1);
        assert_eq!(core.dependencies[0].name, "archastro_config");
        // Resolved to the actual project path (config directory)
        assert_eq!(
            core.dependencies[0].path,
            std::path::PathBuf::from("//src/elixir/config")
        );
    }

    #[test]
    fn discovers_ruby_sibling_gems_and_resolves_runtime_dependencies_by_name() {
        use crate::plugins::RubyPlugin;

        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        for (directory, name, dependency) in [
            ("gems/shared", "shared", None),
            ("gems/app", "app", Some("shared")),
        ] {
            let project = tmp.path().join(directory);
            std::fs::create_dir_all(project.join("test")).unwrap();
            std::fs::write(project.join("Gemfile"), "gemspec\n").unwrap();
            std::fs::write(
                project.join(format!("{name}.gemspec")),
                format!(
                    "Gem::Specification.new do |s|\n  s.name = '{name}'\n{}end\n",
                    dependency
                        .map(|value| format!("  s.add_dependency '{value}'\n"))
                        .unwrap_or_default()
                ),
            )
            .unwrap();
            std::fs::write(
                project.join("Rakefile"),
                "require 'rake/testtask'\nRake::TestTask.new\n",
            )
            .unwrap();
        }

        let mut registry = PluginRegistry::new();
        registry.register(Box::new(RubyPlugin));
        let projects = discover_projects(tmp.path(), &registry).unwrap();
        assert_eq!(projects.len(), 2);
        let app = projects
            .iter()
            .find(|project| project.metadata.name == "app")
            .unwrap();
        assert_eq!(app.dependencies.len(), 1);
        assert_eq!(app.dependencies[0].path, Path::new("//gems/shared"));
        assert_eq!(app.targets["test"].command, "bundle exec rake test");
    }

    #[test]
    fn skips_pyproject_without_a_project_name_and_keeps_other_parse_errors_fatal() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("pyproject.toml"),
            "[tool.ruff]\nline-length = 100\n",
        )
        .unwrap();
        let svc = tmp.path().join("svc");
        std::fs::create_dir(&svc).unwrap();
        std::fs::write(svc.join("package.json"), r#"{"name":"svc"}"#).unwrap();
        let poetry = tmp.path().join("poetry-app");
        std::fs::create_dir(&poetry).unwrap();
        std::fs::write(
            poetry.join("pyproject.toml"),
            "[tool.poetry]\nname = \"poetry-app\"\n",
        )
        .unwrap();

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        let addresses: Vec<String> = projects
            .iter()
            .map(|project| format!("//{}", project.relative_path.display()))
            .collect();
        assert!(addresses.contains(&"//svc".to_string()));
        assert!(addresses.contains(&"//poetry-app".to_string()));
        assert!(
            !projects
                .iter()
                .any(|project| project.relative_path.as_os_str().is_empty()),
            "a nameless root pyproject.toml must not become a project: {addresses:?}"
        );

        std::fs::write(tmp.path().join("pyproject.toml"), "[\n").unwrap();
        let error = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap_err();
        assert!(
            error.to_string().contains("Failed to parse python project"),
            "{error:#}"
        );

        std::fs::write(
            tmp.path().join("pyproject.toml"),
            "[tool.ruff]\nline-length = 100\n",
        )
        .unwrap();
        std::fs::write(svc.join("package.json"), "{").unwrap();
        let error = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap_err();
        assert!(
            error.to_string().contains("Failed to parse nodejs project"),
            "other plugins' parse failures stay fatal: {error:#}"
        );
    }

    #[test]
    fn uv_virtual_workspace_root_is_skipped_and_member_dependencies_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("pyproject.toml"),
            "[tool.uv.workspace]\nmembers = [\"pkg\", \"lib\"]\n",
        )
        .unwrap();
        let lib = tmp.path().join("lib");
        std::fs::create_dir(&lib).unwrap();
        std::fs::write(lib.join("pyproject.toml"), "[project]\nname = \"lib\"\n").unwrap();
        std::fs::write(
            lib.join("aster.toml"),
            "[targets.build]\ncommand = \"true\"\n",
        )
        .unwrap();
        let pkg = tmp.path().join("pkg");
        std::fs::create_dir(&pkg).unwrap();
        std::fs::write(
            pkg.join("pyproject.toml"),
            r#"
[project]
name = "pkg"
dependencies = ["lib"]

[tool.uv.sources]
lib = { workspace = true }

[tool.pytest.ini_options]
testpaths = ["tests"]
"#,
        )
        .unwrap();

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        assert!(
            !projects
                .iter()
                .any(|project| project.relative_path.as_os_str().is_empty()),
            "uv virtual workspace root must not be a project"
        );
        let pkg_project = projects
            .iter()
            .find(|project| project.relative_path == Path::new("pkg"))
            .expect("member pkg");
        assert!(
            pkg_project.dependencies.iter().any(|dependency| {
                dependency.name == "lib" && dependency.path == Path::new("//lib")
            }),
            "workspace dependency was not resolved: {:?}",
            pkg_project.dependencies
        );
        assert!(
            pkg_project.targets["test"]
                .depends_on
                .contains(&"//lib:build".to_string()),
            "resolved workspace dependency did not become a target edge: {:?}",
            pkg_project.targets["test"].depends_on
        );
    }

    fn project<'a>(projects: &'a [DiscoveredProject], path: &str) -> &'a DiscoveredProject {
        projects
            .iter()
            .find(|project| project.relative_path == Path::new(path))
            .unwrap_or_else(|| panic!("missing project {path}"))
    }

    fn edge_count(target: &Target, edge: &str) -> usize {
        target
            .depends_on
            .iter()
            .filter(|dependency| dependency == &edge)
            .count()
    }

    #[test]
    fn project_level_depends_on_unions_onto_configured_targets() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        let write = |path: &str, content: &str| {
            let full = tmp.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        };
        write(
            "a/package.json",
            r#"{"name":"a","scripts":{"build":"echo a"}}"#,
        );
        write(
            "b/package.json",
            r#"{"name":"b","scripts":{"build":"echo b","test":"echo test","lint":"echo lint","format":"echo format"}}"#,
        );
        write(
            "b/aster.toml",
            r#"
depends_on = ["//a:build"]

[targets.build]
command = "echo overridden"
depends_on = ["//b:lint"]

[targets.only]
command = "echo only"

[targets.deps]
command = "echo deps"

[targets.format]
command = "echo format-override"
"#,
        );
        write(
            "c/package.json",
            r#"{"name":"c","scripts":{"build":"echo c","test":"echo test","format":"echo format"}}"#,
        );
        write(
            "c/aster.toml",
            r#"
[targets.build]
command = "echo c-override"
depends_on = ["//c:test"]

[targets.extra]
command = "echo extra"
"#,
        );
        write(
            "e/package.json",
            r#"{"name":"e","scripts":{"build":"echo e","format":"echo format"}}"#,
        );
        write("e/aster.toml", "depends_on = [\"//a:build\"]\n");
        write(
            "selfish/package.json",
            r#"{"name":"selfish","scripts":{"build":"echo selfish"}}"#,
        );
        write(
            "selfish/aster.toml",
            r#"
depends_on = ["//selfish", "//a"]

[targets.build]
command = "echo selfish"
depends_on = ["//a:build"]

[targets.only]
command = "echo only"
"#,
        );

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        let b = project(&projects, "b");
        assert_eq!(
            b.targets["build"].depends_on,
            vec!["//b:lint".to_string(), "//a:build".to_string()],
            "rich depends_on must keep the project edge"
        );
        assert_eq!(b.targets["only"].depends_on, vec!["//a:build".to_string()]);
        assert!(
            b.targets["deps"].depends_on.is_empty(),
            "deps must not gain the project edge: {:?}",
            b.targets["deps"].depends_on
        );
        assert_eq!(edge_count(&b.targets["test"], "//a:build"), 1);
        assert_eq!(edge_count(&b.targets["lint"], "//a:build"), 1);
        assert!(
            b.targets["format"]
                .depends_on
                .contains(&"//a:build".to_string()),
            "a configured format override must gain the project edge: {:?}",
            b.targets["format"].depends_on
        );
        assert!(
            !b.targets["clean"]
                .depends_on
                .contains(&"//a:build".to_string()),
            "detected-only clean must stay unchanged: {:?}",
            b.targets["clean"].depends_on
        );

        let c = project(&projects, "c");
        assert_eq!(c.targets["build"].depends_on, vec!["//c:test".to_string()]);
        assert!(c.targets["extra"].depends_on.is_empty());
        assert!(
            c.targets.values().all(|target| {
                !target
                    .depends_on
                    .iter()
                    .any(|dependency| dependency == "//a:build")
            }),
            "a project without project depends_on must gain no edge: {:?}",
            c.targets
        );

        let e = project(&projects, "e");
        assert_eq!(edge_count(&e.targets["build"], "//a:build"), 1);
        assert!(
            !e.targets["format"]
                .depends_on
                .contains(&"//a:build".to_string()),
            "detected-only format must stay unchanged: {:?}",
            e.targets["format"].depends_on
        );
        assert!(!e.targets["clean"]
            .depends_on
            .contains(&"//a:build".to_string()));

        let selfish = project(&projects, "selfish");
        assert_eq!(
            selfish.targets["build"].depends_on,
            vec!["//a:build".to_string()],
            "a target must not depend on its own address"
        );
        assert!(selfish.targets["only"]
            .depends_on
            .contains(&"//selfish:build".to_string()));
        assert!(selfish.targets["only"]
            .depends_on
            .contains(&"//a:build".to_string()));
    }

    #[test]
    fn project_level_depends_on_skips_a_selected_by_join_of_that_project() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        let write = |path: &str, content: &str| {
            let full = tmp.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        };
        write(
            "a/package.json",
            r#"{"name":"a","scripts":{"build":"echo a","test":"echo test"}}"#,
        );
        write(
            "b/package.json",
            r#"{"name":"b","scripts":{"build":"echo b","test":"echo test"}}"#,
        );
        write(
            "b/aster.toml",
            r#"
depends_on = ["//a"]

[targets.reads]
command = "echo reads"
selected_by = ["//a:test"]

[targets.test-ci]
command = "echo ci"
depends_on = ["//self:reads"]

[targets.ship]
command = "echo ship"
"#,
        );

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        let b = project(&projects, "b");
        assert!(
            !b.targets["reads"]
                .depends_on
                .contains(&"//a:build".to_string()),
            "a selected_by joiner must not gain the joined project's build edge: {:?}",
            b.targets["reads"].depends_on
        );
        assert!(
            !b.targets["test-ci"]
                .depends_on
                .contains(&"//a:build".to_string()),
            "a target that runs the joiner must not gain that edge: {:?}",
            b.targets["test-ci"].depends_on
        );
        assert_eq!(
            b.targets["test-ci"].depends_on,
            vec!["//b:reads".to_string()]
        );
        assert!(
            b.targets["ship"]
                .depends_on
                .contains(&"//a:build".to_string()),
            "an unrelated configured target still gains the project edge: {:?}",
            b.targets["ship"].depends_on
        );
        assert_eq!(edge_count(&b.targets["build"], "//a:build"), 1);
        assert_eq!(edge_count(&b.targets["test"], "//a:build"), 1);
    }

    #[test]
    fn sparse_checkout_does_not_attach_project_depends_on_outside_the_cone() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(
            app.join("package.json"),
            r#"{"name":"app","scripts":{"build":"echo app"}}"#,
        )
        .unwrap();
        std::fs::write(
            app.join("aster.toml"),
            r#"
depends_on = ["//outside"]

[targets.build]
command = "echo app"
depends_on = ["//app:gate"]

[targets.gate]
depends_on = ["//app:deps"]
"#,
        )
        .unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(tmp.path())
                .args(args)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "core.sparseCheckout", "true"]);

        let projects = discover_projects(tmp.path(), &setup_registry()).unwrap();
        let app = project(&projects, "app");
        assert_eq!(
            app.targets["gate"].depends_on,
            vec!["//app:deps".to_string()],
            "an outside-cone project edge must not be attached: {:?}",
            app.targets["gate"].depends_on
        );
        assert!(!app.targets["build"]
            .depends_on
            .contains(&"//outside:build".to_string()));
    }

    fn write_go_module(root: &Path, rel: &str, go_mod: &str) {
        let dir = root.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("go.mod"), go_mod).unwrap();
    }

    fn go_project<'a>(projects: &'a [DiscoveredProject], rel: &str) -> &'a DiscoveredProject {
        projects
            .iter()
            .find(|project| project.relative_path == Path::new(rel))
            .unwrap_or_else(|| panic!("missing //{rel} in {projects:?}"))
    }

    fn assert_member_edge(project: &DiscoveredProject, module: &str, address: &str) {
        assert!(
            project.dependencies.iter().any(|dependency| {
                dependency.name == module && dependency.path == Path::new(address)
            }),
            "missing {module} -> {address}: {:?}",
            project.dependencies
        );
        let build = format!("{address}:build");
        for target in ["build", "test"] {
            assert!(
                project.targets[target]
                    .depends_on
                    .iter()
                    .any(|edge| edge == &build),
                "{target} missing {build}: {:?}",
                project.targets[target].depends_on
            );
        }
    }

    #[test]
    fn go_work_require_depends_on_the_used_member() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("go.work"),
            "go 1.21\n\nuse (\n\t./lib\n\t./other\n)\n",
        )
        .unwrap();
        write_go_module(tmp.path(), "lib", "module ex.com/lib\n\ngo 1.21\n");
        write_go_module(
            tmp.path(),
            "other",
            "module ex.com/other\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\nrequire ex.com/external v1.2.3\n",
        );

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        let other = go_project(&projects, "other");
        assert_eq!(other.dependencies.len(), 1, "{:?}", other.dependencies);
        assert_member_edge(other, "ex.com/lib", "//lib");
        assert!(go_project(&projects, "lib").dependencies.is_empty());
    }

    #[test]
    fn go_work_member_without_require_has_no_edge() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("go.work"),
            "go 1.21\n\nuse ./lib\nuse ./other\n",
        )
        .unwrap();
        write_go_module(tmp.path(), "lib", "module ex.com/lib\n\ngo 1.21\n");
        write_go_module(tmp.path(), "other", "module ex.com/other\n\ngo 1.21\n");

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        let other = go_project(&projects, "other");
        assert!(other.dependencies.is_empty(), "{:?}", other.dependencies);
        assert!(
            !other.targets["build"]
                .depends_on
                .iter()
                .any(|edge| edge.contains("lib")),
            "{:?}",
            other.targets["build"].depends_on
        );
        assert!(
            !other.targets["test"]
                .depends_on
                .iter()
                .any(|edge| edge.contains("lib")),
            "{:?}",
            other.targets["test"].depends_on
        );
    }

    #[test]
    fn go_module_outside_go_work_is_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::create_dir_all(tmp.path().join("go")).unwrap();
        std::fs::write(
            tmp.path().join("go/go.work"),
            "go 1.21\n\nuse (\n\t./lib\n\t./other\n)\n",
        )
        .unwrap();
        write_go_module(tmp.path(), "go/lib", "module ex.com/lib\n\ngo 1.21\n");
        write_go_module(
            tmp.path(),
            "go/other",
            "module ex.com/other\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n",
        );
        write_go_module(
            tmp.path(),
            "solo",
            "module ex.com/solo\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n\nreplace ex.com/lib => ../go/lib\n",
        );
        write_go_module(
            tmp.path(),
            "go/unlisted",
            "module ex.com/unlisted\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n",
        );

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        assert_member_edge(go_project(&projects, "go/other"), "ex.com/lib", "//go/lib");

        let solo = go_project(&projects, "solo");
        assert_eq!(solo.dependencies.len(), 1, "{:?}", solo.dependencies);
        assert_eq!(solo.dependencies[0].name, "ex.com/lib");
        assert_eq!(solo.dependencies[0].path, PathBuf::from("../go/lib"));

        let unlisted = go_project(&projects, "go/unlisted");
        assert!(
            unlisted.dependencies.is_empty(),
            "a module omitted from use must not gain an edge: {:?}",
            unlisted.dependencies
        );
    }

    #[test]
    fn go_work_rewrites_replace_that_points_at_the_member() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("go.work"),
            "go 1.21\n\nuse (\n\t./lib\n\t./other\n)\n",
        )
        .unwrap();
        write_go_module(tmp.path(), "lib", "module ex.com/lib\n\ngo 1.21\n");
        write_go_module(
            tmp.path(),
            "other",
            "module ex.com/other\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n\nreplace ex.com/lib => ../lib\n",
        );

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        let other = go_project(&projects, "other");
        assert_eq!(other.dependencies.len(), 1, "{:?}", other.dependencies);
        assert_member_edge(other, "ex.com/lib", "//lib");
        assert_eq!(
            other.targets["build"]
                .depends_on
                .iter()
                .filter(|edge| edge.as_str() == "//lib:build")
                .count(),
            1,
            "{:?}",
            other.targets["build"].depends_on
        );
    }

    #[test]
    fn go_work_replace_that_misses_the_member_does_not_hide_it() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("go.work"),
            "go 1.21\n\nuse (\n\t./lib\n\t./missing-replace\n\t./other-dir\n)\n",
        )
        .unwrap();
        write_go_module(tmp.path(), "lib", "module ex.com/lib\n\ngo 1.21\n");
        std::fs::create_dir_all(tmp.path().join("elsewhere")).unwrap();
        write_go_module(
            tmp.path(),
            "missing-replace",
            "module ex.com/missing\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n\nreplace ex.com/lib => ../missing\n",
        );
        write_go_module(
            tmp.path(),
            "other-dir",
            "module ex.com/other\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n\nreplace ex.com/lib => ../elsewhere\n",
        );

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();

        let missing = go_project(&projects, "missing-replace");
        assert!(
            missing
                .dependencies
                .iter()
                .any(|dependency| dependency.path == Path::new("../missing")),
            "missing replace was dropped: {:?}",
            missing.dependencies
        );
        assert_member_edge(missing, "ex.com/lib", "//lib");

        let other = go_project(&projects, "other-dir");
        assert!(
            other
                .dependencies
                .iter()
                .any(|dependency| dependency.path == Path::new("../elsewhere")),
            "different replace was dropped: {:?}",
            other.dependencies
        );
        assert_member_edge(other, "ex.com/lib", "//lib");
    }

    #[test]
    fn nearest_go_work_shadows_a_parent_use_list() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("go.work"),
            "go 1.21\n\nuse (\n\t./lib\n\t./other\n\t./nested/app\n)\n",
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join("nested")).unwrap();
        std::fs::write(
            tmp.path().join("nested/go.work"),
            "go 1.21\n\nuse (\n\t./app\n\t./helper\n)\n",
        )
        .unwrap();
        write_go_module(tmp.path(), "lib", "module ex.com/lib\n\ngo 1.21\n");
        write_go_module(
            tmp.path(),
            "other",
            "module ex.com/other\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n",
        );
        write_go_module(
            tmp.path(),
            "nested/helper",
            "module ex.com/helper\n\ngo 1.21\n",
        );
        write_go_module(
            tmp.path(),
            "nested/app",
            "module ex.com/app\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\nrequire ex.com/helper v0.0.0\n",
        );

        let projects = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap();
        assert_member_edge(go_project(&projects, "other"), "ex.com/lib", "//lib");
        let app = go_project(&projects, "nested/app");
        assert_member_edge(app, "ex.com/helper", "//nested/helper");
        assert!(
            !app.dependencies
                .iter()
                .any(|dependency| dependency.path == Path::new("//lib")),
            "parent use list leaked through the nearer go.work: {:?}",
            app.dependencies
        );
        assert!(
            !app.targets["test"]
                .depends_on
                .iter()
                .any(|edge| edge == "//lib:build"),
            "{:?}",
            app.targets["test"].depends_on
        );
    }

    #[test]
    fn go_work_above_the_workspace_root_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("go.work"),
            "go 1.21\n\nuse (\n\t./child/lib\n\t./child/app\n)\n",
        )
        .unwrap();
        let child = tmp.path().join("child");
        std::fs::create_dir_all(&child).unwrap();
        write_go_module(&child, "lib", "module ex.com/lib\n\ngo 1.21\n");
        write_go_module(
            &child,
            "app",
            "module ex.com/app\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n",
        );

        let projects = discover_projects(&child, &PluginRegistry::with_all_plugins()).unwrap();
        let app = go_project(&projects, "app");
        assert!(
            app.dependencies.is_empty(),
            "go.work above the workspace root added an edge: {:?}",
            app.dependencies
        );
    }

    #[test]
    fn go_work_mutual_require_is_a_dependency_cycle() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".git")).unwrap();
        std::fs::write(
            tmp.path().join("go.work"),
            "go 1.21\n\nuse (\n\t./a\n\t./b\n)\n",
        )
        .unwrap();
        write_go_module(
            tmp.path(),
            "a",
            "module ex.com/a\n\ngo 1.21\n\nrequire ex.com/b v0.0.0\n",
        );
        write_go_module(
            tmp.path(),
            "b",
            "module ex.com/b\n\ngo 1.21\n\nrequire ex.com/a v0.0.0\n",
        );

        let error = discover_projects(tmp.path(), &PluginRegistry::with_all_plugins()).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("Dependency cycle detected"), "{message}");
        assert!(message.contains("//a:build"), "{message}");
        assert!(message.contains("//b:build"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn go_work_edge_is_kept_when_the_workspace_root_is_not_canonical() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir(real.join(".git")).unwrap();
        std::fs::write(
            real.join("go.work"),
            "go 1.21\n\nuse (\n\t./lib\n\t./other\n)\n",
        )
        .unwrap();
        write_go_module(&real, "lib", "module ex.com/lib\n\ngo 1.21\n");
        write_go_module(
            &real,
            "other",
            "module ex.com/other\n\ngo 1.21\n\nrequire ex.com/lib v0.0.0\n\nreplace ex.com/lib => ../lib\n",
        );
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let projects = discover_projects(&link, &PluginRegistry::with_all_plugins()).unwrap();
        let other = go_project(&projects, "other");
        assert_member_edge(other, "ex.com/lib", "//lib");
    }
}
