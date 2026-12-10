//! Owns the child handles for managed local MCP HTTP servers.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sqarvo_common::managed_mcp::{CLEAN, FORCED, READY, STOP_LIMIT, UNKNOWN};
use sqarvo_common::{Error, ErrorCode};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{Mutex, oneshot, watch};
use tonic::Status;

use crate::error::to_status;
use crate::proto::services::v1::{McpServerConfig, McpServerStatus, mcp_server_status::State};

const HOST: &str = "127.0.0.1";
const PATH: &str = "/mcp";
const DEFAULT_PORT: u16 = 8765;
const PORT_IN_USE: &str = "mcp.http.port_in_use";
const FAILED: &str = "mcp.http.failed";
const CONTROL_LINE_LIMIT: u64 = 96;
const REAP_LIMIT: Duration = Duration::from_secs(2);
const SHUTDOWN_LIMIT: Duration =
    Duration::from_secs(STOP_LIMIT.as_secs() + REAP_LIMIT.as_secs() + 1);

#[derive(Default)]
struct Managed {
    stop: Option<oneshot::Sender<()>>,
}

struct ProcessStatus {
    public: McpServerStatus,
    reaped: bool,
}

impl ProcessStatus {
    fn new(public: McpServerStatus, reaped: bool) -> Self {
        Self { public, reaped }
    }

    fn state(&self) -> State {
        self.public.state()
    }
}

/// Configuration and supervision for the MCP process owned by this backend.
pub struct McpServerManager {
    config_file: PathBuf,
    executable: Option<PathBuf>,
    operations: Mutex<Managed>,
    credentials: Mutex<()>,
    shutdown: AtomicBool,
    status: watch::Sender<ProcessStatus>,
}

