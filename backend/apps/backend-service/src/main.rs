//! Sqarvo 后端服务进程入口。
//!
//! 职责：
//!
//! 1. 解析本地目录与命令行参数；
//! 2. 构建驱动注册表、会话管理器与查询登记表；
//! 3. 绑定本地 IPC（Unix socket 或回环 TCP），生成会话 token；
//! 4. 写入端点描述文件（0600），启动 gRPC 服务；
//! 5. 收到 SIGINT/SIGTERM、或父进程（前端）消失后退出并清理。
//!
//! 安全约束：日志中绝不输出 token 原文；正常退出时删除 socket 与端点文件。
//!
//! # 退出与清理（三平台）
//!
//! Ctrl-C、Unix `SIGTERM`（Linux 上也可能来自 `PR_SET_PDEATHSIG`）、父进程消失和 Windows 启动方事件
//! 触发路径都汇入 [`shutdown_signal`]。停止监听时释放 Unix socket，关闭会话之后
//! 释放本进程发布的端点文件。两条路径都在各自的所有权锁内核对文件身份。
//!
//! **Windows 上没有可捕获的 `SIGTERM`**：前端如果直接用 `TerminateProcess` 结束后端，
//! 进程不会执行这里的任何清理代码——会话不会优雅关闭，端点文件会残留。这是 Win32 的
//! 语义（没有等价于 `SIGTERM` 的、可被所有进程处理的终止通知），不是本模块的缺陷：
//!
//! - 「前端退出后不留孤儿后端」由前端负责（创建 Job Object 并设置
//!   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，把后端放进该 Job）；
//! - 被 `TerminateProcess` 之后残留的端点文件也由前端删除，或由前端凭文件中的 pid
//!   判活后当作残留忽略；
//! - 后端保证的是：只要它还在运行且收到了可捕获的退出信号（Ctrl-C、父进程消失、启动方事件），
//!   就一定走同一条清理路径。详见 `docs/decisions/0002-local-ipc-transport.md` 附记。
//!
//! # 端点描述文件路径
//!
//! 路径来源按优先级排列：显式 `--endpoint-file`、环境变量 `SQARVO_ENDPOINT_FILE`
//! （Unix 兼容口径）、默认运行时目录。Windows 没有 `XDG_RUNTIME_DIR`，前端应始终
//! 显式传 `--endpoint-file`，让「后端写哪儿」和「前端读哪儿」来自同一个参数，
//! 而不是依赖两套约定恰好一致。

#[cfg(windows)]
mod shutdown_event;

use std::ffi::OsString;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, error::ErrorKind as CliErrorKind};
use sqarvo_common::{BUILD_INFO, BUILD_VERSION, Error, ErrorCategory, ErrorCode, Result};
use sqarvo_connection::SessionManager;
use sqarvo_drivers::DriverRegistry;
use sqarvo_local_store::endpoint::EndpointPublication;
use sqarvo_local_store::{
    AppPaths, AuthToken, EndpointInfo, ProfileStore, TransportKind, UnavailableCredentialStore,
    open_default_credential_store,
};
use sqarvo_query_engine::{QueryLimits, QueryRegistry};
use sqarvo_rpc_server::services::mcp_server::McpServerManager;
use sqarvo_rpc_server::{LocalListener, PROTOCOL_VERSION, Services, serve};
use time::OffsetDateTime;
use tracing_subscriber::EnvFilter;

/// 端点描述文件路径的兼容环境变量。
///
/// Linux 前端历史上用它（配合 `XDG_RUNTIME_DIR`）覆盖端点位置，因此保留；
/// 新代码（尤其 Windows 前端）应当传显式的 `--endpoint-file`。
const ENDPOINT_FILE_ENV: &str = "SQARVO_ENDPOINT_FILE";
const LAUNCHER_PIPE_ENV: &str = "SQARVO_BACKEND_LAUNCHER_PIPE";
const MCP_REAPED: &str = "mcp reaped";
/// Lets the Linux launcher wait for the process that won startup.
const IPC_BUSY_EXIT: u8 = 75;

