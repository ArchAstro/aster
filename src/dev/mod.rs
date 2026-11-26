//! Config-driven local service supervision for `aster services up`.

mod daemon;
mod dashboard;
mod log_files;
mod plan;
mod port_allocator;
mod port_cleanup;
mod port_report;
mod process;
mod runner;
mod service_report;
mod session;
mod tls;

#[doc(hidden)]
pub use daemon::read_accepted_line;
pub use daemon::{
    attach_bundle, launch_bundle, list_workspace_bundles, ping_daemon, stop_all_bundles,
    stop_workspace_bundles, supervisor_startup_log, BundleDescriptor, BundleState, DaemonError,
    DaemonErrorCode, DaemonResult, LaunchOptions, LaunchResult, LaunchStatus, DEFAULT_GROUP,
    PROTOCOL_VERSION, SUPERVISOR_ENV,
};
#[doc(hidden)]
pub use daemon::{is_internal_serve_invocation, register_supervisor_ready, serve_from_environment};
pub use log_files::show_service_logs;
pub use plan::{
    resolve_dev_plan, resolve_dev_ports, resolve_static_dev_ports, DevPlan, ServicePlan,
};
pub use port_cleanup::{
    kill_ports, kill_workspace_ports, resolve_port_selection, resolve_workspace_port_selection,
    KillPortsOptions,
};
pub use port_report::{
    format_workspace_ports, unmanaged_allocations, workspace_ports_report, WorkspacePortsReport,
};
#[cfg(unix)]
pub use runner::attach_dashboard;
pub use runner::{run_dev, DevOptions};
pub use service_report::{
    format_service_bundles, load_published_service_states, service_bundles_report,
    ServiceBundleReport, ServiceBundleState, ServiceBundlesReport, ServiceRuntimeState,
};
pub use tls::{serve_tls, setup_tls};