impl McpServerManager {
    /// Create a manager for the current backend deployment.
    pub fn new(config_dir: &Path) -> Arc<Self> {
        let executable = if cfg!(target_os = "linux") {
            std::env::current_exe()
                .ok()
                .map(|path| path.with_file_name("sqarvo-mcp"))
                .and_then(|path| path.canonicalize().ok())
                .filter(|path| {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        path.metadata().is_ok_and(|metadata| {
                            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                        })
                    }
                    #[cfg(not(unix))]
                    {
                        path.is_file()
                    }
                })
        } else {
            None
        };
        Arc::new(Self {
            executable,
            config_file: config_dir.join("mcp-http-port"),
            operations: Mutex::new(Managed::default()),
            credentials: Mutex::new(()),
            shutdown: AtomicBool::new(false),
            status: watch::Sender::new(ProcessStatus::new(state(State::Stopped), true)),
        })
    }

    /// Latest confirmed managed process state.
    pub fn status(&self) -> McpServerStatus {
        self.status.borrow().public.clone()
    }

    /// Read next-launch configuration.
    pub async fn config(&self) -> Result<McpServerConfig, Status> {
        let path = self.config_file.clone();
        let port = tokio::task::spawn_blocking(move || read_port(&path))
            .await
            .map_err(|_| Status::internal("The MCP HTTP configuration read task failed"))??;
        Ok(McpServerConfig {
            port: u32::from(port),
            host: HOST.into(),
            path: PATH.into(),
            authentication_required: true,
            stdio_command: self.executable.as_ref().map_or_else(String::new, |path| {
                path.to_str().unwrap_or_default().to_owned()
            }),
        })
    }

    /// Persist a valid port atomically while the managed server is stopped.
    pub async fn update(&self, port: u32) -> Result<McpServerConfig, Status> {
        let port = u16::try_from(port)
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| {
                Status::invalid_argument("The MCP HTTP port must be between 1 and 65535")
            })?;
        let _operation = self.operations.lock().await;
        if self.shutdown.load(Ordering::Acquire) || in_progress(self.status().state()) {
            return Err(Status::failed_precondition(
                "Stop the MCP HTTP server first",
            ));
        }
        let file = self.config_file.clone();
        tokio::task::spawn_blocking(move || write_port(&file, port))
            .await
            .map_err(|_| Status::internal("The MCP HTTP configuration write task failed"))?
            .map_err(|_| Status::internal("Failed to save the MCP HTTP port"))?;
        self.config().await
    }

    /// Request a supervised start. The status changes to Running only on child readiness.
    pub async fn start(&self) -> Result<McpServerStatus, Status> {
        let mut operation = self.operations.lock().await;
        if self.shutdown.load(Ordering::Acquire) {
            return Err(Status::failed_precondition("Backend is shutting down"));
        }
        {
            let current = self.status.borrow();
            if in_progress(current.state()) {
                return Ok(current.public.clone());
            }
            if !current.reaped {
                return Err(mcp_error(
                    UNKNOWN,
                    "The previous MCP companion could not be confirmed reaped",
                ));
            }
        }
        let config = self.config().await?;
        if self.shutdown.load(Ordering::Acquire) {
            return Err(Status::failed_precondition("Backend is shutting down"));
        }
        let executable = self.executable()?;
        let child = Command::new(executable)
            .args([
                "serve",
                "--transport",
                "http",
                "--port",
                &config.port.to_string(),
                "--managed",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| {
                self.status
                    .send_replace(ProcessStatus::new(failed(FAILED), true));
                mcp_error(FAILED, "Failed to start the MCP companion process")
            })?;
        let (stop, stop_request) = oneshot::channel();
        operation.stop = Some(stop);
        let starting = state(State::Starting);
        self.status
            .send_replace(ProcessStatus::new(starting.clone(), false));
        tokio::spawn(supervise(
            child,
            stop_request,
            self.status.clone(),
            config.port,
        ));
        Ok(starting)
    }

    /// Request a stop for the owned child only.
    pub async fn stop(&self) -> Result<McpServerStatus, Status> {
        let mut operation = self.operations.lock().await;
        let current = self.status();
        match current.state() {
            State::Starting | State::Running => {
                // Serialize the replacement with the supervisor's readiness transition.
                self.status.send_if_modified(|status| {
                    if matches!(status.state(), State::Starting | State::Running) {
                        status.public = state(State::Stopping);
                        true
                    } else {
                        false
                    }
                });
                if let Some(stop) = operation.stop.take() {
                    let _ = stop.send(());
                }
                Ok(self.status())
            }
            State::Failed if current.error_code == PORT_IN_USE => Err(mcp_error(
                "mcp.http.external_listener",
                "An external process is using this port and cannot be stopped by this backend",
            )),
            _ => Ok(current),
        }
    }

    /// Revoke or replace the keyring credential through the installed companion.
    pub async fn auth(&self, rotate: bool) -> Result<(), Status> {
        let _credentials = self.credentials.lock().await;
        if self.shutdown.load(Ordering::Acquire) {
            return Err(Status::failed_precondition("Backend is shutting down"));
        }
        let child = Command::new(self.executable()?)
            .args(["http-auth", if rotate { "rotate" } else { "revoke" }])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| mcp_error(FAILED, "Failed to start the MCP companion process"))?;
        let result = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await;
        match result {
            Ok(Ok(output)) if output.status.success() => Ok(()),
            _ => Err(mcp_error(
                "credential.unavailable",
                "Failed to update the HTTP credential. Check the system keyring",
            )),
        }
    }

    /// Prevent subsequent starts and confirm the owned child has been reaped.
    pub async fn shutdown(&self) -> bool {
        self.shutdown_with_limit(SHUTDOWN_LIMIT).await
    }

    async fn shutdown_with_limit(&self, limit: Duration) -> bool {
        self.shutdown.store(true, Ordering::Release);
        let mut status = self.status.subscribe();
        if let Ok(reaped) = tokio::time::timeout(limit, async {
            let _ = self.stop().await;
            status
                .wait_for(|status| !in_progress(status.state()))
                .await
                .is_ok_and(|status| status.reaped)
        })
        .await
        {
            return reaped;
        }

        self.status.send_if_modified(|status| {
            if in_progress(status.state()) {
                status.public = failed(UNKNOWN);
                true
            } else {
                false
            }
        });
        false
    }

    fn executable(&self) -> Result<&Path, Status> {
        self.executable.as_deref().ok_or_else(|| {
            mcp_error(
                "mcp.http.binary_unavailable",
                "The sqarvo-mcp executable was not found",
            )
        })
    }
}