#[derive(Parser)]
#[command(
    name = "sqarvo-backend",
    version = BUILD_VERSION,
    about = "Sqarvo database client backend service (local IPC)"
)]
struct Cli {
    /// Unix domain socket path. Defaults to the user runtime directory.
    #[arg(long, value_name = "PATH")]
    socket: Option<PathBuf>,

    /// Endpoint descriptor path. Takes precedence over `SQARVO_ENDPOINT_FILE` and the default runtime directory.
    ///
    /// Pass an absolute path from the frontend, especially on Windows, where `XDG_RUNTIME_DIR` is unavailable.
    #[arg(long, value_name = "PATH")]
    endpoint_file: Option<PathBuf>,

    /// Development only. Listen on a loopback TCP address such as 127.0.0.1:0.
    #[arg(long, value_name = "ADDR")]
    listen: Option<SocketAddr>,

    /// Log filter, for example `info,sqarvo_rpc_server=debug`.
    #[arg(
        long,
        env = "SQARVO_LOG",
        default_value = "info",
        value_name = "FILTER"
    )]
    log_filter: String,

    /// 内部参数（不出现在 --help）：启动本进程的前端 pid。
    ///
    /// 只有显式给出时才监视父进程：手工启动的后端父进程可能是 shell，
    /// 无条件设置 `PR_SET_PDEATHSIG` 会被误杀。
    #[arg(long, value_name = "PID", hide = true)]
    parent_pid: Option<u32>,

    #[cfg(windows)]
    #[arg(long, hide = true, requires = "parent_pid", value_parser = parse_shutdown_event)]
    shutdown_event: Option<usize>,
}

