#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

fn condition_met(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    condition()
}

fn wait_until(timeout: Duration, condition: impl FnMut() -> bool) {
    assert!(
        condition_met(timeout, condition),
        "condition was not satisfied within {timeout:?}"
    );
}

fn occurrences(path: &Path, needle: &str) -> usize {
    fs::read_to_string(path)
        .unwrap_or_default()
        .matches(needle)
        .count()
}

fn allocation_manifest_count(lease_dir: &Path) -> usize {
    fs::read_dir(lease_dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("allocation-") && name.ends_with(".json"))
        })
        .count()
}

fn process_is_running(pid: i32) -> bool {
    if unsafe { libc::kill(pid, 0) } == -1 {
        return false;
    }
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&output.stdout);
    !state.trim().is_empty() && !state.trim_start().starts_with('Z')
}

fn fail_with_process_diagnostics(
    aster: &mut std::process::Child,
    events: &Path,
    stdout: &Path,
    stderr: &Path,
    context: &str,
) -> ! {
    unsafe {
        libc::kill(aster.id() as i32, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut status = None;
    while Instant::now() < deadline {
        status = aster.try_wait().unwrap();
        if status.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    if status.is_none() {
        aster.kill().unwrap();
        status = Some(aster.wait().unwrap());
    }
    panic!(
        "{context}:\nstatus: {:?}\nevents:\n{}\nstdout:\n{}\nstderr:\n{}",
        status.unwrap(),
        fs::read_to_string(events).unwrap_or_default(),
        fs::read_to_string(stdout).unwrap_or_default(),
        fs::read_to_string(stderr).unwrap_or_default(),
    );
}

fn control_request(port: u16, request: &str) -> serde_json::Value {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    writeln!(stream, "{request}").unwrap();
    let mut response = String::new();
    BufReader::new(stream).read_line(&mut response).unwrap();
    serde_json::from_str(&response).unwrap()
}

fn wait_for_control_token(port: u16, process_id: u32) -> (std::path::PathBuf, String) {
    let prefix = format!("aster-services-{port}-{process_id}-");
    let mut found = None;
    wait_until(Duration::from_secs(5), || {
        found = fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".token"))
            });
        found.is_some()
    });
    let path = found.unwrap();
    let token = fs::read_to_string(&path).unwrap();
    (path, token)
}

fn reserve_consecutive_dynamic_bundles() -> (u16, u16) {
    for start in 30000u16..60000u16 {
        let Some(derived_start) = start.checked_add(1000) else {
            break;
        };
        let Some(derived_next) = derived_start.checked_add(1) else {
            break;
        };
        let listeners = [start, start + 1, derived_start, derived_next]
            .into_iter()
            .map(|port| TcpListener::bind(("127.0.0.1", port)))
            .collect::<Result<Vec<_>, _>>();
        if let Ok(listeners) = listeners {
            drop(listeners);
            return (start, derived_start);
        }
    }
    panic!("could not find two consecutive free dynamic port bundles");
}

/// A window in 20000..30000, which no other test scans. Parallel tests bind
/// with port 0 in the ephemeral range, and `reserve_consecutive_dynamic_bundles`
/// scans upward from 30000 with its own lease directory, so a window there can
/// be claimed by `dynamic_port_bundles_are_distinct_propagated_and_released`
/// after this probe releases it. The supervisor then advertises ports that the
/// sibling's servers hold, and they never both accept a connection.
fn reserve_dynamic_port_window(width: u16) -> u16 {
    let window_floor = 20_000u16;
    let window_ceiling = 30_000u16;
    let last = window_ceiling - width;
    for start in window_floor..=last {
        let end = start + width - 1;
        let listeners = (start..=end)
            .map(|port| TcpListener::bind(("127.0.0.1", port)))
            .collect::<Result<Vec<_>, _>>();
        if let Ok(listeners) = listeners {
            drop(listeners);
            return start;
        }
    }
    panic!(
        "could not reserve {width} consecutive dynamic ports in {window_floor}..{window_ceiling}"
    );
}

fn runtime_log_text(xdg: &Path) -> String {
    let runtime = xdg.join("aster-daemon-v1");
    let mut paths = fs::read_dir(&runtime)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "log"))
        .collect::<Vec<_>>();
    paths.sort();
    if paths.is_empty() {
        return format!("no logs in {}\n", runtime.display());
    }
    paths
        .iter()
        .map(|path| {
            format!(
                "--- {} ---\n{}\n",
                path.display(),
                fs::read_to_string(path).unwrap_or_default()
            )
        })
        .collect()
}

fn http_get(port: u16) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;
    stream.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

/// Static-file HTTP server for service fixtures, listening on 127.0.0.1.
///
/// `python3 -m http.server` is not used: `HTTPServer.server_bind` calls
/// `socket.getfqdn()` after `bind()` and before `listen()`. On macOS CI
/// runners that reverse lookup can take tens of seconds, so the port refuses
/// connections long after the service started and readiness waits time out.
const HTTP_SERVER_FIXTURE: &str = r#"import http.server
import socketserver
import sys


class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name = "localhost"
        self.server_port = self.server_address[1]


Server(("127.0.0.1", int(sys.argv[1])), http.server.SimpleHTTPRequestHandler).serve_forever()
"#;

/// Writes `http_server.py` into `directory`; run it as
/// `python3 http_server.py {port}` from a target in that directory.
fn write_http_server_fixture(directory: &Path) {
    fs::write(directory.join("http_server.py"), HTTP_SERVER_FIXTURE).unwrap();
}

fn terminate_aster(child: &mut std::process::Child) {
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(143));
}

/// Owns one dynamic-port supervisor and the service group it starts.
///
/// Drop terminates that group and removes only this fixture's allocation
/// manifests, including when an assertion panics. It does not call
/// `services kill-ports`, which would terminate unrelated listeners.
struct OwnedBundle {
    child: std::process::Child,
    lease_dir: std::path::PathBuf,
    released: bool,
}

impl OwnedBundle {
    fn launch(root: &Path, lease_dir: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_aster"))
            .args(["services", "up", "--no-ui", "--no-watch"])
            .current_dir(root)
            .env("ASTER_PORT_LEASE_DIR", lease_dir)
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(
            is_process_group_leader(child.id()),
            "fixture supervisor {} was not placed in its own process group",
            child.id()
        );
        Self {
            child,
            lease_dir: lease_dir.to_path_buf(),
            released: false,
        }
    }

    fn id(&self) -> u32 {
        self.child.id()
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    fn terminate(&mut self) {
        self.signal_group(libc::SIGTERM);
        let status = self.child.wait().unwrap();
        assert_eq!(status.code(), Some(143));
        self.finish_group();
        self.released = true;
    }

    fn signal_group(&self, signal: i32) {
        let pid = self.child.id() as i32;
        // process_group(0) ignores a failed setpgid and still spawns. Never
        // signal a negative ID unless this child is that group's leader.
        let target = if is_process_group_leader(self.child.id()) {
            -pid
        } else {
            pid
        };
        unsafe {
            libc::kill(target, signal);
        }
    }

    fn finish_group(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && process_group_exists(self.child.id() as i32) {
            thread::sleep(Duration::from_millis(25));
        }
        if process_group_exists(self.child.id() as i32) {
            self.signal_group(libc::SIGKILL);
            let force_deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < force_deadline && process_group_exists(self.child.id() as i32) {
                thread::sleep(Duration::from_millis(25));
            }
        }
        remove_fixture_manifests(&self.lease_dir, self.child.id());
    }
}

impl Drop for OwnedBundle {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.signal_group(libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if self.child.try_wait().ok().flatten().is_none() {
            self.signal_group(libc::SIGKILL);
            let _ = self.child.wait();
        }
        self.finish_group();
    }
}

fn is_process_group_leader(pid: u32) -> bool {
    let pid = pid as i32;
    unsafe { libc::getpgid(pid) == pid }
}

fn process_group_exists(pgid: i32) -> bool {
    if !is_process_group_leader(pgid as u32) {
        return false;
    }
    let result = unsafe { libc::kill(-pgid, 0) };
    if result == 0 {
        return true;
    }
    // EPERM means some member of the group is still alive.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn remove_fixture_manifests(lease_dir: &Path, supervisor_pid: u32) {
    let prefix = format!("allocation-{supervisor_pid}-");
    let Ok(entries) = fs::read_dir(lease_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with(".json") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

struct OwnedExternalListener {
    child: std::process::Child,
    released: bool,
}

impl OwnedExternalListener {
    fn spawn(port: u16) -> Self {
        let child = Command::new("python3")
            .args([
                "-c",
                // Accept and close every probe so the backlog never fills,
                // and live until the owner drops it rather than a fixed sleep
                // that a slow runner can outlast.
                "import socket,sys; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(('127.0.0.1',int(sys.argv[1]))); s.listen(); print('ready', flush=True)\nwhile True: s.accept()[0].close()",
                &port.to_string(),
            ])
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(
            is_process_group_leader(child.id()),
            "external listener {} was not placed in its own process group",
            child.id()
        );
        let mut listener = Self {
            child,
            released: false,
        };
        // Wait for this process to report its own listen() so the occupied
        // port is known to belong to it, not to a lingering earlier socket.
        let mut ready = String::new();
        let stdout = listener.child.stdout.take().unwrap();
        let _ = BufReader::new(stdout).read_line(&mut ready);
        if ready.trim() != "ready" {
            listener.assert_running();
            panic!("external listener did not report readiness: {ready:?}");
        }
        listener
    }

    fn assert_running(&mut self) {
        if let Some(status) = self.child.try_wait().unwrap() {
            let mut stderr = String::new();
            if let Some(pipe) = self.child.stderr.as_mut() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("external listener exited with {status}: {stderr}");
        }
    }

    fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let pid = self.child.id() as i32;
        let target = if is_process_group_leader(self.child.id()) {
            -pid
        } else {
            pid
        };
        unsafe {
            libc::kill(target, libc::SIGTERM);
        }
        let _ = self.child.wait();
    }
}

impl Drop for OwnedExternalListener {
    fn drop(&mut self) {
        self.release();
    }
}

fn hold_port_lock(lease_dir: &Path, port: u16) -> fs::File {
    fs::create_dir_all(lease_dir).unwrap();
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lease_dir.join(format!("{port}.lock")))
        .unwrap();
    fs2::FileExt::lock_exclusive(&file).unwrap();
    file
}

#[test]
fn services_kill_ports_previews_then_clears_configured_listener() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let mut listener = Command::new("python3")
        .args([
            "-c",
            "import socket,time; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(('127.0.0.1',int(__import__('sys').argv[1]))); s.listen(); time.sleep(60)",
            &port.to_string(),
        ])
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });

    // Explicit numeric cleanup works without an aster.toml or .git workspace.
    let outside_workspace = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "kill-ports", &port.to_string(), "--dry-run"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(outside_workspace.status.success());
    assert!(String::from_utf8_lossy(&outside_workspace.stdout).contains("Would terminate"));
    assert!(listener.try_wait().unwrap().is_none());

    fs::create_dir(root.join(".git")).unwrap();
    fs::write(
        root.join("aster.toml"),
        format!("[dev.ports.web]\ndefault = {port}\n"),
    )
    .unwrap();

    let preview = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "kill-ports", "web", "--dry-run"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(preview.status.success());
    assert!(String::from_utf8_lossy(&preview.stdout).contains("Would terminate"));
    assert!(listener.try_wait().unwrap().is_none());

    let cleanup = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "kill-ports"])
        .current_dir(root)
        .output()
        .unwrap();
    if !cleanup.status.success() {
        let _ = listener.kill();
        let _ = listener.wait();
    }
    assert!(
        cleanup.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&cleanup.stdout),
        String::from_utf8_lossy(&cleanup.stderr)
    );
    wait_until(Duration::from_secs(3), || {
        listener.try_wait().unwrap().is_some()
    });
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
    assert!(String::from_utf8_lossy(&cleanup.stdout).contains("Cleared"));
}

#[test]
fn ports_report_drops_a_dead_supervisors_manifest_after_a_new_supervisor_takes_its_ports() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lease_dir = root.join("leases");
    let reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);

    // A one-port range forces the second supervisor onto the first one's port.
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    write_http_server_fixture(&root.join("app"));
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev.ports.http]
allocation = "dynamic"
range = [{port}, {port}]

[dev.services.web]
target = "//app:dev"
port = "http"
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.dev]
command = "sh -c 'echo $$ > ../service.pid; exec python3 http_server.py {port}'"
stream = true
"#,
    )
    .unwrap();

    // First supervisor crashes, then its service dies too. SIGKILL skips
    // PortLease::drop, so the manifest outlives every process and lock it named.
    let mut crashed = OwnedBundle::launch(root, &lease_dir);
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
            && allocation_manifest_count(&lease_dir) == 1
    });
    let crashed_pid = crashed.id();
    let service_pid: i32 = fs::read_to_string(root.join("service.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    crashed.signal_group(libc::SIGKILL);
    wait_until(Duration::from_secs(5), || {
        crashed.try_wait().ok().flatten().is_some()
    });
    unsafe {
        libc::kill(service_pid, libc::SIGKILL);
    }
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", port)).is_err()
    });
    // The group is reaped, so its IDs may be reused: never signal it again.
    crashed.released = true;
    assert_eq!(allocation_manifest_count(&lease_dir), 1);

    // A second supervisor in the same worktree leases the freed port.
    let live = OwnedBundle::launch(root, &lease_dir);
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
            && allocation_manifest_count(&lease_dir) == 2
    });

    // The port lock is held, but by the live supervisor. The crashed
    // supervisor's manifest is stale: it must not be reported, and the report
    // removes it.
    let output = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["--json", "services", "ports"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let instances = report["instances"].as_array().unwrap();
    assert_eq!(instances.len(), 1, "report: {report}");
    assert_eq!(instances[0]["supervisor_pid"], live.id());
    assert_eq!(instances[0]["status"], "active");
    assert_eq!(allocation_manifest_count(&lease_dir), 1);
    drop(live);
    remove_fixture_manifests(&lease_dir, crashed_pid);
}

