//! Native diagnostic tests compiled against one exact Tiberius release at a time.

mod common;

use std::time::Duration;

use futures_util::TryStreamExt;
use tiberius::{AuthMethod, Client, Config, EncryptionLevel, QueryItem, Row};
use tokio::{net::TcpStream, time::timeout};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use common::{CertificateRejection, ENCRYPTION_LOOKUP, Fixture, RESULTS, TRANSACTIONS};

type SqlClient = Client<Compat<TcpStream>>;

fn checked<T>(result: tiberius::Result<T>, step: &str) -> T {
    result.unwrap_or_else(|error| {
        if let tiberius::error::Error::Protocol(detail) = &error
            && detail.contains("DONE token acknowledging the Attention")
        {
            panic!(
                "{step} failed: the client did not consume the server Attention acknowledgement"
            );
        }
        panic!("{step} failed (SQL Server code {:?})", error.code());
    })
}

async fn connect(
    fixture: &Fixture,
    certificate_name: &str,
    ca: Option<&str>,
    ephemeral_trust: bool,
) -> tiberius::Result<SqlClient> {
    let mut config = Config::new();
    config.host(certificate_name);
    config.port(fixture.port);
    config.database(&fixture.database);
    config.authentication(AuthMethod::sql_server(&fixture.user, &fixture.password));
    config.encryption(EncryptionLevel::Required);
    if let Some(ca) = ca {
        config.trust_cert_ca(ca);
    } else if ephemeral_trust {
        config.trust_cert();
    }
    let tcp = TcpStream::connect(fixture.endpoint()).await?;
    timeout(
        Duration::from_secs(10),
        Client::connect(config, tcp.compat_write()),
    )
    .await
    .expect("fixture login deadline")
}

async fn client(fixture: &Fixture) -> SqlClient {
    checked(
        connect(
            fixture,
            fixture.tls_name.as_deref().unwrap_or("127.0.0.1"),
            fixture.ca.as_deref(),
            true,
        )
        .await,
        "connect to disposable fixture",
    )
}

async fn one(client: &mut SqlClient, sql: &str) -> Row {
    let result = checked(client.simple_query(sql).await, "submit singleton query");
    checked(result.into_row().await, "read singleton query").expect("expected one row")
}

fn value<'a, T: tiberius::FromSql<'a>>(row: &'a Row, index: usize) -> T {
    checked(row.try_get(index), "decode non-null field").expect("expected non-null field")
}

fn certificate_rejection(error: &tiberius::error::Error) -> Option<CertificateRejection> {
    let tiberius::error::Error::Tls(detail) = error else {
        return None;
    };
    let detail = detail.to_ascii_lowercase();
    let mismatch = detail.contains("hostname mismatch") || detail.contains("ip address mismatch");
    let unknown = [
        "unable to get local issuer certificate",
        "unable to verify the first certificate",
        "self-signed certificate",
        "self signed certificate",
        "certificate not trusted",
    ]
    .iter()
    .any(|reason| detail.contains(reason));
    match (mismatch, unknown) {
        (true, false) => Some(CertificateRejection::HostnameMismatch),
        (false, true) => Some(CertificateRejection::UnknownAuthority),
        _ => None,
    }
}

fn require_certificate_rejection(
    result: tiberius::Result<SqlClient>,
    expected: CertificateRejection,
) {
    let Err(error) = result else {
        panic!("unexpected success for {expected:?}")
    };
    assert_eq!(
        certificate_rejection(&error),
        Some(expected),
        "expected a classified certificate rejection, SQL Server code {:?}",
        error.code()
    );
}

#[test]
fn certificate_rejection_requires_the_specific_tls_diagnostic() {
    use tiberius::error::Error;
    assert_eq!(
        certificate_rejection(&Error::Tls(
            "certificate verify failed: Hostname mismatch".into()
        )),
        Some(CertificateRejection::HostnameMismatch)
    );
    assert_eq!(
        certificate_rejection(&Error::Tls(
            "certificate verify failed: unable to get local issuer certificate".into()
        )),
        Some(CertificateRejection::UnknownAuthority)
    );
    assert_eq!(
        certificate_rejection(&Error::Tls("certificate has expired".into())),
        None
    );
    let network_error =
        std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "hostname mismatch");
    assert_eq!(certificate_rejection(&network_error.into()), None);
}

