//! Private local inventory of SQL documents. The store never sends SQL to the backend.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::proto::services::v1::{ConnectionParams, ObjectKind, ObjectRef};

const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_SQL_BYTES: usize = 1024 * 1024;
const MAX_QUERIES: usize = 4096;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Scope {
    profile: String,
    kind: i32,
    catalog: String,
    name: String,
    sqlite_file: Option<String>,
    // Older MariaDB rows lack endpoint provenance. Keep them on disk without
    // attributing their SQL to whichever server the profile happens to use now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server: Option<ServerEndpoint>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServerEndpoint {
    host: String,
    port: u32,
    // Historical server records belong to MariaDB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    driver: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Endpoint {
    Sqlite(String),
    Server(ServerEndpoint),
}

impl Endpoint {
    pub(crate) fn from_params(params: &ConnectionParams) -> Option<Self> {
        match params.driver_id.as_str() {
            crate::config::SQLITE_DRIVER_ID if !params.host.is_empty() => {
                Some(Self::Sqlite(params.host.clone()))
            }
            driver @ ("mariadb" | "mysql" | "postgresql" | "sqlserver")
                if !params.host.trim().is_empty() && params.port != 0 =>
            {
                Some(Self::Server(ServerEndpoint {
                    host: params.host.trim().to_ascii_lowercase(),
                    port: params.port,
                    driver: (driver != "mariadb").then(|| driver.to_owned()),
                }))
            }
            _ => None,
        }
    }
}

