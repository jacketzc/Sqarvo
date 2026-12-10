//! 后端进程生命周期：查找可执行文件、按需启动、等待端点描述、退出清理。
//!
//! 设计取舍：
//!
//! - **只清理自己启动的后端**。若端点描述来自别处（例如用户手动启动的后端），
//!   前端退出时既不发送信号，也不删除端点文件或 socket。
//! - 协议主版本不兼容时**不启动**新后端：多一个进程无法修复版本错配，只会
//!   掩盖问题、并可能与正在运行的后端争抢 socket。此时直接进入错误状态并提示
//!   用户升级。
//! - 用实际监听状态识别崩溃残留；并发启动由后端的跨进程锁裁决。

use std::io::{self, BufRead, BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::backend::endpoint::{self, EndpointInfo, PeerPidMismatch};
use crate::backend::error::BackendError;

/// 覆盖后端可执行文件路径的环境变量。
pub const BACKEND_BIN_ENV: &str = "SQARVO_BACKEND_BIN";

/// 后端可执行文件名（package 名是 `sqarvo-backend-service`，二进制名是 `sqarvo-backend`）。
const BACKEND_BINARY_NAME: &str = "sqarvo-backend";

/// 等待端点描述文件出现的上限。
const ENDPOINT_TIMEOUT: Duration = Duration::from_secs(10);

/// 轮询端点描述文件的间隔。
const ENDPOINT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 后端确认回收 MCP 后，用于完成剩余会话和端点清理。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// 伴生进程的 50 秒 MCP 看门狗，加上启动停止与回传确认的余量。
const MCP_REAP_WAIT: Duration = Duration::from_secs(55);
const MCP_REAPED: &[u8] = b"mcp reaped\n";
/// backend-service reserves this status for IPC ownership contention.
const IPC_BUSY_EXIT: i32 = 75;

/// 握手的阶段，用于在「正在连接」界面展示进度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// 读取端点描述文件。
    ReadingEndpoint,
    /// 校验协议版本与后端进程。
    CheckingEndpoint,
    /// 启动后端进程。
    StartingBackend,
    /// 等待后端写出端点描述。
    WaitingEndpoint,
    /// 建立 gRPC 通道。
    Connecting,
    /// 调用 GetVersion 做版本核对。
    VerifyingVersion,
}

impl Stage {
    /// 展示给用户的文案（ADR 0031：#199 存量迁移）。
    ///
    /// 必须只在**显示边界**（UI 线程，`ui.rs` 的 `Event::Stage` 处理）调用：
    /// 文案来自 `l10n/startup.toml`（`startup.stage_*`，zh 与迁移前逐字节相同），
    /// 而生效语言是主线程的 thread-local——worker 线程上取会恒读成中文。
    /// worker 事件只携带枚举本身（`Event::Stage(Stage)`），不再预取文案。
    #[must_use]
    pub fn message(self) -> &'static str {
        crate::l10n::t(self.catalog_key())
    }

    /// Loading 页说明行的 catalog key（`l10n/startup.toml`）。
    #[must_use]
    pub fn catalog_key(self) -> &'static str {
        match self {
            Self::ReadingEndpoint => "startup.stage_reading_endpoint",
            Self::CheckingEndpoint => "startup.stage_checking_endpoint",
            Self::StartingBackend => "startup.stage_starting_backend",
            Self::WaitingEndpoint => "startup.stage_waiting_endpoint",
            Self::Connecting => "startup.stage_connecting",
            Self::VerifyingVersion => "startup.stage_verifying_version",
        }
    }
}

/// 后端进程管理器（每个前端实例一个）。
pub struct BackendSupervisor {
    endpoint_path: PathBuf,
    child: Option<Child>,
    mcp_reaped: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
}

impl BackendSupervisor {
    /// 创建管理器；`cancel` 置位时握手流程会尽快放弃。
    #[must_use]
    pub fn new(endpoint_path: PathBuf, cancel: Arc<AtomicBool>) -> Self {
        Self {
            endpoint_path,
            child: None,
            mcp_reaped: Arc::new(AtomicBool::new(false)),
            cancel,
        }
    }

    /// 端点描述文件路径（供界面展示）。
    #[must_use]
    pub fn endpoint_path(&self) -> &Path {
        &self.endpoint_path
    }

    /// 后端进程是否由本前端启动。
    #[must_use]
    pub fn owns_backend(&self) -> bool {
        self.child.is_some()
    }