#[tokio::test]
#[ignore = "requires Proxy's disposable TLS fixture and its CA"]
async fn rejects_tls_hostname_and_authority() {
    let fixture = Fixture::load();
    let name = fixture
        .tls_name
        .as_deref()
        .expect("TLS fixture DNS name required");
    let ca = fixture.ca.as_deref().expect("TLS fixture CA required");
    let mut client = checked(
        connect(&fixture, name, Some(ca), false).await,
        "validate TLS",
    );
    let row = one(&mut client, "SELECT DB_NAME()").await;
    assert_eq!(value::<&str>(&row, 0), fixture.database);
    require_certificate_rejection(
        connect(&fixture, "wrong.fixture.invalid", Some(ca), false).await,
        CertificateRejection::HostnameMismatch,
    );
    println!("certificate rejection: hostname mismatch");
    require_certificate_rejection(
        connect(&fixture, name, None, false).await,
        CertificateRejection::UnknownAuthority,
    );
    println!("certificate rejection: unknown authority");

    let absent_login = Fixture {
        user: "d04_absent_certificate_probe".to_owned(),
        ..fixture.clone()
    };
    let Err(error) = connect(&absent_login, name, Some(ca), false).await else {
        panic!("expected the absent probe login to fail")
    };
    assert_eq!(error.code(), Some(18456));
    assert_eq!(certificate_rejection(&error), None);
    println!("separate authentication control: SQL Server 18456");
}