impl Scope {
    pub(crate) fn new(profile: &str, scope: &ObjectRef, endpoint: Endpoint) -> Option<Self> {
        let kind = ObjectKind::try_from(scope.kind).ok()?;
        if scope.name.is_empty() || !matches!(kind, ObjectKind::Catalog | ObjectKind::Schema) {
            return None;
        }
        let (sqlite_file, server) = match endpoint {
            Endpoint::Sqlite(path) => (Some(path), None),
            Endpoint::Server(server) => (None, Some(server)),
        };
        Some(Self {
            profile: profile.to_owned(),
            kind: scope.kind,
            catalog: if kind == ObjectKind::Schema {
                scope.catalog.clone()
            } else {
                String::new()
            },
            name: scope.name.clone(),
            sqlite_file,
            server,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Query {
    pub(crate) id: String,
    pub(crate) scope: Scope,
    pub(crate) name: String,
    pub(crate) sql: String,
    pub(crate) modified: i64,
    revision: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) modified: i64,
    revision: String,
}

impl Query {
    pub(crate) fn matches(&self, summary: &Summary) -> bool {
        self.id == summary.id && self.revision == summary.revision
    }

    pub(crate) fn apply_rename(&mut self, previous: &Summary, current: &Summary) {
        if self.matches(previous) {
            self.name.clone_from(&current.name);
            self.modified = current.modified;
            self.revision.clone_from(&current.revision);
        }
    }
}

impl From<&Query> for Summary {
    fn from(query: &Query) -> Self {
        Self {
            id: query.id.clone(),
            name: query.name.clone(),
            modified: query.modified,
            revision: query.revision.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Storage,
    Name,
    Duplicate,
    Stale,
    Limit,
}

impl Error {
    pub(crate) fn label(&self) -> &'static str {
        crate::l10n::t(match self {
            Self::Storage => "objects_page.queries_storage_error",
            Self::Name => "objects_page.queries_invalid_name",
            Self::Duplicate => "objects_page.queries_duplicate",
            Self::Stale => "objects_page.queries_stale",
            Self::Limit => "objects_page.queries_limit",
        })
    }
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Storage
    }
}

/// Read or change the inventory under one cross-process lock. Publish an entire
/// validated snapshot by same-directory rename so failed writes preserve old data.
async fn access<R: Send + 'static>(
    write: bool,
    apply: impl FnOnce(&mut Vec<Query>) -> Result<R, Error> + Send + 'static,
) -> Result<R, Error> {
    gtk::gio::spawn_blocking(move || {
        let dir = crate::config::config_dir().map_err(|_| Error::Storage)?;
        transaction(&dir, write, apply)
    })
    .await
    .map_err(|_| Error::Storage)?
}

fn transaction<R>(
    dir: &std::path::Path,
    write: bool,
    apply: impl FnOnce(&mut Vec<Query>) -> Result<R, Error>,
) -> Result<R, Error> {
    fs::create_dir_all(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(dir.join("saved-queries.lock"))?;
    lock.lock()?;
    let path = dir.join("saved-queries.json");
    let mut queries = match File::open(&path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(MAX_DOCUMENT_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_DOCUMENT_BYTES {
                return Err(Error::Limit);
            }
            serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    let result = apply(&mut queries)?;
    if write {
        let bytes = serde_json::to_vec(&queries).map_err(|_| Error::Storage)?;
        if bytes.len() > MAX_DOCUMENT_BYTES {
            return Err(Error::Limit);
        }
        let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
        use std::io::Write;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|_| Error::Storage)?;
    }
    Ok(result)
}

fn position(queries: &[Query], scope: &Scope, expected: &Summary) -> Result<usize, Error> {
    queries
        .iter()
        .position(|query| &query.scope == scope && query.matches(expected))
        .ok_or(Error::Stale)
}

fn check_name(
    queries: &[Query],
    scope: &Scope,
    except: Option<usize>,
    name: &str,
) -> Result<(), Error> {
    if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > 128 {
        return Err(Error::Name);
    }
    if queries.iter().enumerate().any(|(index, query)| {
        Some(index) != except
            && &query.scope == scope
            && gtk::glib::casefold(&query.name) == gtk::glib::casefold(name)
    }) {
        return Err(Error::Duplicate);
    }
    Ok(())
}

fn mark_modified(query: &mut Query) {
    query.modified = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64);
    query.revision = Uuid::new_v4().to_string();
}

pub(crate) async fn list(scope: Scope) -> Result<Vec<Summary>, Error> {
    access(false, move |queries| {
        let mut rows: Vec<_> = queries
            .iter()
            .filter(|query| query.scope == scope)
            .map(Summary::from)
            .collect();
        rows.sort_by_cached_key(|row| gtk::glib::casefold(&row.name));
        Ok(rows)
    })
    .await
}

pub(crate) async fn open(scope: Scope, expected: Summary) -> Result<Query, Error> {
    access(false, move |queries| {
        Ok(queries[position(queries, &scope, &expected)?].clone())
    })
    .await
}

pub(crate) async fn save(
    scope: Scope,
    expected: Option<Summary>,
    name: String,
    sql: String,
) -> Result<Query, Error> {
    access(true, move |queries| {
        save_document(queries, scope, expected, name, sql)
    })
    .await
}

fn save_document(
    queries: &mut Vec<Query>,
    scope: Scope,
    expected: Option<Summary>,
    name: String,
    sql: String,
) -> Result<Query, Error> {
    if sql.len() > MAX_SQL_BYTES {
        return Err(Error::Limit);
    }
    if let Some(expected) = expected {
        let index = position(queries, &scope, &expected)?;
        let query = &mut queries[index];
        query.sql = sql;
        mark_modified(query);
        return Ok(query.clone());
    }
    let name = name.trim();
    check_name(queries, &scope, None, name)?;
    if queries.len() >= MAX_QUERIES {
        return Err(Error::Limit);
    }
    let mut query = Query {
        id: Uuid::new_v4().to_string(),
        scope,
        name: name.to_owned(),
        sql,
        modified: 0,
        revision: String::new(),
    };
    mark_modified(&mut query);
    queries.push(query.clone());
    Ok(query)
}

pub(crate) async fn rename(
    scope: Scope,
    expected: Summary,
    name: String,
) -> Result<Summary, Error> {
    access(true, move |queries| {
        let index = position(queries, &scope, &expected)?;
        let name = name.trim();
        check_name(queries, &scope, Some(index), name)?;
        let query = &mut queries[index];
        query.name = name.to_owned();
        mark_modified(query);
        Ok(Summary::from(&*query))
    })
    .await
}

pub(crate) async fn delete(scope: Scope, expected: Summary) -> Result<(), Error> {
    access(true, move |queries| {
        let index = position(queries, &scope, &expected)?;
        queries.remove(index);
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scope(profile: &str, database: &str) -> Scope {
        Scope::new(
            profile,
            &ObjectRef {
                session_id: "ignored lease".into(),
                kind: ObjectKind::Catalog as i32,
                catalog: database.into(),
                name: database.into(),
                ..Default::default()
            },
            Endpoint::Sqlite("fixture.sqlite".to_owned()),
        )
        .unwrap()
    }

    #[test]
    fn mariadb_endpoint_and_catalog_isolate_legacy_queries_without_reassigning_them() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let path = dir.join("saved-queries.json");
        fs::write(&path, format!(r#"[{{
            "id":"legacy","scope":{{"profile":"profile-a","kind":{},"catalog":"","name":"first","sqlite_file":null}},
            "name":"Report","sql":"SELECT DATABASE()","modified":0,"revision":"legacy"
        }}]"#, ObjectKind::Catalog as i32)).unwrap();

        let maria_scope = |host: &str, port, database: &str| {
            Scope::new(
                "profile-a",
                &ObjectRef {
                    kind: ObjectKind::Catalog as i32,
                    name: database.to_owned(),
                    ..Default::default()
                },
                Endpoint::from_params(&ConnectionParams {
                    driver_id: "mariadb".to_owned(),
                    host: host.to_owned(),
                    port,
                    ..Default::default()
                })
                .unwrap(),
            )
            .unwrap()
        };
        let original = maria_scope("server-a", 3306, "first");
        let saved = transaction(dir, true, |queries| {
            save_document(
                queries,
                original.clone(),
                None,
                "Report".into(),
                "SELECT 1".into(),
            )
        })
        .unwrap();
        let reference = Summary::from(&saved);
        transaction(dir, false, |queries| {
            assert_eq!(queries.len(), 2);
            assert_eq!(queries[0].id, "legacy");
            assert_eq!(queries[0].sql, "SELECT DATABASE()");
            assert!(queries[0].scope != original);
            assert_eq!(
                position(
                    queries,
                    &maria_scope(" SERVER-A ", 3306, "first"),
                    &reference
                )
                .unwrap(),
                1
            );
            for unrelated in [
                maria_scope("server-b", 3306, "first"),
                maria_scope("server-a", 3307, "first"),
                maria_scope("server-a", 3306, "second"),
            ] {
                assert!(matches!(
                    position(queries, &unrelated, &reference),
                    Err(Error::Stale)
                ));
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn inventory_is_private_persistent_scoped_and_rejects_stale_writes() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        let primary = scope("profile-a", "main");
        let create = |owner: Scope, name: &str| {
            transaction(dir, true, |queries| {
                save_document(queries, owner, None, name.into(), "SELECT 101".into())
            })
        };
        let query = create(primary.clone(), " Example ").unwrap();
        let snapshot = Summary::from(&query);
        assert_eq!(query.name, "Example");
        assert!(matches!(
            create(primary.clone(), "EXAMPLE"),
            Err(Error::Duplicate)
        ));

        for owner in [scope("profile-b", "main"), scope("profile-a", "other")] {
            create(owner.clone(), "Example").unwrap();
            let result = transaction(dir, false, |queries| position(queries, &owner, &snapshot));
            assert!(matches!(result, Err(Error::Stale)));
        }
        transaction(dir, true, |queries| {
            save_document(
                queries,
                primary.clone(),
                Some(snapshot.clone()),
                String::new(),
                "SELECT 202".into(),
            )
        })
        .unwrap();
        let stale = transaction(dir, true, |queries| {
            save_document(
                queries,
                primary.clone(),
                Some(snapshot),
                String::new(),
                "SELECT 303".into(),
            )
        });
        assert!(matches!(stale, Err(Error::Stale)));
        transaction(dir, false, |queries| {
            assert_eq!(queries.len(), 3);
            assert_eq!(
                queries.iter().find(|row| row.id == query.id).unwrap().sql,
                "SELECT 202"
            );
            Ok(())
        })
        .unwrap();

        let path = dir.join("saved-queries.json");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::write(&path, b"invalid JSON").unwrap();
        assert!(matches!(create(primary, "new entry"), Err(Error::Storage)));
        assert_eq!(fs::read(&path).unwrap(), b"invalid JSON");
    }

    #[test]
    fn sql_server_saved_queries_keep_driver_and_database_provenance() {
        let scope = |driver: &str, database: &str| {
            let endpoint = Endpoint::from_params(&ConnectionParams {
                driver_id: driver.to_owned(),
                host: "localhost".to_owned(),
                port: 1433,
                ..Default::default()
            })
            .unwrap();
            Scope::new(
                "same-profile",
                &ObjectRef {
                    kind: ObjectKind::Catalog as i32,
                    name: database.to_owned(),
                    ..Default::default()
                },
                endpoint,
            )
            .unwrap()
        };
        let query_scope = scope("sqlserver", "Sales");
        assert!(query_scope != scope("sqlserver", "Other"));
        assert!(query_scope != scope("mariadb", "Sales"));
        let snapshot = serde_json::to_string(&query_scope).unwrap();
        assert!(query_scope == serde_json::from_str::<Scope>(&snapshot).unwrap());
    }
}
