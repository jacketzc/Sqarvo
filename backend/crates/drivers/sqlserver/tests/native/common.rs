//! Settings shared by the opt-in probes against Proxy's disposable loopback fixture.

use std::{env, net::Ipv4Addr, net::SocketAddrV4, sync::atomic::AtomicBool};

pub const RESULTS: &str = include_str!("../sql/results.sql");
pub const TRANSACTIONS: &str = include_str!("../sql/transactions.sql");
pub const ENCRYPTION_LOOKUP: &str = "SELECT encrypt_option FROM sys.dm_exec_connections WHERE net_transport = N'TCP' AND session_id = ";
#[cfg(target_os = "linux")]
pub const LOB_BYTES: usize = 32 * 1024 * 1024;
#[cfg(target_os = "linux")]
pub const LOB_QUERY: &str =
    "SELECT CONVERT(varbinary(max), REPLICATE(CAST('x' AS varchar(max)), 33554432))";

#[derive(Clone)]
pub struct Fixture {
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub tls_name: Option<String>,
    pub ca: Option<String>,
}

impl Fixture {
    pub fn load() -> Self {
        let port = required("D04_SQLSERVER_PORT")
            .parse()
            .expect("invalid fixture port");
        assert_ne!(port, 0, "fixture port must be nonzero");
        Self {
            port,
            user: required("D04_SQLSERVER_USER"),
            password: required("D04_SQLSERVER_PASSWORD"),
            database: required("D04_SQLSERVER_DATABASE"),
            tls_name: env::var("D04_SQLSERVER_TLS_NAME").ok(),
            ca: env::var("D04_SQLSERVER_CA").ok(),
        }
    }

    pub fn endpoint(&self) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port)
    }

    pub fn observer(&self) -> Option<Self> {
        let user = match env::var("D04_SQLSERVER_OBSERVER_USER") {
            Ok(user) => user,
            Err(env::VarError::NotPresent) => {
                assert!(
                    env::var_os("D04_SQLSERVER_OBSERVER_PASSWORD").is_none(),
                    "observer password requires a separate login"
                );
                return None;
            }
            Err(env::VarError::NotUnicode(_)) => panic!("observer login must be UTF-8"),
        };
        assert!(
            user != self.user,
            "the DMV observer must use a separate fixture login"
        );
        Some(Self {
            user,
            password: required("D04_SQLSERVER_OBSERVER_PASSWORD"),
            ..self.clone()
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CertificateRejection {
    HostnameMismatch,
    UnknownAuthority,
}

pub fn script_batches(script: &str) -> impl Iterator<Item = &str> + '_ {
    sqarvo_sql_analysis::sql_server_batches(script, &AtomicBool::new(false))
        .expect("checked-in T-SQL fixture must split into valid batches")
        .into_iter()
        .map(|range| &script[range])
}

pub fn required(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| panic!("fixture variable {name} is required"))
}

#[cfg(target_os = "linux")]
pub fn peak_resident_kib() -> usize {
    let status =
        std::fs::read_to_string("/proc/self/status").expect("read process high-water mark");
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|line| line.split_ascii_whitespace().next())
        .expect("process has a VmHWM field");
    kib.parse().expect("valid VmHWM number")
}

#[test]
fn transaction_fixture_uses_shared_go_splitter() {
    let batches = script_batches(TRANSACTIONS).collect::<Vec<_>>();
    assert_eq!(batches.len(), 3);
    assert!(batches[0].contains("CREATE TABLE #d04_transactions"));
    assert!(batches[1].contains("SET XACT_ABORT OFF;"));
    assert!(batches[2].contains("SET XACT_ABORT ON;"));
}