    /// 获取可用的端点描述：复用已运行的后端，或在必要时启动自己的后端。
    ///
    /// Read and verify the existing listener before launching a child. If a
    /// concurrent launcher wins publication, reuse it without taking ownership.
    pub async fn acquire(
        &mut self,
        progress: &(dyn Fn(Stage) + Send + Sync),
    ) -> Result<EndpointInfo, BackendError> {
        progress(Stage::ReadingEndpoint);
        self.ensure_not_cancelled()?;
        if let Some(info) = self.reuse_existing(progress, ENDPOINT_TIMEOUT).await? {
            eprintln!(
                "[sqarvo-desktop] 复用已运行的后端：{}",
                info.redacted_summary()
            );
            return Ok(info);
        }

        if let Some(child) = self.child.as_mut() {
            let pid = child.id();
            if child
                .try_wait()
                .map_err(|error| BackendError::Runtime {
                    detail: format!("无法查询后端进程 {pid} 状态：{error}"),
                })?
                .is_none()
            {
                progress(Stage::WaitingEndpoint);
                return self.wait_for_endpoint().await;
            }
            self.child.take();
        }

        self.ensure_not_cancelled()?;
        // SQARVO_ENDPOINT_FILE 覆盖端点路径时，子进程必须写到同一目录，所以要同步
        // 它的 XDG_RUNTIME_DIR；不符合标准布局时直接报错，而不是白等 10 秒超时。
        let endpoint_override =
            std::env::var_os(endpoint::ENDPOINT_FILE_ENV).is_some_and(|value| !value.is_empty());
        let child_runtime_root = endpoint::child_runtime_root(&self.endpoint_path);
        if endpoint_override && child_runtime_root.is_none() {
            return Err(BackendError::EndpointInvalid {
                detail: format!(
                    "{} 需要指向 <runtime_root>/sqarvo/{}，前端才能让新启动的后端把端点写到这里",
                    endpoint::ENDPOINT_FILE_ENV,
                    endpoint::ENDPOINT_FILE_NAME,
                ),
            });
        }

        progress(Stage::StartingBackend);
        let binary = locate_binary()?;
        let mut command = Command::new(&binary);
        command.args(backend_args(std::process::id()));
        command.arg("--endpoint-file").arg(&self.endpoint_path);
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        command.env("SQARVO_BACKEND_LAUNCHER_PIPE", "1");
        if endpoint_override && let Some(root) = child_runtime_root {
            command.env("XDG_RUNTIME_DIR", root);
        }
        // 保留后端日志（stderr）以便诊断；后端自身保证不输出 token。
        let mut child = command
            .spawn()
            .map_err(|error| BackendError::BackendSpawnFailed { kind: error.kind() })?;
        let child_pid = child.id();
        self.mcp_reaped = Arc::new(AtomicBool::new(false));
        if let Some(stdout) = child.stdout.take() {
            let reaped = Arc::clone(&self.mcp_reaped);
            if let Err(error) = std::thread::Builder::new()
                .name("backend-control".into())
                .spawn(move || read_mcp_reaped(stdout, &reaped))
            {
                eprintln!("[sqarvo-desktop] 无法读取后端回收确认：{error}");
            }
        }
        eprintln!("[sqarvo-desktop] 已启动后端进程 pid={child_pid}");
        self.child = Some(child);

        progress(Stage::WaitingEndpoint);
        match self.wait_for_endpoint().await {
            Ok(info) => Ok(info),
            Err(error) => {
                // 失败时不要留下无人管理的后端进程。
                if let Err(cleanup) = self.shutdown().await {
                    eprintln!("[sqarvo-desktop] 启动失败后的清理未完成：{cleanup}");
                }
                Err(error)
            }
        }
    }

    async fn reuse_existing(
        &self,
        progress: &(dyn Fn(Stage) + Send + Sync),
        timeout: Duration,
    ) -> Result<Option<EndpointInfo>, BackendError> {
        let mismatch_error = || BackendError::EndpointInvalid {
            detail: PeerPidMismatch.to_string(),
        };

        // A new backend can bind while the old descriptor is still present.
        // After a PID mismatch, only a verified reread can authorize reuse.
        let reread = async {
            let mut waiting_for_publication = false;
            loop {
                self.ensure_not_cancelled()?;
                if let Some(info) = endpoint::read(&self.endpoint_path)? {
                    if !waiting_for_publication {
                        progress(Stage::CheckingEndpoint);
                    }
                    match info.is_listening().await {
                        Ok(true) => {
                            info.ensure_compatible()?;
                            return Ok(Some(info));
                        }
                        Ok(false) if !waiting_for_publication => return Ok(None),
                        Ok(false) => {}
                        Err(error)
                            if error.get_ref().is_some_and(|e| e.is::<PeerPidMismatch>()) =>
                        {
                            waiting_for_publication = true;
                        }
                        Err(error) => return Err(listening_error(&error)),
                    }
                } else if !waiting_for_publication {
                    return Ok(None);
                }
                tokio::time::sleep(ENDPOINT_POLL_INTERVAL).await;
            }
        };
        tokio::time::timeout(timeout, reread)
            .await
            .map_err(|_| mismatch_error())?
    }