async fn supervise(
    mut child: Child,
    mut stop: oneshot::Receiver<()>,
    status: watch::Sender<ProcessStatus>,
    port: u32,
) {
    // Child::wait closes the stdin still attached to Child. Own the control pipe
    // separately so waiting for unexpected exit does not request a normal stop.
    let stdin = child.stdin.take();
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        let terminal = kill_child(&mut child).await;
        status.send_replace(startup_failure(FAILED, terminal.reaped));
        return;
    };
    let mut startup = Vec::new();
    let mut stdout = BufReader::new(stdout);
    let ready = tokio::select! {
        biased;
        _ = &mut stop => {
            drop(stdin);
            let terminal = stop_child(child, stdout, startup, false, STOP_LIMIT).await;
            status.send_replace(terminal);
            return;
        }
        result = tokio::time::timeout(
            Duration::from_secs(8),
            async { (&mut stdout).take(CONTROL_LINE_LIMIT).read_until(b'\n', &mut startup).await },
        ) => {
            matches!(result, Ok(Ok(_))) && control_line(&startup, READY)
        }
    };
    if !ready {
        drop(stdin);
        let terminal = kill_child(&mut child).await;
        let error = match startup.as_slice() {
            b"error mcp.http.port_in_use\n" => PORT_IN_USE,
            b"error credential.unavailable\n" | b"error credential.not_found\n" => {
                "credential.unavailable"
            }
            _ => FAILED,
        };
        status.send_replace(startup_failure(error, terminal.reaped));
        return;
    }
    status.send_if_modified(|status| {
        if status.state() == State::Starting {
            status.public = McpServerStatus {
                state: State::Running as i32,
                url: format!("http://{HOST}:{port}{PATH}"),
                error_code: String::new(),
            };
            true
        } else {
            false
        }
    });
    tokio::select! {
        biased;
        _ = &mut stop => {
            drop(stdin);
            let terminal = stop_child(child, stdout, Vec::new(), true, STOP_LIMIT).await;
            status.send_replace(terminal);
        }
        exit = child.wait() => {
            let mut report = Vec::new();
            let reported = tokio::time::timeout(
                Duration::from_secs(1),
                stdout.take(CONTROL_LINE_LIMIT).read_to_end(&mut report),
            ).await.is_ok_and(|result| result.is_ok());
            let terminal = if reported && exit.as_ref().is_ok_and(std::process::ExitStatus::success) {
                stop_report(&report, true)
            } else {
                failed(UNKNOWN)
            };
            status.send_replace(ProcessStatus::new(terminal, exit.is_ok()));
        }
    }
}

fn startup_failure(code: &str, reaped: bool) -> ProcessStatus {
    ProcessStatus::new(failed(if reaped { code } else { UNKNOWN }), reaped)
}

fn control_line(line: &[u8], message: &str) -> bool {
    line.strip_suffix(b"\n") == Some(message.as_bytes())
}

fn stop_report(report: &[u8], ready: bool) -> McpServerStatus {
    let mut lines = report.split_inclusive(|byte| *byte == b'\n');
    let mut terminal = lines.next();
    if !ready && terminal.is_some_and(|line| control_line(line, READY)) {
        terminal = lines.next();
    }
    if terminal.is_some_and(|line| control_line(line, CLEAN)) && lines.next().is_none() {
        state(State::Stopped)
    } else {
        failed(UNKNOWN)
    }
}