#[cfg(windows)]
fn parse_shutdown_event(text: &str) -> std::result::Result<usize, &'static str> {
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("Expected an unsigned decimal shutdown event handle");
    }
    text.parse()
        .map_err(|_| "Expected an unsigned decimal shutdown event handle")
}

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os()
        .skip(1)
        .eq([OsString::from("--build-info")])
    {
        println!("{BUILD_INFO}");
        return ExitCode::SUCCESS;
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                CliErrorKind::DisplayHelp | CliErrorKind::DisplayVersion
            ) =>
        {
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!(
                "Invalid backend command line ({:?}). Use --help for usage.",
                error.kind()
            );
            return ExitCode::from(2);
        }
    };
    init_tracing(&cli.log_filter);

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Display 只包含安全文案与稳定错误码，不含凭据与堆栈。
            tracing::error!(code = %error.code(), %error, "Backend exiting");
            if error.code() == ErrorCode::TRANSPORT_FAILED
                && error.category() == ErrorCategory::AlreadyExists
            {
                return ExitCode::from(IPC_BUSY_EXIT);
            }
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    #[cfg(windows)]
    let mut shutdown_event = cli.shutdown_event.map(open_shutdown_event).transpose()?;
    // 先注册 SIGTERM 处理器，再设置 PR_SET_PDEATHSIG：反过来会留下一个窗口期，
    // 父进程在这段时间退出时 SIGTERM 走默认处置（立刻终止），来不及清理。
    let signals = Signals::register();
    let parent = sqarvo_parent_watch::install(cli.parent_pid).map_err(|error| {
        // 参数错误的分类与文案由调用方决定：crate 只管判活，不认识项目错误码。
        Error::invalid_argument(ErrorCode::CONFIG_INVALID, error.to_string())
    })?;
    if let sqarvo_parent_watch::Installed::ParentGone(pid) = parent {
        // 还没有创建目录、绑定 socket 或写端点文件：直接退出即可。
        tracing::warn!(parent_pid = pid, "The parent process is gone. Exiting");
        return Ok(());
    }

    #[cfg(windows)]
    if let Some(event) = &mut shutdown_event {
        match event.is_signaled() {
            Some(true) => return Ok(()),
            Some(false) => {}
            None => return Err(Error::internal("Cannot observe launcher shutdown event")),
        }
    }
    let paths = AppPaths::discover()?;
    let (mut publication, listener) =
        prepare_local_ipc(&paths, cli.endpoint_file, cli.listen, cli.socket.as_deref())?;

    #[cfg(feature = "odbc18")]
    let registry = Arc::new(DriverRegistry::with_odbc18());
    #[cfg(not(feature = "odbc18"))]
    let registry = Arc::new(DriverRegistry::with_builtin_drivers());
    if registry.is_empty() {
        tracing::warn!(
            "This version has no built-in database drivers. Connection requests will return driver.not_found"
        );
    }
    // 凭据存储：Linux 上是 Secret Service（D-Bus），Windows 上是 Credential Manager
    // （advapi32 的 CredWrite/CredRead/CredDelete）。装配过程可能连接会话总线、读取
    // 当前用户 SID 或探测凭据库，属于阻塞调用，放进阻塞池以免占住运行时 worker（ADR 0014）。
    // 失败不会 panic：退回「不可用」实现，凭据相关操作如实报 credential.unavailable；
    // 日志只记实现名与错误码，不记凭据。
    let credentials = match tokio::task::spawn_blocking(open_default_credential_store).await {
        Ok(store) => store,
        Err(join_error) => {
            tracing::error!(%join_error, "The credential store initialization task ended unexpectedly. Falling back to an unavailable credential store");
            Arc::new(UnavailableCredentialStore)
        }
    };
    tracing::info!(
        implementation = credentials.implementation(),
        "Credential storage initialized. Credential operations report errors if the store is unavailable, with no plaintext fallback"
    );

    let sessions = Arc::new(SessionManager::with_credential_store(
        Arc::clone(&registry),
        Arc::clone(&credentials),
    ));
    let queries = Arc::new(QueryRegistry::new(QueryLimits::default()));
    // 同一份凭据存储同时注入会话管理与 CredentialService：写入的密码必须能被
    // 连接路径读到（ADR 0015 / 0016）。
    let mut services = Services::new(
        Arc::clone(&sessions),
        Arc::clone(&registry),
        queries,
        credentials,
    )
    .with_profile_store(ProfileStore::new(&paths))
    .with_schema_storage(&paths);
    let mcp = McpServerManager::new(paths.config_dir());
    services.system.set_mcp_manager(Arc::clone(&mcp));
    if let Err(status) = services.profile.initialize().await {
        tracing::warn!(code = ?status.code(), "Shared connection profile migration failed. The profile service will return an error until a retry succeeds");
    }

    let token = AuthToken::generate();
    let endpoint = build_endpoint_info(&listener, &token);
    publication.publish(&endpoint)?;

    tracing::info!(
        transport = ?endpoint.transport,
        pid = std::process::id(),
        "Backend started"
    );
    drop(endpoint);

    let (stop_grpc, grpc_shutdown) = tokio::sync::oneshot::channel();
    let grpc = serve(listener, token, services, async move {
        let _ = grpc_shutdown.await;
    });
    tokio::pin!(grpc);

    let reap_mcp = reap_managed_mcp(&mcp, cli.parent_pid.is_some());
    let (result, mcp_clean) = tokio::select! {
        result = &mut grpc => (result, reap_mcp.await),
        reason = shutdown_signal(
            signals,
            parent,
            #[cfg(windows)]
            shutdown_event,
        ) => {
            reason.log();
            let _ = stop_grpc.send(());
            // gRPC requests can still be draining. Start MCP cleanup on the
            // same signal, and acknowledge reaping before desktop session cleanup.
            tokio::join!(grpc, reap_mcp)
        }
    };
    sessions.close_all().await;
    drop(publication);
    result?;
    // Only the Windows event launcher uses process success as a cleanup receipt.
    #[cfg(windows)]
    if cli.shutdown_event.is_some() {
        confirm_shutdown(mcp_clean, sessions.cleanup_failure_count())?;
    }
    #[cfg(not(windows))]
    let _ = mcp_clean;
    Ok(())
}

#[cfg(windows)]
fn open_shutdown_event(value: usize) -> Result<shutdown_event::ShutdownEvent> {
    shutdown_event::ShutdownEvent::open(value).ok_or_else(|| {
        Error::invalid_argument(ErrorCode::CONFIG_INVALID, "Invalid shutdown event handle")
    })
}