#[tokio::test]
#[ignore = "requires the disposable TLS fixture and a separate DMV observer"]
async fn verifies_encryption_on_ordinary_probe_session() {
    let fixture = Fixture::load();
    let name = fixture
        .tls_name
        .as_deref()
        .expect("TLS fixture DNS name required");
    let ca = fixture.ca.as_deref().expect("TLS fixture CA required");
    let mut client = checked(
        connect(&fixture, name, Some(ca), false).await,
        "validate TLS",
    );
    let row = one(&mut client, "SELECT DB_NAME()").await;
    assert_eq!(value::<&str>(&row, 0), fixture.database);
    let session = value::<i16>(&one(&mut client, "SELECT @@SPID").await, 0);
    let mut observer = match fixture.observer() {
        Some(observer) => Some(checked(
            connect(&observer, name, Some(ca), false).await,
            "connect read-only DMV observer",
        )),
        None => None,
    };
    let lookup_client = observer.as_mut().unwrap_or(&mut client);
    let recorded = checked(
        lookup_client
            .query(format!("{ENCRYPTION_LOOKUP}@P1"), &[&session])
            .await,
        "lookup ordinary probe session",
    );
    let row = checked(recorded.into_row().await, "read server encryption state")
        .expect("ordinary probe connection is visible to the observer");
    assert_eq!(value::<&str>(&row, 0), "TRUE");
    assert_eq!(
        value::<i16>(&one(&mut client, "SELECT @@SPID").await, 0),
        session
    );
    println!("ordinary probe SPID {session} observed with native TCP encrypt_option=TRUE");
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture"]
async fn cancels_before_first_row_and_reuses_exact_session() {
    let fixture = Fixture::load();
    let mut target = client(&fixture).await;
    let mut unrelated = client(&fixture).await;
    let spid = value::<i16>(&one(&mut target, "SELECT @@SPID").await, 0);
    let unrelated_spid = value::<i16>(&one(&mut unrelated, "SELECT @@SPID").await, 0);
    assert_ne!(spid, unrelated_spid);

    let pending = timeout(
        Duration::from_millis(750),
        target.simple_query("WAITFOR DELAY '00:00:20'; SELECT 43"),
    );
    assert!(
        pending.await.is_err(),
        "WAITFOR returned before the cancellation window"
    );
    let cancel = timeout(Duration::from_secs(5), target.cancel_query())
        .await
        .expect("native cancellation acknowledgement deadline");
    checked(cancel, "native cancellation acknowledgement");

    let row = one(&mut target, "SELECT @@SPID, CAST(11 AS int)").await;
    assert_eq!(value::<i16>(&row, 0), spid);
    assert_eq!(value::<i32>(&row, 1), 11);
    assert_eq!(
        value::<i16>(&one(&mut unrelated, "SELECT @@SPID").await, 0),
        unrelated_spid
    );
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture"]
async fn cancels_between_results_and_preserves_session() {
    let mut client = client(&Fixture::load()).await;
    let spid = value::<i16>(&one(&mut client, "SELECT @@SPID").await, 0);
    {
        let mut stream = checked(
            client
                .simple_query("SELECT CAST(42 AS int); RAISERROR ('d04 marker', 0, 1) WITH NOWAIT; WAITFOR DELAY '00:00:20'; SELECT 43")
                .await,
            "start multi-result batch",
        );
        while let Some(event) = checked(stream.try_next().await, "first result") {
            if let QueryItem::Row(row) = event {
                assert_eq!(value::<i32>(&row, 0), 42);
                break;
            }
        }
        let pending = async {
            while let Some(event) = checked(stream.try_next().await, "pending result") {
                assert!(
                    event.into_row().is_none(),
                    "unexpected second row before WAITFOR completed"
                );
            }
        };
        assert!(timeout(Duration::from_millis(750), pending).await.is_err());
    }
    checked(
        timeout(Duration::from_secs(5), client.cancel_query())
            .await
            .expect("native cancellation acknowledgement deadline"),
        "native cancellation acknowledgement",
    );
    let row = one(&mut client, "SELECT @@SPID, CAST(11 AS int)").await;
    assert_eq!(value::<i16>(&row, 0), spid);
    assert_eq!(value::<i32>(&row, 1), 11);
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture"]
async fn binds_a_catalog_metadata_filter() {
    let mut client = client(&Fixture::load()).await;
    let stream = checked(
        client
            .query("SELECT name FROM sys.schemas WHERE name = @P1", &[&"dbo"])
            .await,
        "submit bound schema lookup",
    );
    let row =
        checked(stream.into_row().await, "read bound schema lookup").expect("expected dbo schema");
    assert_eq!(value::<&str>(&row, 0), "dbo");
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture"]
async fn reads_ordered_rows_and_native_types() {
    let fixture = Fixture::load();
    let mut client = client(&fixture).await;
    let version = one(
        &mut client,
        "SELECT CAST(SERVERPROPERTY('ProductVersion') AS varchar(40)), DB_NAME()",
    )
    .await;
    println!("SQL Server product version {}", value::<&str>(&version, 0));
    assert_eq!(value::<&str>(&version, 1), fixture.database);
    let mut stream = checked(
        client.simple_query(RESULTS).await,
        "start ordered and typed results",
    );
    let mut rows = 0;
    let mut typed_rows = 0;
    while let Some(event) = checked(stream.try_next().await, "stream result item") {
        let QueryItem::Row(row) = event else { continue };
        match row.result_index() {
            0 => {
                rows += 1;
                assert_eq!(value::<i32>(&row, 0), rows);
                if rows % 128 == 0 {
                    tokio::task::yield_now().await;
                }
            }
            1 => {
                typed_rows += 1;
                let guid = checked(row.get_column_data(0), "decode UNIQUEIDENTIFIER");
                let tiberius::ColumnData::Guid(Some(guid)) = guid else {
                    panic!("expected native GUID");
                };
                assert_eq!(guid.to_string(), "a3e69126-6bc4-4d9e-b7fc-e99cb4af782a");
                let offset = value::<time::OffsetDateTime>(&row, 1);
                assert_eq!(offset.offset().whole_seconds(), 10_800);
                assert_eq!(offset.hour(), 12);
                assert_eq!(offset.nanosecond(), 123_456_700);
                let decimal = value::<tiberius::numeric::Numeric>(&row, 4);
                assert_eq!(decimal.scale(), 38);
                assert_eq!(decimal.value(), 10_i128.pow(38) - 1);
                assert_eq!(value::<&str>(&row, 5), "汉字😀");
                assert_eq!(value::<&str>(&row, 6), "");
                assert_eq!(checked(row.try_get::<&str, _>(7), "decode NULL"), None);
                assert_eq!(value::<&[u8]>(&row, 8), [0, 255, 7]);
            }
            _ => panic!("unexpected result index"),
        }
    }
    assert_eq!((rows, typed_rows), (100_000, 1));
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture"]
async fn requires_exact_native_money() {
    let mut client = client(&Fixture::load()).await;
    let row = one(
        &mut client,
        "SELECT CAST('922337203685477.5807' AS money), CAST('-922337203685477.5808' AS money)",
    )
    .await;
    for (column, units) in [(0, i64::MAX), (1, i64::MIN)] {
        let exact = checked(row.get_column_data(column), "inspect MONEY representation");
        match exact {
            tiberius::ColumnData::Numeric(Some(value)) => {
                assert_eq!(value.value(), i128::from(units));
                assert_eq!(value.scale(), 4);
            }
            tiberius::ColumnData::F64(_) => panic!("native MONEY decoded via f64"),
            _ => panic!("unrecognized native MONEY representation"),
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "run in a fresh process against the disposable fixture to measure native LOB memory"]
async fn does_not_materialize_the_entire_native_lob() {
    let mut client = client(&Fixture::load()).await;
    let before = common::peak_resident_kib();
    let row = one(&mut client, common::LOB_QUERY).await;
    assert_eq!(value::<&[u8]>(&row, 0).len(), common::LOB_BYTES);
    let growth = common::peak_resident_kib().saturating_sub(before);
    println!("32 MiB VARBINARY(MAX) peak resident growth: {growth} KiB");
    assert!(
        growth < common::LOB_BYTES / 2048,
        "native decoder materialized the LOB"
    );
}

#[tokio::test]
#[ignore = "requires Proxy's disposable SQL Server fixture"]
async fn verifies_exceptional_transaction_states() {
    let mut client = client(&Fixture::load()).await;
    let mut states = Vec::new();
    for sql in common::script_batches(TRANSACTIONS) {
        let mut stream = checked(
            client.simple_query(sql).await,
            "submit same-session transaction fixture batch",
        );
        while let Some(event) = checked(stream.try_next().await, "read transaction fixture") {
            if let QueryItem::Row(row) = event
                && row.len() == 2
            {
                states.push((value::<i16>(&row, 0), value::<i32>(&row, 1)));
            }
        }
    }
    assert_eq!(states, [(1, 1), (-1, 1), (0, 0)]);
}