#[test]
fn dynamic_port_bundles_are_distinct_propagated_and_released() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lease_dir = root.join("leases");
    let (start, derived_start) = reserve_consecutive_dynamic_bundles();
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(root.join("service.env"), "DEPENDENT_PORT=wrong\n").unwrap();
    write_http_server_fixture(&root.join("app"));
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev.ports.http]
allocation = "dynamic"
range = [{start}, {}]
preferred = {start}

[dev.ports.dependent]
default = {derived_start}
offset_from = "http"
offset_base = {start}

[dev.services.web]
target = "//app:dev"
port = "http"
env_files = ["service.env"]
port_env = {{ DEPENDENT_PORT = "dependent" }}
"#,
            start + 1
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.dev]
command = "sh -c 'echo $ASTER_SERVICE_PORT:$DEPENDENT_PORT >> ../events.log; python3 http_server.py {port}'"
stream = true
"#,
    )
    .unwrap();

    let launch = || OwnedBundle::launch(root, &lease_dir);

    let events = root.join("events.log");
    let mut first = launch();
    wait_until(Duration::from_secs(20), || {
        fs::read_to_string(&events)
            .unwrap_or_default()
            .contains(&format!("{start}:{derived_start}"))
            && TcpStream::connect(("127.0.0.1", start)).is_ok()
    });
    assert_eq!(allocation_manifest_count(&lease_dir), 1);

    let mut second = launch();
    wait_until(Duration::from_secs(20), || {
        fs::read_to_string(&events)
            .unwrap_or_default()
            .contains(&format!("{}:{}", start + 1, derived_start + 1))
            && TcpStream::connect(("127.0.0.1", start + 1)).is_ok()
    });
    assert_eq!(allocation_manifest_count(&lease_dir), 2);
    assert!(first.try_wait().unwrap().is_none());
    assert!(second.try_wait().unwrap().is_none());

    let json_ports = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["--json", "services", "ports"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(json_ports.status.success());
    let report: serde_json::Value = serde_json::from_slice(&json_ports.stdout).unwrap();
    assert_eq!(
        report["workspace"],
        root.canonicalize().unwrap().to_string_lossy().as_ref()
    );
    let instances = report["instances"].as_array().unwrap();
    assert_eq!(instances.len(), 2);
    for expected_port in [start, start + 1] {
        let instance = instances
            .iter()
            .find(|instance| instance["ports"]["http"] == expected_port)
            .unwrap();
        assert_eq!(instance["status"], "active");
        assert_eq!(
            instance["ports"]["dependent"],
            derived_start + expected_port - start
        );
        assert_eq!(instance["services"][0]["name"], "web");
        assert_eq!(instance["services"][0]["port_name"], "http");
        assert_eq!(instance["services"][0]["port"], expected_port);
    }

    let human_ports = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "ports"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(human_ports.status.success());
    let human_ports = String::from_utf8_lossy(&human_ports.stdout);
    assert!(human_ports.contains("SERVICE"));
    assert!(human_ports.contains("web"));
    assert!(human_ports.contains("dependent"));
    assert!(human_ports.contains(&start.to_string()));
    assert!(human_ports.contains(&(start + 1).to_string()));

    first.terminate();
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", start)).is_err()
            && allocation_manifest_count(&lease_dir) == 1
    });

    let previous = occurrences(&events, &format!("{start}:{derived_start}"));
    let mut third = launch();
    wait_until(Duration::from_secs(20), || {
        occurrences(&events, &format!("{start}:{derived_start}")) > previous
            && TcpStream::connect(("127.0.0.1", start)).is_ok()
    });

    third.terminate();
    second.terminate();
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", start)).is_err()
            && TcpStream::connect(("127.0.0.1", start + 1)).is_err()
            && allocation_manifest_count(&lease_dir) == 0
    });

    let empty_ports = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "ports", "--json"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(empty_ports.status.success());
    let report: serde_json::Value = serde_json::from_slice(&empty_ports.stdout).unwrap();
    assert!(report["instances"].as_array().unwrap().is_empty());

    // Occupied preferred port: an external listener must survive, and the
    // supervisor must take the next collision-free bundle instead.
    let mut external = OwnedExternalListener::spawn(start);
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", start)).is_ok()
    });
    let before_shift = occurrences(&events, &format!("{}:{}", start + 1, derived_start + 1));
    let mut occupied_bundle = launch();
    wait_until(Duration::from_secs(20), || {
        occurrences(&events, &format!("{}:{}", start + 1, derived_start + 1)) > before_shift
            && TcpStream::connect(("127.0.0.1", start + 1)).is_ok()
    });
    external.assert_running();
    occupied_bundle.terminate();
    external.assert_running();
    assert!(TcpStream::connect(("127.0.0.1", start)).is_ok());
    external.release();

    // Interruption: dropping the owner before an explicit terminate still
    // reaps the supervisor group and this fixture's manifests.
    let interrupted = launch();
    let interrupted_pid = interrupted.id();
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", start)).is_ok()
            && allocation_manifest_count(&lease_dir) == 1
    });
    drop(interrupted);
    wait_until(Duration::from_secs(5), || {
        !process_is_running(interrupted_pid as i32)
            && !process_group_exists(interrupted_pid as i32)
            && TcpStream::connect(("127.0.0.1", start)).is_err()
            && TcpStream::connect(("127.0.0.1", start + 1)).is_err()
            && allocation_manifest_count(&lease_dir) == 0
    });

    // WouldBlock: a held exclusive lock is a collision, not a fatal lease error.
    let held = hold_port_lock(&lease_dir, start);
    let mut blocked = launch();
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", start + 1)).is_ok()
            && allocation_manifest_count(&lease_dir) == 1
    });
    assert!(blocked.try_wait().unwrap().is_none());
    assert!(TcpStream::connect(("127.0.0.1", start)).is_err());
    blocked.terminate();
    drop(held);
    let mut after_release = launch();
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", start)).is_ok()
    });
    after_release.terminate();
}

fn write_delayed_bind_workspace(root: &Path, start: u16, end: u16) {
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    write_http_server_fixture(&root.join("app"));
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev]
daemon = true

[dev.ports.http]
allocation = "dynamic"
range = [{start}, {end}]
preferred = {start}

[dev.services.web]
target = "//app:dev"
port = "http"
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.dev]
command = "sh -c 'sleep 1; exec python3 http_server.py {port}'"
stream = true
"#,
    )
    .unwrap();
}

fn aster_in(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aster"));
    command.args(args).current_dir(root);
    command
}

fn shared_runtime_command(mut command: Command, home: &Path, tmp: &Path, xdg: &Path) -> Command {
    command
        .env("HOME", home)
        .env("TMPDIR", tmp)
        .env("XDG_RUNTIME_DIR", xdg)
        .env_remove("ASTER_PORT_LEASE_DIR")
        .env_remove("ASTER_DAEMON_RUNTIME_DIR");
    command
}

fn launch_delayed_service(root: &Path, home: &Path, tmp: &Path, xdg: &Path) -> u16 {
    let output = shared_runtime_command(
        aster_in(root, &["--json", "services", "up", "--no-ui", "--no-watch"]),
        home,
        tmp,
        xdg,
    )
    .output()
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "services up failed in {}\nstdout:\n{stdout}\nstderr:\n{stderr}\nruntime logs:\n{}",
        root.display(),
        runtime_log_text(xdg)
    );
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
        panic!("launch output was not JSON: {error}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    });
    report["bundle"]["ports"]["http"]
        .as_u64()
        .unwrap_or_else(|| panic!("missing http port in {report}\nstderr:\n{stderr}")) as u16
}

/// Stops the isolated daemon even when an assertion panics.
struct IsolatedDaemon {
    xdg: std::path::PathBuf,
    home: std::path::PathBuf,
    tmp: std::path::PathBuf,
    root: std::path::PathBuf,
}

impl Drop for IsolatedDaemon {
    fn drop(&mut self) {
        let _ = shared_runtime_command(
            aster_in(&self.root, &["services", "daemon", "stop"]),
            &self.home,
            &self.tmp,
            &self.xdg,
        )
        .output();
        let _ = fs::remove_dir_all(&self.xdg);
    }
}

#[test]
fn dynamic_ports_do_not_collide_across_different_tmpdirs() {
    let home = tempfile::tempdir().unwrap();
    let tmp_a = tempfile::tempdir().unwrap();
    let tmp_b = tempfile::tempdir().unwrap();
    let workspace_a = tempfile::tempdir().unwrap();
    let workspace_b = tempfile::tempdir().unwrap();
    let start = reserve_dynamic_port_window(32);
    let end = start + 31;
    // A short shared runtime dir keeps the socket under SUN_LEN and away from
    // any daemon the user already has under $XDG_RUNTIME_DIR or /tmp.
    let xdg = std::path::PathBuf::from(format!("/tmp/aster-e2e-{}-{start}", std::process::id()));
    fs::create_dir_all(&xdg).unwrap();
    fs::set_permissions(&xdg, fs::Permissions::from_mode(0o700)).unwrap();
    write_delayed_bind_workspace(workspace_a.path(), start, end);
    write_delayed_bind_workspace(workspace_b.path(), start, end);
    let _cleanup = IsolatedDaemon {
        xdg: xdg.clone(),
        home: home.path().to_path_buf(),
        tmp: tmp_b.path().to_path_buf(),
        root: workspace_b.path().to_path_buf(),
    };

    let home_path = home.path().to_path_buf();
    let xdg_path = xdg.clone();
    let root_a = workspace_a.path().to_path_buf();
    let root_b = workspace_b.path().to_path_buf();
    let tmp_a_path = tmp_a.path().to_path_buf();
    let tmp_b_path = tmp_b.path().to_path_buf();
    let first =
        thread::spawn(move || launch_delayed_service(&root_a, &home_path, &tmp_a_path, &xdg_path));
    let home_path = home.path().to_path_buf();
    let xdg_path = xdg.clone();
    let second =
        thread::spawn(move || launch_delayed_service(&root_b, &home_path, &tmp_b_path, &xdg_path));
    let port_a = first.join().expect("first launch thread panicked");
    let port_b = second.join().expect("second launch thread panicked");
    assert_ne!(port_a, port_b, "dynamic ports collided across TMPDIR");
    assert!(
        (start..=end).contains(&port_a),
        "{port_a} outside {start}..={end}"
    );
    assert!(
        (start..=end).contains(&port_b),
        "{port_b} outside {start}..={end}"
    );

    let bound = condition_met(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", port_a)).is_ok()
            && TcpStream::connect(("127.0.0.1", port_b)).is_ok()
    });
    if !bound {
        let runtime = xdg.join("aster-daemon-v1");
        panic!(
            "ports {port_a} and {port_b} did not both accept a connection\nruntime {}:\n{}\ndaemon log:\n{}",
            runtime.display(),
            fs::read_dir(&runtime)
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
            fs::read_to_string(runtime.join("daemon.log")).unwrap_or_default()
        );
    }

    let lease_dir = home.path().join(".cache/aster/port-leases-v1");
    assert_eq!(
        allocation_manifest_count(&lease_dir),
        2,
        "leases were not shared under {}",
        lease_dir.display()
    );
    let lease_mode = fs::metadata(&lease_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(lease_mode, 0o700, "lease directory mode was {lease_mode:o}");
    let euid = unsafe { libc::geteuid() };
    assert!(!tmp_a
        .path()
        .join(format!("aster-port-leases-v1-{euid}"))
        .exists());
    assert!(!tmp_b
        .path()
        .join(format!("aster-port-leases-v1-{euid}"))
        .exists());
    let socket = xdg.join("aster-daemon-v1/daemon.sock");
    assert!(
        socket.exists(),
        "daemon socket missing at {}",
        socket.display()
    );
    assert!(!tmp_a
        .path()
        .join(format!("aster-daemon-v1-{euid}"))
        .exists());
    assert!(!tmp_b
        .path()
        .join(format!("aster-daemon-v1-{euid}"))
        .exists());

    let stop = shared_runtime_command(
        aster_in(
            workspace_b.path(),
            &["--json", "services", "daemon", "stop"],
        ),
        home.path(),
        tmp_b.path(),
        &xdg,
    )
    .output()
    .unwrap();
    let stop_stdout = String::from_utf8_lossy(&stop.stdout);
    let stop_stderr = String::from_utf8_lossy(&stop.stderr);
    assert!(
        stop.status.success(),
        "daemon stop failed\nstdout:\n{stop_stdout}\nstderr:\n{stop_stderr}"
    );
    let stopped: serde_json::Value = serde_json::from_str(stop_stdout.trim())
        .unwrap_or_else(|error| panic!("daemon stop output was not JSON: {error}\n{stop_stdout}"));
    assert_eq!(stopped["stopped"], 2, "{stopped}");
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", port_a)).is_err()
            && TcpStream::connect(("127.0.0.1", port_b)).is_err()
            && !socket.exists()
    });
}

#[test]
fn optional_service_proxy_preserves_the_advertised_port_end_to_end() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lease_dir = root.join("leases");
    let advertised_reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let advertised_port = advertised_reservation.local_addr().unwrap().port();
    let upstream_reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let upstream_port = upstream_reservation.local_addr().unwrap().port();

    // Setup: one real HTTP service and one real TCP proxy are ordinary stream targets.
    fs::create_dir(root.join(".git")).unwrap();
    for project in ["app", "proxy"] {
        fs::create_dir(root.join(project)).unwrap();
        fs::write(
            root.join(project).join("package.json"),
            format!(r#"{{"name":"{project}"}}"#),
        )
        .unwrap();
    }
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev.ports]
platform = {advertised_port}
platform-upstream = {upstream_port}

