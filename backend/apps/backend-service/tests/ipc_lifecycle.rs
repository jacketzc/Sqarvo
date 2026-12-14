//! Companion process ownership and recovery, using isolated Linux runtime state.

#![cfg(target_os = "linux")]

use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use http::Uri;
use hyper_util::rt::TokioIo;
use sqarvo_local_store::{AuthToken, EndpointInfo, read_endpoint_file, write_endpoint_file};
use sqarvo_rpc_server::proto::common::v1::Empty;
use sqarvo_rpc_server::proto::services::v1::system_service_client::SystemServiceClient;
use tempfile::TempDir;
use tokio::process::{Child, Command};
use tonic::transport::Endpoint;
use tonic::{Code, Request};
use tower::service_fn;

const DEADLINE: Duration = Duration::from_secs(10);

struct Runtime(TempDir);

impl Runtime {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("sqipc-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sqarvo-backend"));
        command
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_RUNTIME_DIR", self.path("runtime"))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", self.path("absent-bus").display()),
            )
            .env_remove("SQARVO_ENDPOINT_FILE")
            .env_remove("SQARVO_BACKEND_LAUNCHER_PIPE")
            .stdout(Stdio::null())
            .kill_on_drop(true);
        command
    }

    fn start(&self, endpoint: &str, socket: Option<&str>) -> Child {
        let mut command = self.command();
        command.arg("--endpoint-file").arg(self.path(endpoint));
        if let Some(socket) = socket {
            command.arg("--socket").arg(self.path(socket));
        } else {
            command.args(["--listen", "127.0.0.1:0"]);
        }
        command.spawn().unwrap()
    }
}

async fn wait(child: &mut Child) -> ExitStatus {
    tokio::time::timeout(DEADLINE, child.wait())
        .await
        .expect("child timed out")
        .unwrap()
}