#[cfg(windows)]
fn confirm_shutdown(mcp_clean: bool, cleanup_failures: u64) -> Result<()> {
    if !mcp_clean || cleanup_failures != 0 {
        return Err(Error::internal("Companion cleanup was not confirmed"));
    }
    Ok(())
}

/// Acquire publication ownership and bind the listener in startup order.
fn prepare_local_ipc(
    paths: &AppPaths,
    endpoint_file: Option<PathBuf>,
    listen: Option<SocketAddr>,
    socket: Option<&Path>,
) -> Result<(EndpointPublication, LocalListener)> {
    let endpoint_path = resolve_endpoint_path(
        endpoint_file,
        std::env::var_os(ENDPOINT_FILE_ENV),
        paths.endpoint_file(),
    );

    let publication = EndpointPublication::acquire(&endpoint_path)?;
    if let Some(previous) = publication.previous()?
        && endpoint_still_listening(&previous)?
    {
        return Err(Error::new(
            ErrorCode::TRANSPORT_FAILED,
            ErrorCategory::AlreadyExists,
            "The existing IPC endpoint is still accepting connections",
        ));
    }

    let listener = match (listen, socket) {
        (Some(addr), _) => LocalListener::bind_tcp(addr)?,
        (None, Some(path)) => bind_socket(path)?,
        (None, None) => default_listener(paths)?,
    };
    paths.ensure_dirs()?;
    Ok((publication, listener))
}

async fn reap_managed_mcp(mcp: &McpServerManager, launched: bool) -> bool {
    if !mcp.shutdown().await {
        tracing::error!("Could not confirm that the managed MCP companion was reaped");
        return false;
    }
    let status = mcp.status();
    let unconfirmed = matches!(
        status.error_code.as_str(),
        sqarvo_common::managed_mcp::FORCED | sqarvo_common::managed_mcp::UNKNOWN
    );
    if unconfirmed {
        tracing::warn!(code = %status.error_code, "Managed MCP stop was not confirmed clean");
    }
    if launched && std::env::var_os(LAUNCHER_PIPE_ENV).is_some() {
        let _ = writeln!(std::io::stdout().lock(), "{MCP_REAPED}");
    }
    !unconfirmed
}

/// 端点描述文件路径：显式参数 > 环境变量 > 默认推导。
///
/// 空的环境变量按「未设置」处理：`SQARVO_ENDPOINT_FILE=` 这种写法应当退回默认值，
/// 而不是让后端把路径变成空字符串后报错。
fn resolve_endpoint_path(
    explicit: Option<PathBuf>,
    env: Option<OsString>,
    default: PathBuf,
) -> PathBuf {
    explicit
        .or_else(|| env.filter(|value| !value.is_empty()).map(PathBuf::from))
        .unwrap_or(default)
}