[dev.services.platform]
target = "//app:dev"
port = "platform"
port_env = {{ PORT = "platform" }}
proxy = {{ target = "//proxy:dev", upstream_port = "platform-upstream", env = {{ LISTEN_PORT = "{{proxy.listen_port}}", UPSTREAM_PORT = "{{proxy.upstream_port}}" }} }}
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        "[targets.dev]\ncommand = \"python3 server.py {port}\"\nstream = true\n",
    )
    .unwrap();
    fs::write(
        root.join("app/server.py"),
        r#"import http.server
import os
import socketserver
import sys

port = int(sys.argv[1])

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = f"app-port={port};env-port={os.environ['PORT']}".encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *_):
        pass

class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # Skip HTTPServer.server_bind: it resolves socket.getfqdn() before
        # listen(), and that lookup can take tens of seconds on macOS.
        socketserver.TCPServer.server_bind(self)
        self.server_name = "localhost"
        self.server_port = self.server_address[1]

server = Server(("127.0.0.1", port), Handler)
with open("../app-events.log", "a") as events:
    events.write(f"{port}:{os.environ['PORT']}\n")
server.serve_forever()
"#,
    )
    .unwrap();
    fs::write(
        root.join("proxy/aster.toml"),
        "[targets.dev]\ncommand = \"python3 proxy.py\"\nstream = true\n",
    )
    .unwrap();
    fs::write(
        root.join("proxy/proxy.py"),
        r#"import os
import select
import socket
import socketserver

listen_port = int(os.environ["LISTEN_PORT"])
upstream_port = int(os.environ["UPSTREAM_PORT"])
with open("../proxy-events.log", "a") as events:
    events.write(f"{listen_port}:{upstream_port}:{os.environ['ASTER_PROXY_LISTEN_PORT']}:{os.environ['ASTER_PROXY_UPSTREAM_PORT']}:{os.environ['ASTER_PROXY_SERVICE_NAME']}\n")
print(f"proxy-ready {listen_port}->{upstream_port}", flush=True)

class Handler(socketserver.BaseRequestHandler):
    def handle(self):
        with socket.create_connection(("127.0.0.1", upstream_port)) as upstream:
            peers = {self.request: upstream, upstream: self.request}
            while True:
                readable, _, _ = select.select(list(peers), [], [])
                for source in readable:
                    data = source.recv(65536)
                    if not data:
                        return
                    peers[source].sendall(data)

class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True

Server(("127.0.0.1", listen_port), Handler).serve_forever()
"#,
    )
    .unwrap();
    drop((advertised_reservation, upstream_reservation));

    let launch = |proxy: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aster"));
        command.args(["services", "up", "--no-ui", "--no-watch"]);
        if proxy {
            command.arg("--proxy");
        }
        let mode = if proxy { "proxied" } else { "direct" };
        command
            .current_dir(root)
            .env("ASTER_PORT_LEASE_DIR", &lease_dir)
            .stdout(Stdio::from(
                fs::File::create(root.join(format!("aster-{mode}.stdout"))).unwrap(),
            ))
            .stderr(Stdio::from(
                fs::File::create(root.join(format!("aster-{mode}.stderr"))).unwrap(),
            ))
            .spawn()
            .unwrap()
    };

    // Proxy boundary: the advertised port belongs to the sidecar while the app receives the upstream port.
    let mut proxied = launch(true);
    let upstream_ready = condition_met(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", upstream_port)).is_ok()
    });
    if !upstream_ready {
        fail_with_process_diagnostics(
            &mut proxied,
            &root.join("app-events.log"),
            &root.join("aster-proxied.stdout"),
            &root.join("aster-proxied.stderr"),
            "upstream app never bound its port",
        );
    }
    let expected_proxied_body = format!("app-port={upstream_port};env-port={upstream_port}");
    let mut last_proxy_attempt = String::new();
    let proxied_ready = condition_met(Duration::from_secs(20), || {
        match http_get(advertised_port) {
            Ok(response) => {
                last_proxy_attempt = format!("response: {response:?}");
                response.contains(&expected_proxied_body)
            }
            Err(error) => {
                last_proxy_attempt = format!("error: {error:?}");
                false
            }
        }
    });
    if !proxied_ready {
        fail_with_process_diagnostics(
            &mut proxied,
            &root.join("proxy-events.log"),
            &root.join("aster-proxied.stdout"),
            &root.join("aster-proxied.stderr"),
            &format!(
                "proxied request never reached the app; last client attempt: {last_proxy_attempt}; app events:\n{}",
                fs::read_to_string(root.join("app-events.log")).unwrap_or_default()
            ),
        );
    }
    assert_eq!(
        fs::read_to_string(root.join("app-events.log")).unwrap(),
        format!("{upstream_port}:{upstream_port}\n")
    );
    assert_eq!(
        fs::read_to_string(root.join("proxy-events.log")).unwrap(),
        format!("{advertised_port}:{upstream_port}:{advertised_port}:{upstream_port}:platform\n")
    );
    wait_until(Duration::from_secs(5), || {
        Command::new(env!("CARGO_BIN_EXE_aster"))
            .args(["services", "logs", "platform-proxy"])
            .current_dir(root)
            .output()
            .is_ok_and(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("proxy-ready")
            })
    });

    // Published state: service discovery still maps platform to its original advertised port.
    let ports = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["--json", "services", "ports"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(ports.status.success(), "{ports:?}");
    let report: serde_json::Value = serde_json::from_slice(&ports.stdout).unwrap();
    let instance = &report["instances"][0];
    assert_eq!(instance["services"][0]["name"], "platform");
    assert_eq!(instance["services"][0]["port_name"], "platform");
    assert_eq!(instance["services"][0]["port"], advertised_port);
    assert_eq!(instance["ports"]["platform"], advertised_port);
    assert_eq!(instance["ports"]["platform-upstream"], upstream_port);

    terminate_aster(&mut proxied);
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", advertised_port)).is_err()
            && TcpStream::connect(("127.0.0.1", upstream_port)).is_err()
    });

    // Optional path: without the flag, the app returns to the same advertised port and no proxy starts.
    let mut direct = launch(false);
    let expected_direct_body = format!("app-port={advertised_port};env-port={advertised_port}");
    let direct_ready = condition_met(Duration::from_secs(20), || {
        http_get(advertised_port).is_ok_and(|response| response.contains(&expected_direct_body))
    });
    if !direct_ready {
        fail_with_process_diagnostics(
            &mut direct,
            &root.join("app-events.log"),
            &root.join("aster-direct.stdout"),
            &root.join("aster-direct.stderr"),
            "direct request never reached the app",
        );
    }
    assert_eq!(
        occurrences(&root.join("proxy-events.log"), ":platform\n"),
        1
    );
    terminate_aster(&mut direct);
}

#[test]
fn ports_reports_static_and_portless_services_from_the_running_instance() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lease_dir = root.join("leases");
    let reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);

    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    write_http_server_fixture(&root.join("app"));
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev.ports.http]
default = {port}

[dev.services.web]
target = "//app:web"
port = "http"

[dev.services.worker]
target = "//app:worker"
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.web]
command = "python3 http_server.py {port}"
stream = true

[targets.worker]
command = "sleep 30"
stream = true
"#,
    )
    .unwrap();

    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "--no-ui", "--no-watch"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });

    let output = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "ports", "--json"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let instance = &report["instances"][0];
    assert_eq!(instance["status"], "active");
    assert_eq!(instance["ports"]["http"], port);
    let services = instance["services"].as_array().unwrap();
    let web = services
        .iter()
        .find(|service| service["name"] == "web")
        .unwrap();
    assert_eq!(web["port_name"], "http");
    assert_eq!(web["port"], port);
    let worker = services
        .iter()
        .find(|service| service["name"] == "worker")
        .unwrap();
    assert!(worker["port_name"].is_null());
    assert!(worker["port"].is_null());

    let human = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "ports"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(human.status.success());
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(human.lines().any(|line| {
        line.contains("web") && line.contains("http") && line.contains(&port.to_string())
    }));
    assert!(human
        .lines()
        .any(|line| line.contains("worker") && line.contains("active")));

    terminate_aster(&mut supervisor);
}

#[test]
fn kill_ports_recovers_dynamic_listener_after_supervisor_crash() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lease_dir = root.join("leases");
    let reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);

    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    write_http_server_fixture(&root.join("app"));
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev.ports.http]
allocation = "dynamic"
range = [{port}, {port}]

[dev.services.web]
target = "//app:dev"
port = "http"
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.dev]
command = "python3 http_server.py {port}"
stream = true
"#,
    )
    .unwrap();

    let mut supervisor = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "--no-ui", "--no-watch"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
            && allocation_manifest_count(&lease_dir) == 1
    });

    let active_preview = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "kill-ports", "http", "--dry-run"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(active_preview.status.success());
    assert!(String::from_utf8_lossy(&active_preview.stdout).contains("Would terminate"));
    assert!(supervisor.try_wait().unwrap().is_none());

    // SIGKILL bypasses PortLease::drop, reproducing a supervisor crash while
    // its independently running service process remains alive.
    supervisor.kill().unwrap();
    supervisor.wait().unwrap();
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    assert_eq!(allocation_manifest_count(&lease_dir), 1);

    let orphaned_ports = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["--json", "services", "ports"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(orphaned_ports.status.success());
    let report: serde_json::Value = serde_json::from_slice(&orphaned_ports.stdout).unwrap();
    assert_eq!(report["instances"].as_array().unwrap().len(), 1);
    assert_eq!(report["instances"][0]["status"], "orphaned");
    assert_eq!(report["instances"][0]["ports"]["http"], port);
    assert_eq!(report["instances"][0]["services"][0]["name"], "web");

    let other_workspace = temp.path().join("other-worktree");
    fs::create_dir(&other_workspace).unwrap();
    fs::create_dir(other_workspace.join(".git")).unwrap();
    fs::write(
        other_workspace.join("aster.toml"),
        format!("[dev.ports.http]\nallocation = \"dynamic\"\nrange = [{port}, {port}]\n"),
    )
    .unwrap();
    let isolated = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "kill-ports", "http", "--dry-run"])
        .current_dir(&other_workspace)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(!isolated.status.success());
    assert!(String::from_utf8_lossy(&isolated.stderr).contains("unknown configured or allocated"));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());

    let preview = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "kill-ports", "http", "--dry-run"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert!(String::from_utf8_lossy(&preview.stdout).contains("Would terminate"));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());
    assert_eq!(allocation_manifest_count(&lease_dir), 1);

    let cleanup = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "kill-ports"])
        .current_dir(root)
        .env("ASTER_PORT_LEASE_DIR", &lease_dir)
        .output()
        .unwrap();
    assert!(
        cleanup.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&cleanup.stdout),
        String::from_utf8_lossy(&cleanup.stderr)
    );
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", port)).is_err()
            && allocation_manifest_count(&lease_dir) == 0
    });
    assert!(String::from_utf8_lossy(&cleanup.stdout).contains("Cleared"));
}

#[test]
fn dev_supervises_targets_runs_prerequisites_and_restarts_on_dependency_changes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    // Keep both reservations open until launch so the OS cannot assign the
    // same ephemeral port to HTTP and the control server.
    let port_reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = port_reservation.local_addr().unwrap().port();
    let control_port_reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let control_port = control_port_reservation.local_addr().unwrap().port();
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::create_dir_all(root.join("lib/src")).unwrap();
    fs::create_dir_all(root.join("lib/generated")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(root.join("lib/package.json"), r#"{"name":"lib"}"#).unwrap();
    fs::write(root.join("lib/src/input.js"), "first").unwrap();
    write_http_server_fixture(&root.join("app"));

    // Configuration boundary: a service maps to one stream target, and ordinary
    // target dependencies describe both preparation and the watched library.
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev]
control_port = "control"

[watch]
suppress_paths = ["lib/src/suppressed.js"]

[dev.ports.http]
default = {port}

[dev.ports.control]
default = {control_port}

[dev.services.web]
target = "//app:dev"
port = "http"
inherit_env = ["ASTER_ALLOWED_VALUE"]
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.prepare]
command = "sh -c 'count=$(grep -c PREPARE ../events.log 2>/dev/null || true); echo PREPARE >> ../events.log; if [ \"$count\" -ge 1 ]; then sleep 1; echo generated > ../lib/src/suppressed.js; fi'"
depends_on = ["//lib:build"]