    /// Our child must publish its own PID. After a contention exit, the winner
    /// can publish later and remains owned by its original launcher.
    async fn wait_for_endpoint(&mut self) -> Result<EndpointInfo, BackendError> {
        let deadline = Instant::now() + ENDPOINT_TIMEOUT;
        let mut last_error: Option<String> = None;

        loop {
            self.ensure_not_cancelled()?;

            if let Some(child) = self.child.as_mut() {
                let pid = child.id();
                match child.try_wait() {
                    Ok(Some(status)) => {
                        self.child.take();
                        if status.code() != Some(IPC_BUSY_EXIT) {
                            return Err(BackendError::BackendExited {
                                status: status.to_string(),
                            });
                        }
                        last_error = Some(status.to_string());
                    }
                    Ok(None) => {}
                    Err(error) => {
                        return Err(BackendError::Runtime {
                            detail: format!("无法查询后端进程 {pid} 状态：{error}"),
                        });
                    }
                }
            }

            match endpoint::read(&self.endpoint_path) {
                Ok(Some(info)) if self.child_pid().is_none_or(|pid| pid == info.pid) => {
                    match info.is_listening().await {
                        Ok(true) => {
                            info.ensure_compatible()?;
                            eprintln!("[sqarvo-desktop] 后端已就绪：{}", info.redacted_summary());
                            return Ok(info);
                        }
                        Ok(false) => {}
                        Err(error) => last_error = Some(listening_error(&error).short()),
                    }
                }
                Ok(_) => {}
                Err(error) => last_error = Some(error.short()),
            }

            if Instant::now() >= deadline {
                return Err(BackendError::EndpointTimeout {
                    waited: ENDPOINT_TIMEOUT,
                    last_error,
                });
            }
            tokio::time::sleep(ENDPOINT_POLL_INTERVAL).await;
        }
    }

    /// 关闭自己启动的后端。收到 MCP 已回收的确认后才允许强制结束后端。
    ///
    /// 后端收到 SIGTERM 后自行删除端点文件。强制回收能证明会话结束，
    /// 但端点文件可能残留。无法确认退出时保留子进程句柄供恢复流程重试。
    pub async fn shutdown(&mut self) -> Result<(), BackendError> {
        let Some(child) = self.child.as_mut() else {
            return Ok(());
        };
        let pid = child.id();
        eprintln!("[sqarvo-desktop] 向后端 {pid} 发送 SIGTERM，等待托管 MCP 回收");

        // SAFETY: 只向本进程创建且尚未回收的子进程发送 SIGTERM；子进程未回收前
        // pid 不会被系统复用，因此不会误伤其他进程。
        let signal_result = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if signal_result != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(BackendError::CleanupFailed {
                    detail: format!("向进程 {pid} 发送 SIGTERM 失败：{error}"),
                });
            }
        }

        let deadline = Instant::now() + MCP_REAP_WAIT;
        let mut cleanup_deadline = None;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    eprintln!("[sqarvo-desktop] 后端进程 {pid} 已退出（{status}）");
                    self.child.take();
                    return Ok(());
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(BackendError::CleanupFailed {
                        detail: format!("无法查询进程 {pid} 状态：{error}"),
                    });
                }
            }
            let now = Instant::now();
            if self.mcp_reaped.load(Ordering::Acquire) {
                if now >= *cleanup_deadline.get_or_insert(now + SHUTDOWN_GRACE) {
                    break;
                }
            } else if now >= deadline {
                return Err(BackendError::CleanupFailed {
                    detail: format!("未收到后端 {pid} 的 MCP 回收确认，后端继续执行清理"),
                });
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        if let Err(error) = child.kill()
            && !child.try_wait().is_ok_and(|status| status.is_some())
        {
            return Err(BackendError::CleanupFailed {
                detail: format!("无法终止进程 {pid}：{error}"),
            });
        }
        match child.wait() {
            Ok(status) => {
                eprintln!("[sqarvo-desktop] 后端 {pid} 已强制回收（{status}）；端点文件可能残留");
                self.child.take();
                Ok(())
            }
            Err(error) => Err(BackendError::CleanupFailed {
                detail: format!("无法确认进程 {pid} 已退出：{error}"),
            }),
        }
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    fn ensure_not_cancelled(&self) -> Result<(), BackendError> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(BackendError::Cancelled);
        }
        Ok(())
    }
}

