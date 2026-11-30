//! Aster CLI entry point
//!
//! Build orchestration for polyglot monorepos.

use anyhow::{Context, Result};
use aster::{errln, out, outln};
use clap::Parser;
use console::style;
use std::env;
use std::fs;
use std::io;
use std::process::ExitCode;

use aster::cli::affected_files::{
    apply_warnings_as_errors, plan_affected_commands, related_proxies, AffectedRequest,
};
use aster::cli::commands::{
    conventional_target_help_name, explicit_target_help_name, print_target_command_usage,
};
use aster::cli::phases::Phases;
use aster::cli::plan_replay::{
    self, DryRunOutput, DryRunTarget, KeyInputs, PlanFile, PlanKey, PlanRecorder, StoredLane,
};
use aster::cli::source_graph;
use aster::cli::{
    build_execution_output, build_execution_output_with_cache, check_reserved_target,
    expand_selection, output_json, parse_run_args, print_summary, select_projects, CacheCommands,
    CiCommands, Cli, Commands, GraphOutput, OutputMode, ProjectCommands, ProjectInfo,
    ResultsCommands, ServicesCommands, ServicesDaemonCommands, SrvCommands, SrvTarget, TlsCommands,
    WhyOutput, SKILLS_MARKDOWN,
};
use aster::config::{find_workspace_root, WorkspaceConfig};
use aster::discovery::{discover_projects, DiscoveredProject};
use aster::executor::logs::LogStore;
use aster::executor::{
    collect_selected_targets, collect_target_deps, compute_target_levels, install_signal_handler,
    parse_target_address, shutdown_signal, CommandOverride, Executor,
};
use aster::git::file_owner::owned_files;
use aster::git::{
    affected_with_dependents, files_to_projects, find_lane, select_affected_lane,
    select_by_declared_inputs, AffectedDetector, AffectedIgnore,
};
use aster::graph::{build_graph, build_target_graph, find_cycle, format_path};
use aster::plugins::PluginRegistry;
use aster::test_results::detect_run;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Number of characters to show when displaying truncated cache hashes
const CACHE_HASH_DISPLAY_LENGTH: usize = 8;

fn main() -> ExitCode {
    if let Some(result) = aster::executor::admission::internal_invocation() {
        return match result {
            Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            Err(error) => {
                errln!("execution supervisor: {error:#}");
                ExitCode::FAILURE
            }
        };
    }
    match env::current_exe() {
        Ok(executable) => aster::executor::admission::enable(executable),
        Err(error) => {
            errln!("cannot locate Aster's execution supervisor: {error}");
            return ExitCode::FAILURE;
        }
    }
    if aster::dev::is_internal_serve_invocation() {
        return match aster::dev::serve_from_environment() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                errln!("daemon error: {error}");
                ExitCode::FAILURE
            }
        };
    }
    // Rust ignores SIGPIPE so a closed stdout becomes a panic. Restore the
    // default so `aster build | head` ends quietly, like other CLIs. The TLS
    // server restores SIG_IGN at dispatch: a disconnected peer must not kill it.
    // Spawned commands retain their own default SIGPIPE disposition.
    #[cfg(unix)]
    // SAFETY: `signal` takes a signal number and a disposition, not a pointer
    // we dereference. SIG_DFL is the process-wide Unix default.
    unsafe {
        let _ = libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }

    install_signal_handler();
    let result = run();
    if let Some(signal) = shutdown_signal() {
        return ExitCode::from(u8::try_from(128 + signal).unwrap_or(u8::MAX));
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            errln!("error: {}", render_error(&e));
            ExitCode::FAILURE
        }
    }
}

fn print_run_args_help(run_args: &aster::cli::RunArgs) {
    let target = if run_args.target.is_empty() {
        None
    } else {
        Some(run_args.target.as_str())
    };
    print_target_command_usage(target);
}

fn target_run_args(command: &Commands) -> Option<&Vec<String>> {
    match command {
        Commands::RunTarget { args } | Commands::ExternalTarget(args) => Some(args),
        _ => None,
    }
}

/// Render an error for stderr. `{:#}` includes the cause chain. libgit2 appends
/// `; class=...; code=...`; hide that tail unless `-v` / `--verbose`.
fn render_error(err: &anyhow::Error) -> String {
    let rendered = format!("{err:#}");
    if verbose_requested() {
        rendered
    } else {
        strip_libgit2_suffix(&rendered)
    }
}

fn verbose_requested() -> bool {
    env::args()
        .skip(1)
        .any(|arg| arg == "-v" || arg == "--verbose")
}