[targets.dev]
command = "sh -c 'echo SERVICE_STDOUT; echo SERVICE_STDERR >&2; if [ -n \"${ASTER_AMBIENT_SECRET:-}\" ]; then echo AMBIENT_SECRET_LEAKED >> ../events.log; fi; echo INHERITED:$ASTER_ALLOWED_VALUE >> ../events.log; echo START:$ASTER_SERVICE_PORT >> ../events.log; python3 http_server.py {port} & server=$!; echo $server > ../child.pid; wait $server'"
depends_on = ["//self:prepare"]
stream = true
"#,
    )
    .unwrap();
    fs::write(
        root.join("lib/aster.toml"),
        r#"
[targets.build]
command = "sh -c 'echo BUILD >> ../events.log'"
"#,
    )
    .unwrap();
    let stdout_log = tempfile::NamedTempFile::new().unwrap();
    let stderr_log = tempfile::NamedTempFile::new().unwrap();

    // Process boundary: launch the public CLI, which starts a real prerequisite
    // process and a real HTTP child in its own process group.
    drop(port_reservation);
    drop(control_port_reservation);
    let mut aster = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "--no-ui"])
        .current_dir(root)
        .env("ASTER_AMBIENT_SECRET", "must-not-reach-service")
        .env("ASTER_ALLOWED_VALUE", "explicitly-allowed")
        .stdout(stdout_log.reopen().unwrap())
        .stderr(stderr_log.reopen().unwrap())
        .spawn()
        .unwrap();
    let events = root.join("events.log");
    let started = condition_met(Duration::from_secs(30), || {
        occurrences(&events, "PREPARE") >= 1
            && occurrences(&events, &format!("START:{port}")) >= 1
            && TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    if !started {
        fail_with_process_diagnostics(
            &mut aster,
            &events,
            stdout_log.path(),
            stderr_log.path(),
            "service did not start",
        );
    }
    assert_eq!(occurrences(&events, "AMBIENT_SECRET_LEAKED"), 0);
    assert!(fs::read_to_string(&events)
        .unwrap()
        .contains("INHERITED:explicitly-allowed"));
    let worktree = root.file_name().unwrap();
    let durable_log = root.join(".aster/logs").join(worktree).join("web/logs.txt");
    wait_until(Duration::from_secs(5), || {
        let contents = fs::read_to_string(&durable_log).unwrap_or_default();
        contents.contains("SERVICE_STDOUT")
            && contents.contains("SERVICE_STDERR")
            && contents.contains("starting //app:dev")
    });
    assert!(fs::metadata(&durable_log).unwrap().len() <= 10 * 1024 * 1024);
    let status = control_request(control_port, r#"{"command":"status"}"#);
    assert_eq!(status["ok"], true);
    assert_eq!(status["services"]["web"], "running");
    let unauthorized = control_request(control_port, r#"{"command":"restart_all"}"#);
    assert_eq!(unauthorized["ok"], false);
    assert_eq!(unauthorized["error"], "valid control token required");

    // The first event after startup is still eligible once the suppression
    // window expires, even when its path matches suppress_paths.
    thread::sleep(Duration::from_secs(1));
    fs::write(root.join("lib/src/suppressed.js"), "manual").unwrap();
    let suppressed_restart_completed = condition_met(Duration::from_secs(20), || {
        occurrences(&events, "PREPARE") >= 2
    });
    if !suppressed_restart_completed {
        fail_with_process_diagnostics(
            &mut aster,
            &events,
            stdout_log.path(),
            stderr_log.path(),
            "suppressed-path restart did not complete",
        );
    }
    thread::sleep(Duration::from_secs(2));

    // Watch boundary: mutate the transitive library dependency, not the service
    // directory. Mutate it again while the deliberately slow prerequisite is
    // running; that genuine source event must survive the restart cooldown.
    fs::write(root.join("lib/src/input.js"), "second").unwrap();
    let dependency_restart_started = condition_met(Duration::from_secs(20), || {
        occurrences(&events, "PREPARE") >= 3
    });
    if !dependency_restart_started {
        fail_with_process_diagnostics(
            &mut aster,
            &events,
            stdout_log.path(),
            stderr_log.path(),
            "dependency restart did not start",
        );
    }
    thread::sleep(Duration::from_millis(250));
    fs::write(root.join("lib/src/input.js"), "third").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline
        && (occurrences(&events, "PREPARE") < 4 || TcpStream::connect(("127.0.0.1", port)).is_err())
    {
        thread::sleep(Duration::from_millis(100));
    }
    if occurrences(&events, "PREPARE") < 4 || TcpStream::connect(("127.0.0.1", port)).is_err() {
        fail_with_process_diagnostics(
            &mut aster,
            &events,
            stdout_log.path(),
            stderr_log.path(),
            "restart did not settle",
        );
    }
    thread::sleep(Duration::from_secs(2));
    assert_eq!(occurrences(&events, "PREPARE"), 4);

    // Shutdown boundary: SIGTERM the launcher and observe conventional status
    // plus complete process-group cleanup of the HTTP descendant.
    let child_pid: i32 = fs::read_to_string(root.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let _partial_control_request = TcpStream::connect(("127.0.0.1", control_port)).unwrap();
    thread::sleep(Duration::from_millis(100));
    unsafe {
        libc::kill(aster.id() as i32, libc::SIGTERM);
    }
    let status = aster.wait().unwrap();
    assert_eq!(status.code(), Some(143));
    // A killed grandchild can remain as a zombie briefly on hosted macOS
    // runners. It is no longer executing, so treat that as terminated while
    // still rejecting any live descendant.
    wait_until(Duration::from_secs(5), || !process_is_running(child_pid));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[test]
fn dev_restores_through_normal_shutdown_when_every_service_fails_to_start() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let control_port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev]
control_port = "control"

[dev.ports.control]
default = {control_port}

[dev.services.broken]
target = "//app:dev"

[dev.services.crashy]
target = "//app:crash"
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.dev]
command = "this-command-does-not-exist"
depends_on = ["//self:prepare"]
stream = true

[targets.prepare]
command = "sh -c 'echo PRESTEP_DIAGNOSTIC >&2; exit 7'"

[targets.crash]
command = "sh -c 'touch ../crash-ran; printf PART; printf IAL; printf \"\\377\"; echo FINAL >&2; exit 7'"
stream = true
"#,
    )
    .unwrap();

    // No supervised child is ever registered. SIGTERM must still take the
    // graceful dev-loop path so an interactive caller can restore its terminal.
    let aster = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "--no-ui"])
        .current_dir(root)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        TcpStream::connect(("127.0.0.1", control_port)).is_ok() && root.join("crash-ran").exists()
    });
    let status = control_request(control_port, r#"{"command":"status"}"#);
    assert_eq!(status["services"]["broken"], "stopped");
    assert_eq!(status["services"]["crashy"], "stopped");
    unsafe {
        libc::kill(aster.id() as i32, libc::SIGTERM);
    }
    let output = aster.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(143));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("PRESTEP_DIAGNOSTIC"));
    assert!(stdout.contains("prerequisite failed"));
    assert!(stdout.contains("PARTIAL"));
    assert!(stdout.contains("FINAL"));
}

#[test]
fn cached_prerequisite_output_is_delivered_only_through_service_logs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        "[dev.services.web]\ntarget = \"//app:dev\"\n",
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.prepare]
command = "sh -c 'echo PREREQUISITE_STDOUT; echo PREREQUISITE_STDERR >&2; echo ran >> ../runs'"
cache = { enabled = true, include = ["package.json"], outputs = [] }

[targets.dev]
command = "echo SERVICE_STARTED"
depends_on = ["//self:prepare"]
stream = true
"#,
    )
    .unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aster"));
        command
            .current_dir(root)
            .env("ASTER_EXECUTION_DIR", root.join("execution"))
            .env("ASTER_CACHE_DIR", root.join("cache"))
            .env("ASTER_PORT_LEASE_DIR", root.join("leases"));
        command
    };

    // Populate the real cache in a separate CLI process, including both streams.
    let warm = command().args(["run", "//app:prepare"]).output().unwrap();
    assert!(warm.status.success(), "{warm:?}");

    // The foreground supervisor must route cached logs through its service
    // channel. Line-oriented output exposes that routing without a terminal.
    let stdout = root.join("stdout");
    let stderr = root.join("stderr");
    let mut aster = command()
        .args(["services", "up", "--no-ui", "--no-watch"])
        .stdout(fs::File::create(&stdout).unwrap())
        .stderr(fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let started = condition_met(Duration::from_secs(10), || {
        occurrences(&stdout, "SERVICE_STARTED") == 1
    });
    unsafe {
        libc::kill(aster.id() as i32, libc::SIGTERM);
    }
    let status = aster.wait().unwrap();
    let output = fs::read_to_string(&stdout).unwrap();
    let errors = fs::read_to_string(&stderr).unwrap();
    assert!(started, "service did not start: {output}\n{errors}");
    assert_eq!(status.code(), Some(143), "{output}\n{errors}");

    // A hit must not rerun the prerequisite or duplicate its raw stdout. Both
    // original streams remain available in the service channel and durable log.
    assert_eq!(fs::read_to_string(root.join("runs")).unwrap(), "ran\n");
    assert!(
        output.contains("[web] | [cached] //app:prepare"),
        "{output}"
    );
    for marker in ["PREREQUISITE_STDOUT", "PREREQUISITE_STDERR"] {
        let lines: Vec<_> = output
            .lines()
            .filter(|line| line.contains(marker))
            .collect();
        assert_eq!(lines, [format!("[web] | [//app:prepare] {marker}")]);
        assert!(!errors.contains(marker), "{errors}");
    }
    let logs = command()
        .args(["services", "logs", "web"])
        .output()
        .unwrap();
    assert!(logs.status.success(), "{logs:?}");
    let logs = String::from_utf8_lossy(&logs.stdout);
    assert!(logs.contains("PREREQUISITE_STDOUT"), "{logs}");
    assert!(logs.contains("PREREQUISITE_STDERR"), "{logs}");
}

#[test]
fn dev_does_not_start_a_service_after_shutdown_interrupts_its_prerequisite() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        r#"
[dev.services.web]
target = "//app:dev"
"#,
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.prepare]
command = "sh -c 'trap \"exit 0\" TERM; echo PREPARE_STARTED >> ../events.log; sleep 30'"
cache = { enabled = true, include = ["package.json"] }

[targets.dev]
command = "sh -c 'echo SERVICE_STARTED >> ../events.log; sleep 30'"
depends_on = ["//self:prepare"]
stream = true
"#,
    )
    .unwrap();

    let mut aster = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "--no-ui"])
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let events = root.join("events.log");
    wait_until(Duration::from_secs(5), || {
        occurrences(&events, "PREPARE_STARTED") == 1
    });
    unsafe {
        libc::kill(aster.id() as i32, libc::SIGTERM);
    }
    let status = aster.wait().unwrap();
    assert_eq!(status.code(), Some(143));
    assert_eq!(occurrences(&events, "SERVICE_STARTED"), 0);
    assert!(
        !fs::read_to_string(root.join(".aster/cache/index/%2F%2Fapp.json"))
            .unwrap_or_default()
            .contains("//app:prepare")
    );
}

#[test]
fn authenticated_control_shutdown_interrupts_an_in_progress_prerequisite() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let control_port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev]
control_port = "control"

[dev.ports.control]
default = {control_port}

[dev.services.web]
target = "//app:dev"
"#
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        r#"
[targets.prepare]
command = "sh -c 'trap \"exit 0\" TERM; echo PREPARE_STARTED >> ../events.log; sleep 30'"

[targets.later]
command = "sh -c 'echo LATER_SIDE_EFFECT >> ../events.log'"
depends_on = ["//self:prepare"]

[targets.dev]
command = "sh -c 'echo SERVICE_STARTED >> ../events.log; sleep 30'"
depends_on = ["//self:later"]
stream = true
"#,
    )
    .unwrap();

    let mut aster = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "--no-ui"])
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let events = root.join("events.log");
    wait_until(Duration::from_secs(5), || {
        occurrences(&events, "PREPARE_STARTED") == 1
    });
    let (token_path, token) = wait_for_control_token(control_port, aster.id());
    let request = serde_json::json!({"command": "shutdown", "token": token}).to_string();
    let response = control_request(control_port, &request);
    assert_eq!(response["ok"], true);
    let status = aster.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(occurrences(&events, "SERVICE_STARTED"), 0);
    assert_eq!(occurrences(&events, "LATER_SIDE_EFFECT"), 0);
    assert!(!token_path.exists());
}

#[test]
fn services_up_selects_an_optional_service_group() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".git")).unwrap();

    for project in ["platform", "intern-data", "intern-fe"] {
        let directory = root.join(project);
        fs::create_dir(&directory).unwrap();
        fs::write(
            directory.join("package.json"),
            format!(r#"{{"name":"{project}"}}"#),
        )
        .unwrap();
        fs::write(
            directory.join("aster.toml"),
            "[targets.dev]\ncommand = \"sh -c true\"\nstream = true\n",
        )
        .unwrap();
    }

    fs::write(
        root.join("aster.toml"),
        r#"
[dev]
control_port = "fallback-control"

[dev.ports]
fallback-control = 5100
main-control = 5101
intern-control = 5102

[dev.service_groups]
main = { services = ["platform"], control_port = "main-control" }
intern = { services = ["intern-data", "intern-fe"], control_port = "intern-control" }

[dev.services.platform]
target = "//platform:dev"

[dev.services.intern-data]
target = "//intern-data:dev"

[dev.services.intern-fe]
target = "//intern-fe:dev"
"#,
    )
    .unwrap();

    let ungrouped = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "--dry-run"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(ungrouped.status.success(), "{ungrouped:?}");
    let stderr = String::from_utf8_lossy(&ungrouped.stderr);
    assert!(stderr.contains("platform -> //platform:dev"), "{stderr}");
    assert!(!stderr.contains("intern-data ->"), "{stderr}");
    assert!(!stderr.contains("intern-fe ->"), "{stderr}");
    assert!(stderr.contains("control :5101"), "{stderr}");

    let intern = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "intern", "--dry-run"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(intern.status.success(), "{intern:?}");
    let stderr = String::from_utf8_lossy(&intern.stderr);
    assert!(!stderr.contains("platform ->"), "{stderr}");
    assert!(
        stderr.contains("intern-data -> //intern-data:dev"),
        "{stderr}"
    );
    assert!(stderr.contains("intern-fe -> //intern-fe:dev"), "{stderr}");
    assert!(stderr.contains("control :5102"), "{stderr}");

    let missing = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "missing", "--dry-run"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("unknown service group 'missing'"));
}