async fn stop_child(
    mut child: Child,
    mut stdout: BufReader<ChildStdout>,
    mut report: Vec<u8>,
    ready: bool,
    limit: Duration,
) -> ProcessStatus {
    let result = tokio::time::timeout(limit, async {
        // Read the bounded report as the child exits. A readiness line may still be
        // in the pipe (or partially read) if Stop raced startup.
        let mut reader = (&mut stdout).take(CONTROL_LINE_LIMIT * 2);
        tokio::join!(child.wait(), reader.read_to_end(&mut report))
    })
    .await;
    if let Ok((Ok(exit), read)) = result {
        return ProcessStatus::new(
            if read.is_ok() && exit.success() {
                stop_report(&report, ready)
            } else {
                failed(UNKNOWN)
            },
            true,
        );
    }

    kill_child(&mut child).await
}

async fn kill_child(child: &mut Child) -> ProcessStatus {
    // The child may have exited at the watchdog deadline.
    if matches!(child.try_wait(), Ok(Some(_))) {
        return ProcessStatus::new(failed(UNKNOWN), true);
    }
    let signal = child.start_kill();
    reap_after_signal(signal, child.wait(), REAP_LIMIT).await
}

async fn reap_after_signal(
    signal: io::Result<()>,
    wait: impl Future<Output = io::Result<ExitStatus>>,
    limit: Duration,
) -> ProcessStatus {
    let Ok(Ok(exit)) = tokio::time::timeout(limit, wait).await else {
        // Drop hands the child to Tokio's reaper. Keep the restart guard closed
        // because neither signal delivery nor a wait error proves process exit.
        return ProcessStatus::new(failed(UNKNOWN), false);
    };
    #[cfg(unix)]
    let killed = {
        use std::os::unix::process::ExitStatusExt;
        exit.signal() == Some(9)
    };
    #[cfg(not(unix))]
    let killed = !exit.success();
    let code = if signal.is_ok() && killed {
        FORCED
    } else {
        UNKNOWN
    };
    ProcessStatus::new(failed(code), true)
}

fn mcp_error(code: &'static str, message: &'static str) -> Status {
    to_status(Error::failed_precondition(
        ErrorCode::from_static(code),
        message,
    ))
}

fn state(state: State) -> McpServerStatus {
    McpServerStatus {
        state: state as i32,
        ..Default::default()
    }
}

fn failed(code: &str) -> McpServerStatus {
    McpServerStatus {
        error_code: code.into(),
        ..state(State::Failed)
    }
}

fn in_progress(state: State) -> bool {
    matches!(state, State::Starting | State::Running | State::Stopping)
}

fn read_port(path: &Path) -> Result<u16, Status> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(DEFAULT_PORT),
        Err(_) => return Err(Status::internal("Failed to read the MCP HTTP port")),
    };
    let mut text = String::new();
    file.take(16)
        .read_to_string(&mut text)
        .map_err(|_| Status::internal("Failed to read the MCP HTTP port"))?;
    text.trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| Status::failed_precondition("Invalid MCP HTTP port configuration"))
}