fn build_endpoint_info(listener: &LocalListener, token: &AuthToken) -> EndpointInfo {
    let tcp_addr = listener.tcp_addr();
    EndpointInfo {
        transport: listener.transport(),
        socket_path: listener
            .socket_path()
            .map(|path| path.display().to_string()),
        host: tcp_addr.map(|addr| addr.ip().to_string()),
        port: tcp_addr.map(|addr| addr.port()),
        token: token.expose().to_owned(),
        pid: std::process::id(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        service_version: BUILD_VERSION.to_owned(),
        created_at: OffsetDateTime::now_utc(),
    }
}

/// 默认监听方式：Unix 平台使用域套接字，其他平台使用回环 TCP。
fn default_listener(paths: &AppPaths) -> Result<LocalListener> {
    #[cfg(unix)]
    {
        LocalListener::bind_unix(paths.socket_path())
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        LocalListener::bind_tcp(SocketAddr::from(([127, 0, 0, 1], 0)))
    }
}

fn bind_socket(path: &Path) -> Result<LocalListener> {
    #[cfg(unix)]
    {
        LocalListener::bind_unix(path)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(sqarvo_common::Error::unsupported(
            sqarvo_common::ErrorCode::TRANSPORT_FAILED,
            "This platform uses loopback TCP and does not support --socket",
        ))
    }
}

/// Preserve a live descriptor from a companion predating the lock protocol.
fn endpoint_still_listening(endpoint: &EndpointInfo) -> Result<bool> {
    let invalid = || {
        Error::invalid_argument(
            ErrorCode::CONFIG_INVALID,
            "Invalid existing IPC endpoint address",
        )
    };
    match endpoint.transport {
        #[cfg(unix)]
        TransportKind::Unix => {
            let path = endpoint
                .socket_path
                .as_deref()
                .map(Path::new)
                .filter(|path| path.is_absolute())
                .ok_or_else(invalid)?;
            sqarvo_rpc_server::transport::unix_listener_present(path)
        }
        #[cfg(not(unix))]
        TransportKind::Unix => Err(invalid()),
        TransportKind::Tcp => {
            let ip = endpoint
                .host
                .as_deref()
                .and_then(|host| host.parse::<IpAddr>().ok())
                .filter(IpAddr::is_loopback)
                .ok_or_else(invalid)?;
            let port = endpoint.port.filter(|port| *port > 0).ok_or_else(invalid)?;
            // On Windows loopback a closed port can take over two seconds to
            // return ConnectionRefused. A timeout is never proof of absence.
            let timeout = if cfg!(windows) {
                Duration::from_secs(5)
            } else {
                Duration::from_millis(250)
            };
            match TcpStream::connect_timeout(&SocketAddr::new(ip, port), timeout) {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => Ok(false),
                Err(error) => Err(Error::from(error)),
            }
        }
    }
}

fn init_tracing(filter: &str) {
    let filter = EnvFilter::try_new(filter).unwrap_or_else(|_| {
        eprintln!("Invalid log filter. Falling back to info");
        EnvFilter::new("info")
    });
    if let Err(error) = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init()
    {
        eprintln!("Failed to initialize logging: {error}");
    }
}

/// 关闭信号：SIGTERM 流在 `run` 的早期（设置 PDEATHSIG 之前）就注册好。
struct Signals {
    #[cfg(unix)]
    terminate: Option<tokio::signal::unix::Signal>,
}

impl Signals {
    /// 注册 SIGTERM；失败时只告警，后端仍能通过 Ctrl-C 与父进程轮询退出。
    fn register() -> Self {
        #[cfg(unix)]
        {
            let terminate =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(signal) => Some(signal),
                    Err(error) => {
                        tracing::warn!(%error, "Failed to listen for SIGTERM");
                        None
                    }
                };
            Self { terminate }
        }
        #[cfg(not(unix))]
        {
            // Windows：`TerminateProcess` 无法被捕获，只能等 Ctrl-C 或父进程消失。
            Self {}
        }
    }
}

/// 退出触发原因。各路径的**作用完全相同**，保留这个枚举只为日志措辞。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownReason {
    /// Ctrl-C（Windows 控制台对应 `CTRL_C_EVENT`）。
    Interrupt,
    /// Unix `SIGTERM`（Linux 上也可能来自 `PR_SET_PDEATHSIG`）。
    #[cfg(not(windows))]
    Terminate,
    /// 前端父进程消失。
    ParentGone(u32),
    #[cfg(windows)]
    LauncherEvent,
}

impl ShutdownReason {
    /// 记录触发原因；不参与清理逻辑本身。
    fn log(self) {
        match self {
            #[cfg(windows)]
            Self::LauncherEvent => tracing::info!("Received launcher shutdown event. Exiting"),
            Self::Interrupt => tracing::info!("Received Ctrl-C. Exiting"),
            #[cfg(not(windows))]
            Self::Terminate => tracing::info!("Received SIGTERM. Exiting"),
            Self::ParentGone(pid) => {
                tracing::warn!(
                    parent_pid = pid,
                    "The parent process is gone. Cleaning up before exit"
                );
            }
        }
    }
}