#[test]
fn concurrent_service_groups_bind_distinct_control_ports() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let alpha_reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let alpha_port = alpha_reservation.local_addr().unwrap().port();
    let beta_reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let beta_port = beta_reservation.local_addr().unwrap().port();

    fs::create_dir(root.join(".git")).unwrap();
    for project in ["alpha", "beta"] {
        let directory = root.join(project);
        fs::create_dir(&directory).unwrap();
        fs::write(
            directory.join("package.json"),
            format!(r#"{{"name":"{project}"}}"#),
        )
        .unwrap();
        fs::write(
            directory.join("aster.toml"),
            "[targets.dev]\ncommand = \"sh -c 'while true; do sleep 1; done'\"\nstream = true\n",
        )
        .unwrap();
    }
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev.ports]
alpha-control = {alpha_port}
beta-control = {beta_port}

[dev.service_groups]
alpha = {{ services = ["alpha"], control_port = "alpha-control" }}
beta = {{ services = ["beta"], control_port = "beta-control" }}

[dev.services.alpha]
target = "//alpha:dev"

[dev.services.beta]
target = "//beta:dev"
"#
        ),
    )
    .unwrap();
    drop(alpha_reservation);
    drop(beta_reservation);

    let mut alpha = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "alpha", "--no-ui", "--no-watch"])
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut beta = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "up", "beta", "--no-ui", "--no-watch"])
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let (alpha_token_path, alpha_token) = wait_for_control_token(alpha_port, alpha.id());
    let (beta_token_path, beta_token) = wait_for_control_token(beta_port, beta.id());
    assert_eq!(
        control_request(alpha_port, r#"{"command":"status"}"#)["ok"],
        true
    );
    assert_eq!(
        control_request(beta_port, r#"{"command":"status"}"#)["ok"],
        true
    );

    for (port, token) in [(alpha_port, alpha_token), (beta_port, beta_token)] {
        let request = serde_json::json!({"command": "shutdown", "token": token}).to_string();
        assert_eq!(control_request(port, &request)["ok"], true);
    }
    assert!(alpha.wait().unwrap().success());
    assert!(beta.wait().unwrap().success());
    assert!(!alpha_token_path.exists());
    assert!(!beta_token_path.exists());
}

#[test]
fn daemon_runtime_is_single_instance_and_exits_after_last_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let runtime_dir = root.join("daemon-runtime");
    let lease_dir = root.join("leases");
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        "[dev.services.worker]\ntarget = \"//app:worker\"\n",
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        "[targets.worker]\ncommand = \"sleep 30\"\nstream = true\n",
    )
    .unwrap();

    let _env = DaemonEnvGuard::set(&runtime_dir, &lease_dir);
    // Two clients race to start the daemon. Each launch runs on its own
    // thread under a hang guard, so a client blocked on a wait the product
    // never bounds fails this test with diagnostics instead of stalling it.
    let first = spawn_launch(root);
    let second = spawn_launch(root);
    let first = await_launch(first, &runtime_dir, "first concurrent launch").unwrap();
    let second = await_launch(second, &runtime_dir, "second concurrent launch").unwrap();
    assert_eq!(first.bundle.supervisor_pid, second.bundle.supervisor_pid);
    assert_eq!(first.bundle.services, vec!["worker"]);
    assert_ne!(first.status, second.status);
    let daemon_pid = aster::dev::ping_daemon().unwrap();
    assert!(process_is_running(daemon_pid as i32));
    assert_eq!(aster::dev::list_workspace_bundles(root).unwrap().len(), 1);
    let attach_socket = aster::dev::attach_bundle(root, None).unwrap();
    assert_eq!(
        first.bundle.attach_socket.as_deref(),
        Some(attach_socket.as_path())
    );
    assert!(attach_socket.exists());

    let stopped = aster::dev::stop_workspace_bundles(root, None).unwrap();
    assert_eq!(stopped.len(), 1);
    wait_until(Duration::from_secs(10), || {
        !runtime_dir.join("daemon.sock").exists()
            && !runtime_dir.join("daemon.pid").exists()
            && !process_is_running(daemon_pid as i32)
            && !process_is_running(first.bundle.supervisor_pid as i32)
    });

    let occupied_root = root.join("occupied");
    let occupied_port = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = occupied_port.local_addr().unwrap().port();
    write_daemon_workspace(&occupied_root, port, None);
    let occupied = await_launch(
        spawn_launch(&occupied_root),
        &runtime_dir,
        "launch with an occupied port",
    );
    let occupied = occupied.expect_err("occupied fixture port must fail the launch");
    assert_eq!(occupied.code, aster::dev::DaemonErrorCode::StartupFailed);
    let diagnostics = occupied.diagnostics.as_deref().unwrap_or_default();
    assert!(
        diagnostics.contains("already allocated or listening")
            && diagnostics.contains(&port.to_string()),
        "{occupied:?}"
    );
    assert!(occupied_port.local_addr().is_ok());
    drop(occupied_port);

    let (mut client, mut accepted) = std::os::unix::net::UnixStream::pair().unwrap();
    accepted.set_nonblocking(false).unwrap();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        client
            .write_all(b"{\"version\":1,\"operation\":\"ping\"}\n")
            .unwrap();
    });
    let line = aster::dev::read_accepted_line(
        &mut BufReader::new(InterruptedAcceptedSocket::new(&mut accepted)),
        "accepted socket closed",
    )
    .unwrap();
    assert!(line.contains("ping"), "{line}");

    let (mut blocked_client, mut blocked) = std::os::unix::net::UnixStream::pair().unwrap();
    blocked.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        blocked_client.write_all(b"ping\n").unwrap();
    });
    let blocked_read =
        aster::dev::read_accepted_line(&mut BufReader::new(&mut blocked), "accepted socket closed");
    assert_eq!(
        blocked_read.unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(
        std::env::var_os("ASTER_DAEMON_RUNTIME_DIR").as_deref() == Some(runtime_dir.as_os_str())
    );
    assert!(std::env::var_os("ASTER_PORT_LEASE_DIR").as_deref() == Some(lease_dir.as_os_str()));
}

#[test]
fn daemon_launch_neither_waits_out_nor_replaces_a_daemon_that_holds_the_instance_lock() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let runtime_dir = root.join("daemon-runtime");
    let lease_dir = root.join("leases");
    fs::create_dir(root.join(".git")).unwrap();
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        "[dev.services.worker]\ntarget = \"//app:worker\"\n",
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        "[targets.worker]\ncommand = \"sleep 30\"\nstream = true\n",
    )
    .unwrap();
    let _env = DaemonEnvGuard::set(&runtime_dir, &lease_dir);

    // Setup: stand in for a daemon that holds `daemon.lock` and owns
    // `daemon.sock` but does not answer pings, as a daemon does between taking
    // the lock and listening, or while it is slow. A real daemon keeps the lock
    // until it exits. The concurrent-launch test hung when a client waited on
    // it: the second client's ping arrived before the first client's daemon
    // was listening, and the daemon then held the lock for its whole life.
    fs::create_dir(&runtime_dir).unwrap();
    fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let instance_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(runtime_dir.join("daemon.lock"))
        .unwrap();
    fs2::FileExt::lock_exclusive(&instance_lock).unwrap();
    let socket = runtime_dir.join("daemon.sock");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());

    // Action: a client launches a bundle while the lock is held.
    let launch = spawn_launch(root);
    let result = await_launch(launch, &runtime_dir, "launch behind a held instance lock");
    fs2::FileExt::unlock(&instance_lock).unwrap();

    // Outcome: the client gives up within its own startup bound instead of
    // waiting for the lock holder to exit, and it leaves the holder alone: the
    // socket stays and no second daemon is spawned to queue behind the lock.
    assert!(
        socket.exists(),
        "client removed the lock holder's socket\n{}",
        daemon_runtime_diagnostics(&runtime_dir)
    );
    assert!(
        !runtime_dir.join("daemon.log").exists(),
        "client spawned a second daemon while daemon.lock was held\n{}",
        daemon_runtime_diagnostics(&runtime_dir)
    );
    let error = result.expect_err("no daemon answered, so the launch must fail");
    assert_eq!(error.code, aster::dev::DaemonErrorCode::DaemonUnavailable);
    assert!(
        error.message.contains("holds the runtime lock"),
        "{error:?}"
    );

    // Once the holder is gone, as after a crash that left its socket and PID
    // file behind, the next launch treats both as stale, starts a daemon, and
    // that daemon exits after its bundle stops.
    let mut exited = Command::new("true").spawn().unwrap();
    let dead_pid = exited.id();
    exited.wait().unwrap();
    fs::write(runtime_dir.join("daemon.pid"), format!("{dead_pid}\n")).unwrap();
    let launched = await_launch(spawn_launch(root), &runtime_dir, "launch after release").unwrap();
    assert_eq!(launched.status, aster::dev::LaunchStatus::Started);
    assert_eq!(launched.bundle.services, vec!["worker"]);
    let daemon_pid = aster::dev::ping_daemon().unwrap();
    assert_eq!(
        aster::dev::stop_workspace_bundles(root, None)
            .unwrap()
            .len(),
        1
    );
    wait_until(Duration::from_secs(10), || {
        !socket.exists()
            && !process_is_running(daemon_pid as i32)
            && !process_is_running(launched.bundle.supervisor_pid as i32)
    });
}

/// Upper bound for one in-process daemon launch. The client bounds each of
/// its own waits (10 s for a spawned daemon to answer a ping, 30 s for the
/// launch response, 20 s inside the daemon for supervisor readiness), so a
/// launch still running after this is blocked on a wait with no bound.
const LAUNCH_HANG_GUARD: Duration = Duration::from_secs(60);

type LaunchReceiver = std::sync::mpsc::Receiver<aster::dev::DaemonResult<aster::dev::LaunchResult>>;

/// Starts `launch_bundle` for `workspace` on its own thread and reports the
/// result through a channel, so the caller can wait with a deadline. A thread
/// left blocked after a failed guard ends with the test process.
fn spawn_launch(workspace: &Path) -> LaunchReceiver {
    let options = aster::dev::LaunchOptions {
        workspace: workspace.to_path_buf(),
        workspace_identity: std::sync::Arc::new(same_file::Handle::from_path(workspace).unwrap()),
        group: None,
        watch: false,
        use_cache: true,
        proxy: false,
        executable: Path::new(env!("CARGO_BIN_EXE_aster")).to_path_buf(),
        environment: std::env::vars().collect(),
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(aster::dev::launch_bundle(options));
    });
    receiver
}

fn await_launch(
    receiver: LaunchReceiver,
    runtime_dir: &Path,
    label: &str,
) -> aster::dev::DaemonResult<aster::dev::LaunchResult> {
    match receiver.recv_timeout(LAUNCH_HANG_GUARD) {
        Ok(result) => result,
        Err(error) => panic!(
            "{label} did not return within {LAUNCH_HANG_GUARD:?} ({error}); \
             the client is blocked on a wait with no bound\n{}",
            daemon_runtime_diagnostics(runtime_dir)
        ),
    }
}

/// Describes a daemon runtime directory for a failure message: its entries,
/// whether the recorded daemon process is alive, and the daemon and
/// supervisor startup logs.
fn daemon_runtime_diagnostics(runtime_dir: &Path) -> String {
    let mut report = format!("daemon runtime {}:\n", runtime_dir.display());
    let mut entries: Vec<_> = fs::read_dir(runtime_dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in &entries {
        report.push_str(&format!("  {}\n", path.display()));
    }
    let pid = fs::read_to_string(runtime_dir.join("daemon.pid")).unwrap_or_default();
    if let Ok(pid) = pid.trim().parse::<i32>() {
        report.push_str(&format!(
            "daemon.pid {pid} running: {}\n",
            process_is_running(pid)
        ));
    }
    for path in entries
        .iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "log"))
    {
        report.push_str(&format!(
            "--- {} ---\n{}\n",
            path.display(),
            fs::read_to_string(path).unwrap_or_default()
        ));
    }
    report
}

/// Points the in-process daemon client at test-owned directories. These are
/// process-wide variables, so tests that set them run one at a time.
struct DaemonEnvGuard {
    runtime: Option<std::ffi::OsString>,
    lease: Option<std::ffi::OsString>,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl DaemonEnvGuard {
    fn set(runtime_dir: &Path, lease_dir: &Path) -> Self {
        static DAEMON_ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let serial = DAEMON_ENV
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let guard = Self {
            runtime: std::env::var_os("ASTER_DAEMON_RUNTIME_DIR"),
            lease: std::env::var_os("ASTER_PORT_LEASE_DIR"),
            _serial: serial,
        };
        std::env::set_var("ASTER_DAEMON_RUNTIME_DIR", runtime_dir);
        std::env::set_var("ASTER_PORT_LEASE_DIR", lease_dir);
        guard
    }
}

impl Drop for DaemonEnvGuard {
    fn drop(&mut self) {
        restore_env("ASTER_DAEMON_RUNTIME_DIR", self.runtime.take());
        restore_env("ASTER_PORT_LEASE_DIR", self.lease.take());
    }
}

fn restore_env(name: &str, previous: Option<std::ffi::OsString>) {
    match previous {
        Some(value) => std::env::set_var(name, value),
        None => std::env::remove_var(name),
    }
}

struct InterruptedAcceptedSocket<'a> {
    inner: &'a mut std::os::unix::net::UnixStream,
    interrupted: bool,
}

impl<'a> InterruptedAcceptedSocket<'a> {
    fn new(inner: &'a mut std::os::unix::net::UnixStream) -> Self {
        Self {
            inner,
            interrupted: false,
        }
    }
}

impl Read for InterruptedAcceptedSocket<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if !self.interrupted {
            self.interrupted = true;
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "accepted socket interrupted",
            ));
        }
        self.inner.read(buffer)
    }
}

struct DaemonCliGuard {
    runtime_dir: std::path::PathBuf,
    lease_dir: std::path::PathBuf,
    cwd: std::path::PathBuf,
}