fn write_port(path: &Path, port: u16) -> std::io::Result<()> {
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(file, "{port}")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    // Serialize script creation and spawn so forked fixtures never inherit a
    // still-open writer for another fixture's executable.
    static FIXTURES: Mutex<()> = Mutex::const_new(());

    async fn fixture(
        script_body: &str,
    ) -> (
        tokio::sync::MutexGuard<'static, ()>,
        tempfile::TempDir,
        Arc<McpServerManager>,
    ) {
        let guard = FIXTURES.lock().await;
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("mcp-fixture");
        std::fs::write(&script, format!("#!/bin/sh\n{script_body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut manager = McpServerManager::new(folder.path());
        Arc::get_mut(&mut manager).unwrap().executable = Some(script);
        (guard, folder, manager)
    }

    async fn wait_for(status: &mut watch::Receiver<ProcessStatus>, expected: State) {
        tokio::time::timeout(
            Duration::from_secs(8),
            status.wait_for(|s| s.state() == expected),
        )
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn waiting_for_an_owned_child_does_not_close_its_control_pipe() {
        let (_guard, _folder, manager) =
            fixture("printf 'ready\\n'\nread -r ignored || true\nprintf 'stopped clean\\n'").await;
        assert_eq!(
            manager.config().await.unwrap().port,
            u32::from(DEFAULT_PORT)
        );
        assert!(manager.update(0).await.is_err());
        assert_eq!(manager.update(18765).await.unwrap().port, 18765);
        let mut status = manager.status.subscribe();
        assert_eq!(manager.start().await.unwrap().state(), State::Starting);
        wait_for(&mut status, State::Running).await;
        assert_eq!(manager.start().await.unwrap().state(), State::Running);
        assert!(manager.update(18766).await.is_err());
        assert!(
            tokio::time::timeout(
                Duration::from_millis(150),
                status.wait_for(|s| s.state() == State::Failed)
            )
            .await
            .is_err()
        );
        assert!(manager.shutdown().await);
        assert_eq!(manager.status().state(), State::Stopped);
        assert!(manager.start().await.is_err());
    }

    #[tokio::test]
    async fn slow_child_keeps_stopping_until_cleanup_and_successful_exit() {
        let (_guard, _folder, manager) = fixture(
            "printf 'ready\\n'\nread -r ignored || true\nsleep 4.5\nprintf 'stopped clean\\n'",
        )
        .await;
        let mut status = manager.status.subscribe();
        manager.start().await.unwrap();
        wait_for(&mut status, State::Running).await;
        assert_eq!(manager.stop().await.unwrap().state(), State::Stopping);
        assert!(
            tokio::time::timeout(
                Duration::from_millis(4200),
                status.wait_for(|s| s.state() != State::Stopping),
            )
            .await
            .is_err()
        );
        assert_eq!(manager.start().await.unwrap().state(), State::Stopping);
        wait_for(&mut status, State::Stopped).await;
    }

    #[tokio::test]
    async fn requested_stop_requires_both_clean_report_and_successful_exit() {
        for result in [
            "exit 0",
            "printf 'error mcp.http.stop_unknown\\n'; exit 1",
            "printf 'stopped clean\\n'; exit 1",
            "printf 'stopped clean\\ntrailing data\\n'",
        ] {
            let (_guard, _folder, manager) = fixture(&format!(
                "printf 'ready\\n'\nread -r ignored || true\n{result}"
            ))
            .await;
            let mut status = manager.status.subscribe();
            manager.start().await.unwrap();
            wait_for(&mut status, State::Running).await;
            manager.stop().await.unwrap();
            wait_for(&mut status, State::Failed).await;
            assert_eq!(manager.status().error_code, UNKNOWN);
        }
    }

    #[tokio::test]
    async fn startup_stop_accepts_readiness_racing_the_stop() {
        let (_guard, _folder, manager) =
            fixture("printf 'rea'\nread -r ignored || true\nprintf 'dy\\nstopped clean\\n'").await;
        let mut status = manager.status.subscribe();
        manager.start().await.unwrap();
        manager.stop().await.unwrap();
        wait_for(&mut status, State::Stopped).await;
    }

    #[tokio::test]
    async fn spontaneous_exit_after_readiness_has_unknown_outcome() {
        let (_guard, _folder, manager) = fixture("printf 'ready\\n'; exit 3").await;
        let mut status = manager.status.subscribe();
        manager.start().await.unwrap();
        wait_for(&mut status, State::Failed).await;
        assert_eq!(manager.status().error_code, UNKNOWN);
    }

    #[tokio::test]
    async fn direct_sigterm_counts_as_clean_only_with_a_successful_report() {
        let (guard, folder, manager) = fixture(
            "trap \"printf 'stopped clean\\n'; exit 0\" TERM\nprintf '%s\\n' \"$$\" > \"$0.pid\"\nprintf 'ready\\n'\nwhile :; do sleep 0.05; done",
        ).await;
        let mut status = manager.status.subscribe();
        manager.start().await.unwrap();
        wait_for(&mut status, State::Running).await;
        let pid = std::fs::read_to_string(folder.path().join("mcp-fixture.pid")).unwrap();
        assert!(
            Command::new("/bin/kill")
                .args(["-TERM", pid.trim()])
                .status()
                .await
                .unwrap()
                .success()
        );
        wait_for(&mut status, State::Stopped).await;
        assert!(manager.shutdown().await);
        drop(guard);
    }

    #[tokio::test]
    async fn stop_watchdog_reports_forced_even_after_a_clean_report() {
        let _guard = FIXTURES.lock().await;
        let mut child = Command::new("/bin/sh")
            .args(["-c", "printf 'stopped clean\\n'; exec sleep 60"])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let result = stop_child(child, stdout, Vec::new(), true, Duration::from_millis(150)).await;
        assert!(result.reaped);
        assert_eq!(result.state(), State::Failed);
        assert_eq!(result.public.error_code, FORCED);
    }

    #[tokio::test]
    async fn watchdog_bounds_reap_with_a_rejected_or_undelivered_signal() {
        for signal in [
            Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            Ok(()),
        ] {
            let terminal = tokio::time::timeout(
                Duration::from_secs(1),
                reap_after_signal(signal, std::future::pending(), Duration::from_millis(25)),
            )
            .await
            .expect("post-watchdog reap must be bounded");
            assert_eq!(terminal.state(), State::Failed);
            assert_eq!(terminal.public.error_code, UNKNOWN);
            assert!(!terminal.reaped);
        }
    }

    #[tokio::test]
    async fn unconfirmed_reap_blocks_restart_and_repeated_shutdown_acknowledgements() {
        let folder = tempfile::tempdir().unwrap();
        let manager = McpServerManager::new(folder.path());
        let terminal = reap_after_signal(
            Ok(()),
            std::future::ready(Err(io::Error::other("injected wait failure"))),
            REAP_LIMIT,
        )
        .await;
        assert_eq!(terminal.public.error_code, UNKNOWN);
        assert!(!terminal.reaped);
        manager.status.send_replace(terminal);

        let blocked = manager.start().await.unwrap_err();
        assert_eq!(
            blocked.metadata().get("sqarvo-error-code").unwrap(),
            UNKNOWN
        );
        assert!(!manager.shutdown().await);
        assert!(!manager.shutdown().await);
        assert_eq!(manager.status().error_code, UNKNOWN);
    }

    #[tokio::test]
    async fn failed_signal_can_still_confirm_a_concurrent_exit() {
        use std::os::unix::process::ExitStatusExt;

        let terminal = reap_after_signal(
            Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            std::future::ready(Ok(ExitStatus::from_raw(0))),
            REAP_LIMIT,
        )
        .await;
        assert_eq!(terminal.public.error_code, UNKNOWN);
        assert!(terminal.reaped);
    }

    #[tokio::test]
    async fn shutdown_without_a_supervisor_result_is_bounded_and_unconfirmed() {
        let folder = tempfile::tempdir().unwrap();
        let manager = McpServerManager::new(folder.path());
        let (stop, requested) = oneshot::channel();
        manager.operations.lock().await.stop = Some(stop);
        manager
            .status
            .send_replace(ProcessStatus::new(state(State::Running), false));

        let reaped = tokio::time::timeout(
            Duration::from_secs(1),
            manager.shutdown_with_limit(Duration::from_millis(25)),
        )
        .await
        .expect("shutdown must be bounded even without a supervisor result");
        assert!(!reaped);
        assert!(requested.await.is_ok());
        assert_eq!(manager.status().error_code, UNKNOWN);
        assert!(!manager.shutdown().await);
    }
}