/// Drop git2's `; class=Name (n)` and `; code=Name (n)` suffixes.
fn strip_libgit2_suffix(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(idx) = next_libgit2_suffix(rest) {
        out.push_str(&rest[..idx]);
        let marker_len = if rest[idx..].starts_with("; class=") {
            "; class=".len()
        } else {
            "; code=".len()
        };
        let after = &rest[idx + marker_len..];
        rest = match after.find(')') {
            Some(end) => &after[end + 1..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

fn next_libgit2_suffix(message: &str) -> Option<usize> {
    let class = message.find("; class=");
    let code = message.find("; code=");
    match (class, code) {
        (Some(class), Some(code)) => Some(class.min(code)),
        (Some(class), None) => Some(class),
        (None, Some(code)) => Some(code),
        (None, None) => None,
    }
}

fn unmanaged_allocation_hint(workspace_root: &Path) -> Result<Option<String>> {
    let pids = aster::dev::unmanaged_allocations(workspace_root)?;
    if pids.is_empty() {
        return Ok(None);
    }
    let listed = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let count = pids.len();
    Ok(Some(format!(
        "{count} active service allocation(s) are not managed by the daemon (supervisor pid {listed}); run 'aster services kill-ports' to stop them"
    )))
}

/// Names live supervisors the daemon no longer owns. Does not signal them.
fn reject_unmanaged_allocations(workspace_root: &Path) -> Result<()> {
    if let Some(hint) = unmanaged_allocation_hint(workspace_root)? {
        errln!("{hint}");
        std::process::exit(1);
    }
    Ok(())
}

fn warn_unmanaged_allocations(workspace_root: &Path) -> Result<()> {
    if let Some(hint) = unmanaged_allocation_hint(workspace_root)? {
        errln!("{hint}");
    }
    Ok(())
}

fn run() -> Result<()> {
    let argv: Vec<String> = env::args().skip(1).collect();
    // Before clap: `aster help <name>`, and `aster target <name> --help`/`-h`
    // (clap may consume that `--help` as the built-in `target` subcommand's flag).
    if let Some(target) =
        conventional_target_help_name(&argv).or_else(|| explicit_target_help_name(&argv))
    {
        print_target_command_usage(Some(target));
        return Ok(());
    }
    let mut cli = Cli::parse();
    if let Some(jobs) = cli.jobs {
        env::set_var("ASTER_JOBS", jobs.to_string());
    }
    if cli.skills {
        return print_skills();
    }
    // Flags after an external target are invisible to clap. Parse them before
    // `--cache-dir` is exported so that form shares the same early path.
    // Help requests stay on the existing short-circuit and are not rejected.
    let parsed_external = match cli.command.as_ref() {
        Some(Commands::ExternalTarget(args) | Commands::RunTarget { args }) => {
            match parse_run_args(args.clone()) {
                Ok(run_args) if run_args.help => None,
                Ok(run_args) => {
                    if run_args.cache_dir.is_some() {
                        cli.cache_dir = run_args.cache_dir.clone();
                    }
                    Some(run_args)
                }
                Err(message) => {
                    errln!("error: {message}");
                    std::process::exit(2);
                }
            }
        }
        _ => None,
    };
    // `--cache-dir` wins over a pre-existing ASTER_CACHE_DIR. Export it before
    // any thread or child process starts so daemon children share one source
    // of truth. A relative flag is made absolute against cwd.
    if let Some(cache_dir) = cli.cache_dir.as_ref() {
        let absolute = if cache_dir.is_absolute() {
            cache_dir.clone()
        } else {
            env::current_dir()
                .context("Failed to get current directory")?
                .join(cache_dir)
        };
        env::set_var(aster::cache::CACHE_DIR_ENV, absolute);
    }
    let command = cli
        .command
        .take()
        .expect("clap requires either --skills or a subcommand");
    let output_mode = cli.output_mode();
    let full_logs = cli.full_logs();

    let cwd = env::current_dir().context("Failed to get current directory")?;

    if let Commands::ExecGoTest { selection, args } = &command {
        let code = aster::plugins::go::exec_go_test(selection.as_deref(), args)?;
        std::process::exit(code);
    }

    // Handle init and daemon lifecycle commands before requiring a workspace.
    if matches!(command, Commands::Init) {
        return handle_init(&cwd, cli.verbose);
    }
    if let Commands::Results { command } = &command {
        return handle_results(command, output_mode);
    }
    // Reads plain trees or git revisions; needs no workspace.
    if let Commands::Analyze { command } = &command {
        return aster::cli::analyze::run(command, &cwd);
    }
    if let Commands::Srv { command } = &command {
        return handle_srv(command, output_mode);
    }
    // These talk to aster-srv and the user's config directory, not the
    // workspace, so they work outside one.
    if let Commands::Cache { command } = &command {
        match command {
            CacheCommands::Login {
                no_browser,
                loopback,
            } => {
                errln!("[aster] `aster cache login` is now `aster srv login`");
                return srv_login(*no_browser, *loopback, output_mode);
            }
            CacheCommands::Logout => {
                errln!("[aster] `aster cache logout` is now `aster srv logout`");
                return srv_logout();
            }
            CacheCommands::Stats { target } => {
                return print_srv_dataset(
                    &aster::test_results::read::Dataset::CacheSummary.path(),
                    target,
                );
            }
            CacheCommands::Save(args) => {
                return aster::cache::dir_cache::run_save(
                    &aster::cache::dir_cache::Spec {
                        key: args.key.clone(),
                        restore_keys: Vec::new(),
                        paths: args.paths.clone(),
                        excludes: args.excludes.clone(),
                    },
                    &std::env::current_dir()?,
                );
            }
            CacheCommands::Restore(args) => {
                return aster::cache::dir_cache::run_restore(
                    &aster::cache::dir_cache::Spec {
                        key: args.key.clone(),
                        restore_keys: args.restore_keys.clone(),
                        paths: args.paths.clone(),
                        excludes: Vec::new(),
                    },
                    &std::env::current_dir()?,
                );
            }
            CacheCommands::Clear { .. }
            | CacheCommands::Status { .. }
            | CacheCommands::Prune { .. } => {}
        }
    }
    if let Commands::Services {
        command: ServicesCommands::Daemon { command },
    } = &command
    {
        return match command {
            ServicesDaemonCommands::Stop => {
                let stopped = aster::dev::stop_all_bundles()?;
                if output_mode == OutputMode::Json {
                    output_json(&serde_json::json!({"stopped": stopped.len()}))?;
                } else if output_mode != OutputMode::Quiet {
                    outln!(
                        "Stopped {} daemon-managed service bundle{}.",
                        stopped.len(),
                        if stopped.len() == 1 { "" } else { "s" }
                    );
                }
                if let Some(workspace_root) = find_workspace_root(&cwd) {
                    reject_unmanaged_allocations(&workspace_root)?;
                }
                Ok(())
            }
            ServicesDaemonCommands::Serve => {
                aster::dev::serve_from_environment().map_err(Into::into)
            }
        };
    }

    // Explicit numeric port cleanup is useful even outside an Aster workspace.
    // Named/default selection still loads the workspace configuration below.
    if let Commands::Services {
        command: ServicesCommands::KillPorts { ports, dry_run },
    } = &command
    {
        if !ports.is_empty() && ports.iter().all(|port| port.parse::<u16>().is_ok()) {
            let selected = aster::dev::resolve_port_selection(&HashMap::new(), ports)?;
            let options = aster::dev::KillPortsOptions { dry_run: *dry_run };
            return match find_workspace_root(&cwd) {
                Some(workspace_root) => {
                    aster::dev::kill_workspace_ports(&workspace_root, &selected, options)
                }
                None => aster::dev::kill_ports(&selected, options),
            };
        }
    }

    // Target-command help must work before project selection and outside a workspace.
    // `--help`/`-h` on an external target are ordinary args to clap, not clap's help flag.
    if let Some(args) = target_run_args(&command) {
        if let Ok(run_args) = parse_run_args(args.clone()) {
            if run_args.help {
                print_run_args_help(&run_args);
                return Ok(());
            }
        }
    }

    // For all other commands, require a workspace
    let workspace_root = find_workspace_root(&cwd).context(
        "Not in an aster workspace (no aster.toml or .git found). Run 'aster init' to create one.",
    )?;
    // Pin service ownership before discovery or planning can overlap retirement.
    let service_workspace_identity = matches!(
        command,
        Commands::Services {
            command: ServicesCommands::Up { .. }
        }
    )
    .then(|| same_file::Handle::from_path(&workspace_root))
    .transpose()
    .context("failed to open service workspace")?;

    // Daemon inspection and worktree shutdown need configuration for stable
    // reporting, but do not require project/plugin discovery.
    if let Commands::Services { command } = &command {
        match command {
            ServicesCommands::List => {
                let workspace_config = WorkspaceConfig::load(&workspace_root)?;
                let bundles = aster::dev::list_workspace_bundles(&workspace_root)?;
                let published = aster::dev::load_published_service_states(&bundles);
                let report =
                    aster::dev::service_bundles_report(&workspace_root, bundles, &published)?;
                if output_mode == OutputMode::Json {
                    output_json(&report)?;
                } else if output_mode != OutputMode::Quiet {
                    out!(
                        "{}",
                        aster::dev::format_service_bundles(&report, &workspace_config.dev)
                    );
                }
                warn_unmanaged_allocations(&workspace_root)?;
                return Ok(());
            }
            ServicesCommands::Down { group } => {
                let stopped =
                    aster::dev::stop_workspace_bundles(&workspace_root, group.as_deref())?;
                if output_mode == OutputMode::Json {
                    output_json(&serde_json::json!({"stopped": stopped.len()}))?;
                } else if output_mode != OutputMode::Quiet {
                    outln!(
                        "Stopped {} daemon-managed service bundle{} in this worktree.",
                        stopped.len(),
                        if stopped.len() == 1 { "" } else { "s" }
                    );
                }
                reject_unmanaged_allocations(&workspace_root)?;
                return Ok(());
            }
            ServicesCommands::Up {
                group,
                no_watch,
                no_ui,
                dry_run,
                daemon,
                proxy,
            } => {
                // Configuration is loaded here to preserve normal workspace
                // diagnostics; full discovery and validation happen in the child.
                let workspace_config = WorkspaceConfig::load(&workspace_root)?;
                let daemon_supervisor = env::var_os(aster::dev::SUPERVISOR_ENV).is_some()
                    && env::var_os("ASTER_INTERNAL_DAEMON_READY_SOCKET").is_some();
                let use_daemon =
                    !daemon_supervisor && (*daemon || (workspace_config.dev.daemon && !dry_run));
                if use_daemon {
                    let mut options = aster::dev::LaunchOptions::new(&workspace_root)?;
                    options.workspace_identity = std::sync::Arc::new(
                        service_workspace_identity.expect("services up captured its workspace"),
                    );
                    options.group.clone_from(group);
                    options.watch = !no_watch;
                    options.use_cache = !cli.no_cache;
                    options.proxy = *proxy;
                    let result = aster::dev::launch_bundle(options).map_err(|error| {
                        if error.diagnostics.is_some() {
                            let startup_log = aster::dev::supervisor_startup_log(
                                &workspace_root,
                                group.as_deref(),
                            );
                            anyhow::anyhow!(
                                "{}",
                                error.with_diagnostics_display(startup_log.as_deref())
                            )
                        } else {
                            anyhow::Error::from(error)
                        }
                    })?;
                    let attach_ui = workspace_config.dev.daemon
                        && !daemon
                        && !no_ui
                        && matches!(output_mode, OutputMode::Normal | OutputMode::Verbose);
                    if attach_ui {
                        #[cfg(unix)]
                        {
                            let socket =
                                aster::dev::attach_bundle(&workspace_root, group.as_deref())?;
                            aster::dev::attach_dashboard(&workspace_root, &socket)?;
                        }
                        #[cfg(not(unix))]
                        unreachable!("daemon launch rejects unsupported platforms");
                    } else if output_mode == OutputMode::Json {
                        output_json(&result)?;
                    } else if output_mode != OutputMode::Quiet {
                        let action = match result.status {
                            aster::dev::LaunchStatus::Started => "Started",
                            aster::dev::LaunchStatus::AlreadyRunning => "Already running",
                        };
                        let group = result.bundle.display_group.as_deref().unwrap_or("default");
                        outln!(
                            "{action} service bundle '{group}' (supervisor {}).",
                            result.bundle.supervisor_pid
                        );
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
    }

    // Reading existing logs does not require project discovery or graph validation.
    if let Commands::Services {
        command: ServicesCommands::Logs { service },
    } = &command
    {
        let workspace_config = WorkspaceConfig::load(&workspace_root)?;
        return aster::dev::show_service_logs(&workspace_root, &workspace_config.dev, service);
    }

    // Allocation metadata is independent of project discovery and remains
    // useful after a supervisor crash leaves service listeners behind.
    if let Commands::Services {
        command: ServicesCommands::Ports,
    } = &command
    {
        let workspace_config = WorkspaceConfig::load(&workspace_root)?;
        let report = aster::dev::workspace_ports_report(&workspace_root, &workspace_config.dev)?;
        if output_mode == OutputMode::Json {
            output_json(&report)?;
        } else if output_mode != OutputMode::Quiet {
            out!("{}", aster::dev::format_workspace_ports(&report));
        }
        return Ok(());
    }

    // TLS setup and serving only need workspace service configuration. Handling
    // them before discovery lets a supervised TLS target remain independent of
    // the repository's project graph.
    if let Commands::Services {
        command: ServicesCommands::Tls { command },
    } = &command
    {
        let workspace_config = WorkspaceConfig::load(&workspace_root)?;
        return match command {
            TlsCommands::Setup { edge } => {
                aster::dev::setup_tls(&workspace_root, &workspace_config.dev, edge)
            }
            TlsCommands::Serve { edge } => {
                // Unlike CLI output, a broken TLS connection is local to one
                // client. Restore Rust's ignored SIGPIPE before Tokio starts,
                // so socket writes return errors instead of killing the edge.
                #[cfg(unix)]
                // SAFETY: SIG_IGN is a valid process-wide signal disposition;
                // no TLS worker threads have been started yet.
                unsafe {
                    libc::signal(libc::SIGPIPE, libc::SIG_IGN);
                }
                aster::dev::serve_tls(&workspace_root, &workspace_config.dev, edge)
            }
        };
    }

    if output_mode == OutputMode::Verbose {
        errln!("[aster] Workspace root: {}", workspace_root.display());
    }

    // `aster check` reports a configuration it cannot load with its own
    // exit status, so it discovers projects itself.
    if let Commands::Check {
        strict,
        rule,
        entry,
    } = &command
    {
        let code = match handle_check(
            &workspace_root,
            *strict,
            rule,
            entry,
            output_mode,
            !cli.no_cache,
        ) {
            Ok(code) => code,
            Err(error) => {
                errln!("error: {}", render_error(&error));
                2
            }
        };
        std::process::exit(code);
    }

    // Set up plugin registry with all language plugins
    let registry = PluginRegistry::with_all_plugins();

    // Discover projects
    let discovery_started = std::time::Instant::now();
    let projects =
        discover_projects(&workspace_root, &registry).context("Failed to discover projects")?;
    let discovery_elapsed = discovery_started.elapsed();

    if output_mode == OutputMode::Verbose {
        errln!("[aster] Discovered {} projects", projects.len());
    }

    let explicit_target = matches!(&command, Commands::RunTarget { .. });
    match command {
        Commands::Init | Commands::ExecGoTest { .. } => unreachable!("handled above"),
        Commands::Check { .. } => unreachable!("check handled above"),
        Commands::Results { .. } => unreachable!("results handled above"),
        Commands::Srv { .. } => unreachable!("srv handled above"),
        Commands::Analyze { .. } => unreachable!("analyze handled above"),
        Commands::List { path, lang } => {
            validate_lang_filter(&lang)?;

            // Filter projects by path if specified
            let filtered_projects: Vec<&DiscoveredProject> = if let Some(ref filter_path) = path {
                // Resolve the filter path relative to cwd
                let filter_path = if filter_path == "." {
                    // Current directory relative to workspace root
                    cwd.strip_prefix(&workspace_root)
                        .map(|p| p.to_path_buf())
                        .unwrap_or_default()
                } else {
                    // Normalize the path (remove trailing slashes, handle ./)
                    let p = filter_path.trim_end_matches('/');
                    let p = p.strip_prefix("./").unwrap_or(p);
                    PathBuf::from(p)
                };

                projects
                    .iter()
                    .filter(|p| p.relative_path.starts_with(&filter_path))
                    .collect()
            } else {
                projects.iter().collect()
            };

            // Apply language filter
            let filtered_projects: Vec<&DiscoveredProject> = if !lang.is_empty() {
                filtered_projects
                    .into_iter()
                    .filter(|p| p.has_any_language(&lang))
                    .collect()
            } else {
                filtered_projects
            };

            if output_mode == OutputMode::Json {
                // JSON output: array of ProjectInfo
                let mut project_infos: Vec<ProjectInfo> = filtered_projects
                    .iter()
                    .map(|p| {
                        let targets: BTreeMap<String, String> = p
                            .targets
                            .iter()
                            .map(|(k, v)| (k.clone(), v.command.clone()))
                            .collect();
                        ProjectInfo {
                            address: format!("//{}", p.relative_path.display()),
                            path: p.relative_path.display().to_string(),
                            plugin: p.plugin_name.clone(),
                            languages: p.languages.clone(),
                            build_system: p.build_system.clone(),
                            targets,
                        }
                    })
                    .collect();
                project_infos.sort_by(|left, right| left.address.cmp(&right.address));
                output_json(&project_infos)?;
            } else if output_mode != OutputMode::Quiet {
                // Normal or Verbose: text output with colors
                for project in &filtered_projects {
                    outln!(
                        "{}",
                        style(format!("//{}", project.relative_path.display()))
                            .cyan()
                            .bold()
                    );

                    if !project.targets.is_empty() {
                        // Sort targets for consistent output
                        let mut target_names: Vec<&str> =
                            project.targets.keys().map(|s| s.as_str()).collect();
                        target_names.sort();

                        for name in target_names {
                            let target = &project.targets[name];
                            if target.depends_on.is_empty() {
                                outln!("  {}: {}", style(name).yellow(), target.command);
                            } else {
                                outln!(
                                    "  {}: {} {} {}",
                                    style(name).yellow(),
                                    target.command,
                                    style("→").dim(),
                                    style(format!("[{}]", target.depends_on.join(", "))).dim()
                                );
                            }
                        }
                    }
                }
            }
            // Quiet mode: no output for list
        }
        Commands::Graph {
            source: true,
            commit,
            dir,
            ext,
            hubs,
            ..
        } => {
            let detector = AffectedDetector::new(&workspace_root)
                .context("Failed to initialize git repository")?;
            let mut changes = detector
                .changes_in(commit.as_deref())
                .context("Failed to read the changed lines")?;
            source_graph::filter_changes(&mut changes, dir.as_deref(), &ext);
            changes.sort_by(|a, b| a.path.cmp(&b.path));
            let graph = build_graph(&projects)?;
            let facts_cache =
                (!cli.no_cache).then(|| aster::cache::resolve_cache_dir(&workspace_root));
            let rules = WorkspaceConfig::load(&workspace_root)?
                .affected
                .related
                .rules();
            let analysis = aster::related::analyse_with(
                &workspace_root,
                &projects,
                &graph,
                &changes,
                facts_cache.as_deref(),
                true,
                &rules,
            );
            let range = source_graph::describe_range(commit.as_deref());
            if let Some(count) = hubs {
                let hubs = source_graph::hubs(&analysis, count);
                if output_mode == OutputMode::Json {
                    let value = source_graph::render_hubs_json(&hubs, &range);
                    outln!("{}", serde_json::to_string_pretty(&value)?);
                } else {
                    out!("{}", source_graph::render_hubs(&hubs, &analysis, &range));
                }
            } else if output_mode == OutputMode::Json {
                let value = source_graph::render_json(&analysis, &range);
                outln!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                out!("{}", source_graph::render_text(&analysis, &range));
            }
        }
        Commands::Graph { target, .. } => {
            // Build the target graph
            let graph = build_target_graph(&projects);

            // Check for cycles
            if let Some(cycle) = graph.find_cycle() {
                return Err(anyhow::anyhow!("{cycle}"));
            }

            if output_mode == OutputMode::Json {
                // JSON output: nodes and edges. Sort nodes and each edge list
                // so identical trees emit identical bytes.
                let (mut nodes, mut edges) = if let Some(ref addr) = target {
                    // Specific target: show its subgraph (target + dependencies)
                    if graph.get(addr).is_none() {
                        return Err(anyhow::anyhow!("Target not found: {addr}"));
                    }

                    let mut nodes = vec![addr.clone()];
                    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();

                    let deps = graph.dependencies(addr);
                    let dep_addrs: Vec<String> = deps.iter().map(|d| d.address.clone()).collect();

                    if !dep_addrs.is_empty() {
                        edges.insert(addr.clone(), dep_addrs.clone());
                        nodes.extend(dep_addrs);
                    } else {
                        edges.insert(addr.clone(), vec![]);
                    }

                    (nodes, edges)
                } else {
                    // Full graph
                    let nodes: Vec<String> = graph.targets().map(|t| t.address.clone()).collect();
                    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();

                    for node in graph.targets() {
                        let deps = graph.dependencies(&node.address);
                        let dep_addrs: Vec<String> =
                            deps.iter().map(|d| d.address.clone()).collect();
                        edges.insert(node.address.clone(), dep_addrs);
                    }

                    (nodes, edges)
                };
                nodes.sort();
                for dependencies in edges.values_mut() {
                    dependencies.sort();
                }

                let workspace_inputs = aster::graph::workspace_inputs(&projects, &nodes)
                    .into_iter()
                    .collect();
                let selected_by = aster::graph::selected_by(&projects, &nodes)
                    .into_iter()
                    .collect();
                let output = GraphOutput {
                    nodes,
                    edges,
                    workspace_inputs,
                    selected_by,
                };
                output_json(&output)?;
            } else if output_mode == OutputMode::Quiet {
                // Quiet mode: no output for graph
            } else {
                // Normal/Verbose: text output with colors
                if let Some(addr) = target {
                    // Show deps for specific target
                    if let Some(node) = graph.get(&addr) {
                        outln!("{}", style(&node.address).cyan().bold());
                        for dep in graph.dependencies(&addr) {
                            outln!("  {} {}", style("→").dim(), style(&dep.address).dim());
                        }
                        let inputs =
                            aster::graph::workspace_inputs(&projects, std::slice::from_ref(&addr));
                        for glob in inputs.get(&addr).into_iter().flatten() {
                            outln!("  {} {}", style("reads").dim(), style(glob).dim());
                        }
                        let selectors =
                            aster::graph::selected_by(&projects, std::slice::from_ref(&addr));
                        for selector in selectors.get(&addr).into_iter().flatten() {
                            outln!("  {} {}", style("selected by").dim(), style(selector).dim());
                        }
                    } else {
                        return Err(anyhow::anyhow!("Target not found: {addr}"));
                    }
                } else {
                    // Show full graph grouped by project
                    let mut current_project = String::new();
                    let mut targets: Vec<_> = graph.targets().collect();
                    targets.sort_by(|a, b| a.address.cmp(&b.address));

                    for node in targets {
                        if node.project_address != current_project {
                            if !current_project.is_empty() {
                                outln!();
                            }
                            current_project = node.project_address.clone();
                            outln!("{}", style(&current_project).cyan().bold());
                        }
                        let deps = graph.dependencies(&node.address);
                        if deps.is_empty() {
                            outln!("  {}", style(format!(":{}", node.target_name)).yellow());
                        } else {
                            let dep_strs: Vec<&str> =
                                deps.iter().map(|d| d.address.as_str()).collect();
                            outln!(
                                "  {} {} {}",
                                style(format!(":{}", node.target_name)).yellow(),
                                style("→").dim(),
                                style(format!("[{}]", dep_strs.join(", "))).dim()
                            );
                        }
                    }
                }
            }
        }
        Commands::Why { from, to } => {
            // Build target graph for path finding
            let graph = build_target_graph(&projects);

            // Validate targets exist
            if graph.get(&from).is_none() {
                return Err(anyhow::anyhow!("Target not found: {from}"));
            }
            if graph.get(&to).is_none() {
                return Err(anyhow::anyhow!("Target not found: {to}"));
            }

            // Find path
            let path = graph.find_path(&from, &to);

            if output_mode == OutputMode::Json {
                let output = WhyOutput {
                    from: from.clone(),
                    to: to.clone(),
                    path,
                };
                output_json(&output)?;
            } else if output_mode != OutputMode::Quiet {
                // Normal/Verbose: text output
                match path {
                    Some(p) => {
                        outln!("{}", format_path(&p));
                    }
                    None => {
                        outln!("No dependency path found between {from} and {to}");
                    }
                }
            }
            // Quiet mode: no output for why
        }
        Commands::Logs { target } => {
            let log_store = LogStore::new(&workspace_root);

            if let Some(ref target_addr) = target {
                // Specific target: show full output
                // Support both "//project:target" and "//project target" formats
                let normalized_addr = if target_addr.contains(':') {
                    target_addr.clone()
                } else if target_addr.contains(' ') {
                    // "//project target" format - convert to "//project:target"
                    let parts: Vec<&str> = target_addr.splitn(2, ' ').collect();
                    if parts.len() == 2 {
                        format!("{}:{}", parts[0], parts[1])
                    } else {
                        target_addr.clone()
                    }
                } else {
                    target_addr.clone()
                };

                match log_store.get_target_log(&normalized_addr)? {
                    Some(target_log) => {
                        if output_mode == OutputMode::Json {
                            output_json(&target_log)?;
                        } else {
                            outln!("--- {} ---", target_log.address);
                            if !target_log.output.is_empty() {
                                out!("{}", target_log.output);
                                if !target_log.output.ends_with('\n') {
                                    outln!();
                                }
                            }
                            outln!(
                                "[{}] {} ({}ms)",
                                target_log.status.to_uppercase(),
                                target_log.address,
                                target_log.duration_ms
                            );
                        }
                    }
                    None => {
                        // Exit silently for missing target (per CONTEXT.md - not an error)
                        if output_mode == OutputMode::Json {
                            // Output empty object for consistency
                            outln!("{{}}");
                        }
                    }
                }
            } else {
                // No target: show summary of last run
                match log_store.load_latest()? {
                    Some(run) => {
                        if output_mode == OutputMode::Json {
                            output_json(&run)?;
                        } else {
                            use aster::ui::colors::{status_fail, status_pass, status_skip};

                            outln!("Last run: {} ({})", run.target, run.timestamp);
                            outln!();
                            for result in &run.results {
                                let status_icon = match result.status.as_str() {
                                    "passed" => status_pass(),
                                    "failed" => status_fail(),
                                    _ => status_skip(),
                                };
                                outln!("  {} {}", status_icon, result.address);
                            }
                            outln!();
                            outln!("Use `aster logs <target>` to view full output");
                        }
                    }
                    None => {
                        if output_mode == OutputMode::Json {
                            // Output empty object for no previous run
                            outln!("{{}}");
                        } else {
                            outln!("No previous run found");
                        }
                    }
                }
            }
        }
        Commands::Affected {
            target,
            base,
            head,
            dependents,
            lane,
            dry_run,
            only_affected_files,
            related,
            warnings_as_errors,
            lang,
            all,
            matrix: matrix_rows,
            explain,
            explain_limit,
            plan_out,
            plan_in,
        } => {
            validate_lang_filter(&lang)?;
            // --matrix plans every lane and prints JSON only. --explain
            // explains a plan, so it does not run one.
            let dry_run = dry_run || matrix_rows || explain;
            if plan_out.is_some() && !dry_run {
                return Err(anyhow::anyhow!(
                    "--plan-out writes a plan without running it: add --dry-run or --matrix"
                ));
            }
            let output_mode = if matrix_rows {
                OutputMode::Json
            } else {
                output_mode
            };
            // --all selects every project and runs it in full.
            let related = related && !all;
            let dependents = dependents && !all;

            // Create affected detector from workspace (requires git)
            let detector = AffectedDetector::new(&workspace_root)?;
            let mut phases = Phases::new(discovery_elapsed);

            // Get changed files
            let changed_files = if all {
                HashSet::new()
            } else {
                detector
                    .all_affected_files(&base, head.as_deref())
                    .with_context(|| {
                        format!(
                            "Failed to detect changed files between '{}' and '{}'",
                            base,
                            head.as_deref().unwrap_or("HEAD + uncommitted")
                        )
                    })?
            };

            // Affected ignores are distinct from discovery ignores: they remove
            // matching Git changes before ownership, rationale, and files-list handling.
            // `.aster/` is always dropped, including when it is not gitignored.
            let workspace_config = WorkspaceConfig::load(&workspace_root)?;
            let ignore = AffectedIgnore::build(&workspace_config.affected)?;
            let configured_ignored = changed_files
                .iter()
                .filter(|path| ignore.is_configured_ignore(path))
                .count();
            let changed_files = ignore.filter(changed_files);
            phases.mark("changes");

            // What a stored plan must have been made for to stand in for the
            // analysis below.
            let plan_key = if plan_out.is_some() || plan_in.is_some() {
                let (base_sha, head_sha) = if all {
                    ("-".to_string(), "-".to_string())
                } else {
                    (
                        detector.resolve_commit(&base, "base")?,
                        detector.resolve_commit(head.as_deref().unwrap_or("HEAD"), "head")?,
                    )
                };
                let dirty_files = ignore.filter(detector.uncommitted_changes()?);
                Some(PlanKey::new(KeyInputs {
                    base_sha,
                    head_sha,
                    head_pinned: head.is_some(),
                    all,
                    related,
                    dependents,
                    only_affected_files,
                    warnings_as_errors,
                    target: &target,
                    lang: &lang,
                    changed_files: &changed_files,
                    dirty_files: &dirty_files,
                    projects: &projects,
                    root: &workspace_root,
                }))
            } else {
                None
            };
            let replay: Option<PlanFile> = match (&plan_in, &plan_key) {
                (Some(path), Some(key)) => {
                    let outcome = if lane.len() != 1 {
                        Err("a plan replays one lane; pass exactly one --lane".to_string())
                    } else if dry_run
                        && output_mode != OutputMode::Json
                        && output_mode != OutputMode::Quiet
                    {
                        Err("a --dry-run replay prints JSON only; add --json".to_string())
                    } else {
                        find_lane(&lane[0], &workspace_config.affected)
                            .map_err(|error| error.to_string())
                            .and_then(|config| {
                                let lane_target =
                                    config.target.clone().unwrap_or_else(|| target.clone());
                                plan_replay::load(
                                    path,
                                    key,
                                    &[(lane[0].clone(), lane_target)],
                                    &projects,
                                )
                            })
                    };
                    match outcome {
                        Ok(file) => {
                            if output_mode != OutputMode::Quiet {
                                errln!(
                                    "[aster] --plan-in {}: replaying lane '{}', skipping the analysis",
                                    path.display(),
                                    lane[0]
                                );
                            }
                            Some(file)
                        }
                        Err(reason) => {
                            errln!(
                                "[aster] --plan-in {}: {reason}; analysing instead",
                                path.display()
                            );
                            None
                        }
                    }
                }
                _ => None,
            };
            phases.mark("plan-in");
            let mut recorder = match (&plan_out, &plan_key) {
                (Some(path), Some(key)) => Some(PlanRecorder::new(path, key.clone())),
                _ => None,
            };

            if output_mode == OutputMode::Verbose {
                errln!("[aster] Found {} changed files", changed_files.len());
                if configured_ignored > 0 {
                    errln!(
                        "[aster] Ignored {configured_ignored} changed files via affected.ignore"
                    );
                }
                for file in &changed_files {
                    errln!("  - {}", file.display());
                }
            }

            // Map files to projects
            let directly_affected = if all {
                projects
                    .iter()
                    .map(|p| format!("//{}", p.relative_path.display()))
                    .collect()
            } else {
                files_to_projects(&changed_files, &projects)
            };

            if output_mode == OutputMode::Verbose {
                errln!("[aster] Directly affected: {directly_affected:?}");
            }

            // Build the graph
            let graph = build_graph(&projects)?;

            // Check for cycles
            if let Some(cycle) = find_cycle(&graph) {
                return Err(anyhow::anyhow!("{cycle}"));
            }
            phases.mark("graph");

            // Keep a copy of directly affected for rationale tracking in dry-run
            let directly_affected_addrs = directly_affected.clone();

            // Under --related the source graph decides which projects the
            // change reaches and which of their tests observe it. A replayed
            // plan already holds that decision.
            let related_analysis = if related && replay.is_none() {
                let mut changes = detector
                    .changes(&base, head.as_deref())
                    .context("Failed to read the changed lines")?;
                changes.retain(|change| changed_files.contains(&change.path));
                for file in &changed_files {
                    // No hunks known: the whole file counts as changed.
                    if !changes.iter().any(|change| &change.path == file) {
                        changes.push(aster::related::Change {
                            path: file.clone(),
                            deleted: !workspace_root.join(file).exists(),
                            ..Default::default()
                        });
                    }
                }
                changes.sort_by(|a, b| a.path.cmp(&b.path));
                let facts_cache =
                    (!cli.no_cache).then(|| aster::cache::resolve_cache_dir(&workspace_root));
                let analysis = aster::related::analyse_with(
                    &workspace_root,
                    &projects,
                    &graph,
                    &changes,
                    facts_cache.as_deref(),
                    explain,
                    &workspace_config.affected.related.rules(),
                );
                if output_mode == OutputMode::Verbose {
                    errln!(
                        "[aster] Analysed {} source files, {} from cache ({})",
                        analysis.files_analysed,
                        analysis.facts_reused,
                        analysis.timings
                    );
                }
                Some(analysis)
            } else {
                None
            };

            phases.mark("related");

            // Expand with dependents if requested
            let affected_addrs = if replay.is_some() {
                HashSet::new()
            } else if let Some(analysis) = &related_analysis {
                let reached: HashSet<String> = analysis
                    .projects
                    .iter()
                    .filter(|(_, outcome)| outcome.affected())
                    .map(|(addr, _)| addr.clone())
                    .collect();
                // Shard and wrapper projects are added per lane below, for
                // the target each lane runs.
                reached
            } else if dependents {
                affected_with_dependents(directly_affected, &graph)
            } else {
                directly_affected
            };

            #[derive(serde::Serialize)]
            struct LaneRow {
                lane: String,
                name: String,
                target: String,
                toolchains: Vec<String>,
                #[serde(flatten)]
                matrix: toml::Table,
                /// `--explain`: why each project of the lane is selected.
                #[serde(skip_serializing_if = "Option::is_none")]
                explain: Option<Vec<aster::cli::explain::ProjectWhy>>,
            }
            // Several lanes are planned from the one analysis above; running
            // them is one invocation per lane, each on its own runner.
            let lane = if matrix_rows && lane.is_empty() {
                let mut configured: Vec<String> =
                    workspace_config.affected.lanes.keys().cloned().collect();
                if configured.is_empty() {
                    // An empty matrix would read as "nothing to run".
                    return Err(anyhow::anyhow!(
                        "--matrix needs lanes: configure [affected.lanes.<name>] in the root aster.toml"
                    ));
                }
                configured.sort();
                configured
            } else {
                lane
            };
            let several_lanes = lane.len() > 1 || matrix_rows;
            if several_lanes && !dry_run {
                return Err(anyhow::anyhow!(
                    "Several lanes can be planned together but not run together: \
                     add --dry-run, or pass one --lane"
                ));
            }
            let reached = affected_addrs;
            let lanes: Vec<Option<&str>> = if lane.is_empty() {
                vec![None]
            } else {
                lane.iter().map(|name| Some(name.as_str())).collect()
            };
            let mut lane_plans = serde_json::Map::new();
            let mut lane_rows: Vec<LaneRow> = Vec::new();
            for lane in lanes {
                let lane_label = lane.unwrap_or_default();
                let lane_config = lane
                    .map(|name| find_lane(name, &workspace_config.affected))
                    .transpose()?;
                // A lane can run its own target instead of the requested one.
                let target = lane_config
                    .and_then(|config| config.target.clone())
                    .unwrap_or_else(|| target.clone());
                let lane_toolchains = lane_config
                    .map(|config| config.toolchains.clone())
                    .unwrap_or_default();
                let stored = replay.as_ref().and_then(|file| file.lanes.get(lane_label));
                let mut affected_addrs = reached.clone();
                let mut declared_inputs = std::collections::BTreeMap::new();
                let mut declared_addrs: HashSet<String> = HashSet::new();
                let mut directly_affected_addrs = directly_affected_addrs.clone();
                let missing_among_affected;
                if let Some(stored) = stored {
                    // The plan holds the selection the analysis made.
                    affected_addrs = stored.affected_set();
                    missing_among_affected = stored.missing_among_affected;
                } else {
                    // A changed file the target declares as a workspace input
                    // selects its project, which then runs the target in full.
                    declared_inputs =
                        select_by_declared_inputs(&target, &changed_files, &projects)?;
                    declared_addrs = declared_inputs.keys().cloned().collect();
                    affected_addrs.extend(declared_addrs.iter().cloned());
                    directly_affected_addrs.extend(declared_addrs.iter().cloned());
                    // Shard and wrapper projects follow the project whose tests
                    // they run.
                    if let Some(analysis) = &related_analysis {
                        affected_addrs.extend(related_proxies(
                            &projects,
                            &target,
                            analysis,
                            &PluginRegistry::with_all_plugins(),
                            &workspace_config.affected.related.wrappers,
                        ));
                    }

                    // Lane selection applies only to primary projects, after optional
                    // dependent expansion and before target dependency closure.
                    if let Some(lane_name) = lane {
                        affected_addrs = select_affected_lane(
                            lane_name,
                            &workspace_config.affected,
                            affected_addrs,
                            &projects,
                        )?;
                        if output_mode == OutputMode::Verbose {
                            errln!("[aster] Affected lane '{lane_name}': {affected_addrs:?}");
                        }
                    }
                    // Every mode runs the target only where it is defined. Dependents,
                    // declared inputs, related proxies, and lane selection have already
                    // chosen this primary set. Target-dependency closure runs later,
                    // from the projects that remain, so a dependency target in another
                    // project is not dropped here.
                    let defines_target: HashSet<String> = projects
                        .iter()
                        .filter(|project| project.targets.contains_key(&target))
                        .map(|project| format!("//{}", project.relative_path.display()))
                        .collect();
                    if defines_target.is_empty() {
                        return Err(anyhow::anyhow!("no project defines target '{target}'"));
                    }
                    let had_affected = !affected_addrs.is_empty();
                    affected_addrs.retain(|addr| defines_target.contains(addr));
                    // Lanes and --all already omitted projects that lack the target
                    // and keep their existing empty-selection message.
                    missing_among_affected =
                        had_affected && affected_addrs.is_empty() && lane.is_none() && !all;
                }
                phases.mark("select");

                // Primary projects are the affected ones (only these run the requested target)
                let primary_addrs: HashSet<String> = affected_addrs.iter().cloned().collect();

                // Find DiscoveredProject refs for affected addresses
                let affected_projects: Vec<_> = projects
                    .iter()
                    .filter(|p| {
                        let addr = format!("//{}", p.relative_path.display());
                        affected_addrs.contains(&addr)
                    })
                    .filter(|p| lang.is_empty() || p.has_any_language(&lang))
                    .collect();

                if affected_projects.is_empty() {
                    if let Some(recorder) = recorder.as_mut() {
                        let empty = DryRunOutput {
                            target: target.clone(),
                            base: base.clone(),
                            head: head.clone(),
                            targets: Vec::new(),
                            count: 0,
                            skipped: Vec::new(),
                            toolchains: Vec::new(),
                        };
                        recorder.record(
                            lane_label,
                            StoredLane::new(
                                &target,
                                &affected_addrs,
                                missing_among_affected,
                                None,
                                empty.clone(),
                            ),
                        );
                    }
                    if several_lanes {
                        if output_mode == OutputMode::Json {
                            let empty = DryRunOutput {
                                target: target.clone(),
                                base: base.clone(),
                                head: head.clone(),
                                targets: Vec::new(),
                                count: 0,
                                skipped: Vec::new(),
                                toolchains: Vec::new(),
                            };
                            lane_plans
                                .insert(lane_label.to_string(), serde_json::to_value(&empty)?);
                        } else if output_mode != OutputMode::Quiet {
                            outln!("Lane {lane_label}: no projects affected");
                            outln!();
                        }
                        continue;
                    }
                    if output_mode == OutputMode::Json {
                        if missing_among_affected && dry_run {
                            let empty = DryRunOutput {
                                target: target.clone(),
                                base: base.clone(),
                                head: head.clone(),
                                targets: Vec::new(),
                                count: 0,
                                skipped: Vec::new(),
                                toolchains: Vec::new(),
                            };
                            output_json(&empty)?;
                        } else {
                            let output = build_execution_output(&[]);
                            output_json(&output)?;
                        }
                    } else if output_mode != OutputMode::Quiet {
                        if missing_among_affected {
                            outln!(
                                "No projects define target '{target}' among the affected projects"
                            );
                        } else {
                            outln!("No projects affected");
                        }
                    }
                    if let Some(recorder) = &recorder {
                        recorder.write()?;
                    }
                    report_phases(&phases, replay.is_some(), output_mode);
                    return Ok(());
                }

                // Sort by dependency order
                let ordered = graph.topological_order_subset(&affected_projects);

                if several_lanes
                    && output_mode != OutputMode::Quiet
                    && output_mode != OutputMode::Json
                {
                    outln!("Lane {lane_label}:");
                }
                if output_mode == OutputMode::Verbose {
                    errln!(
                        "[aster] Running '{}' on {} affected projects",
                        target,
                        ordered.len()
                    );
                }

                // Machine-readable output must contain JSON only, including dry runs.
                if output_mode != OutputMode::Quiet && output_mode != OutputMode::Json {
                    outln!(
                        "Affected projects ({}):",
                        if lane.is_some() {
                            "selected by lane"
                        } else if related {
                            "reached by the change"
                        } else if dependents {
                            "including dependents"
                        } else {
                            "directly affected only"
                        }
                    );
                    for p in &ordered {
                        outln!("  //{}", p.relative_path.display());
                    }
                }

                // Narrow targets to changed files and apply warnings-as-errors.
                // Under --dependents, a project whose dependency changed cannot be
                // narrowed to its own files.
                let command_plan = if let Some(stored) = stored {
                    stored.commands()
                } else if only_affected_files || related || warnings_as_errors {
                    let registry = PluginRegistry::with_all_plugins();
                    // Under --dependents a project answers for a changed
                    // project it depends on, which its own files do not
                    // describe. Without it the run is about each project's
                    // own change.
                    let dependency_changed: HashSet<String> = if only_affected_files && dependents {
                        directly_affected_addrs
                            .iter()
                            .flat_map(|addr| {
                                let mut reached =
                                    affected_with_dependents(HashSet::from([addr.clone()]), &graph);
                                reached.remove(addr);
                                reached
                            })
                            .filter(|addr| primary_addrs.contains(addr))
                            .collect()
                    } else {
                        HashSet::new()
                    };
                    let mut changed_list: Vec<PathBuf> = changed_files.iter().cloned().collect();
                    changed_list.sort();
                    Some(plan_affected_commands(
                        &AffectedRequest {
                            target: &target,
                            projects: &ordered,
                            changed_files: &changed_list,
                            primary: &primary_addrs,
                            dependency_changed: &dependency_changed,
                            only_affected_files,
                            warnings_as_errors,
                            related: related_analysis.as_ref(),
                            all_projects: &projects,
                            declared_inputs: &declared_addrs,
                            related_wrappers: &workspace_config.affected.related.wrappers,
                            pack_shards_up_to: workspace_config.affected.related.pack_shards_up_to,
                        },
                        &registry,
                    )?)
                } else {
                    None
                };
                phases.mark("narrow");
                let primary_addrs = command_plan
                    .as_ref()
                    .map(|plan| plan.primary.clone())
                    .unwrap_or(primary_addrs);
                let no_notes: HashMap<String, Vec<String>> = HashMap::new();
                let target_notes = command_plan
                    .as_ref()
                    .map(|plan| &plan.notes)
                    .unwrap_or(&no_notes);

                // Dry run of a replayed lane: the plan is already stored.
                if let (true, Some(stored)) = (dry_run, stored) {
                    if output_mode == OutputMode::Json {
                        let mut plan = stored.plan.clone();
                        // Name the refs this invocation was given.
                        plan.base = base.clone();
                        plan.head = head.clone();
                        output_json(&plan)?;
                    }
                    report_phases(&phases, true, output_mode);
                    return Ok(());
                }

                // Dry run: show the full execution graph with rationale
                if dry_run {
                    // Build project map from ALL projects (same as executor would)
                    let all_project_map: HashMap<String, &DiscoveredProject> = projects
                        .iter()
                        .map(|p| (format!("//{}", p.relative_path.display()), p))
                        .collect();

                    // Compute targets_to_run (same logic as executor)
                    let mut targets_to_run: HashSet<String> = HashSet::new();
                    for addr in &primary_addrs {
                        let target_addr = format!("{addr}:{target}");
                        targets_to_run.insert(target_addr.clone());
                        collect_target_deps(&target_addr, &all_project_map, &mut targets_to_run);
                    }
                    collect_selected_targets(&all_project_map, &mut targets_to_run);

                    // A target that joined through `selected_by` says whose run.
                    let joined_runs = |target_addr: &str| -> Vec<String> {
                        parse_target_address(target_addr)
                            .and_then(|(project_addr, name)| {
                                all_project_map.get(&project_addr)?.targets.get(&name)
                            })
                            .map(|def| {
                                def.selected_by
                                    .iter()
                                    .filter(|selector| targets_to_run.contains(*selector))
                                    .map(|selector| {
                                        format!("selected_by: joins the run of {selector}")
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    };

                    // Compute DAG levels for execution order
                    let levels = compute_target_levels(&targets_to_run, &all_project_map);

                    // Build map of project -> affected files
                    let mut files_per_project: HashMap<String, Vec<String>> = HashMap::new();
                    for project in &projects {
                        let project_addr = format!("//{}", project.relative_path.display());
                        let project_files: Vec<String> =
                            owned_files(project, &projects, &changed_files)
                                .into_iter()
                                .map(|file| file.to_string_lossy().into_owned())
                                .collect();
                        if !project_files.is_empty() {
                            files_per_project.insert(project_addr, project_files);
                        }
                    }
                    for (project_addr, files) in &declared_inputs {
                        files_per_project
                            .entry(project_addr.clone())
                            .or_default()
                            .extend(files.iter().map(|f| f.to_string_lossy().to_string()));
                    }

                    let mut toolchains: Vec<String> = targets_to_run
                        .iter()
                        .filter_map(|addr| parse_target_address(addr))
                        .filter_map(|(project_addr, _)| all_project_map.get(&project_addr))
                        .map(|project| project.plugin_name.clone())
                        .chain(lane_toolchains.iter().cloned())
                        .collect();
                    toolchains.sort();
                    toolchains.dedup();

                    // Categorize each target's rationale
                    let rationale_for = |target_addr: &str| -> &'static str {
                        if let Some((project_addr, target_name)) = parse_target_address(target_addr)
                        {
                            if target_name == target && primary_addrs.contains(&project_addr) {
                                // Only lane-selected requested targets are primary work.
                                if directly_affected_addrs.contains(&project_addr) {
                                    return "affected";
                                }
                                return "dependent";
                            }
                        }
                        "target dependency"
                    };

                    // `--explain`: why a project runs the requested target.
                    let explain_directly: HashSet<String> = directly_affected_addrs.clone();
                    let explain_ctx = aster::cli::explain::Context {
                        related: related_analysis.as_ref(),
                        graph: &graph,
                        directly_affected: &explain_directly,
                        files_per_project: &files_per_project,
                        declared_inputs: &declared_addrs,
                        limit: explain_limit,
                    };
                    let explain_project = |project_addr: &str| {
                        let relative = all_project_map
                            .get(project_addr)
                            .map(|project| project.relative_path.clone())
                            .unwrap_or_default();
                        aster::cli::explain::explain_project(project_addr, &relative, &explain_ctx)
                    };
                    if output_mode == OutputMode::Json || recorder.is_some() {
                        let mut all_targets = Vec::new();
                        for level in &levels {
                            for target_addr in level {
                                let reason = rationale_for(target_addr).to_string();
                                let project_addr = parse_target_address(target_addr)
                                    .map(|(p, _)| p)
                                    .unwrap_or_default();
                                let files = if reason == "affected" {
                                    files_per_project
                                        .get(&project_addr)
                                        .cloned()
                                        .unwrap_or_default()
                                } else {
                                    vec![]
                                };
                                let commands = match command_plan
                                    .as_ref()
                                    .and_then(|plan| plan.overrides.get(target_addr))
                                {
                                    Some(CommandOverride::Run(commands)) => commands.clone(),
                                    _ => vec![],
                                };
                                let mut selection =
                                    target_notes.get(target_addr).cloned().unwrap_or_default();
                                selection.extend(joined_runs(target_addr));
                                let explanation = (explain && reason != "target dependency")
                                    .then(|| explain_project(&project_addr));
                                all_targets.push(DryRunTarget {
                                    address: target_addr.clone(),
                                    reason,
                                    files,
                                    commands,
                                    selection,
                                    explain: explanation,
                                });
                            }
                        }
                        let count = all_targets.len();
                        let output = DryRunOutput {
                            target: target.clone(),
                            base: base.clone(),
                            head: head.clone(),
                            targets: all_targets,
                            count,
                            skipped: command_plan
                                .as_ref()
                                .map(|plan| plan.skipped.clone())
                                .unwrap_or_default(),
                            toolchains,
                        };
                        if let (true, Some(config)) = (!primary_addrs.is_empty(), lane_config) {
                            lane_rows.push(LaneRow {
                                lane: lane_label.to_string(),
                                name: config
                                    .name
                                    .clone()
                                    .unwrap_or_else(|| lane_label.to_string()),
                                target: target.clone(),
                                toolchains: output.toolchains.clone(),
                                matrix: config.matrix.clone(),
                                explain: explain.then(|| {
                                    let mut projects: Vec<&String> = primary_addrs.iter().collect();
                                    projects.sort();
                                    projects
                                        .into_iter()
                                        .map(|addr| explain_project(addr))
                                        .collect()
                                }),
                            });
                        }
                        if let Some(recorder) = recorder.as_mut() {
                            recorder.record(
                                lane_label,
                                StoredLane::new(
                                    &target,
                                    &affected_addrs,
                                    missing_among_affected,
                                    command_plan.as_ref(),
                                    {
                                        // A stored plan replays a selection;
                                        // the explanation is not part of it.
                                        let mut stored = output.clone();
                                        for target in &mut stored.targets {
                                            target.explain = None;
                                        }
                                        stored
                                    },
                                ),
                            );
                        }
                        if output_mode != OutputMode::Json {
                            // Recorded only; the text below is what prints.
                        } else if several_lanes {
                            lane_plans
                                .insert(lane_label.to_string(), serde_json::to_value(&output)?);
                        } else {
                            output_json(&output)?;
                        }
                    }
                    if output_mode == OutputMode::Json {
                    } else if output_mode != OutputMode::Quiet {
                        // Count targets by category
                        let dep_count = targets_to_run
                            .iter()
                            .filter(|t| rationale_for(t) == "target dependency")
                            .count();

                        if let Some(plan) = &command_plan {
                            if !plan.skipped.is_empty() {
                                outln!();
                                if related {
                                    outln!("Skipped by --related (no test reaches the change):");
                                } else {
                                    outln!(
                                    "Skipped by --only-affected-files (no relevant changed files):"
                                );
                                }
                                for addr in &plan.skipped {
                                    outln!("  {addr}");
                                    for line in target_notes.get(addr).into_iter().flatten() {
                                        outln!("    > {line}");
                                    }
                                }
                            }
                        }

                        outln!();
                        if dep_count > 0 {
                            outln!(
                                "Would run '{}' on {} projects (+{} dependency targets):",
                                target,
                                primary_addrs.len(),
                                dep_count
                            );
                        } else {
                            outln!(
                                "Would run '{}' on {} projects:",
                                target,
                                primary_addrs.len()
                            );
                        }
                        outln!();
                        for level in &levels {
                            for target_addr in level {
                                let reason = rationale_for(target_addr);
                                outln!("  {target_addr}  ({reason})");
                                if reason == "affected" {
                                    if let Some((project_addr, _)) =
                                        parse_target_address(target_addr)
                                    {
                                        if let Some(files) = files_per_project.get(&project_addr) {
                                            for file in files {
                                                outln!("    - {file}");
                                            }
                                        }
                                    }
                                }
                                for line in target_notes.get(target_addr).into_iter().flatten() {
                                    outln!("    > {line}");
                                }
                                if explain && reason != "target dependency" {
                                    if let Some((project_addr, _)) =
                                        parse_target_address(target_addr)
                                    {
                                        let why = explain_project(&project_addr);
                                        for line in aster::cli::explain::render_lines(&why) {
                                            outln!("    {line}");
                                        }
                                    }
                                }
                            }
                        }
                        if several_lanes {
                            outln!();
                        }
                    }
                    if several_lanes {
                        continue;
                    }
                    if let Some(recorder) = &recorder {
                        recorder.write()?;
                    }
                    report_phases(&phases, false, output_mode);
                    return Ok(());
                }

                // Execute target on projects
                // Pass ALL projects so executor can resolve target-level dependencies
                // (e.g., //app:build depends on //lib:build). Only primary (affected)
                // projects will run the requested target.
                let test_results = cli.test_results();
                let run_record = test_results.as_ref().map(|_| {
                    detect_run(&workspace_root, &target, lane, &|name| env::var(name).ok())
                });
                let quarantine = quarantine_for(
                    &workspace_root,
                    test_results.is_some() || cli.retry_failed() > 0,
                )?;
                phases.mark("quarantine");
                report_phases(&phases, replay.is_some(), output_mode);
                let recorder = ResultsRecorder::new(test_results.clone(), run_record);
                let executor = Executor::with_all_options(
                    &workspace_root,
                    output_mode,
                    full_logs,
                    !cli.no_cache,
                )
                .with_test_capture(test_results.is_some())
                .with_results_hook(recorder_hook(&recorder))
                .with_retry_failed(cli.retry_failed())
                .with_require_test_results(cli.require_test_results())
                .with_wrappers(&workspace_config.affected.related.wrappers)
                .with_no_replay(cli.no_replay)
                .with_quarantine(quarantine);
                let all_project_refs: Vec<_> = projects.iter().collect();

                let results = if let Some(plan) = &command_plan {
                    if output_mode == OutputMode::Verbose {
                        let mut addresses: Vec<&String> = plan.notes.keys().collect();
                        addresses.sort();
                        for addr in addresses {
                            for line in &plan.notes[addr] {
                                errln!("[aster] {addr}: {line}");
                            }
                        }
                        for addr in &plan.skipped {
                            errln!(
                            "[aster] Skipping {addr}: no matching files for --only-affected-files"
                        );
                        }
                        if !plan.overrides.is_empty() {
                            errln!(
                                "[aster] Using modified commands for {} targets",
                                plan.overrides.len()
                            );
                        }
                    }
                    executor.execute_with_command_overrides(
                        &target,
                        &all_project_refs,
                        &plan.overrides,
                        Some(&plan.primary),
                    )
                } else {
                    executor.execute(&target, &all_project_refs, &graph, Some(&primary_addrs))
                };
                record_results(recorder.as_ref(), &results);

                // Output results based on mode
                if output_mode == OutputMode::Json {
                    let output = build_execution_output_with_cache(
                        &results,
                        aster::cache::current_gha().map(|backend| backend.summary()),
                    );
                    output_json(&output)?;
                } else {
                    print_summary(&results, &target, output_mode, true);
                }

                // Return error if any failed (for exit code)
                let failed = results.iter().filter(|r| !r.success && !r.blocked).count();
                let blocked = results.iter().filter(|r| r.blocked).count();
                if failed > 0 {
                    return Err(anyhow::anyhow!("{failed} project(s) failed"));
                }
                if blocked > 0 {
                    return Err(anyhow::anyhow!("{blocked} project(s) blocked"));
                }
            }
            if let Some(recorder) = &recorder {
                recorder.write()?;
            }
            report_phases(&phases, false, output_mode);
            if matrix_rows {
                output_json(&lane_rows)?;
            } else if several_lanes && output_mode == OutputMode::Json {
                output_json(&serde_json::json!({ "lanes": lane_plans }))?;
            }
        }
        Commands::Run {
            targets,
            no_deps,
            lang,
        } => {
            validate_lang_filter(&lang)?;
            // Heterogeneous run: execute multiple //project:target pairs

            // Validate all targets exist and have correct format
            let target_graph = build_target_graph(&projects);

            // Check for cycles
            if let Some(cycle) = target_graph.find_cycle() {
                return Err(anyhow::anyhow!("{cycle}"));
            }

            let mut invalid_targets = Vec::new();
            for target in &targets {
                if !target.contains(':') {
                    invalid_targets.push(format!("{target} (missing :target suffix)"));
                } else if target_graph.get(target).is_none() {
                    invalid_targets.push(format!("{target} (not found)"));
                }
            }

            if !invalid_targets.is_empty() {
                return Err(anyhow::anyhow!(
                    "Invalid targets:\n  {}\n\nFormat: //project:target (e.g., //services/api:test)",
                    invalid_targets.join("\n  ")
                ));
            }

            // Build project map for lang filtering and executor
            let project_map: std::collections::HashMap<String, &DiscoveredProject> = projects
                .iter()
                .map(|p| (format!("//{}", p.relative_path.display()), p))
                .collect();

            // Apply language filter to requested targets
            let filtered_targets: Vec<String> = if !lang.is_empty() {
                targets
                    .into_iter()
                    .filter(|t| {
                        if let Some((proj_addr, _)) = t.rsplit_once(':') {
                            project_map
                                .get(proj_addr)
                                .map(|p| p.has_any_language(&lang))
                                .unwrap_or(true)
                        } else {
                            true
                        }
                    })
                    .collect()
            } else {
                targets
            };

            if filtered_targets.is_empty() {
                if output_mode != OutputMode::Quiet {
                    outln!("No targets match the specified language filter");
                }
                return Ok(());
            }

            let primary_targets: std::collections::HashSet<String> =
                filtered_targets.into_iter().collect();
            let all_project_refs: Vec<_> = projects.iter().collect();
            let test_results = cli.test_results();
            let run_record = test_results
                .as_ref()
                .map(|_| detect_run(&workspace_root, "run", None, &|name| env::var(name).ok()));
            let recorder = ResultsRecorder::new(test_results.clone(), run_record);
            let executor =
                Executor::with_all_options(&workspace_root, output_mode, full_logs, !cli.no_cache)
                    .with_test_capture(test_results.is_some())
                    .with_results_hook(recorder_hook(&recorder))
                    .with_retry_failed(cli.retry_failed())
                    .with_require_test_results(cli.require_test_results())
                    .with_wrappers(
                        &WorkspaceConfig::load(&workspace_root)?
                            .affected
                            .related
                            .wrappers,
                    )
                    .with_no_replay(cli.no_replay)
                    .with_quarantine(quarantine_for(
                        &workspace_root,
                        test_results.is_some() || cli.retry_failed() > 0,
                    )?);
            let results = executor.execute_targets(&primary_targets, &all_project_refs, no_deps);
            record_results(recorder.as_ref(), &results);

            // Output results based on mode
            if output_mode == OutputMode::Json {
                let output = build_execution_output_with_cache(
                    &results,
                    aster::cache::current_gha().map(|backend| backend.summary()),
                );
                output_json(&output)?;
            } else {
                print_heterogeneous_summary(&results, output_mode);
            }

            // Return error if any failed (for exit code). Blocked dependents
            // are not failures of their own, but still make the run fail.
            let failed = results
                .iter()
                .filter(|r| !r.success && !r.skipped && !r.blocked)
                .count();
            let blocked = results.iter().filter(|r| r.blocked).count();
            if failed > 0 {
                return Err(anyhow::anyhow!("{failed} target(s) failed"));
            }
            if blocked > 0 {
                return Err(anyhow::anyhow!("{blocked} target(s) blocked"));
            }
        }
        Commands::Project { command } => {
            handle_project_command(command, &workspace_root, &projects, output_mode)?;
        }
        Commands::Ci { command } => {
            let CiCommands::CachePlan {
                projects: addresses,
                all,
                github_output,
            } = command;
            let mut included = Vec::new();
            let mut exclusions = Vec::new();
            for address in &addresses {
                if let Some(excluded) = address.strip_prefix('-') {
                    exclusions.push(excluded.to_string());
                } else {
                    included.push(address.clone());
                }
            }
            // No addresses means every discovered project. `aster run`
            // instead falls back to the project containing cwd.
            let select_all = all || included.is_empty();
            let graph = build_graph(&projects)?;
            let args = aster::cli::RunArgs {
                all: select_all,
                projects: if select_all { Vec::new() } else { included },
                exclusions,
                ..aster::cli::RunArgs::default()
            };
            let selected = select_projects(&args, &graph, &projects, &cwd, &workspace_root)
                .map_err(|error| anyhow::anyhow!(error))?;
            let runtime = aster::cache::RuntimeInputCache::new(&workspace_root);
            let plan = aster::cli::cache_plan::plan_native_caches(
                &selected,
                &registry,
                &workspace_root,
                &runtime,
            )?;
            aster::cli::cache_plan::render_cache_plan(&plan, output_mode, github_output)?;
        }
        Commands::Cache { command } => {
            use aster::cache::{resolve_cache_dir, ArtifactCache};
            use aster::cli::CacheCommands;

            let artifact_cache =
                ArtifactCache::new(resolve_cache_dir(&workspace_root), &workspace_root);

            match command {
                CacheCommands::Clear { target } => {
                    let (removed, scope) = if let Some(pattern) = target {
                        let removed = if pattern.contains(':') {
                            artifact_cache.remove(&pattern)?
                        } else {
                            artifact_cache.invalidate_project(&pattern)?
                        };
                        (removed, format!(" matching {pattern}"))
                    } else {
                        (artifact_cache.clear()?, String::new())
                    };
                    if output_mode != OutputMode::Quiet {
                        outln!(
                            "Cleared {removed} cache entries{scope}. Blobs are kept until `aster cache prune`."
                        );
                    }
                }
                CacheCommands::Status { target, inputs } => {
                    if inputs {
                        let addr = target.ok_or_else(|| {
                            anyhow::anyhow!(
                                "cache status --inputs requires a target address, for example //app:build"
                            )
                        })?;
                        print_cache_inputs(
                            &addr,
                            &workspace_root,
                            &projects,
                            &registry,
                            output_mode,
                        )?;
                    } else {
                        let status = artifact_cache.status(target.as_deref())?;
                        print_cache_status(&status, target.as_deref(), output_mode)?;
                    }
                }
                CacheCommands::Login { .. }
                | CacheCommands::Logout
                | CacheCommands::Save(_)
                | CacheCommands::Restore(_)
                | CacheCommands::Stats { .. } => {
                    unreachable!("handled before workspace discovery")
                }
                CacheCommands::Prune { max_size, max_age } => {
                    use aster::cache::{format_prune_summary, prune_cache, PruneLimits};
                    use aster::config::WorkspaceConfig;

                    let workspace = WorkspaceConfig::load(&workspace_root)?;
                    let limits = PruneLimits::from_config(
                        workspace.cache.max_size.as_deref(),
                        workspace.cache.max_age.as_deref(),
                    )?
                    .with_flags(max_size.as_deref(), max_age.as_deref())?;
                    let stats = prune_cache(&workspace_root, limits)?;
                    if output_mode == OutputMode::Json {
                        output_json(&stats)?;
                    } else if output_mode != OutputMode::Quiet {
                        outln!("{}", format_prune_summary(&stats));
                    }
                }
            }
        }
        Commands::Watch {
            targets,
            target,
            debounce,
            no_initial,
            lang,
        } => {
            validate_lang_filter(&lang)?;

            handle_watch(
                &workspace_root,
                projects,
                targets,
                target,
                debounce,
                no_initial,
                lang,
                output_mode,
                full_logs,
                cli.no_cache,
            )?;
        }
        Commands::Services { command } => match command {
            ServicesCommands::Up {
                group,
                no_watch,
                no_ui,
                dry_run,
                daemon: false,
                proxy,
            } => {
                let workspace_config = WorkspaceConfig::load(&workspace_root)?;
                let graph = build_target_graph(&projects);
                if let Some(cycle) = graph.find_cycle() {
                    return Err(anyhow::anyhow!("{cycle}"));
                }
                let plan = aster::dev::resolve_dev_plan(
                    &workspace_root,
                    &workspace_config.dev,
                    group.as_deref(),
                    proxy,
                    &projects,
                    &graph,
                    &registry,
                )?;
                aster::dev::run_dev(
                    &workspace_root,
                    service_workspace_identity.expect("services up captured its workspace"),
                    projects,
                    graph,
                    plan,
                    &workspace_config,
                    aster::dev::DevOptions {
                        watch: !no_watch,
                        ui: !no_ui,
                        dry_run,
                        use_cache: !cli.no_cache,
                    },
                )?;
            }
            ServicesCommands::KillPorts { ports, dry_run } => {
                let workspace_config = WorkspaceConfig::load(&workspace_root)?;
                let configured =
                    aster::dev::resolve_static_dev_ports(&workspace_root, &workspace_config.dev)?;
                let selected = aster::dev::resolve_workspace_port_selection(
                    &workspace_root,
                    &configured,
                    &ports,
                )?;
                aster::dev::kill_workspace_ports(
                    &workspace_root,
                    &selected,
                    aster::dev::KillPortsOptions { dry_run },
                )?;
            }
            ServicesCommands::Up { daemon: true, .. } => {
                unreachable!("daemon service up handled before discovery")
            }
            ServicesCommands::List | ServicesCommands::Down { .. } => {
                unreachable!("daemon worktree commands handled before discovery")
            }
            ServicesCommands::Daemon { .. } => {
                unreachable!("daemon lifecycle handled before workspace discovery")
            }
            ServicesCommands::Logs { .. } => unreachable!("service logs handled before discovery"),
            ServicesCommands::Ports => unreachable!("service ports handled before discovery"),
            ServicesCommands::Tls { .. } => unreachable!("TLS commands handled before discovery"),
        },
        Commands::RunTarget { ref args } | Commands::ExternalTarget(ref args) => {
            // Parsed before `--cache-dir` export, except help requests which return above.
            let run_args = match parsed_external {
                Some(run_args) => run_args,
                None => parse_run_args(args.clone()).unwrap_or_else(|message| {
                    errln!("error: {message}");
                    std::process::exit(2);
                }),
            };
            // Help must not validate, discover, or execute. The check above
            // returns before workspace discovery; this is the same guard if a
            // help request reaches the run arm.
            if run_args.help {
                print_run_args_help(&run_args);
                return Ok(());
            }

            if run_args.target.is_empty() {
                return Err(anyhow::anyhow!("No target specified. Usage: aster <target> [projects...] [--all] [--no-deps] [--dependents] [--allow-empty]"));
            }

            validate_lang_filter(&run_args.lang)?;

            // Apply global flags that clap couldn't parse from external subcommands
            if let Some(jobs) = &run_args.jobs {
                let jobs = jobs
                    .parse::<std::num::NonZeroUsize>()
                    .context("--jobs must be a positive integer")?;
                env::set_var("ASTER_JOBS", jobs.to_string());
            }
            if run_args.no_cache {
                cli.no_cache = true;
            }
            if run_args.verbose {
                cli.verbose = true;
            }
            if run_args.quiet {
                cli.quiet = true;
            }
            if run_args.json {
                cli.json = true;
            }
            if run_args.full_logs {
                cli.full_logs = true;
            }
            if run_args.no_replay {
                cli.no_replay = true;
            }
            if let Some(retry_failed) = run_args.retry_failed {
                cli.retry_failed = Some(retry_failed);
            }
            if let Some(test_results) = run_args.test_results.clone() {
                cli.test_results = Some(test_results);
            }
            let output_mode = cli.output_mode();
            let full_logs = cli.full_logs();

            // Check for reserved command conflicts
            if !explicit_target {
                if let Some(err_msg) = check_reserved_target(&run_args.target) {
                    return Err(anyhow::anyhow!("{err_msg}"));
                }
            }

            // Build the graph
            let graph = build_graph(&projects)?;

            // Check for cycles
            if let Some(cycle) = find_cycle(&graph) {
                return Err(anyhow::anyhow!("{cycle}"));
            }

            // Select initial projects
            let initial = select_projects(&run_args, &graph, &projects, &cwd, &workspace_root)
                .map_err(|e| anyhow::anyhow!("{e}"))?;

            // Build set of primary projects (originally selected, before expansion)
            // Only these will run the requested target; dependency projects are included
            // for target-level dependency resolution but won't run the requested target
            let primary_projects: HashSet<String> = initial
                .iter()
                .map(|p| format!("//{}", p.relative_path.display()))
                .collect();

            // Expand selection based on flags
            let selected = expand_selection(&run_args, &initial, &graph, &projects);

            // Sort by dependency order
            let ordered = graph.topological_order_subset(&selected);

            if output_mode == OutputMode::Verbose {
                errln!(
                    "[aster] Running '{}' on {} projects",
                    run_args.target,
                    primary_projects.len()
                );
            }

            // Determine if streaming is enabled for this target
            // CLI override takes precedence, otherwise use target config
            let should_stream = if let Some(override_val) = run_args.stream_override {
                override_val
            } else {
                // Check if the target has stream=true in any primary project
                initial.iter().any(|p| {
                    p.targets
                        .get(&run_args.target)
                        .map(|t| t.stream)
                        .unwrap_or(false)
                })
            };

            // Execute target on projects
            let test_results = cli.test_results();
            let run_record = test_results.as_ref().map(|_| {
                detect_run(&workspace_root, &run_args.target, None, &|name| {
                    env::var(name).ok()
                })
            });
            let recorder = ResultsRecorder::new(test_results.clone(), run_record);
            let executor =
                Executor::with_all_options(&workspace_root, output_mode, full_logs, !cli.no_cache)
                    .with_test_capture(test_results.is_some())
                    .with_results_hook(recorder_hook(&recorder))
                    .with_retry_failed(cli.retry_failed())
                    .with_require_test_results(cli.require_test_results())
                    .with_wrappers(
                        &WorkspaceConfig::load(&workspace_root)?
                            .affected
                            .related
                            .wrappers,
                    )
                    .with_no_replay(cli.no_replay)
                    .with_quarantine(quarantine_for(
                        &workspace_root,
                        test_results.is_some() || cli.retry_failed() > 0,
                    )?);

            // A missing target must not enter streaming. That path returns
            // before the empty-target policy, so `--allow-empty` would be ignored
            // and a multi-project typo would fail for the wrong reason.
            let none_define_target = !initial.is_empty()
                && initial
                    .iter()
                    .all(|project| !project.targets.contains_key(&run_args.target));

            // Handle streaming execution (single project only, output to terminal)
            if should_stream && !none_define_target {
                if initial.len() != 1 {
                    return Err(anyhow::anyhow!(
                        "Streaming mode only supports running on a single project.\n\
                        Found {} projects selected. Use a more specific selector or --no-stream.",
                        initial.len()
                    ));
                }

                let project = initial[0];
                match executor.execute_streaming(&run_args.target, project) {
                    Ok(exit_code) => {
                        if exit_code != 0 {
                            return Err(anyhow::anyhow!("Process exited with code {exit_code}"));
                        }
                        return Ok(());
                    }
                    Err(e) => {
                        return Err(anyhow::anyhow!("{e}"));
                    }
                }
            }

            let results = if run_args.warnings_as_errors {
                // Build command overrides for warnings-as-errors
                let mut command_overrides: HashMap<String, CommandOverride> = HashMap::new();

                // Create plugin registry for capability handling
                let registry = PluginRegistry::with_all_plugins();

                for project in &ordered {
                    let project_addr = format!("//{}", project.relative_path.display());
                    let target_addr = format!("{project_addr}:{}", run_args.target);

                    if let Some(target_def) = project.targets.get(&run_args.target) {
                        if let Some(modified_cmd) = apply_warnings_as_errors(
                            target_def,
                            &run_args.target,
                            &project.plugin_name,
                            &registry,
                        ) {
                            command_overrides
                                .insert(target_addr, CommandOverride::Run(vec![modified_cmd]));
                        }
                    }
                }

                if output_mode == OutputMode::Verbose && !command_overrides.is_empty() {
                    errln!(
                        "[aster] Using warnings-as-errors for {} targets",
                        command_overrides.len()
                    );
                }

                // Pass ALL projects so executor can resolve target-level dependencies
                // (e.g., workspace member :build depends on workspace root :deps).
                // Only primary projects will run the requested target.
                // With --no-deps, only pass the ordered subset to skip dependency projects entirely.
                let executor_projects: Vec<_> = if run_args.no_deps {
                    ordered.to_vec()
                } else {
                    projects.iter().collect()
                };
                executor.execute_with_command_overrides(
                    &run_args.target,
                    &executor_projects,
                    &command_overrides,
                    Some(&primary_projects),
                )
            } else {
                // Pass ALL projects so executor can resolve target-level dependencies
                // (e.g., workspace member :build depends on workspace root :deps).
                // Only primary projects will run the requested target.
                // With --no-deps, only pass the ordered subset to skip dependency projects entirely.
                let executor_projects: Vec<_> = if run_args.no_deps {
                    ordered.to_vec()
                } else {
                    projects.iter().collect()
                };
                executor.execute(
                    &run_args.target,
                    &executor_projects,
                    &graph,
                    Some(&primary_projects),
                )
            };
            record_results(recorder.as_ref(), &results);

            // Output results based on mode
            if output_mode == OutputMode::Json {
                let output = build_execution_output_with_cache(
                    &results,
                    aster::cache::current_gha().map(|backend| backend.summary()),
                );
                output_json(&output)?;
            } else {
                print_summary(&results, &run_args.target, output_mode, false);
            }

            // Return error if any failed (for exit code). Blocked dependents
            // are not failures of their own, but still make the run fail.
            let failed = results.iter().filter(|r| !r.success && !r.blocked).count();
            let blocked = results.iter().filter(|r| r.blocked).count();
            if failed > 0 {
                return Err(anyhow::anyhow!("{failed} project(s) failed"));
            }
            if blocked > 0 {
                return Err(anyhow::anyhow!("{blocked} project(s) blocked"));
            }

            // A typo such as `aster tset --all` used to print "skipped (no
            // target)" and exit 0, so CI stayed green. Fail when every
            // selected project skipped the target. An empty selection,
            // including an empty workspace, stays success. `--allow-empty`
            // restores the old exit code.
            if !run_args.allow_empty
                && !results.is_empty()
                && results.iter().all(|result| result.skipped)
            {
                return Err(anyhow::anyhow!(
                    "target '{}' is not defined in any selected project",
                    run_args.target
                ));
            }
        }
    }

    Ok(())
}

/// Records a run's test results in two phases so a slow or hung step cannot
/// delay the failure output or lose the file:
///
/// 1. [`write`](Self::write): the local results file. The executor calls it
///    before printing failure output.
/// 2. [`publish`](Self::publish): the aster-srv upload and the GitHub summary.
///    `main` calls it after the executor returns.
///
/// Each phase runs once, whichever call reaches it first.
struct ResultsRecorder {
    pending: std::sync::Mutex<Option<(Option<PathBuf>, aster_results_model::RunRecord)>>,
    written: std::sync::Mutex<Option<PathBuf>>,
}

impl ResultsRecorder {
    fn new(
        destination: Option<Option<PathBuf>>,
        run: Option<aster_results_model::RunRecord>,
    ) -> Option<std::sync::Arc<Self>> {
        Some(std::sync::Arc::new(Self {
            pending: std::sync::Mutex::new(Some((destination?, run?))),
            written: std::sync::Mutex::new(None),
        }))
    }

    fn write(&self, results: &[aster::executor::ExecutionResult]) {
        let taken = self.pending.lock().ok().and_then(|mut slot| slot.take());
        if let Some((destination, run)) = taken {
            let written = write_test_results_file(destination, run, results);
            if let Ok(mut slot) = self.written.lock() {
                *slot = written;
            }
        }
    }

    fn publish(&self) {
        let path = self.written.lock().ok().and_then(|mut slot| slot.take());
        if let Some(path) = path {
            if let Some(url) = srv_url(None) {
                upload_test_results(&url, &path, OutputMode::Normal);
            }
            github_test_summary(&path);
        }
    }
}

type Recorder = std::sync::Arc<ResultsRecorder>;

/// The executor hook that runs [`ResultsRecorder::write`].
fn recorder_hook(recorder: &Option<Recorder>) -> Option<aster::executor::ResultsHook> {
    recorder.as_ref().map(|recorder| {
        let recorder = recorder.clone();
        std::sync::Arc::new(move |results: &[aster::executor::ExecutionResult]| {
            recorder.write(results)
        }) as aster::executor::ResultsHook
    })
}

fn record_results(recorder: Option<&Recorder>, results: &[aster::executor::ExecutionResult]) {
    if let Some(recorder) = recorder {
        recorder.write(results);
        recorder.publish();
    }
}

/// Write the run's test results when recording is on. A file that cannot be
/// written is a warning: recording never fails the build.
fn write_test_results_file(
    destination: Option<PathBuf>,
    run: aster_results_model::RunRecord,
    results: &[aster::executor::ExecutionResult],
) -> Option<PathBuf> {
    let path = destination.unwrap_or_else(|| aster::test_results::default_path(&run.run_id));
    let records = aster::test_results::records(run, results);
    let tests = records
        .iter()
        .filter(|record| matches!(record, aster_results_model::Record::Test(_)))
        .count();
    match aster::test_results::write(&path, &records) {
        Ok(()) => errln!(
            "[aster] Test results ({tests} test{}) written to {}",
            if tests == 1 { "" } else { "s" },
            path.display()
        ),
        Err(error) => {
            errln!("[aster] Warning: {error:#}");
            return None;
        }
    }
    Some(path)
}

/// `aster results ...`.
/// Run `aster check`; the exit status, or an error for a configuration
/// that cannot be loaded.
fn handle_check(
    workspace_root: &std::path::Path,
    strict: bool,
    rules: &[String],
    entries: &[String],
    output_mode: OutputMode,
    use_cache: bool,
) -> Result<i32> {
    let registry = PluginRegistry::with_all_plugins();
    let config = WorkspaceConfig::load(workspace_root)?;
    let projects =
        discover_projects(workspace_root, &registry).context("Failed to discover projects")?;
    let options = aster::check::Options {
        rules: rules.to_vec(),
        entries: entries.to_vec(),
        cache_dir: use_cache.then(|| aster::cache::resolve_cache_dir(workspace_root)),
    };
    let report = aster::check::run(workspace_root, &projects, &registry, &config, &options)?;
    if output_mode == OutputMode::Json {
        outln!("{}", serde_json::to_string_pretty(&report.to_json())?);
    } else {
        out!("{}", report.render_text());
        if output_mode == OutputMode::Verbose {
            errln!(
                "[aster] Checked {} source files, {} from cache, in {} ms",
                report.stats.source_files,
                report.stats.facts_reused,
                report.stats.elapsed_ms
            );
        }
    }
    Ok(report.exit_code(strict))
}

fn handle_results(command: &ResultsCommands, output_mode: OutputMode) -> Result<()> {
    match command {
        ResultsCommands::Upload { path, url, strict } => {
            let url = srv_url(url.as_deref())
                .ok_or_else(|| anyhow::anyhow!("give --url or set ASTER_SRV_URL"))?;
            if upload_test_results(&url, path, output_mode) || !strict {
                Ok(())
            } else {
                Err(anyhow::anyhow!("the test results were not uploaded"))
            }
        }
        ResultsCommands::Summary { path, url, github } => aster::test_results::summary::run(
            &aster::test_results::summary::Options {
                path,
                url: srv_url(url.as_deref()),
                github: *github,
                flaky_warnings: true,
            },
            &|name| env::var(name).ok(),
            &mut aster::safe_io::ConsoleOut,
        ),
        ResultsCommands::Failures {
            github_run,
            attempt,
            url,
        } => {
            use aster::test_results::{client::Server, upload::Credentials};
            let url = srv_url(url.as_deref())
                .ok_or_else(|| anyhow::anyhow!("give --url or set ASTER_SRV_URL"))?;
            let env = |name: &str| env::var(name).ok();
            let credentials = Credentials::from_env(&env).ok_or_else(|| {
                anyhow::anyhow!(
                    "no credentials: in GitHub Actions grant `id-token: write`; \
                     elsewhere set ASTER_SRV_TOKEN"
                )
            })?;
            let proxy_token = aster::test_results::upload::proxy_token_from_env(&env);
            let report = Server::connect(&url, &credentials, proxy_token)?
                .failures_for_github_run(github_run, *attempt)?
                .ok_or_else(|| {
                    anyhow::anyhow!("aster-srv has no results for GitHub run {github_run}")
                })?;
            outln!("{report}");
            Ok(())
        }
        ResultsCommands::Flaky { target } => {
            print_srv_dataset(&aster::test_results::read::Dataset::Flaky.path(), target)
        }
        ResultsCommands::Broken { target } => {
            print_srv_dataset(&aster::test_results::read::Dataset::Broken.path(), target)
        }
        ResultsCommands::Quarantine { target } => print_srv_dataset(
            &aster::test_results::read::Dataset::Quarantine.path(),
            target,
        ),
        ResultsCommands::Clusters { target } => {
            print_srv_dataset(&aster::test_results::read::Dataset::Clusters.path(), target)
        }
        ResultsCommands::Test { id, target } => print_srv_dataset(
            &aster::test_results::read::Dataset::Test(id.clone()).path(),
            target,
        ),
        ResultsCommands::Durations { url } => {
            use aster::test_results::balance;
            let url = srv_url(url.as_deref())
                .ok_or_else(|| anyhow::anyhow!("give --url or set ASTER_SRV_URL"))?;
            let cwd = env::current_dir().context("Failed to get current directory")?;
            let workspace_root = find_workspace_root(&cwd)
                .ok_or_else(|| anyhow::anyhow!("not in an aster workspace"))?;
            let registry = PluginRegistry::with_all_plugins();
            let projects = discover_projects(&workspace_root, &registry)
                .context("Failed to discover projects")?;
            let project_map: HashMap<String, &DiscoveredProject> = projects
                .iter()
                .map(|project| (project_address(project), project))
                .collect();
            let suites = aster::executor::runner::partitioned_suites(&workspace_root, &project_map);
            if suites.is_empty() {
                anyhow::bail!("no partitioned `mix test --partitions` suites in this workspace");
            }
            let day = chrono::Utc::now().date_naive();
            let file = balance::fetch_all(&url, &suites, day, &|name| env::var(name).ok())?;
            balance::write(&workspace_root, &file)?;
            if output_mode != OutputMode::Quiet {
                for (dir, suite) in &file.suites {
                    errln!(
                        "[aster] {dir}: {} files timed from {} partitions",
                        suite.files.len(),
                        suite.targets.len()
                    );
                }
                errln!(
                    "[aster] Wrote {}",
                    workspace_root.join(balance::FILE).display()
                );
            }
            Ok(())
        }
    }
}

/// The aster-srv URL login, logout and whoami use: `--url`, else
/// `$ASTER_SRV_URL`.
fn srv_login_url(url: Option<&str>, verb: &str) -> Result<String> {
    srv_url(url).ok_or_else(|| {
        anyhow::anyhow!(
            "set {} to your aster-srv URL, then run aster srv {verb} again",
            aster::cache::ASTER_SRV_URL_ENV
        )
    })
}

/// `aster srv login`.
fn srv_login(no_browser: bool, loopback: bool, output_mode: OutputMode) -> Result<()> {
    let server = srv_login_url(None, "login")?;
    let options = aster::cache::LoginOptions {
        mode: match (loopback, no_browser) {
            (true, _) => aster::cache::LoginMode::Loopback,
            (false, true) => aster::cache::LoginMode::Copy,
            (false, false) => aster::cache::LoginMode::Auto,
        },
        open_browser: !no_browser,
        timeout: aster::cache::LOGIN_TIMEOUT,
    };
    let quiet = output_mode == OutputMode::Quiet;
    let signed_in = aster::cache::login(
        &server,
        &options,
        &mut |announcement| {
            use aster::cache::{CodeReason, Flow};
            // A pasted code cannot work without the URL and the prompt,
            // so those print even when quiet.
            let copy = matches!(announcement.flow, Flow::Code(_));
            if quiet && !copy {
                return;
            }
            match announcement.flow {
                Flow::OpenedBrowser => {
                    outln!("Opening your browser to sign in. If it does not open, visit:")
                }
                Flow::LoopbackUrl => outln!("Open this URL in a browser to sign in:"),
                Flow::Code(reason) => {
                    match reason {
                        CodeReason::Requested => {}
                        CodeReason::RemoteSession => outln!(
                            "This looks like a remote shell, so Aster will ask for a code instead of a redirect."
                        ),
                        CodeReason::BrowserFailed => outln!(
                            "Could not open a browser, so Aster will ask for a code instead of a redirect."
                        ),
                    }
                    outln!("Open this URL in a browser on any computer and sign in:");
                }
            }
            outln!("{}", announcement.url);
            outln!(
                "Confirm only if the page shows this code: {}",
                announcement.user_code
            );
            if copy {
                outln!("Request id: {}", announcement.request_id);
                outln!("{}", aster::cache::PASTE_WARNING);
                out!("Paste the code the page shows, then press Enter: ");
            } else {
                outln!("Waiting for the browser (Ctrl-C to cancel)...");
            }
        },
        &mut std::io::stdin().lock(),
    )?;
    if !quiet {
        print_signed_in(&signed_in);
    }
    Ok(())
}

fn print_signed_in(signed_in: &aster::cache::SignedIn) {
    let who = signed_in
        .email
        .as_deref()
        .map(|email| format!(" as {email}"))
        .unwrap_or_default();
    let until = chrono::DateTime::from_timestamp(signed_in.expires_at as i64, 0)
        .map(|at| at.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "it expires".to_string());
    outln!(
        "Signed in{who}. Token stored at {} until {until}.",
        signed_in.path.display()
    );
}

/// `aster srv login --no-wait`: print the copy-mode URL, save the request,
/// and exit. Everything prints even when quiet: the next step needs it.
fn srv_login_start() -> Result<()> {
    let server = srv_login_url(None, "login")?;
    let started = aster::cache::start_login(&server)?;
    outln!("Open this URL in a browser on any computer and sign in:");
    outln!("{}", started.url);
    outln!(
        "Confirm only if the page shows this code: {}",
        started.user_code
    );
    outln!("Request id: {}", started.request_id);
    outln!("{}", aster::cache::PASTE_WARNING);
    outln!(
        "Then, within {} minutes, finish with the code the page shows:",
        aster::cache::PENDING_LIFETIME.as_secs() / 60
    );
    outln!("  aster srv login --code <CODE>");
    Ok(())
}

/// `aster srv login --code CODE`: finish a `--no-wait` sign-in.
fn srv_login_finish(code: &str, output_mode: OutputMode) -> Result<()> {
    let server = srv_login_url(None, "login")?;
    let signed_in = aster::cache::finish_login(&server, code)?;
    if output_mode != OutputMode::Quiet {
        print_signed_in(&signed_in);
    }
    Ok(())
}

/// `aster srv logout`.
fn srv_logout() -> Result<()> {
    let server = srv_login_url(None, "logout")?;
    let signed_out = aster::cache::logout(&server)?;
    if let Some(path) = &signed_out.deleted {
        outln!("Deleted {}.", path.display());
    }
    match signed_out.revoked {
        Ok(()) => {
            outln!("Signed out: the server refuses every token issued to you before now.");
            Ok(())
        }
        Err(reason) if signed_out.deleted.is_none() => {
            outln!("Nothing to do: {reason}.");
            Ok(())
        }
        Err(reason) => anyhow::bail!(
            "the local token is deleted, but the server was not told: {reason}; \
             run aster srv login and aster srv logout again to revoke it"
        ),
    }
}

/// `aster srv whoami`.
fn srv_whoami(url: Option<&str>) -> Result<()> {
    let server = srv_login_url(url, "whoami")?;
    let stored = aster::cache::stored_token(&server, std::time::SystemTime::now())
        .ok_or_else(|| anyhow::anyhow!("not signed in to {server}; run aster srv login"))?;
    let until = chrono::DateTime::from_timestamp(stored.expires_at as i64, 0)
        .map(|at| at.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| "it expires".to_string());
    let who = stored.email.as_deref().unwrap_or("an unknown account");
    outln!("Signed in to {} as {who} until {until}.", stored.server);
    Ok(())
}

/// `aster srv ...`.
fn handle_srv(command: &SrvCommands, output_mode: OutputMode) -> Result<()> {
    use aster::test_results::read::Dataset;
    let (path, target, renamed) = match command {
        SrvCommands::Login {
            no_wait: true,
            no_browser: _,
            loopback: _,
            code: _,
        } => return srv_login_start(),
        SrvCommands::Login {
            code: Some(code), ..
        } => return srv_login_finish(code, output_mode),
        SrvCommands::Login {
            no_browser,
            loopback,
            ..
        } => return srv_login(*no_browser, *loopback, output_mode),
        SrvCommands::Logout => return srv_logout(),
        SrvCommands::Whoami { url } => return srv_whoami(url.as_deref()),
        SrvCommands::Get { path, target } => {
            if !path.starts_with('/') {
                anyhow::bail!("the path must start with /, for example /v1/cache/summary");
            }
            (path.clone(), target, None)
        }
        SrvCommands::Cache { target } => {
            (Dataset::CacheSummary.path(), target, Some("cache stats"))
        }
        SrvCommands::Flaky { target } => (Dataset::Flaky.path(), target, Some("results flaky")),
        SrvCommands::Broken { target } => (Dataset::Broken.path(), target, Some("results broken")),
        SrvCommands::Quarantine { target } => (
            Dataset::Quarantine.path(),
            target,
            Some("results quarantine"),
        ),
        SrvCommands::Clusters { target } => {
            (Dataset::Clusters.path(), target, Some("results clusters"))
        }
        SrvCommands::Test { id, target } => (
            Dataset::Test(id.clone()).path(),
            target,
            Some("results test"),
        ),
    };
    if let Some(renamed) = renamed {
        errln!("[aster] this command is now `aster {renamed}`");
    }
    print_srv_dataset(&path, target)
}

/// Print one aster-srv `/v1` GET as JSON.
fn print_srv_dataset(path: &str, target: &SrvTarget) -> Result<()> {
    use aster::test_results::read;
    let url = srv_url(target.url.as_deref())
        .ok_or_else(|| anyhow::anyhow!("give --url or set ASTER_SRV_URL to your aster-srv URL"))?;
    let cwd = env::current_dir().context("Failed to get current directory")?;
    let root = find_workspace_root(&cwd).unwrap_or(cwd);
    let env_var = |name: &str| env::var(name).ok();
    let repo = read::default_repo(target.repo.as_deref(), &root, &env_var);
    let body = read::get(
        &url,
        &read::with_repo(path, repo.as_deref()),
        &env_var,
        std::time::SystemTime::now(),
    )?;
    outln!("{}", serde_json::to_string_pretty(&body)?);
    Ok(())
}

/// The quarantine for a run, loaded once per invocation (a run over
/// several lanes executes several times). Only a run that captures test
/// results can use one.
/// The `affected` timing line, on stderr so JSON output stays clean.
fn report_phases(phases: &Phases, replayed: bool, output_mode: OutputMode) {
    if output_mode != OutputMode::Quiet {
        errln!("{}", phases.line(replayed));
    }
}

fn quarantine_for(
    workspace_root: &Path,
    capturing: bool,
) -> Result<Option<aster::test_results::quarantine::Quarantine>> {
    static LOADED: std::sync::OnceLock<
        std::result::Result<Option<aster::test_results::quarantine::Quarantine>, String>,
    > = std::sync::OnceLock::new();
    if !capturing {
        return Ok(None);
    }
    LOADED
        .get_or_init(|| {
            aster::test_results::quarantine::load(workspace_root, &|name| env::var(name).ok())
                .map_err(|error| format!("{error:#}"))
        })
        .clone()
        .map_err(anyhow::Error::msg)
}

/// The server URL from `--url`, else `ASTER_SRV_URL`.
fn srv_url(flag: Option<&str>) -> Option<String> {
    flag.map(str::to_string)
        .or_else(|| env::var("ASTER_SRV_URL").ok())
        .filter(|url| !url.is_empty())
}

/// In GitHub Actions, add the run's failures to the job's step summary and
/// annotate them, unless `ASTER_GITHUB_SUMMARY=0`. Annotations go to stderr
/// like the retry warnings, so `--json` output stays clean; a run that retried
/// has already warned about its flaky tests. Never fails the build.
fn github_test_summary(path: &Path) {
    let set = |name: &str| env::var(name).ok().filter(|v| !v.is_empty());
    if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || set("GITHUB_STEP_SUMMARY").is_none()
        || env::var("ASTER_GITHUB_SUMMARY").as_deref() == Ok("0")
    {
        return;
    }
    let result = aster::test_results::summary::run(
        &aster::test_results::summary::Options {
            path,
            url: srv_url(None),
            github: true,
            flaky_warnings: false,
        },
        &|name| env::var(name).ok(),
        &mut aster::safe_io::ConsoleErr,
    );
    if let Err(error) = result {
        errln!("[aster] Warning: test results summary not written: {error:#}");
    }
}

/// Upload a results file, reporting the outcome on stderr. Returns whether
/// it was stored.
fn upload_test_results(url: &str, path: &Path, output_mode: OutputMode) -> bool {
    use aster::test_results::upload::{upload, Credentials};
    let Some(credentials) = Credentials::from_env(&|name| env::var(name).ok()) else {
        errln!(
            "[aster] Warning: test results not uploaded: no credentials. In GitHub Actions \
             grant `id-token: write`; elsewhere set ASTER_SRV_TOKEN."
        );
        return false;
    };
    let proxy_token = env::var("ASTER_SRV_PROXY_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    match upload(url, path, &credentials, proxy_token.as_deref()) {
        Ok(receipt) => {
            if output_mode != OutputMode::Quiet {
                errln!(
                    "[aster] Test results uploaded: run {}{}",
                    receipt.run_id,
                    if receipt.duplicate {
                        " (already stored)".to_string()
                    } else {
                        format!(" ({} tests)", receipt.tests)
                    }
                );
            }
            true
        }
        Err(error) => {
            errln!("[aster] Warning: test results not uploaded: {error:#}");
            false
        }
    }
}

fn print_skills() -> Result<()> {
    match aster::safe_io::write_stdout_checked(SKILLS_MARKDOWN.as_bytes()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(error).context("Failed to write the Aster skills guide"),
    }
}

/// Print summary for heterogeneous execution
fn print_heterogeneous_summary(
    results: &[aster::executor::ExecutionResult],
    output_mode: OutputMode,
) {
    use console::style;

    let cached = results.iter().filter(|r| r.cached).count();
    let passed = results
        .iter()
        .filter(|r| r.success && !r.skipped && !r.cached)
        .count();
    let failed = results
        .iter()
        .filter(|r| !r.success && !r.skipped && !r.blocked)
        .count();
    let blocked = results.iter().filter(|r| r.blocked).count();
    let skipped = results.iter().filter(|r| r.skipped).count();
    let cached_summary = if cached > 0 {
        format!(", {cached} cached")
    } else {
        String::new()
    };
    let blocked_summary = if blocked > 0 {
        format!(", {blocked} blocked")
    } else {
        String::new()
    };

    if output_mode == OutputMode::Quiet {
        outln!("{passed} passed{cached_summary}, {failed} failed{blocked_summary}");
        return;
    }

    outln!();
    outln!(
        "{} {} passed{}, {} failed{}{}",
        if failed > 0 || blocked > 0 {
            style("✗").red()
        } else {
            style("✓").green()
        },
        passed,
        cached_summary,
        failed,
        blocked_summary,
        if skipped > 0 {
            format!(", {skipped} skipped")
        } else {
            String::new()
        }
    );
}

/// Directory entry appended to the workspace `.gitignore` by `aster init`.
const ASTER_GITIGNORE_ENTRY: &str = ".aster/";

/// Ensure `<workspace>/.gitignore` ignores `.aster/`.
///
/// Creates the file when it is missing. Appends `.aster/` when no existing
/// line already ignores that directory. Other lines are never rewritten.
/// Returns whether the file was created or changed.
fn ensure_aster_gitignored(workspace_root: &Path) -> Result<bool> {
    let path = workspace_root.join(".gitignore");
    let existing = match fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            return Err(error).with_context(|| format!("Failed to read {}", path.display()));
        }
    };

    if gitignore_covers_aster(workspace_root, &existing) {
        return Ok(false);
    }

    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(ASTER_GITIGNORE_ENTRY);
    updated.push('\n');
    fs::write(&path, updated).with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(true)
}

/// Whether `contents`, as the workspace-root `.gitignore`, already ignores
/// the `.aster` directory. Unparseable lines are skipped; they cannot be the
/// rule that covers that directory.
///
/// Only a match on `.aster` itself counts. A child path such as
/// `.aster/logs/latest.json` would also match unrelated rules (`logs`,
/// `*.json`) and hide cache files, quarantine state, and TLS keys.
fn gitignore_covers_aster(workspace_root: &Path, contents: &str) -> bool {
    let contents = contents.trim_start_matches('\u{feff}');
    let mut builder = ignore::gitignore::GitignoreBuilder::new(workspace_root);
    let from = Some(workspace_root.join(".gitignore"));
    for line in contents.lines() {
        let _ = builder.add_line(from.clone(), line);
    }
    let Ok(gitignore) = builder.build() else {
        return false;
    };

    matches!(
        gitignore.matched(workspace_root.join(".aster"), true),
        ignore::Match::Ignore(_)
    )
}

/// Handle the init command
///
/// Creates aster.toml in either:
/// - The existing workspace root (if in a git repo)
/// - The current directory (if no workspace exists)
///
/// Also ensures `.aster/` is listed in the workspace `.gitignore`.
fn handle_init(cwd: &std::path::Path, verbose: bool) -> Result<()> {
    // Try to find an existing workspace root (git repo or existing aster.toml)
    let workspace_root = find_workspace_root(cwd).unwrap_or_else(|| cwd.to_path_buf());

    // Check if aster.toml already exists
    let aster_toml_path = workspace_root.join("aster.toml");
    if aster_toml_path.exists() {
        return Err(anyhow::anyhow!(
            "aster.toml already exists at {}",
            aster_toml_path.display()
        ));
    }

    if verbose {
        errln!("Workspace root: {}", workspace_root.display());
    }

    // Write minimal aster.toml
    let content = r#"# Aster workspace configuration
# This file marks the root of an aster workspace.
# See https://github.com/archastro/aster for documentation.
"#;
    fs::write(&aster_toml_path, content)
        .with_context(|| format!("Failed to write {}", aster_toml_path.display()))?;

    outln!("Created {}", aster_toml_path.display());

    if ensure_aster_gitignored(&workspace_root)? {
        outln!("Updated .gitignore");
    }

    // Set up plugin registry
    let registry = PluginRegistry::with_all_plugins();

    // Discover projects
    let projects =
        discover_projects(&workspace_root, &registry).context("Failed to discover projects")?;

    // Print discovery summary
    if projects.is_empty() {
        outln!("No projects discovered yet.");
    } else {
        out!("Found {} projects: ", projects.len());
        let addrs: Vec<String> = projects
            .iter()
            .map(|p| format!("//{}", p.relative_path.display()))
            .collect();
        outln!("{}", addrs.join(", "));
    }

    Ok(())
}

/// Handle the `watch` command.
#[allow(clippy::too_many_arguments)]
fn handle_watch(
    workspace_root: &Path,
    projects: Vec<DiscoveredProject>,
    targets: Vec<String>,
    default_target: String,
    debounce: Option<String>,
    no_initial: bool,
    lang: Vec<String>,
    output_mode: OutputMode,
    full_logs: bool,
    no_cache: bool,
) -> Result<()> {
    use aster::config::WorkspaceConfig;
    use aster::watch::{run_watch, WatchOpts, WatchPlan, WorkspaceIgnore};
    use std::time::Duration;

    // Resolve each entry to //project:target. Bare //project uses default_target.
    let mut resolved: Vec<String> = Vec::new();
    for entry in &targets {
        if entry.ends_with("/...") || entry == "//..." {
            return Err(anyhow::anyhow!(
                "glob selectors are not yet supported by `aster watch`; specify targets explicitly: {entry}"
            ));
        }
        if entry.contains(':') {
            resolved.push(entry.clone());
        } else if let Some(rest) = entry.strip_prefix("//") {
            if rest.is_empty() {
                return Err(anyhow::anyhow!("invalid target: {entry}"));
            }
            resolved.push(format!("{entry}:{default_target}"));
        } else {
            return Err(anyhow::anyhow!("target must start with '//': {entry}"));
        }
    }

    // Apply language filter by dropping targets from non-matching projects.
    if !lang.is_empty() {
        let project_languages: HashMap<String, Vec<String>> = projects
            .iter()
            .map(|p| {
                (
                    format!("//{}", p.relative_path.display()),
                    p.languages.clone(),
                )
            })
            .collect();
        resolved.retain(|addr| {
            let project_addr = addr.rsplit_once(':').map(|(p, _)| p).unwrap_or(addr);
            project_languages
                .get(project_addr)
                .map(|project_languages| {
                    lang.iter()
                        .any(|language| project_languages.contains(language))
                })
                .unwrap_or(false)
        });
        if resolved.is_empty() {
            return Err(anyhow::anyhow!(
                "no targets match the specified language filter"
            ));
        }
    }

    // Build target graph for validation + dependents traversal.
    let graph = build_target_graph(&projects);
    if let Some(cycle) = graph.find_cycle() {
        return Err(anyhow::anyhow!("{cycle}"));
    }

    let registry = PluginRegistry::with_all_plugins();

    let plan = WatchPlan::build(&resolved, &projects, &graph, &registry)?;

    let workspace_config = WorkspaceConfig::load(workspace_root)?;
    let ignore = WorkspaceIgnore::build(&workspace_config.watch)?;

    let debounce_duration = match debounce.as_deref() {
        Some(s) => humantime::parse_duration(s)
            .map_err(|e| anyhow::anyhow!("invalid --debounce '{s}': {e}"))?,
        None => Duration::from_millis(workspace_config.watch.debounce_ms.unwrap_or(300)),
    };

    let opts = WatchOpts {
        debounce: debounce_duration,
        run_initial: !no_initial,
        ..Default::default()
    };

    let executor = Executor::with_all_options(workspace_root, output_mode, full_logs, !no_cache);

    run_watch(
        plan,
        workspace_root.to_path_buf(),
        projects,
        graph,
        executor,
        ignore,
        opts,
    )
}

/// Handle project subcommands
fn handle_project_command(
    command: ProjectCommands,
    workspace_root: &Path,
    projects: &[DiscoveredProject],
    output_mode: OutputMode,
) -> Result<()> {
    match command {
        ProjectCommands::Init { path, force } => {
            handle_project_init(&path, workspace_root, projects, force, output_mode)
        }
    }
}

/// Handle `aster project init` command
fn handle_project_init(
    path: &str,
    workspace_root: &Path,
    projects: &[DiscoveredProject],
    force: bool,
    output_mode: OutputMode,
) -> Result<()> {
    // Resolve the target directory
    let target_dir = if path == "." {
        env::current_dir().context("Failed to get current directory")?
    } else {
        let p = Path::new(path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            env::current_dir()?.join(p)
        }
    };

    let aster_toml_path = target_dir.join("aster.toml");

    // Check if aster.toml already exists
    if aster_toml_path.exists() && !force {
        return Err(anyhow::anyhow!(
            "aster.toml already exists at {}. Use --force to overwrite.",
            aster_toml_path.display()
        ));
    }

    // Find if there's already a discovered project at this path
    let relative_path = target_dir
        .strip_prefix(workspace_root)
        .unwrap_or(&target_dir);

    let existing_project = projects.iter().find(|p| p.relative_path == relative_path);

    // Detect language plugin by looking for marker files
    let detected_plugin = detect_plugin_for_directory(&target_dir);

    // Generate the aster.toml content
    let content = generate_aster_toml_content(existing_project, detected_plugin.as_deref());

    // Write the file
    fs::write(&aster_toml_path, &content)
        .with_context(|| format!("Failed to write {}", aster_toml_path.display()))?;

    if output_mode != OutputMode::Quiet {
        outln!("Created {}", aster_toml_path.display());
        if let Some(plugin) = detected_plugin {
            outln!("Detected language: {plugin}");
        } else {
            outln!("No language detected - using generic template");
        }
    }

    Ok(())
}

/// Detect which language plugin applies to a directory
fn detect_plugin_for_directory(dir: &Path) -> Option<String> {
    let markers = [
        ("Gemfile", "ruby"),
        ("package.json", "nodejs"),
        ("go.mod", "go"),
        ("pyproject.toml", "python"),
        ("mix.exs", "elixir"),
        ("Cargo.toml", "rust"),
        ("pom.xml", "maven"),
        ("settings.gradle.kts", "gradle"),
        ("settings.gradle", "gradle"),
        ("build.gradle.kts", "gradle"),
        ("build.gradle", "gradle"),
    ];

    for (marker, plugin_name) in markers {
        if dir.join(marker).exists() {
            return Some(plugin_name.to_string());
        }
    }

    if std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .any(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "gemspec")
        })
    {
        return Some("ruby".to_string());
    }

    None
}

/// Generate aster.toml content based on detected language
fn generate_aster_toml_content(
    existing_project: Option<&DiscoveredProject>,
    detected_plugin: Option<&str>,
) -> String {
    let mut content = String::new();

    content.push_str("# Project configuration for aster\n");
    content.push_str("# See https://github.com/archastro/aster for documentation\n");
    content.push('\n');

    // Add project name section
    if let Some(project) = existing_project {
        content.push_str(&format!(
            "# Detected project name: \"{}\"\n",
            project.metadata.name
        ));
        content.push_str("# Uncomment to override:\n");
        content.push_str(&format!("# name = \"{}\"\n", project.metadata.name));
    } else {
        content.push_str("# Override the auto-detected project name\n");
        content.push_str("# name = \"my-project\"\n");
    }

    content.push('\n');
    content.push_str("# Add explicit dependencies on other projects\n");
    content.push_str("# depends_on = [\"//libs/shared\", \"//libs/utils:build\"]\n");
    content.push('\n');

    // Add language-specific target examples
    let target_examples = match detected_plugin {
        Some("nodejs") => {
            r#"# Target configuration
# Simple format - just override the command:
# [targets]
# test = "npm run test:ci"
# lint = "npm run lint -- --fix"

# Rich format - full control over target behavior:
# [targets.test]
# command = "npm test -- {files}"
# depends_on = ["//self:deps", "//libs/shared:build"]
# capabilities = ["files_list"]
# files_glob = "*.test.ts"

# [targets.typecheck]
# command = "tsc --noEmit"
# depends_on = ["//self:deps"]
"#
        }
        Some("go") => {
            r#"# Target configuration
# Simple format - just override the command:
# [targets]
# test = "go test -race ./..."
# build = "go build -o bin/app ./cmd/app"

# Rich format - full control over target behavior:
# [targets.test]
# command = "go test {files}"
# depends_on = ["//self:deps"]
# capabilities = ["files_list"]
# files_glob = "*_test.go"

# [targets.integration]
# command = "go test -tags=integration ./..."
# depends_on = ["//self:build", "//services/db:up"]
"#
        }
        Some("python") => {
            r#"# Target configuration
# Simple format - just override the command:
# [targets]
# test = "pytest -v"
# lint = "ruff check --fix ."

# Rich format - full control over target behavior:
# [targets.test]
# command = "pytest {files}"
# depends_on = ["//self:deps"]
# capabilities = ["files_list"]
# files_glob = "*_test.py"

# [targets.typecheck]
# command = "mypy ."
# depends_on = ["//self:deps"]
"#
        }
        Some("elixir") => {
            r#"# Target configuration
# Simple format - just override the command:
# [targets]
# test = "mix test --cover"
# lint = "mix credo --strict"

# Rich format - full control over target behavior:
# [targets.test]
# command = "mix test {files}"
# depends_on = ["//self:deps"]
# capabilities = ["files_list"]
# files_glob = "*_test.exs"

# [targets.dialyzer]
# command = "mix dialyzer"
# depends_on = ["//self:build"]
"#
        }
        Some("gradle") => {
            r#"# Target configuration
# Simple format - just override the command:
# [targets]
# test = "./gradlew test"
# lint = "./gradlew check"

# Rich format - full control over target behavior:
# [targets.integration]
# command = "./gradlew integrationTest"
# depends_on = ["//self:build"]
"#
        }
        Some("maven") => {
            r#"# Target configuration
# Simple format - just override the command:
# [targets]
# test = "./mvnw test"
# lint = "./mvnw verify -DskipTests"

# Rich format - full control over target behavior:
# [targets.integration]
# command = "./mvnw verify -Pintegration"
# depends_on = ["//self:build"]
"#
        }
        Some("ruby") => {
            r#"# Target configuration
# Simple format - just override the command:
# [targets]
# test = "bundle exec rake test"
# lint = "bundle exec rubocop"

# Rich format - full control over target behavior:
# [targets.integration]
# command = "bundle exec rspec spec/integration"
# depends_on = ["//self:deps"]
"#
        }
        _ => {
            r#"# Target configuration
# Define custom targets for your project:

# Simple format - just a command:
# [targets]
# test = "make test"
# build = "make build"
# lint = "make lint"

# Rich format - full control over target behavior:
# [targets.test]
# command = "make test {files}"
# depends_on = ["//self:build"]
# capabilities = ["files_list"]
# files_glob = "*_test.*"

# [targets.deploy]
# command = "./scripts/deploy.sh"
# depends_on = ["//self:build", "//self:test"]
"#
        }
    };

    content.push_str(target_examples);
    content
}

/// Format a timestamp as a human-readable relative time
///
/// Known source-language names for --lang validation
const VALID_LANGS: &[&str] = &[
    "nodejs", "python", "rust", "go", "elixir", "java", "kotlin", "ruby",
];

/// Validate that all --lang values are known source languages
fn validate_lang_filter(langs: &[String]) -> Result<()> {
    for lang in langs {
        if !VALID_LANGS.contains(&lang.as_str()) {
            return Err(anyhow::anyhow!(
                "Unknown language '{}'. Valid languages: {}",
                lang,
                VALID_LANGS.join(", ")
            ));
        }
    }
    Ok(())
}

fn print_cache_status(
    status: &aster::cache::CacheStatus,
    target: Option<&str>,
    output_mode: OutputMode,
) -> Result<()> {
    if output_mode == OutputMode::Json {
        if target.is_some_and(|addr| addr.contains(':')) && status.targets.is_empty() {
            outln!("null");
            return Ok(());
        }
        output_json(status)?;
        return Ok(());
    }

    if let Some(addr) = target.filter(|addr| addr.contains(':')) {
        if status.targets.is_empty() {
            outln!("{addr}: not cached");
            return Ok(());
        }
    }

    outln!("Cache dir: {}", status.cache_dir);
    if status.targets.is_empty() {
        outln!("No cached targets");
        return Ok(());
    }
    outln!("Cached targets ({}):", status.targets.len());
    outln!(
        "  {:<24} {:<12} {:>8} {:>12} {:>6}  CREATED",
        "ADDRESS",
        "KEY",
        "OUTPUTS",
        "BYTES",
        "EXIT"
    );
    for row in &status.targets {
        let key = &row.key[..CACHE_HASH_DISPLAY_LENGTH.min(row.key.len())];
        let exit = row
            .exit_code
            .map(|code| code.to_string())
            .unwrap_or_else(|| "-".to_string());
        outln!(
            "  {:<24} {:<12} {:>8} {:>12} {:>6}  {}",
            row.address,
            key,
            row.outputs,
            row.output_bytes,
            exit,
            row.created_at
        );
    }
    Ok(())
}

/// Print every component of `addr`'s cache key, using the same hasher the
/// executor uses. Dependency keys are recomputed from current inputs.
fn print_cache_inputs(
    addr: &str,
    workspace_root: &Path,
    projects: &[DiscoveredProject],
    registry: &aster::plugins::PluginRegistry,
    output_mode: OutputMode,
) -> Result<()> {
    use aster::cache::{CacheHasher, DependencyHash, RuntimeInputCache};

    let (project_addr, target_name) = parse_target_address(addr)
        .ok_or_else(|| anyhow::anyhow!("invalid target address '{addr}'"))?;
    let project = projects
        .iter()
        .find(|project| project_address(project) == project_addr)
        .ok_or_else(|| anyhow::anyhow!("project '{project_addr}' not found"))?;
    let target = project
        .targets
        .get(&target_name)
        .ok_or_else(|| anyhow::anyhow!("target '{target_name}' not found in {project_addr}"))?;
    let plugin = registry
        .find_by_name(&project.plugin_name)
        .ok_or_else(|| anyhow::anyhow!("plugin '{}' not found", project.plugin_name))?;

    let mut inputs = plugin.cache_inputs(&target_name);
    inputs.workspace_files =
        plugin.workspace_cache_inputs(&project.root, workspace_root, &target_name);

    // Dependency keys are recomputed from current inputs, as a fresh run
    // would, so a stale stored entry cannot change the displayed key.
    let env_snapshot: HashMap<String, String> = std::env::vars().collect();
    let runtime = RuntimeInputCache::new(workspace_root);
    let project_map: HashMap<String, &DiscoveredProject> = projects
        .iter()
        .map(|project| (project_address(project), project))
        .collect();
    let mut fresh_keys = HashMap::new();
    let deps: Vec<DependencyHash> = target
        .depends_on
        .iter()
        .map(|dep| DependencyHash {
            hash: aster::executor::fresh_cache_key(
                dep,
                &project_map,
                workspace_root,
                registry,
                &env_snapshot,
                &runtime,
                &mut fresh_keys,
            ),
            address: dep.clone(),
        })
        .collect();

    let excluded = nested_project_roots(project, projects);
    let hasher = CacheHasher::new(&project.root, workspace_root).with_excluded_dirs(excluded);
    let (material, key) = hasher.explain(
        &inputs,
        target.cache.as_ref(),
        &target.command,
        &deps,
        &env_snapshot,
        &runtime,
    );

    if output_mode == OutputMode::Json {
        let value = serde_json::to_value(&material)?;
        let key_value = key.as_ref().cloned().unwrap_or_default();
        let mut ordered = serde_json::Map::new();
        ordered.insert("key".to_string(), serde_json::Value::String(key_value));
        if let Some(object) = value.as_object() {
            for (field, field_value) in object {
                ordered.insert(field.clone(), field_value.clone());
            }
        }
        ordered.insert(
            "outputs".to_string(),
            serde_json::Value::Array(
                effective_outputs(target)
                    .into_iter()
                    .map(serde_json::Value::String)
                    .collect(),
            ),
        );
        output_json(&ordered)?;
    } else {
        outln!("salt: {}", material.salt.replace('\n', " "));
        outln!("platform: {}", material.platform);
        if material.files.is_empty() {
            outln!("files: (none)");
        } else {
            outln!("files:");
            for file in &material.files {
                outln!("  {} {}", file.digest, file.path);
            }
        }
        outln!("command: {}", material.command);
        if material.deps.is_empty() {
            outln!("deps: (none)");
        } else {
            outln!("deps:");
            for dep in &material.deps {
                match &dep.hash {
                    Some(hash) => outln!("  {} {hash}", dep.address),
                    None => outln!("  {} (no key)", dep.address),
                }
            }
        }
        if material.env.is_empty() {
            outln!("env: (none)");
        } else {
            outln!("env:");
            for var in &material.env {
                match &var.value_hash {
                    Some(hash) => outln!("  {} set {hash}", var.name),
                    None => outln!("  {} unset", var.name),
                }
            }
        }
        if !material.path_env.is_empty() {
            outln!("path-env:");
            for var in &material.path_env {
                if let Some(hash) = &var.value_hash {
                    outln!("  {} set {hash}", var.name);
                }
            }
        }
        if material.runtime.is_empty() {
            outln!("runtime: (none)");
        } else {
            outln!("runtime:");
            for input in &material.runtime {
                match &input.output_hash {
                    Some(hash) => outln!("  {} {hash}", input.cmd),
                    None => outln!(
                        "  {} failed: {}",
                        input.cmd,
                        input.error.as_deref().unwrap_or("unknown error")
                    ),
                }
            }
        }
        let outputs = effective_outputs(target);
        if outputs.is_empty() {
            outln!("outputs: (none)");
        } else {
            outln!("outputs:");
            for output in outputs {
                outln!("  {output}");
            }
        }
        match &key {
            Ok(key) => outln!("key: {key}"),
            Err(_) => outln!("key: (unavailable)"),
        }
    }

    key.map(|_| ())
}

/// Output globs the artifact cache stores for this resolved target.
///
/// Discovery already replaced an omitted `outputs` field with the plugin
/// default, and left a user-set list (including empty) in place.
fn effective_outputs(target: &aster::plugins::Target) -> Vec<String> {
    target
        .cache
        .as_ref()
        .and_then(|cache| cache.outputs.clone())
        .unwrap_or_default()
}

fn project_address(project: &DiscoveredProject) -> String {
    format!("//{}", project.relative_path.display())
}

fn nested_project_roots(
    project: &DiscoveredProject,
    projects: &[DiscoveredProject],
) -> Vec<PathBuf> {
    let parent = project.root.as_path();
    let mut roots: Vec<PathBuf> = projects
        .iter()
        .filter(|other| other.root != parent && other.root.starts_with(parent))
        .map(|other| other.root.clone())
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

#[cfg(test)]
mod init_gitignore_tests {
    use super::*;

    fn gitignore(root: &Path) -> String {
        fs::read_to_string(root.join(".gitignore")).unwrap()
    }

    #[test]
    fn creates_gitignore_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(ensure_aster_gitignored(tmp.path()).unwrap());
        assert_eq!(gitignore(tmp.path()), ".aster/\n");

        assert!(!ensure_aster_gitignored(tmp.path()).unwrap());
        assert_eq!(gitignore(tmp.path()), ".aster/\n");
    }

    #[test]
    fn appends_to_file_without_trailing_newline() {
        let tmp = tempfile::tempdir().unwrap();
        let original = "# keep me\n\nnode_modules/";
        fs::write(tmp.path().join(".gitignore"), original).unwrap();

        assert!(ensure_aster_gitignored(tmp.path()).unwrap());
        assert_eq!(
            gitignore(tmp.path()),
            "# keep me\n\nnode_modules/\n.aster/\n"
        );
    }

    #[test]
    fn does_not_duplicate_when_already_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        for existing in [".aster/\n", ".aster\n", "/.aster/\n", "**/.aster\n"] {
            fs::write(tmp.path().join(".gitignore"), existing).unwrap();
            assert!(
                !ensure_aster_gitignored(tmp.path()).unwrap(),
                "appended despite {existing:?}"
            );
            assert_eq!(gitignore(tmp.path()), existing, "rewrote {existing:?}");
        }
    }

    #[test]
    fn appends_when_unrelated_rules_would_match_a_child_path() {
        let tmp = tempfile::tempdir().unwrap();
        for existing in ["logs\n", "*.json\n", "dist/\n**/.aster/**\n"] {
            fs::write(tmp.path().join(".gitignore"), existing).unwrap();
            assert!(
                ensure_aster_gitignored(tmp.path()).unwrap(),
                "treated {existing:?} as covering .aster/"
            );
            let updated = gitignore(tmp.path());
            assert!(
                updated.ends_with(".aster/\n"),
                "did not append to {existing:?}: {updated:?}"
            );
            assert!(
                updated.starts_with(existing),
                "rewrote earlier lines of {existing:?}: {updated:?}"
            );
        }
    }
}

#[cfg(test)]
mod error_format_tests {
    use super::strip_libgit2_suffix;

    #[test]
    fn strips_class_and_code_from_a_libgit2_tail() {
        let raw = "no merge base found; class=Merge (22); code=NotFound (-3)";
        assert_eq!(strip_libgit2_suffix(raw), "no merge base found");
    }

    #[test]
    fn keeps_the_cause_chain_around_the_suffix() {
        let raw = "Git ref 'HEAD' not found. Check your --base value.: revspec 'HEAD' not found; class=Reference (4); code=NotFound (-3)";
        assert_eq!(
            strip_libgit2_suffix(raw),
            "Git ref 'HEAD' not found. Check your --base value.: revspec 'HEAD' not found"
        );
    }
}