impl DaemonCliGuard {
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_aster"));
        command
            .current_dir(&self.cwd)
            .env("ASTER_DAEMON_RUNTIME_DIR", &self.runtime_dir)
            .env("ASTER_PORT_LEASE_DIR", &self.lease_dir);
        command
    }
}

impl Drop for DaemonCliGuard {
    fn drop(&mut self) {
        let _ = self
            .command()
            .args(["services", "daemon", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn write_cold_start_daemon_workspace(root: &Path) {
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        "[dev]\ndaemon = true\n\n[dev.services.worker]\ntarget = \"//app:worker\"\n",
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        "[targets.worker]\ncommand = \"sleep 60\"\nstream = true\n",
    )
    .unwrap();
}

/// Racing first-start clients must attach to one bundle. The runtime directory
/// is created only by those clients, so a 0755 window fails this test.
#[test]
fn cold_start_clients_share_one_daemon_bundle() {
    const ROUNDS: usize = 5;
    const CLIENTS: usize = 3;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    write_cold_start_daemon_workspace(&root);

    for round in 0..ROUNDS {
        let runtime_dir = temp.path().join(format!("runtime-{round}"));
        let lease_dir = temp.path().join(format!("leases-{round}"));
        assert!(
            !runtime_dir.exists(),
            "round {round} runtime directory must not exist yet"
        );
        let guard = DaemonCliGuard {
            runtime_dir: runtime_dir.clone(),
            lease_dir: lease_dir.clone(),
            cwd: root.clone(),
        };
        let barrier = Arc::new(Barrier::new(CLIENTS));
        let mut handles = Vec::new();
        for _ in 0..CLIENTS {
            let barrier = Arc::clone(&barrier);
            let runtime_dir = runtime_dir.clone();
            let lease_dir = lease_dir.clone();
            let cwd = root.clone();
            handles.push(thread::spawn(move || {
                barrier.wait();
                Command::new(env!("CARGO_BIN_EXE_aster"))
                    .args(["services", "up", "--no-ui", "--no-watch"])
                    .current_dir(&cwd)
                    .env("ASTER_DAEMON_RUNTIME_DIR", &runtime_dir)
                    .env("ASTER_PORT_LEASE_DIR", &lease_dir)
                    .output()
                    .expect("spawn aster services up")
            }));
        }
        let outputs: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().expect("client thread"))
            .collect();
        let texts: Vec<String> = outputs
            .iter()
            .map(|output| {
                assert!(
                    output.status.success(),
                    "round {round} client exited {}: stdout={} stderr={}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8_lossy(&output.stdout).into_owned()
            })
            .collect();
        let started = texts.iter().filter(|text| text.contains("Started")).count();
        let attached = texts
            .iter()
            .filter(|text| text.contains("Already running"))
            .count();
        assert_eq!(
            (started, attached),
            (1, CLIENTS - 1),
            "round {round} statuses: {texts:?}"
        );
        let mode = fs::symlink_metadata(&runtime_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "round {round} runtime mode is {mode:o}");

        let listed = guard
            .command()
            .args(["--json", "services", "list"])
            .output()
            .unwrap();
        assert!(
            listed.status.success(),
            "round {round} list failed: {}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
        assert_eq!(
            listed["bundles"].as_array().map(Vec::len),
            Some(1),
            "round {round}: {listed}"
        );
        assert_eq!(
            listed["bundles"][0]["services"],
            serde_json::json!(["worker"])
        );
    }
}

fn write_daemon_workspace(root: &Path, port: u16, group: Option<&str>) {
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    write_http_server_fixture(&root.join("app"));
    let group_config = group.map_or_else(String::new, |group| {
        format!("[dev.service_groups]\n{group} = {{ services = [\"web\", \"worker\"] }}\n")
    });
    fs::write(
        root.join("aster.toml"),
        format!(
            "[dev]\ndaemon = true\n\n[dev.ports.http]\ndefault = {port}\n\n[dev.services.web]\ntarget = \"//app:web\"\nport = \"http\"\n\n[dev.services.worker]\ntarget = \"//app:worker\"\n\n{group_config}"
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        "[targets.web]\ncommand = \"python3 http_server.py {port}\"\nstream = true\n\n[targets.worker]\ncommand = \"sleep 60\"\nstream = true\n",
    )
    .unwrap();
}

#[test]
fn daemon_up_failure_reports_supervisor_cause_and_log_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    write_http_server_fixture(&root.join("app"));
    fs::write(
        root.join("aster.toml"),
        format!(
            "[dev.ports.web]\ndefault = {port}\n\n[dev.services.web]\ntarget = \"//app:web\"\nport = \"web\"\n"
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        "[targets.web]\ncommand = \"python3 http_server.py {port}\"\nstream = true\n",
    )
    .unwrap();
    let guard = DaemonCliGuard {
        runtime_dir: temp.path().join("runtime"),
        lease_dir: temp.path().join("leases"),
        cwd: root,
    };

    let output = guard
        .command()
        .args(["services", "up", "--daemon"])
        .output()
        .unwrap();

    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let cause =
        format!("configured static service ports are already allocated or listening: web={port}");
    assert!(stderr.contains(&cause), "{stderr}");
    let log_path = stderr
        .lines()
        .find_map(|line| line.trim().strip_prefix("supervisor startup log: "))
        .unwrap_or_else(|| panic!("stderr does not name the startup log:\n{stderr}"));
    let log_path = Path::new(log_path);
    assert!(
        log_path.is_file(),
        "startup log {} is missing\n{stderr}",
        log_path.display()
    );
    let log = fs::read_to_string(log_path).unwrap();
    assert!(log.contains(&cause), "{log}");
    assert!(listener.local_addr().is_ok());
}

fn write_proxy_daemon_workspace(root: &Path, advertised_port: u16, upstream_port: u16) {
    fs::create_dir_all(root.join(".git")).unwrap();
    for project in ["app", "proxy"] {
        fs::create_dir_all(root.join(project)).unwrap();
        fs::write(
            root.join(project).join("package.json"),
            format!(r#"{{"name":"{project}"}}"#),
        )
        .unwrap();
        fs::write(
            root.join(project).join("aster.toml"),
            "[targets.dev]\ncommand = \"sleep 60\"\nstream = true\n",
        )
        .unwrap();
    }
    fs::write(
        root.join("aster.toml"),
        format!(
            r#"
[dev.ports]
http = {advertised_port}
http-upstream = {upstream_port}

[dev.services.web]
target = "//app:dev"
port = "http"
proxy = {{ target = "//proxy:dev", upstream_port = "http-upstream" }}
"#
        ),
    )
    .unwrap();
}

#[test]
fn daemon_rejects_reattach_with_a_different_proxy_mode() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let advertised = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let advertised_port = advertised.local_addr().unwrap().port();
    let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let upstream_port = upstream.local_addr().unwrap().port();
    write_proxy_daemon_workspace(&root, advertised_port, upstream_port);
    drop((advertised, upstream));
    let guard = DaemonCliGuard {
        runtime_dir: temp.path().join("runtime"),
        lease_dir: temp.path().join("leases"),
        cwd: root,
    };

    let first = guard
        .command()
        .args([
            "--json",
            "services",
            "up",
            "--daemon",
            "--no-watch",
            "--proxy",
        ])
        .output()
        .unwrap();
    assert!(first.status.success(), "{first:?}");
    let first_json: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(first_json["status"], "started");
    assert_eq!(
        first_json["bundle"]["services"],
        serde_json::json!(["web", "web-proxy"])
    );
    assert_eq!(first_json["bundle"]["ports"]["http"], advertised_port);
    assert_eq!(
        first_json["bundle"]["ports"]["http-upstream"],
        upstream_port
    );

    let mismatch = guard
        .command()
        .args(["--json", "services", "up", "--daemon", "--no-watch"])
        .output()
        .unwrap();
    assert!(!mismatch.status.success(), "{mismatch:?}");
    assert!(
        String::from_utf8_lossy(&mismatch.stderr)
            .contains("already running with proxies; stop it before launching without proxies"),
        "{mismatch:?}"
    );

    let same_mode = guard
        .command()
        .args([
            "--json",
            "services",
            "up",
            "--daemon",
            "--no-watch",
            "--proxy",
        ])
        .output()
        .unwrap();
    assert!(same_mode.status.success(), "{same_mode:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&same_mode.stdout).unwrap()["status"],
        "already_running"
    );
}

#[test]
fn daemon_cli_manages_and_lists_worktree_bundles() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    write_daemon_workspace(&root, port, Some("intern"));
    let guard = DaemonCliGuard {
        runtime_dir: temp.path().join("runtime"),
        lease_dir: temp.path().join("leases"),
        cwd: root.clone(),
    };

    let absent = guard
        .command()
        .args(["--json", "services", "list"])
        .output()
        .unwrap();
    assert!(absent.status.success(), "{absent:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&absent.stdout).unwrap()["bundles"],
        serde_json::json!([])
    );
    assert!(!guard.runtime_dir.join("daemon.sock").exists());

    let first = guard
        .command()
        .args([
            "--json",
            "services",
            "up",
            "intern",
            "--no-ui",
            "--no-watch",
        ])
        .output()
        .unwrap();
    assert!(first.status.success(), "{first:?}");
    let first: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(first["status"], "started");
    assert_eq!(
        first["bundle"]["services"],
        serde_json::json!(["web", "worker"])
    );
    assert_eq!(first["bundle"]["ports"]["http"], port);

    let second = guard
        .command()
        .args([
            "--json",
            "services",
            "up",
            "intern",
            "--daemon",
            "--no-watch",
        ])
        .output()
        .unwrap();
    assert!(second.status.success(), "{second:?}");
    let second: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(second["status"], "already_running");
    assert_eq!(
        second["bundle"]["supervisor_pid"],
        first["bundle"]["supervisor_pid"]
    );

    let listed = guard
        .command()
        .args(["--json", "services", "list"])
        .output()
        .unwrap();
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(
        listed["workspace"],
        root.canonicalize().unwrap().to_string_lossy().as_ref()
    );
    assert_eq!(listed["bundles"][0]["group"], "intern");
    assert_eq!(listed["bundles"][0]["display_group"], "intern");
    assert_eq!(listed["bundles"][0]["state"], "running");
    assert_eq!(
        listed["bundles"][0]["services"],
        serde_json::json!(["web", "worker"])
    );
    assert_eq!(listed["bundles"][0]["ports"]["http"], port);

    let down = guard
        .command()
        .args(["--json", "services", "down", "intern"])
        .output()
        .unwrap();
    assert!(down.status.success(), "{down:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&down.stdout).unwrap()["stopped"],
        1
    );
    wait_until(Duration::from_secs(10), || {
        !guard.runtime_dir.join("daemon.sock").exists()
    });
}

#[test]
fn daemon_cli_isolates_worktrees_and_supports_global_stop() {
    let temp = tempfile::tempdir().unwrap();
    let first_root = temp.path().join("first");
    let second_root = temp.path().join("second");
    let first_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let first_port = first_listener.local_addr().unwrap().port();
    let second_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let second_port = second_listener.local_addr().unwrap().port();
    drop((first_listener, second_listener));
    write_daemon_workspace(&first_root, first_port, None);
    write_daemon_workspace(&second_root, second_port, None);
    let mut guard = DaemonCliGuard {
        runtime_dir: temp.path().join("runtime"),
        lease_dir: temp.path().join("leases"),
        cwd: first_root.clone(),
    };

    for root in [&first_root, &second_root] {
        guard.cwd.clone_from(root);
        let up = guard
            .command()
            .args(["services", "up", "--daemon", "--no-watch"])
            .output()
            .unwrap();
        assert!(up.status.success(), "{up:?}");
    }
    for (root, other) in [(&first_root, &second_root), (&second_root, &first_root)] {
        guard.cwd.clone_from(root);
        let list = guard
            .command()
            .args(["--json", "services", "list"])
            .output()
            .unwrap();
        let list = String::from_utf8(list.stdout).unwrap();
        assert!(list.contains(root.canonicalize().unwrap().to_string_lossy().as_ref()));
        assert!(!list.contains(other.canonicalize().unwrap().to_string_lossy().as_ref()));
    }

    guard.cwd.clone_from(&first_root);
    assert!(guard
        .command()
        .args(["services", "down"])
        .status()
        .unwrap()
        .success());
    guard.cwd = temp.path().to_path_buf();
    assert!(guard
        .command()
        .args(["services", "daemon", "stop"])
        .status()
        .unwrap()
        .success());
    wait_until(Duration::from_secs(10), || {
        !guard.runtime_dir.join("daemon.sock").exists()
            && TcpStream::connect(("127.0.0.1", first_port)).is_err()
            && TcpStream::connect(("127.0.0.1", second_port)).is_err()
    });
}

fn parent_pid(pid: u32) -> u32 {
    let output = Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "ps failed for {pid}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap_or_else(|error| panic!("ppid for {pid} was not a pid: {error}"))
}

fn process_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn unmanaged_supervisor_hint(pid: u32) -> String {
    format!(
        "1 active service allocation(s) are not managed by the daemon (supervisor pid {pid}); run 'aster services kill-ports' to stop them"
    )
}

/// SIGKILLs a supervisor left behind when a test fails before `kill-ports`.
struct SignalOnDrop(u32);

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        if self.0 == 0 || !process_alive(self.0) {
            return;
        }
        let target = if is_process_group_leader(self.0) {
            -(self.0 as i32)
        } else {
            self.0 as i32
        };
        unsafe {
            libc::kill(target, libc::SIGKILL);
        }
    }
}

#[test]
fn services_down_flags_supervisor_orphaned_by_daemon_sigkill() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let other = temp.path().join("other");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let other_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let other_port = other_listener.local_addr().unwrap().port();
    write_daemon_workspace(&root, port, None);
    write_daemon_workspace(&other, other_port, None);
    drop((listener, other_listener));
    let mut guard = DaemonCliGuard {
        runtime_dir: temp.path().join("runtime"),
        lease_dir: temp.path().join("leases"),
        cwd: root.clone(),
    };

    let idle = guard.command().args(["services", "down"]).output().unwrap();
    assert!(
        idle.status.success(),
        "idle down failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&idle.stdout),
        String::from_utf8_lossy(&idle.stderr)
    );
    assert!(String::from_utf8_lossy(&idle.stdout)
        .contains("Stopped 0 daemon-managed service bundles in this worktree."));
    assert!(!String::from_utf8_lossy(&idle.stderr).contains("kill-ports"));

    let up = guard
        .command()
        .args(["services", "up", "--daemon", "--no-watch"])
        .output()
        .unwrap();
    assert!(
        up.status.success(),
        "services up failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );
    wait_until(Duration::from_secs(20), || {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });

    let listed = guard
        .command()
        .args(["--json", "services", "list"])
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "list before sigkill failed: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listed: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let supervisor_pid = listed["bundles"][0]["supervisor_pid"].as_u64().unwrap() as u32;
    let mut supervisor_cleanup = SignalOnDrop(supervisor_pid);
    let daemon_pid = parent_pid(supervisor_pid);
    assert_eq!(
        fs::read_to_string(guard.runtime_dir.join("daemon.pid"))
            .unwrap()
            .trim(),
        daemon_pid.to_string(),
        "daemon.pid was not the supervisor's parent"
    );

    unsafe {
        libc::kill(daemon_pid as i32, libc::SIGKILL);
    }
    wait_until(Duration::from_secs(5), || !process_alive(daemon_pid));
    assert!(
        process_alive(supervisor_pid),
        "supervisor died with the daemon"
    );
    assert_ne!(parent_pid(supervisor_pid), daemon_pid);
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());

    let hint = unmanaged_supervisor_hint(supervisor_pid);
    let list = guard.command().args(["services", "list"]).output().unwrap();
    assert!(
        list.status.success(),
        "list after sigkill failed: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert!(String::from_utf8_lossy(&list.stdout)
        .contains("No daemon-managed service bundles found for this worktree."));
    assert!(
        String::from_utf8_lossy(&list.stderr).contains(&hint),
        "list stderr:\n{}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert!(process_alive(supervisor_pid));

    let down = guard.command().args(["services", "down"]).output().unwrap();
    assert_eq!(down.status.code(), Some(1), "{down:?}");
    assert!(String::from_utf8_lossy(&down.stdout)
        .contains("Stopped 0 daemon-managed service bundles in this worktree."));
    assert!(
        String::from_utf8_lossy(&down.stderr).contains(&hint),
        "down stderr:\n{}",
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        process_alive(supervisor_pid),
        "services down signaled the unmanaged supervisor"
    );
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());

    let stop = guard
        .command()
        .args(["services", "daemon", "stop"])
        .output()
        .unwrap();
    assert_eq!(stop.status.code(), Some(1), "{stop:?}");
    assert!(
        String::from_utf8_lossy(&stop.stdout).contains("Stopped 0 daemon-managed service bundles.")
    );
    assert!(
        String::from_utf8_lossy(&stop.stderr).contains(&hint),
        "daemon stop stderr:\n{}",
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(
        process_alive(supervisor_pid),
        "services daemon stop signaled the unmanaged supervisor"
    );
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());

    guard.cwd.clone_from(&other);
    let other_down = guard.command().args(["services", "down"]).output().unwrap();
    assert!(
        other_down.status.success(),
        "other worktree down failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&other_down.stdout),
        String::from_utf8_lossy(&other_down.stderr)
    );
    assert!(String::from_utf8_lossy(&other_down.stdout)
        .contains("Stopped 0 daemon-managed service bundles in this worktree."));
    assert!(!String::from_utf8_lossy(&other_down.stderr).contains("kill-ports"));
    assert!(process_alive(supervisor_pid));

    guard.cwd.clone_from(&root);
    let preview = guard
        .command()
        .args(["services", "kill-ports", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "dry-run failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&preview.stdout),
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_stdout = String::from_utf8_lossy(&preview.stdout);
    assert!(
        preview_stdout.contains(&format!("supervisor {supervisor_pid}")),
        "dry-run did not name the supervisor:\n{preview_stdout}"
    );
    assert!(process_alive(supervisor_pid));
    assert!(TcpStream::connect(("127.0.0.1", port)).is_ok());

    let cleanup = guard
        .command()
        .args(["services", "kill-ports"])
        .output()
        .unwrap();
    assert!(
        cleanup.status.success(),
        "kill-ports failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&cleanup.stdout),
        String::from_utf8_lossy(&cleanup.stderr)
    );
    wait_until(Duration::from_secs(5), || {
        !process_alive(supervisor_pid)
            && TcpStream::connect(("127.0.0.1", port)).is_err()
            && allocation_manifest_count(&guard.lease_dir) == 0
    });
    supervisor_cleanup.0 = 0;

    let again = guard.command().args(["services", "down"]).output().unwrap();
    assert!(
        again.status.success(),
        "down after kill-ports failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&again.stdout),
        String::from_utf8_lossy(&again.stderr)
    );
    assert!(String::from_utf8_lossy(&again.stdout)
        .contains("Stopped 0 daemon-managed service bundles in this worktree."));
    assert!(!String::from_utf8_lossy(&again.stderr).contains("kill-ports"));
}

#[test]
fn daemon_rejects_retired_workspace_while_launch_waits_for_startup() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    write_daemon_workspace(&root, port, None);
    let guard = DaemonCliGuard {
        runtime_dir: temp.path().join("runtime"),
        lease_dir: temp.path().join("leases"),
        cwd: temp.path().to_path_buf(),
    };
    let _environment = DaemonEnvGuard::set(&guard.runtime_dir, &guard.lease_dir);
    fs::create_dir(&guard.runtime_dir).unwrap();
    fs::set_permissions(&guard.runtime_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(guard.runtime_dir.join("startup.lock"))
        .unwrap();
    fs2::FileExt::lock_exclusive(&lock).unwrap();

    // The client selects A before starting its thread. The real startup lock
    // prevents admission until after a different directory B occupies the path.
    let launch = spawn_launch(&root);
    fs::rename(&root, temp.path().join("retired")).unwrap();
    write_daemon_workspace(&root, port, None);
    fs2::FileExt::unlock(&lock).unwrap();
    let result = await_launch(launch, &guard.runtime_dir, "retired workspace launch");
    assert_eq!(
        result.unwrap_err().code,
        aster::dev::DaemonErrorCode::InvalidPath
    );
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[test]
fn workspace_replacement_during_discovery_cannot_inherit_services() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    write_daemon_workspace(&root, port, None);
    let config_path = root.join("aster.toml");
    let config = fs::read_to_string(&config_path)
        .unwrap()
        .replace("daemon = true", "daemon = false");
    fs::remove_file(&config_path).unwrap();
    assert!(Command::new("mkfifo")
        .arg(&config_path)
        .status()
        .unwrap()
        .success());
    let mut supervisor = OwnedBundle::launch(&root, &temp.path().join("leases"));

    // A real configuration read pauses startup before discovery. Opening the
    // writer proves the CLI has opened the old directory's configuration FIFO.
    let mut writer = None;
    wait_until(Duration::from_secs(5), || {
        writer = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&config_path)
            .ok();
        writer.is_some()
    });
    fs::rename(&root, temp.path().join("retired")).unwrap();
    write_daemon_workspace(&root, port, None);
    fs::write(root.join("aster.toml"), &config).unwrap();
    let mut writer = writer.unwrap();
    writer.write_all(config.as_bytes()).unwrap();
    drop(writer);

    // Discovery may finish using the replacement's files, but ownership stays
    // with the original directory and the supervisor must exit without launch.
    assert!(
        condition_met(Duration::from_secs(5), || supervisor
            .try_wait()
            .unwrap()
            .is_some()),
        "startup survived workspace replacement; service listening: {}",
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    );
    assert!(supervisor.child.wait().unwrap().success());
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
}

#[test]
fn services_stop_when_workspace_directory_disappears() {
    // Both entry points own their children even when source watching is off.
    for (daemon, watch) in [(false, false), (false, true), (true, false), (true, true)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("removed");
        let sibling = temp.path().join("retained");
        let ports = [
            TcpListener::bind(("127.0.0.1", 0)).unwrap(),
            TcpListener::bind(("127.0.0.1", 0)).unwrap(),
        ];
        let removed_port = ports[0].local_addr().unwrap().port();
        let retained_port = ports[1].local_addr().unwrap().port();
        drop(ports);
        write_daemon_workspace(&root, removed_port, None);
        write_daemon_workspace(&sibling, retained_port, None);
        let mut guard = DaemonCliGuard {
            runtime_dir: temp.path().join("runtime"),
            lease_dir: temp.path().join("leases"),
            cwd: root.clone(),
        };

        let mut foreground = None;
        if !daemon {
            let config = root.join("aster.toml");
            fs::write(
                &config,
                fs::read_to_string(&config)
                    .unwrap()
                    .replace("daemon = true", "daemon = false"),
            )
            .unwrap();
            let mut command = guard.command();
            command.args(["services", "up", "--no-ui"]);
            if !watch {
                command.arg("--no-watch");
            }
            foreground = Some(OwnedBundle {
                child: command
                    .process_group(0)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
                lease_dir: guard.lease_dir.clone(),
                released: false,
            });
        } else {
            let mut command = guard.command();
            command.args(["services", "up", "--daemon"]);
            if !watch {
                command.arg("--no-watch");
            }
            let up = command.output().unwrap();
            assert!(up.status.success(), "{up:?}");
        }
        guard.cwd = sibling.clone();
        let up = guard
            .command()
            .args(["services", "up", "--daemon", "--no-watch"])
            .output()
            .unwrap();
        assert!(up.status.success(), "{up:?}");
        wait_until(Duration::from_secs(10), || {
            http_get(removed_port).is_ok() && http_get(retained_port).is_ok()
        });
        let daemon_pid = fs::read_to_string(guard.runtime_dir.join("daemon.pid")).unwrap();

        // Rename is ArchDev's retirement boundary; direct deletion must work too.
        if watch {
            fs::rename(&root, temp.path().join(".cleanup-trash")).unwrap();
        } else {
            fs::remove_dir_all(&root).unwrap();
        }
        assert!(
            condition_met(Duration::from_secs(10), || TcpStream::connect((
                "127.0.0.1",
                removed_port
            ))
            .is_err()),
            "service survived workspace removal: daemon={daemon}, watch={watch}"
        );
        if let Some(bundle) = foreground.as_mut() {
            wait_until(Duration::from_secs(5), || {
                bundle.try_wait().unwrap().is_some()
            });
            assert!(bundle.child.wait().unwrap().success());
        }
        assert!(http_get(retained_port).unwrap().contains("200 OK"));
        assert_eq!(
            fs::read_to_string(guard.runtime_dir.join("daemon.pid")).unwrap(),
            daemon_pid
        );
    }
}

#[test]
fn daemon_replaces_stale_bundle_when_workspace_path_is_reused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("reused");
    let sibling = temp.path().join("retained");
    let ports: Vec<_> = (0..3)
        .map(|_| TcpListener::bind(("127.0.0.1", 0)).unwrap())
        .collect();
    let old_port = ports[0].local_addr().unwrap().port();
    let new_port = ports[1].local_addr().unwrap().port();
    let sibling_port = ports[2].local_addr().unwrap().port();
    drop(ports);
    write_daemon_workspace(&root, old_port, None);
    write_daemon_workspace(&sibling, sibling_port, None);
    let mut guard = DaemonCliGuard {
        // Pinning this relative runtime before detaching must survive the cwd change.
        runtime_dir: "../runtime".into(),
        lease_dir: temp.path().join("leases"),
        cwd: root.clone(),
    };
    let up = guard
        .command()
        .env("ARCHASTRO_AGENT_PROCESS", "workspace-lifetime-proof")
        .args(["--json", "services", "up", "--daemon", "--no-watch"])
        .output()
        .unwrap();
    assert!(up.status.success(), "{up:?}");
    let old: serde_json::Value = serde_json::from_slice(&up.stdout).unwrap();
    let supervisor_environment = Command::new("ps")
        .args(["eww", "-p", &old["bundle"]["supervisor_pid"].to_string()])
        .output()
        .unwrap();
    assert!(supervisor_environment.status.success());
    assert!(String::from_utf8_lossy(&supervisor_environment.stdout)
        .contains("ARCHASTRO_AGENT_PROCESS=workspace-lifetime-proof"));
    guard.runtime_dir = temp.path().join("runtime");
    guard.cwd = sibling.clone();
    let up = guard
        .command()
        .args(["services", "up", "--daemon", "--no-watch"])
        .output()
        .unwrap();
    assert!(up.status.success(), "{up:?}");
    wait_until(Duration::from_secs(10), || {
        http_get(old_port).is_ok() && http_get(sibling_port).is_ok()
    });
    let daemon_pid = fs::read_to_string(guard.runtime_dir.join("daemon.pid")).unwrap();

    // Keep the old directory alive and immediately launch from a different one at
    // the same path. Path equality must not attach us to the retired service.
    fs::rename(&root, temp.path().join("retired")).unwrap();
    write_daemon_workspace(&root, new_port, None);
    guard.cwd = root.clone();
    let up = guard
        .command()
        .args(["--json", "services", "up", "--daemon", "--no-watch"])
        .output()
        .unwrap();
    assert!(up.status.success(), "{up:?}");
    let replacement: serde_json::Value = serde_json::from_slice(&up.stdout).unwrap();
    assert_eq!(replacement["status"], "started");
    assert_ne!(
        replacement["bundle"]["supervisor_pid"],
        old["bundle"]["supervisor_pid"]
    );
    wait_until(Duration::from_secs(10), || {
        http_get(new_port).is_ok() && TcpStream::connect(("127.0.0.1", old_port)).is_err()
    });
    assert!(http_get(sibling_port).unwrap().contains("200 OK"));
    assert_eq!(
        fs::read_to_string(guard.runtime_dir.join("daemon.pid")).unwrap(),
        daemon_pid
    );

    // Only workspace supervisors inherit the caller's ownership marker.
    let environment = Command::new("ps")
        .args(["eww", "-p", daemon_pid.trim()])
        .output()
        .unwrap();
    assert!(environment.status.success());
    assert!(!String::from_utf8_lossy(&environment.stdout)
        .contains("ARCHASTRO_AGENT_PROCESS=workspace-lifetime-proof"));
}

#[test]
fn services_logs_writes_raw_log_text_when_stdout_is_piped() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(
        root.join("aster.toml"),
        "[dev.services.api]\ntarget = \"//api:dev\"\n",
    )
    .unwrap();
    let log = root
        .join(".aster/logs")
        .join(root.file_name().unwrap())
        .join("api/logs.txt");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, "ready\nERROR exploded\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "logs", "api"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"ready\nERROR exploded\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn services_logs_rejects_unknown_services_and_missing_logs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(
        root.join("aster.toml"),
        "[dev.services.api]\ntarget = \"//api:dev\"\n",
    )
    .unwrap();