impl Drop for BackendSupervisor {
    fn drop(&mut self) {
        // 保留后端自身的看门狗。即使 worker 异常退出，后端也要负责回收 MCP。
        if let Some(mut child) = self.child.take() {
            if self.mcp_reaped.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
            } else {
                // SAFETY: Child still owns this PID and has not reaped it.
                let _ = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            }
        }
    }
}

fn listening_error(error: &io::Error) -> BackendError {
    let detail = if error.get_ref().is_some_and(|e| e.is::<PeerPidMismatch>()) {
        PeerPidMismatch.to_string()
    } else {
        format!("无法核对端点监听状态：{}", error.kind())
    };
    BackendError::EndpointInvalid { detail }
}

fn read_mcp_reaped(stdout: ChildStdout, reaped: &AtomicBool) {
    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::with_capacity(MCP_REAPED.len());
    loop {
        line.clear();
        match (&mut stdout)
            .take(MCP_REAPED.len() as u64)
            .read_until(b'\n', &mut line)
        {
            Ok(0) | Err(_) => return,
            Ok(_) if line == MCP_REAPED => reaped.store(true, Ordering::Release),
            Ok(_) if !line.ends_with(b"\n") => {
                if stdout.skip_until(b'\n').is_err() {
                    return;
                }
            }
            Ok(_) => {}
        }
    }
}

/// 启动后端时追加的内部参数：父进程 pid。
///
/// 后端只有收到这个参数才设置 `PR_SET_PDEATHSIG` 并轮询 `getppid()`（#146）：
/// 这样前端被 `SIGKILL` 时后端会自行清理退出，而用户手工启动、父进程是 shell
/// 的后端不会因为 shell 退出被误杀。
#[must_use]
pub fn backend_args(parent_pid: u32) -> Vec<String> {
    vec!["--parent-pid".to_owned(), parent_pid.to_string()]
}