async fn descriptor(path: &Path) -> EndpointInfo {
    tokio::time::timeout(DEADLINE, async {
        loop {
            if path.exists() {
                return read_endpoint_file(path).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("endpoint publication timed out")
}

async fn term(child: &mut Child) {
    let pid = child.id().unwrap().to_string();
    let status = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .await
        .unwrap();
    assert!(status.success());
    assert!(wait(child).await.success());
}

async fn assert_auth(socket: &Path, token: &str, stale: Option<&str>) {
    let socket = socket.to_owned();
    let channel = Endpoint::from_static("http://[::]:1")
        .connect_timeout(DEADLINE)
        .timeout(DEADLINE)
        .connect_with_connector(service_fn(move |_: Uri| {
            let socket = socket.clone();
            async move {
                tokio::net::UnixStream::connect(socket)
                    .await
                    .map(TokioIo::new)
            }
        }))
        .await
        .unwrap();
    let mut client = SystemServiceClient::new(channel);
    let rejected = client.get_version(Empty {}).await.unwrap_err();
    assert_eq!(rejected.code(), Code::Unauthenticated);
    if let Some(stale) = stale {
        let mut request = Request::new(Empty {});
        request
            .metadata_mut()
            .insert("x-sqarvo-token", stale.parse().unwrap());
        let rejected = client.get_version(request).await.unwrap_err();
        assert_eq!(rejected.code(), Code::Unauthenticated);
    }
    let mut request = Request::new(Empty {});
    request
        .metadata_mut()
        .insert("x-sqarvo-token", token.parse().unwrap());
    assert!(client.get_version(request).await.is_ok());

    let mut request = Request::new(Empty {});
    request
        .metadata_mut()
        .insert("x-sqarvo-token", token.parse().unwrap());
    let drivers = client
        .list_drivers(request)
        .await
        .unwrap()
        .into_inner()
        .drivers;
    assert_eq!(
        drivers.iter().any(|driver| driver.driver_id == "sqlserver"),
        cfg!(feature = "odbc18")
    );
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

#[tokio::test]
async fn default_runtime_is_private_and_diagnostics_omit_token() {
    let runtime = Runtime::new();
    let directory = runtime.path("runtime/sqarvo");
    let endpoint = directory.join("backend-endpoint.json");
    let socket = directory.join("backend.sock");
    let diagnostics = runtime.path("backend.log");
    assert!(!directory.exists());

    let mut child = runtime
        .command()
        .args(["--log-filter", "info"])
        .stderr(Stdio::from(fs::File::create(&diagnostics).unwrap()))
        .spawn()
        .unwrap();
    let info = descriptor(&endpoint).await;
    assert_eq!(Some(info.pid), child.id());
    assert_eq!(mode(&directory), 0o700);
    assert_eq!(mode(&endpoint), 0o600);
    assert_eq!(mode(&socket), 0o600);
    assert_auth(&socket, &info.token, None).await;
    term(&mut child).await;

    let log = fs::read_to_string(diagnostics).unwrap();
    assert!(log.contains("Backend started"));
    assert!(!log.contains(&info.token));
    assert!(!log.contains(endpoint.to_str().unwrap()));
    assert!(!endpoint.exists());
    assert!(!socket.exists());
    assert!(
        !directory
            .join("backend-endpoint.json.sqarvo-pending")
            .exists()
    );
}

#[tokio::test]
async fn default_runtime_rejects_an_exposed_group_writable_ancestor() {
    let runtime = Runtime::new();
    fs::set_permissions(runtime.0.path(), fs::Permissions::from_mode(0o770)).unwrap();
    let child = runtime.command().stderr(Stdio::piped()).spawn().unwrap();
    let output = tokio::time::timeout(DEADLINE, child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("config.invalid"));
    assert!(
        !runtime
            .path("runtime/sqarvo/backend-endpoint.json")
            .exists()
    );
    assert!(!runtime.path("runtime/sqarvo/backend.sock").exists());
}

#[tokio::test]
async fn concurrent_publication_and_socket_binding_preserve_the_winner() {
    let runtime = Runtime::new();
    // Launch without waiting for either contender to publish. Distinct sockets
    // make the endpoint lock the only common IPC resource.
    let mut first = runtime.start("endpoint.json", Some("first.sock"));
    let mut second = runtime.start("endpoint.json", Some("second.sock"));
    let published = descriptor(&runtime.path("endpoint.json")).await;
    let (winner, loser, socket, unused_socket) = if first.id() == Some(published.pid) {
        (&mut first, &mut second, "first.sock", "second.sock")
    } else {
        assert_eq!(second.id(), Some(published.pid));
        (&mut second, &mut first, "second.sock", "first.sock")
    };
    assert_eq!(wait(loser).await.code(), Some(75));
    assert!(!runtime.path(unused_socket).exists());

    // A different endpoint pathname cannot bypass the socket lock either.
    let mut socket_contender = runtime.start("other.json", Some(socket));
    assert_eq!(wait(&mut socket_contender).await.code(), Some(75));
    assert!(!runtime.path("other.json").exists());

    let mut tcp_contender = runtime.start("endpoint.json", None);
    assert_eq!(wait(&mut tcp_contender).await.code(), Some(75));
    let original = read_endpoint_file(&runtime.path("endpoint.json")).unwrap();
    assert!(
        AuthToken::from_hex(original.token)
            .unwrap()
            .verify(&published.token)
    );
    assert_auth(&runtime.path(socket), &published.token, None).await;
    assert_eq!(mode(runtime.0.path()), 0o700);
    assert_eq!(mode(&runtime.path("endpoint.json")), 0o600);
    assert_eq!(mode(&runtime.path(socket)), 0o600);
    for sidecar in ["endpoint.json".to_owned(), socket.to_owned()] {
        let path = runtime.path(&format!("{sidecar}.sqarvo-lock"));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(fs::metadata(path).unwrap().len(), 0);
    }

    term(winner).await;
    assert!(!runtime.path("endpoint.json").exists());
    assert!(!runtime.path(socket).exists());
    assert!(!runtime.path("endpoint.json.sqarvo-pending").exists());
}

#[tokio::test]
async fn crash_recovery_uses_listener_state_and_keeps_lock_inodes() {
    let runtime = Runtime::new();
    let path = runtime.path("endpoint.json");
    let socket = runtime.path("backend.sock");
    let sidecar = runtime.path("endpoint.json.sqarvo-lock");
    let mut child = runtime.start("endpoint.json", Some("backend.sock"));
    let mut old = descriptor(&path).await;
    let lock_inode = fs::metadata(&sidecar).unwrap().ino();
    child.kill().await.unwrap();
    assert!(path.exists());
    assert!(
        fs::symlink_metadata(&socket)
            .unwrap()
            .file_type()
            .is_socket()
    );

    // Simulate reuse of the recorded PID by a live, unrelated process.
    old.pid = std::process::id();
    write_endpoint_file(&path, &old).unwrap();
    let pending = runtime.path("endpoint.json.sqarvo-pending");
    fs::write(&pending, b"synthetic-partial-descriptor").unwrap();
    fs::set_permissions(&pending, fs::Permissions::from_mode(0o600)).unwrap();

    let mut replacement = runtime.start("endpoint.json", Some("backend.sock"));
    let fresh = tokio::time::timeout(DEADLINE, async {
        loop {
            let info = read_endpoint_file(&path).unwrap();
            if Some(info.pid) == replacement.id() {
                return info;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("crash recovery timed out");
    assert_ne!(fresh.pid, old.pid);
    assert!(
        !AuthToken::from_hex(old.token.clone())
            .unwrap()
            .verify(&fresh.token)
    );
    assert_eq!(fs::metadata(&sidecar).unwrap().ino(), lock_inode);
    assert!(!pending.exists());
    assert_auth(&socket, &fresh.token, Some(&old.token)).await;
    term(&mut replacement).await;
    assert!(!path.exists());
    assert!(!socket.exists());
}

#[tokio::test]
async fn graceful_cleanup_preserves_replaced_pathnames() {
    let runtime = Runtime::new();
    let path = runtime.path("endpoint.json");
    let socket = runtime.path("backend.sock");
    let mut child = runtime.start("endpoint.json", Some("backend.sock"));
    descriptor(&path).await;

    fs::rename(&path, runtime.path("old-endpoint.json")).unwrap();
    fs::write(&path, b"replacement").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&socket, runtime.path("old.sock")).unwrap();
    let new_listener = UnixListener::bind(&socket).unwrap();
    let new_inode = fs::metadata(&socket).unwrap().ino();

    term(&mut child).await;
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
    assert_eq!(fs::metadata(&socket).unwrap().ino(), new_inode);
    assert!(new_listener.local_addr().is_ok());
}

#[tokio::test]
async fn legacy_listener_and_unsafe_temporary_artifact_are_preserved() {
    let runtime = Runtime::new();
    let socket = runtime.path("backend.sock");
    let legacy = UnixListener::bind(&socket).unwrap();
    let inode = fs::metadata(&socket).unwrap().ino();
    let mut child = runtime.start("endpoint.json", Some("backend.sock"));
    assert_eq!(wait(&mut child).await.code(), Some(75));
    assert_eq!(fs::metadata(&socket).unwrap().ino(), inode);
    legacy.set_nonblocking(true).unwrap();
    assert!(legacy.accept().is_ok());
    drop(legacy);

    let sentinel = runtime.path("unrelated");
    fs::write(&sentinel, b"sentinel").unwrap();
    let pending = runtime.path("endpoint.json.sqarvo-pending");
    symlink(&sentinel, &pending).unwrap();
    let mut child = runtime.start("endpoint.json", Some("backend.sock"));
    assert!(!wait(&mut child).await.success());
    assert!(
        fs::symlink_metadata(&pending)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
    assert!(!runtime.path("endpoint.json").exists());
    assert_eq!(
        fs::symlink_metadata(&socket).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[tokio::test]
async fn relative_legacy_descriptor_requires_owner_review() {
    let runtime = Runtime::new();
    let endpoint = runtime.path("endpoint.json");
    let mut child = runtime.start("endpoint.json", Some("backend.sock"));
    let mut old = descriptor(&endpoint).await;
    child.kill().await.unwrap();
    old.socket_path = Some("backend.sock".to_owned());
    write_endpoint_file(&endpoint, &old).unwrap();

    let mut replacement = runtime.start("endpoint.json", Some("backend.sock"));
    assert_eq!(wait(&mut replacement).await.code(), Some(1));
    let preserved = read_endpoint_file(&endpoint).unwrap();
    assert_eq!(preserved.socket_path, old.socket_path);
    assert!(runtime.path("backend.sock").exists());
}

#[tokio::test]
async fn backend_cli_redacts_rejected_values_and_keeps_help_and_version() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sqarvo-backend"));
    let marker = "synthetic-cli-secret-marker";
    let rejected = command.args(["--listen", marker]).output().await.unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    let stderr = String::from_utf8(rejected.stderr).unwrap();
    assert!(stderr.contains("Invalid backend command line"));
    assert!(!stderr.contains(marker));
    assert_eq!(rejected.stdout.len(), 0);

    for flag in ["--help", "--version"] {
        let output = Command::new(env!("CARGO_BIN_EXE_sqarvo-backend"))
            .arg(flag)
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("sqarvo-backend")
        );
    }
}