    let unknown = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "logs", "missing"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr)
        .contains("unknown service 'missing'; configured services: api"));

    let missing = Command::new(env!("CARGO_BIN_EXE_aster"))
        .args(["services", "logs", "api"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("no logs found for service 'api'"));
}

#[test]
fn services_list_and_ports_report_a_killed_service_as_exited() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    let http = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = http.local_addr().unwrap().port();
    let control = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let control_port = control.local_addr().unwrap().port();
    drop((http, control));
    write_exit_report_workspace(&root, port, control_port);
    let guard = DaemonCliGuard {
        runtime_dir: temp.path().join("runtime"),
        lease_dir: temp.path().join("leases"),
        cwd: root.clone(),
    };

    let started = guard
        .command()
        .args(["--json", "services", "up", "--daemon", "--no-watch"])
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );

    let ready = condition_met(Duration::from_secs(30), || {
        service_state(&guard, "api").is_some_and(|state| state["state"] == "running")
            && service_state(&guard, "web").is_some_and(|state| state["state"] == "running")
            && service_state(&guard, "worker")
                .is_some_and(|state| state["state"] == "exited" && state["exit"]["code"] == 3)
            && root.join("web.pid").is_file()
            && root.join("api.pid").is_file()
    });
    assert!(
        ready,
        "services did not publish running/exited state\n{}",
        list_text(&guard)
    );

    let web_pid = fs::read_to_string(root.join("web.pid"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    unsafe {
        libc::kill(web_pid, libc::SIGKILL);
    }

    let killed = condition_met(Duration::from_secs(20), || {
        service_state(&guard, "web").is_some_and(|state| {
            state["state"] == "exited"
                && state["exit"]["signal"] == 9
                && state["exit"]["name"] == "SIGKILL"
        }) && service_state(&guard, "api").is_some_and(|state| state["state"] == "running")
    });
    assert!(
        killed,
        "killed web service was not reported as exited\n{}",
        list_text(&guard)
    );

    let listed = guard.command().args(["services", "list"]).output().unwrap();
    assert!(listed.status.success(), "{listed:?}");
    let listed_text = String::from_utf8(listed.stdout).unwrap();
    let web_line = listed_text
        .lines()
        .find(|line| line.split_whitespace().nth(1) == Some("web"))
        .unwrap_or_else(|| panic!("missing web row:\n{listed_text}"));
    let api_line = listed_text
        .lines()
        .find(|line| line.split_whitespace().nth(1) == Some("api"))
        .unwrap_or_else(|| panic!("missing api row:\n{listed_text}"));
    let worker_line = listed_text
        .lines()
        .find(|line| line.split_whitespace().nth(1) == Some("worker"))
        .unwrap_or_else(|| panic!("missing worker row:\n{listed_text}"));
    assert!(web_line.contains("exited (signal SIGKILL)"), "{web_line}");
    assert!(worker_line.contains("exited (code 3)"), "{worker_line}");
    assert!(api_line.contains("running"), "{api_line}");
    assert!(!api_line.contains("exited"), "{api_line}");

    let listed_json = json_output(&guard, &["services", "list"]);
    assert_eq!(listed_json["bundles"][0]["state"], "running");
    assert_eq!(
        listed_json["bundles"][0]["services"],
        serde_json::json!(["api", "web", "worker"])
    );
    assert_eq!(listed_json["bundles"][0]["ports"]["http"], port);
    assert_eq!(
        listed_json["bundles"][0]["service_state"]["web"]["exit"]["name"],
        "SIGKILL"
    );
    assert_eq!(
        listed_json["bundles"][0]["service_state"]["worker"]["exit"]["code"],
        3
    );
    assert_eq!(
        listed_json["bundles"][0]["service_state"]["api"]["state"],
        "running"
    );
    assert!(listed_json["bundles"][0].get("group").is_some());
    assert!(listed_json["bundles"][0].get("supervisor_pid").is_some());

    let ports_text = String::from_utf8(
        guard
            .command()
            .args(["services", "ports"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let web_ports = ports_text
        .lines()
        .find(|line| line.split_whitespace().next() == Some("web"))
        .unwrap_or_else(|| panic!("missing web ports row:\n{ports_text}"));
    let worker_ports = ports_text
        .lines()
        .find(|line| line.split_whitespace().next() == Some("worker"))
        .unwrap_or_else(|| panic!("missing worker ports row:\n{ports_text}"));
    let api_ports = ports_text
        .lines()
        .find(|line| line.split_whitespace().next() == Some("api"))
        .unwrap_or_else(|| panic!("missing api ports row:\n{ports_text}"));
    assert!(
        web_ports.contains("active, exited (signal SIGKILL)"),
        "{web_ports}"
    );
    assert!(!web_ports.contains("  active  "), "{web_ports}");
    assert!(
        worker_ports.contains("active, exited (code 3)"),
        "{worker_ports}"
    );
    assert!(api_ports.contains("active"), "{api_ports}");
    assert!(!api_ports.contains("exited"), "{api_ports}");

    let ports_json = json_output(&guard, &["services", "ports"]);
    let instance = &ports_json["instances"][0];
    assert_eq!(instance["status"], "active");
    let web_service = instance["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|service| service["name"] == "web")
        .unwrap();
    assert_eq!(web_service["service_state"]["state"], "exited");
    assert_eq!(web_service["service_state"]["exit"]["signal"], 9);
    assert_eq!(web_service["port"], port);

    let supervisor_pid = listed_json["bundles"][0]["supervisor_pid"]
        .as_u64()
        .unwrap() as u32;
    let (_token_path, token) = wait_for_control_token(control_port, supervisor_pid);
    let status = control_request(
        control_port,
        &serde_json::json!({"command": "status", "token": token}).to_string(),
    );
    assert_eq!(status["ok"], true);
    assert_eq!(status["services"]["web"], "stopped");
    assert_eq!(status["services"]["worker"], "stopped");
    assert_eq!(status["services"]["api"], "running");
    assert_eq!(status["exits"]["web"]["signal"], 9);
    assert_eq!(status["exits"]["web"]["name"], "SIGKILL");
    assert_eq!(status["exits"]["worker"]["code"], 3);
    assert!(status["exits"].get("api").is_none());

    let web_log = guard
        .command()
        .args(["services", "logs", "web"])
        .output()
        .unwrap();
    assert!(web_log.status.success(), "{web_log:?}");
    let web_log = String::from_utf8_lossy(&web_log.stdout);
    assert!(
        web_log.contains("process terminated by signal SIGKILL (9)"),
        "{web_log}"
    );
    assert!(
        !web_log.contains("process exited with code -1"),
        "{web_log}"
    );
    let worker_log = String::from_utf8(
        guard
            .command()
            .args(["services", "logs", "worker"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        worker_log.contains("process exited with code 3"),
        "{worker_log}"
    );

    let api_pid = fs::read_to_string(root.join("api.pid"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    unsafe {
        libc::kill(api_pid, libc::SIGKILL);
    }
    let both_dead = condition_met(Duration::from_secs(20), || {
        service_state(&guard, "api")
            .is_some_and(|state| state["state"] == "exited" && state["exit"]["name"] == "SIGKILL")
            && service_state(&guard, "web").is_some_and(|state| state["state"] == "exited")
            && service_state(&guard, "worker").is_some_and(|state| state["exit"]["code"] == 3)
    });
    assert!(
        both_dead,
        "both killed services were not reported exited\n{}",
        list_text(&guard)
    );

    for entry in fs::read_dir(&guard.runtime_dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with("service-state-") && name.ends_with(".json") {
            fs::remove_file(&path).unwrap();
        }
    }
    let fallback = json_output(&guard, &["services", "list"]);
    assert_eq!(fallback["bundles"][0]["state"], "running");
    assert!(fallback["bundles"][0].get("service_state").is_none());
    let fallback_text = String::from_utf8(
        guard
            .command()
            .args(["services", "list"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        !fallback_text.contains("exited"),
        "deleted state file should fall back to bundle state:\n{fallback_text}"
    );
    assert!(fallback_text.contains("running"), "{fallback_text}");
}

fn write_exit_report_workspace(root: &Path, port: u16, control_port: u16) {
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::write(root.join("app/package.json"), r#"{"name":"app"}"#).unwrap();
    fs::write(
        root.join("aster.toml"),
        format!(
            "[dev]\ndaemon = true\ncontrol_port = \"control\"\n\n[dev.ports.http]\ndefault = {port}\n\n[dev.ports.control]\ndefault = {control_port}\n\n[dev.services.web]\ntarget = \"//app:web\"\nport = \"http\"\n\n[dev.services.worker]\ntarget = \"//app:worker\"\n\n[dev.services.api]\ntarget = \"//app:api\"\n"
        ),
    )
    .unwrap();
    fs::write(
        root.join("app/aster.toml"),
        "[targets.web]\ncommand = \"sh -c 'echo $$ > ../web.pid; exec sleep 120'\"\nstream = true\n\n[targets.worker]\ncommand = \"sh -c 'sleep 1; exit 3'\"\nstream = true\n\n[targets.api]\ncommand = \"sh -c 'echo $$ > ../api.pid; exec sleep 120'\"\nstream = true\n",
    )
    .unwrap();
}

fn json_output(guard: &DaemonCliGuard, args: &[&str]) -> serde_json::Value {
    let output = guard.command().arg("--json").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "args: {args:?}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn list_text(guard: &DaemonCliGuard) -> String {
    let output = guard.command().args(["services", "list"]).output().unwrap();
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn service_state(guard: &DaemonCliGuard, service: &str) -> Option<serde_json::Value> {
    let output = guard
        .command()
        .args(["--json", "services", "list"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    report["bundles"]
        .get(0)?
        .get("service_state")?
        .get(service)
        .cloned()
}

#[test]
fn concurrent_ports_readers_survive_a_stale_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let lease_dir = root.join("leases");
    fs::create_dir_all(&lease_dir).unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    let workspace = root.canonicalize().unwrap();

    const ROUNDS: usize = 12;
    const READERS: usize = 6;
    let mut completed = 0;
    let mut attempts = 0;
    while completed < ROUNDS {
        attempts += 1;
        assert!(
            attempts <= ROUNDS + 8,
            "could not keep a free port long enough to remove a stale manifest"
        );
        let listener = TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            continue;
        }

        let manifest = lease_dir.join("allocation-1-1-0.json");
        let body = serde_json::json!({
            "version": 1,
            "supervisor_pid": 1,
            "workspace_root": workspace.to_string_lossy(),
            "ports": { "http": port },
            "services": {}
        });
        fs::write(&manifest, serde_json::to_vec_pretty(&body).unwrap()).unwrap();
        assert_eq!(
            allocation_manifest_count(&lease_dir),
            1,
            "round {completed}"
        );

        let barrier = Arc::new(Barrier::new(READERS));
        let mut handles = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            let barrier = Arc::clone(&barrier);
            let lease_dir = lease_dir.clone();
            let root = root.to_path_buf();
            handles.push(thread::spawn(move || {
                barrier.wait();
                Command::new(env!("CARGO_BIN_EXE_aster"))
                    .args(["services", "ports"])
                    .current_dir(root)
                    .env("ASTER_PORT_LEASE_DIR", lease_dir)
                    .output()
                    .unwrap()
            }));
        }

        for handle in handles {
            let output = handle.join().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "round {completed} exited {:?}\nstdout: {stdout}\nstderr: {stderr}",
                output.status
            );
            assert!(
                !stdout.contains("failed to remove stale allocation manifest")
                    && !stderr.contains("failed to remove stale allocation manifest"),
                "round {completed} printed an allocation error\nstdout: {stdout}\nstderr: {stderr}"
            );
        }
        if allocation_manifest_count(&lease_dir) == 0 {
            completed += 1;
            continue;
        }
        // Another process took the port after we released it, so the manifest
        // is orphaned rather than stale. That is not this race; try again.
        if TcpStream::connect(("127.0.0.1", port)).is_ok()
            || TcpListener::bind(("0.0.0.0", port)).is_err()
        {
            let _ = fs::remove_file(&manifest);
            continue;
        }
        panic!("round {completed} left the stale manifest in place");
    }
}