/// 按固定优先级查找后端可执行文件：
///
/// 1. `SQARVO_BACKEND_BIN`；
/// 2. 与前端可执行文件同目录；
/// 3. 仓库内相对路径 `backend/target/debug/sqarvo-backend`（相对可执行文件目录
///    与当前工作目录各尝试若干层上级）。
///
/// 找不到时返回配置提示。
pub fn locate_binary() -> Result<PathBuf, BackendError> {
    let mut searched = Vec::new();

    if let Some(raw) = std::env::var_os(BACKEND_BIN_ENV) {
        let candidate = PathBuf::from(&raw);
        if candidate.is_file() {
            return Ok(canonical(candidate));
        }
        // 显式指定却不可用：直接报错，避免悄悄回退到别的二进制。
        return Err(BackendError::BackendBinaryNotFound);
    }

    let exe = std::env::current_exe().ok();
    if let Some(dir) = exe.as_deref().and_then(Path::parent) {
        let candidate = dir.join(BACKEND_BINARY_NAME);
        searched.push(candidate.clone());
        if candidate.is_file() {
            return Ok(canonical(candidate));
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = exe.as_deref().and_then(Path::parent) {
        roots.push(dir.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    for root in roots {
        for depth in ["..", "../..", "../../..", "../../../.."] {
            let candidate = root
                .join(depth)
                .join("backend/target/debug")
                .join(BACKEND_BINARY_NAME);
            if searched.contains(&candidate) {
                continue;
            }
            searched.push(candidate.clone());
            if candidate.is_file() {
                return Ok(canonical(candidate));
            }
        }
    }

    Err(BackendError::BackendBinaryNotFound)
}

/// 统一成绝对路径，便于日志与错误提示阅读。
fn canonical(path: PathBuf) -> PathBuf {
    path.canonicalize().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_messages_are_chinese_and_stable() {
        assert!(Stage::ReadingEndpoint.message().contains("端点"));
        assert!(Stage::WaitingEndpoint.message().contains("10 秒"));
    }

    #[test]
    fn backend_args_request_parent_pid() {
        // 后端只认显式的 --parent-pid：参数形态变化会破坏父进程监视（#146）。
        assert_eq!(
            backend_args(4321),
            vec!["--parent-pid".to_owned(), "4321".to_owned()]
        );
    }

    #[tokio::test]
    async fn contention_reuses_winner_without_retaining_child_ownership() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let runtime = tempfile::tempdir().unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = runtime.path().join("endpoint.json");
        let socket = runtime.path().join("backend.sock");
        let winner = tokio::net::UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();

        let mut supervisor = BackendSupervisor::new(path.clone(), Arc::new(AtomicBool::new(false)));
        supervisor.child = Some(Command::new("sh").args(["-c", "exit 75"]).spawn().unwrap());
        let publish = async {
            tokio::time::sleep(ENDPOINT_POLL_INTERVAL).await;
            fs::write(
                &path,
                serde_json::json!({
                    "transport": "unix",
                    "socket_path": socket,
                    "token": "ab".repeat(32),
                    "pid": std::process::id(),
                    "protocol_version": "v1",
                    "service_version": "0.1.0",
                })
                .to_string(),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        let (_, info) = tokio::join!(publish, supervisor.wait_for_endpoint());
        assert_eq!(info.unwrap().pid, std::process::id());
        assert!(!supervisor.owns_backend());
        supervisor.shutdown().await.unwrap();
        assert!(path.is_file());
        assert!(winner.local_addr().is_ok());
    }

    fn publish_endpoint(path: &Path, socket: &Path, pid: u32) {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let pending = path.with_extension("pending");
        fs::write(
            &pending,
            serde_json::json!({
                "transport": "unix",
                "socket_path": socket,
                "pid": pid,
                "token": "ab".repeat(32),
                "protocol_version": "v1",
                "service_version": "0.1.0",
            })
            .to_string(),
        )
        .unwrap();
        fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();
        fs::rename(pending, path).unwrap();
    }

    #[tokio::test]
    async fn stale_descriptor_is_reread_after_replacement_binds() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let runtime = tempfile::tempdir().unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = runtime.path().join("endpoint.json");
        let socket = runtime.path().join("backend.sock");
        publish_endpoint(&path, &socket, u32::MAX);
        let winner = tokio::net::UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        let supervisor = BackendSupervisor::new(path.clone(), Arc::new(AtomicBool::new(false)));

        let publish = async {
            // The probe has already dialed using the stale PID when this connects.
            let (_stream, _) = tokio::time::timeout(Duration::from_secs(2), winner.accept())
                .await
                .unwrap()
                .unwrap();
            publish_endpoint(&path, &socket, std::process::id());
        };
        let (_, result) = tokio::join!(
            publish,
            supervisor.reuse_existing(&|_| {}, Duration::from_secs(2))
        );
        assert_eq!(result.unwrap().unwrap().pid, std::process::id());
        assert!(!supervisor.owns_backend());
    }

    #[tokio::test]
    async fn persistent_peer_mismatch_is_rejected_without_path_or_token() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let runtime = tempfile::tempdir().unwrap();
        fs::set_permissions(runtime.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = runtime.path().join("private-endpoint-marker.json");
        let socket = runtime.path().join("private-socket-marker.sock");
        let _winner = tokio::net::UnixListener::bind(&socket).unwrap();
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
        publish_endpoint(&path, &socket, u32::MAX);
        let supervisor = BackendSupervisor::new(path, Arc::new(AtomicBool::new(false)));
        let result = supervisor
            .reuse_existing(&|_| {}, 2 * ENDPOINT_POLL_INTERVAL)
            .await;
        let error = result.unwrap_err();
        assert!(error.to_string().contains("Unix 端点与后端进程身份不符"));
        let diagnostic = format!("{error} / {error:?} / {}", error.short());
        for marker in [
            "private-endpoint-marker",
            "private-socket-marker",
            &"ab".repeat(32),
        ] {
            assert!(!diagnostic.contains(marker));
        }
        assert!(!supervisor.owns_backend());
    }

    #[test]
    fn locate_binary_redacts_searched_paths() {
        // 用不存在的 SQARVO_BACKEND_BIN 触发错误路径；环境变量只在测试内可见。
        let key = BACKEND_BIN_ENV;
        let previous = std::env::var_os(key);
        // SAFETY: 本用例串行修改进程环境变量。
        unsafe { std::env::set_var(key, "/nonexistent/sqarvo-backend") };
        let error = locate_binary().unwrap_err();
        let message = error.to_string();
        assert!(message.contains("SQARVO_BACKEND_BIN"));
        assert!(!message.contains("/nonexistent/sqarvo-backend"));
        assert!(!format!("{error:?}").contains("/nonexistent/sqarvo-backend"));
        match previous {
            Some(value) => unsafe { std::env::set_var(key, value) },
            None => unsafe { std::env::remove_var(key) },
        }
    }
}