/// 等待停机触发；各分支返回 [`ShutdownReason`]，作用完全相同。
async fn shutdown_signal(
    signals: Signals,
    parent: sqarvo_parent_watch::Installed,
    #[cfg(windows)] shutdown_event: Option<shutdown_event::ShutdownEvent>,
) -> ShutdownReason {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(%error, "Failed to listen for Ctrl-C");
        }
    };

    #[cfg(windows)]
    let platform_signal = {
        let _ = signals;
        wait_shutdown_event(shutdown_event)
    };
    #[cfg(not(windows))]
    let platform_signal = async {
        wait_terminate(signals).await;
        ShutdownReason::Terminate
    };

    tokio::select! {
        () = ctrl_c => ShutdownReason::Interrupt,
        reason = platform_signal => reason,
        pid = sqarvo_parent_watch::wait_until_gone(parent) => ShutdownReason::ParentGone(pid),
    }
}

#[cfg(windows)]
async fn wait_shutdown_event(event: Option<shutdown_event::ShutdownEvent>) -> ShutdownReason {
    if let Some(mut event) = event {
        loop {
            match event.is_signaled() {
                Some(true) => return ShutdownReason::LauncherEvent,
                Some(false) => tokio::time::sleep(Duration::from_millis(50)).await,
                None => {
                    tracing::warn!("Failed to wait for launcher shutdown event");
                    break;
                }
            }
        }
    }
    std::future::pending().await
}

/// 等待 SIGTERM；注册失败时永不返回（其余退出路径仍然有效）。
#[cfg(not(windows))]
async fn wait_terminate(signals: Signals) {
    #[cfg(unix)]
    match signals.terminate {
        Some(mut signal) => {
            signal.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
    #[cfg(not(unix))]
    {
        let _ = signals;
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn launcher_requires_confirmed_cleanup() {
        assert!(confirm_shutdown(true, 0).is_ok());
        assert!(confirm_shutdown(false, 0).is_err());
        assert!(confirm_shutdown(true, 1).is_err());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn distinguishes_live_and_closed_windows_loopback() {
        let listener = LocalListener::bind_tcp(SocketAddr::from(([127, 0, 0, 1], 0))).unwrap();
        let info = build_endpoint_info(&listener, &AuthToken::generate());
        assert!(endpoint_still_listening(&info).unwrap());
        drop(listener);
        assert!(!endpoint_still_listening(&info).unwrap());
    }

    fn path(raw: &str) -> PathBuf {
        PathBuf::from(raw)
    }

    #[test]
    fn explicit_endpoint_file_wins_over_env_and_default() {
        assert_eq!(
            resolve_endpoint_path(
                Some(path("/run/explicit.json")),
                Some(OsString::from("/run/from-env.json")),
                path("/run/default.json"),
            ),
            path("/run/explicit.json")
        );
    }

    #[test]
    fn env_is_used_without_explicit_argument() {
        // `SQARVO_ENDPOINT_FILE` 保留为 Unix 兼容口径。
        assert_eq!(
            resolve_endpoint_path(
                None,
                Some(OsString::from("/run/from-env.json")),
                path("/run/default.json"),
            ),
            path("/run/from-env.json")
        );
    }

    #[test]
    fn default_is_used_without_any_override() {
        assert_eq!(
            resolve_endpoint_path(None, None, path("/run/default.json")),
            path("/run/default.json")
        );
    }

    #[test]
    fn empty_env_value_falls_back_to_default() {
        assert_eq!(
            resolve_endpoint_path(None, Some(OsString::from("")), path("/run/default.json")),
            path("/run/default.json")
        );
    }

    #[test]
    fn shutdown_reasons_are_distinct_and_keep_parent_pid() {
        #[cfg(not(windows))]
        assert_ne!(ShutdownReason::Interrupt, ShutdownReason::Terminate);
        assert_eq!(
            ShutdownReason::ParentGone(4321),
            ShutdownReason::ParentGone(4321)
        );
        assert_ne!(ShutdownReason::ParentGone(1), ShutdownReason::ParentGone(2));
    }
}
