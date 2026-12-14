use std::collections::BTreeSet;

use mysql_async::{Conn, prelude::Queryable};
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_driver_api::ddl::compiler::{Effect, check_inspection, compile, ordinary_definition};
use sqarvo_driver_api::ddl::{
    Acknowledgment, Action, Change, Grammar, Index, Inspection, Table, TableColumn,
};
use sqarvo_driver_api::schema::{
    self, Atomicity, Availability, ChangeInspection, ConcurrencyProtection, Dependency, Execution,
    ExecutionPolicy, MAX_GROUP_ITEMS, Outcome, RecoveryMarker, SchemaKind, SchemaTarget, Snapshot,
    Step, StepResult, StepState,
};

use crate::engine::Engine;

use super::{
    Budget, CREATE, READ_TIMEOUT, RETIRE, SessionSettings, current_grantee, limit, map, privilege,
    read_locked, recovery_marker, retired, snapshot, snapshot_for_step, target_name,
    validate_target, verified_write_settings, views,
};

const EXISTING: [(&str, &[&str]); 7] = [
    ("add_column", &["ALTER"]),
    ("drop_column", &["ALTER"]),
    ("rename_column", &["ALTER"]),
    ("rename_table", &["ALTER", "DROP"]),
    ("drop_table", &["DROP"]),
    ("create_index", &["INDEX"]),
    ("drop_index", &["ALTER"]),
];

#[derive(Default)]
struct Grants {
    target: BTreeSet<String>,
    global: BTreeSet<String>,
    system_read_lock: bool,
    permissions_complete: bool,
}

impl Grants {
    async fn read(conn: &mut Conn, table: &SchemaTarget) -> Result<Self> {
        let Some((grantee, role)) = current_grantee(conn).await? else {
            return Ok(Self::default());
        };
        let rows: Vec<(String, u8)> = conn
            .exec(
                "SELECT PRIVILEGE_TYPE, 1 FROM information_schema.USER_PRIVILEGES
                  WHERE BINARY GRANTEE = ?
                 UNION ALL
                 SELECT PRIVILEGE_TYPE, 0 FROM information_schema.SCHEMA_PRIVILEGES
                  WHERE BINARY GRANTEE = ? AND BINARY TABLE_SCHEMA = ?
                 UNION ALL
                 SELECT PRIVILEGE_TYPE, 0 FROM information_schema.TABLE_PRIVILEGES
                  WHERE BINARY GRANTEE = ? AND BINARY TABLE_SCHEMA = ? AND BINARY TABLE_NAME = ?
                 UNION ALL
                 SELECT PRIVILEGE_TYPE, 2 FROM information_schema.SCHEMA_PRIVILEGES
                  WHERE BINARY GRANTEE = ? AND BINARY TABLE_SCHEMA = 'mysql'
                    AND PRIVILEGE_TYPE = 'LOCK TABLES'
                 UNION ALL
                 SELECT DISTINCT '', 3 FROM information_schema.SCHEMA_PRIVILEGES
                  WHERE BINARY GRANTEE = ? AND BINARY TABLE_SCHEMA <> ?
                    AND BINARY ? LIKE BINARY TABLE_SCHEMA",
                (
                    &grantee,
                    &grantee,
                    &table.catalog,
                    &grantee,
                    &table.catalog,
                    &table.name,
                    &grantee,
                    &grantee,
                    &table.catalog,
                    &table.catalog,
                ),
            )
            .await
            .map_err(map)?;
        let mut grants = Self {
            permissions_complete: role.is_none(),
            ..Self::default()
        };
        for (name, scope) in rows {
            match scope {
                1 => {
                    grants.target.insert(name.clone());
                    grants.global.insert(name);
                }
                2 => grants.system_read_lock = true,
                3 => grants.permissions_complete = false,
                _ => {
                    grants.target.insert(name);
                }
            }
        }
        grants.system_read_lock |= grants.global.contains("LOCK TABLES");
        Ok(grants)
    }

    fn permits(&self, permissions: &[&str]) -> Availability {
        if self.target.contains("LOCK TABLES")
            && self.target.contains("SELECT")
            && permissions.iter().all(|grant| self.target.contains(*grant))
        {
            Availability::Available
        } else if self.permissions_complete {
            Availability::PermissionDenied
        } else {
            Availability::Unknown
        }
    }

    fn dependency_visibility(&self) -> bool {
        self.system_read_lock
            && ["SELECT", "SHOW VIEW", "TRIGGER", "EVENT"]
                .iter()
                .all(|grant| self.global.contains(*grant))
    }
}

pub(super) async fn view_alter_rights(
    conn: &mut Conn,
    target: &SchemaTarget,
) -> Result<Availability> {
    let grants = Grants::read(conn, target).await?;
    Ok(
        if ["CREATE VIEW", "DROP"]
            .iter()
            .all(|grant| grants.target.contains(*grant))
        {
            Availability::Available
        } else if grants.permissions_complete {
            Availability::PermissionDenied
        } else {
            Availability::Unknown
        },
    )
}

pub(super) async fn stamp_existing(
    conn: &mut Conn,
    snapshot: &mut Snapshot,
    settings: &SessionSettings,
    budget: &mut Budget,
) -> Result<()> {
    snapshot
        .actions
        .insert(CREATE.into(), Availability::Unsupported);
    let grants = Grants::read(conn, &snapshot.target).await?;
    let write_context = verified_write_settings(conn, &snapshot.target, settings).await?;
    let ordinary = snapshot.object_identity.is_some()
        && write_context.is_some()
        && snapshot.coverage.get("native_definition") == Some(&Availability::Available)
        && snapshot
            .stable_definition
            .as_deref()
            .is_some_and(|definition| ordinary_definition(definition, Grammar::MySql));
    let engine = Engine::on(conn);
    if engine == Engine::MariaDb
        && ordinary
        && grants.dependency_visibility()
        && snapshot.dependencies.is_empty()
        && !snapshot.constraints.iter().any(|c| c.kind == "FOREIGN KEY")
    {
        read_inbound_foreign_keys(conn, snapshot, budget).await?;
        if snapshot.dependencies.is_empty() && no_opaque_declarations(conn).await? {
            snapshot
                .coverage
                .insert("dependencies".into(), Availability::Available);
        }
    }
    let closed_dependencies =
        snapshot.coverage.get("dependencies") == Some(&Availability::Available);
    for (action, permissions) in EXISTING {
        let additive = engine == Engine::MySql && action == "add_column";
        let permissions = if additive {
            &["ALTER", "CREATE", "INSERT"][..]
        } else {
            permissions
        };
        let availability = match grants.permits(permissions) {
            // Only independent and additive changes have a verified MySQL lock scope.
            _ if engine == Engine::MySql && !additive && action != "create_index" => {
                Availability::Unsupported
            }
            Availability::Available
                if !ordinary || (action != "create_index" && !additive && !closed_dependencies) =>
            {
                Availability::Unknown
            }
            available => available,
        };
        snapshot.actions.insert(action.into(), availability);
    }
    if engine == Engine::MySql {
        snapshot
            .coverage
            .insert("field_editing".into(), snapshot.actions["add_column"]);
        for column in &mut snapshot.columns {
            column
                .properties
                .insert("design_locked".into(), "true".into());
        }
    }
    if let (Some(id), Some(context)) = (&snapshot.concurrency, write_context) {
        snapshot.concurrency = Some(format!("{id}:{context}"));
    }
    Ok(())
}

async fn read_inbound_foreign_keys(
    conn: &mut Conn,
    snapshot: &mut Snapshot,
    budget: &mut Budget,
) -> Result<()> {
    let rows = budget
        .rows(
            conn,
            "SELECT FOR_NAME, ID FROM information_schema.INNODB_SYS_FOREIGN
              WHERE BINARY REF_NAME = BINARY CONCAT(?, '/', ?)
              ORDER BY BINARY FOR_NAME, BINARY ID",
            &snapshot.target,
        )
        .await?;
    for row in rows {
        snapshot.dependencies.push(Dependency {
            kind: "referencing_table".into(),
            name: super::value(&row, "FOR_NAME")?,
            native_definition: None,
        });
    }
    Ok(())
}

/// MariaDB cannot enumerate all table references in opaque SQL bodies.
/// Permit a closed scope only if application declarations are absent and any
/// vendor schemas match the definitions from the audited 11.8.6 bootstrap.
async fn no_opaque_declarations(conn: &mut Conn) -> Result<bool> {
    let bodies: Option<bool> = conn
        .query_first(
            "SELECT EXISTS(SELECT 1 FROM information_schema.TRIGGERS)
                 OR EXISTS(SELECT 1 FROM information_schema.EVENTS)
                 OR EXISTS(SELECT 1 FROM information_schema.VIEWS
                            WHERE BINARY TABLE_SCHEMA NOT IN ('mysql', 'sys'))
                 OR EXISTS(SELECT 1 FROM information_schema.ROUTINES
                            WHERE BINARY ROUTINE_SCHEMA NOT IN ('mysql', 'sys'))",
        )
        .await
        .map_err(map)?;
    if bodies != Some(false) {
        return Ok(false);
    }
    let groups: Vec<(String, Option<String>)> = conn
        .query(format!(
            "SELECT namespace, digest FROM (
                SELECT TABLE_SCHEMA AS namespace, 'view' AS object_kind, TABLE_NAME AS object_name,
                       SHA2(CONCAT_WS(':', HEX(TABLE_NAME), HEX(VIEW_DEFINITION), HEX(CHECK_OPTION),
                            HEX(DEFINER), HEX(SECURITY_TYPE)), 256) AS digest
                  FROM information_schema.VIEWS
                UNION ALL
                SELECT ROUTINE_SCHEMA, ROUTINE_TYPE, ROUTINE_NAME,
                       SHA2(CONCAT_WS(':', HEX(ROUTINE_NAME), HEX(ROUTINE_DEFINITION), HEX(SQL_MODE),
                            HEX(ROUTINE_TYPE), HEX(DEFINER), HEX(SECURITY_TYPE)), 256)
                  FROM information_schema.ROUTINES
            ) AS declarations
            ORDER BY BINARY namespace, BINARY object_kind, BINARY object_name
            LIMIT {}",
            MAX_GROUP_ITEMS + 1
        ))
        .await
        .map_err(map)?;
    if groups.len() > MAX_GROUP_ITEMS {
        return Ok(false);
    }
    for namespace in groups.chunk_by(|left, right| left.0 == right.0) {
        let expected = match namespace[0].0.as_str() {
            "mysql" => "b32770545b217cf2d92a31120ed6e339f829c560b093e832770dcf8ff4ac8509",
            "sys" => "9aff91e0d21f46fc204ea3a6f656916e9e6680d0bfc6a7cb8c060e3e98eb8c4c",
            _ => return Ok(false),
        };
        let mut digests = String::with_capacity(namespace.len() * 64);
        for (_, digest) in namespace {
            let Some(digest) = digest else {
                return Ok(false);
            };
            digests.push_str(digest);
        }
        if schema::hash(digests.as_bytes()) != expected {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn verify_trigger_visibility(conn: &mut Conn) -> Result<()> {
    let Some((grantee, _)) = current_grantee(conn).await? else {
        return Err(dependency_blocked());
    };
    let clear: Option<bool> = conn
        .exec_first(
            "SELECT EXISTS(SELECT 1 FROM information_schema.USER_PRIVILEGES
                            WHERE BINARY GRANTEE = ? AND PRIVILEGE_TYPE = 'TRIGGER')
                AND NOT EXISTS(SELECT 1 FROM information_schema.TRIGGERS)",
            (grantee,),
        )
        .await
        .map_err(map)?;
    if clear != Some(true) {
        return Err(dependency_blocked());
    }
    Ok(())
}

fn target(change: &Change) -> SchemaTarget {
    SchemaTarget {
        catalog: change.database.clone(),
        schema: change.schema().map(str::to_owned),
        kind: if change.action.is_view() {
            SchemaKind::View
        } else {
            SchemaKind::Table
        },
        name: change.table.clone(),
    }
}

fn dependency_blocked() -> Error {
    Error::failed_precondition(
        ErrorCode::SCHEMA_BLOCKED,
        "MariaDB could not prove the required structure or dependency scope",
    )
}

fn require(availability: Availability) -> Result<()> {
    match availability {
        Availability::Available => Ok(()),
        Availability::PermissionDenied => Err(Error::new(
            ErrorCode::METADATA_PERMISSION_DENIED,
            ErrorCategory::PermissionDenied,
            "MariaDB has not granted the required structure privilege",
        )),
        Availability::Unknown => Err(dependency_blocked()),
        _ => Err(schema::unsupported()),
    }
}

pub(super) fn require_action(snapshot: &Snapshot, change: &Change) -> Result<()> {
    if change.action.is_strict_create() && snapshot.exists {
        return Err(schema::name_conflict());
    }
    if !snapshot.exists && !change.action.is_strict_create() {
        return Err(schema::stale());
    }
    require(
        snapshot
            .actions
            .get(change.action.operation())
            .copied()
            .unwrap_or(Availability::NotImplemented),
    )
}

fn execution_policy(action: &Action) -> ExecutionPolicy {
    let protection = match action {
        Action::AlterView { .. } => ConcurrencyProtection::Optimistic,
        Action::DropView => ConcurrencyProtection::Unsupported,
        action if action.is_strict_create() => ConcurrencyProtection::NativeConflict,
        _ => ConcurrencyProtection::NativeLock,
    };
    ExecutionPolicy {
        atomicity: Atomicity::ImplicitCommit,
        protection,
    }
}

pub(super) async fn inspect(conn: &mut Conn, change: Change) -> Result<ChangeInspection> {
    let observed = snapshot(conn, target(&change)).await?;
    let metadata = inspect_observed(conn, &change, &observed).await?;
    Ok(ChangeInspection {
        metadata,
        policy: execution_policy(&change.action),
    })
}

async fn inspect_observed(
    conn: &mut Conn,
    change: &Change,
    observed: &Snapshot,
) -> Result<Inspection> {
    require_action(observed, change)?;
    if matches!(change.action, Action::AlterView { .. }) {
        views::inspect_candidate(conn, change, observed).await?;
        return Ok(Inspection {
            table: None,
            view_exists: Some(true),
            destination_exists: false,
            // The native ALTER keeps the name and explicit published column list.
            // The server resolves references in the new query before writing it.
            dependencies_known: true,
            native_additive: false,
        });
    }
    if matches!(change.action, Action::CreateView { .. }) {
        // Strict CREATE lets MariaDB arbitrate the vacant view name atomically.
        return Ok(Inspection {
            table: None,
            view_exists: Some(false),
            destination_exists: false,
            dependencies_known: true,
            native_additive: false,
        });
    }
    if change.action.is_strict_create() {
        // The engine arbitrates the name of a new, independent table.
        return Ok(Inspection {
            view_exists: None,
            table: None,
            destination_exists: false,
            dependencies_known: false,
            native_additive: true,
        });
    }
    let destination_exists = match &change.action {
        Action::CreateTable { .. } | Action::DropTable { if_exists: true } => {
            return Err(schema::unsupported());
        }
        Action::AddColumn { column }
            if column.identity || (!column.nullable && column.default.is_none()) =>
        {
            // An implicit backfill must never manufacture a default for existing rows.
            return Err(schema::unsupported());
        }
        Action::RenameTable { new_table } => {
            let destination = SchemaTarget {
                name: new_table.clone(),
                ..observed.target.clone()
            };
            validate_target(&destination)?;
            for grant in ["CREATE", "INSERT"] {
                require(privilege(conn, &destination, grant).await?)?;
            }
            let checks: Option<(bool, bool)> = conn
                .exec_first(
                    "SELECT EXISTS(SELECT 1 FROM information_schema.TABLES
                                    WHERE BINARY TABLE_SCHEMA = ? AND BINARY TABLE_NAME = ?),
                            EXISTS(SELECT 1 FROM information_schema.INNODB_SYS_FOREIGN
                                    WHERE BINARY REF_NAME = BINARY CONCAT(?, '/', ?))",
                    (
                        &destination.catalog,
                        &destination.name,
                        &destination.catalog,
                        &destination.name,
                    ),
                )
                .await
                .map_err(map)?;
            if let Some((exists, false)) = checks {
                exists
            } else {
                return Err(dependency_blocked());
            }
        }
        Action::CreateIndex { index, .. } => observed
            .indexes
            .iter()
            .any(|existing| existing.name.eq_ignore_ascii_case(index)),
        _ => false,
    };
    let native_additive =
        Engine::on(conn) == Engine::MySql && matches!(change.action, Action::AddColumn { .. });
    Ok(Inspection {
        view_exists: None,
        table: Some(table_evidence(observed)?),
        destination_exists,
        dependencies_known: !native_additive,
        native_additive,
    })
}

fn table_evidence(observed: &Snapshot) -> Result<Table> {
    let columns = observed
        .columns
        .iter()
        .map(|column| {
            Ok(TableColumn {
                name: column.name.clone(),
                kind: column.declared_type.clone(),
                nullable: column.nullable.ok_or_else(dependency_blocked)?,
                primary_key: (1u32..)
                    .zip(&observed.primary_key)
                    .find_map(|(rank, name)| (name == &column.name).then_some(rank))
                    .unwrap_or_default(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let indexes = observed
        .indexes
        .iter()
        .map(|index| {
            let simple = index
                .properties
                .get("index_type")
                .is_some_and(|kind| kind == "BTREE")
                && index
                    .parts
                    .iter()
                    .all(|part| !part.properties.contains_key("prefix_length"));
            Ok(Index {
                name: index.name.clone(),
                columns: index
                    .parts
                    .iter()
                    .map(|part| part.column.clone().ok_or_else(dependency_blocked))
                    .collect::<Result<_>>()?,
                unique: index.unique.ok_or_else(dependency_blocked)?,
                independent: simple && index.name != "PRIMARY",
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Table {
        definition: observed
            .stable_definition
            .clone()
            .ok_or_else(dependency_blocked)?,
        columns,
        indexes,
    })
}

pub(super) struct Applied {
    pub(super) execution: Execution,
    pub(super) retire: bool,
}

pub(super) async fn apply(
    conn: &mut Conn,
    steps: Vec<Step>,
    marker: RecoveryMarker,
) -> Result<Applied> {
    const MAX_STEPS: usize = 8;
    const MAX_PLAN_SQL: usize = 128 * 1024;
    if steps.is_empty()
        || steps.len() > MAX_STEPS
        || steps.iter().map(|step| step.sql.len()).sum::<usize>() > MAX_PLAN_SQL
    {
        return Err(limit());
    }
    if steps.iter().any(|step| {
        step.policy != execution_policy(&step.change.action)
            || step.policy.protection == ConcurrencyProtection::Unsupported
            || (step.policy.protection == ConcurrencyProtection::Optimistic && steps.len() != 1)
    }) {
        return Err(schema::unsupported());
    }
    SessionSettings::read(conn).await?.idle()?;
    if recovery_marker(conn).await? != marker {
        return Err(schema::stale());
    }
    let previous: u64 = conn
        .query_first("SELECT @@SESSION.lock_wait_timeout")
        .await
        .map_err(map)?
        .ok_or_else(schema::unsupported)?;
    if previous > 5 {
        conn.query_drop("SET SESSION lock_wait_timeout=5")
            .await
            .map_err(retired)?;
    }
    let mut applied = execute_steps(conn, steps).await;
    if !applied.retire
        && previous > 5
        && conn
            .exec_drop("SET SESSION lock_wait_timeout = ?", (previous,))
            .await
            .is_err()
    {
        applied.retire = true;
    }
    Ok(applied)
}

async fn execute_steps(conn: &mut Conn, steps: Vec<Step>) -> Applied {
    let count = steps.len();
    let mut results = Vec::with_capacity(count);
    let mut outcome = Outcome::Succeeded;
    let mut retire = false;
    for step in steps {
        let (state, error, close) = execute_step(conn, step).await;
        let done = results.len();
        retire = close || state == StepState::Unconfirmed;
        results.push(StepResult {
            state,
            error: error.map(|error| error.code().as_str().into()),
        });
        if state != StepState::Confirmed || (retire && results.len() < count) {
            outcome = match state {
                StepState::Unconfirmed => Outcome::Unknown,
                StepState::Confirmed => Outcome::Partial,
                _ if done == 0 => Outcome::Failed,
                _ => Outcome::Partial,
            };
            break;
        }
    }
    results.resize_with(count, || StepResult {
        state: StepState::NotRun,
        error: None,
    });
    Applied {
        execution: Execution {
            outcome,
            steps: results,
        },
        retire,
    }
}

async fn execute_step(conn: &mut Conn, step: Step) -> (StepState, Option<Error>, bool) {
    if step.change.schema().is_some() || !step.change.matches_target(&step.target) {
        return (StepState::NotRun, Some(schema::unsupported()), false);
    }
    if step.policy.protection == ConcurrencyProtection::Optimistic {
        if let Err(error) = views::verify_before_dispatch(conn, &step).await {
            let retire = error.code() == RETIRE;
            return (StepState::NotRun, Some(error), retire);
        }
        let (state, mut error, retire) = settle(crate::ddl::execute(conn, &step.sql, false).await);
        if state == StepState::Confirmed
            && conn.last_ok_packet().is_some_and(|ok| ok.warnings() > 0)
        {
            error = Some(Error::failed_precondition(
                ErrorCode::from_static("schema.view_alter_warning"),
                "MariaDB confirmed the change with warnings about the view definition",
            ));
        }
        return (state, error, retire);
    }
    let syntax = crate::ddl::syntax();
    if !compile(&step.change, &syntax).is_ok_and(|compiled| compiled.sql == step.sql) {
        return (StepState::NotRun, Some(schema::unsupported()), false);
    }
    let strict_create = step.change.action.is_strict_create();
    let lock_existing = step.policy.protection == ConcurrencyProtection::NativeLock;
    let observed = match snapshot_for_step(conn, step.target.clone(), strict_create).await {
        Ok(observed) => observed,
        Err(error) => {
            let retire = error.code() == RETIRE;
            return (StepState::NotRun, Some(error), retire);
        }
    };
    if let Err(error) = verify_step(conn, &step, &observed).await {
        return (StepState::NotRun, Some(error), false);
    }

    if lock_existing {
        // MariaDB's implicit DDL commit keeps this explicit native lock until
        // dispatch. Protected reads below cannot be replaced by an earlier snapshot.
        let system_locks = if Engine::on(conn) == Engine::MySql
            || matches!(step.change.action, Action::CreateIndex { .. })
        {
            ""
        } else {
            ", mysql.proc READ, mysql.event READ"
        };
        let lock = format!(
            "LOCK TABLES {} WRITE{system_locks}",
            target_name(&step.target)
        );
        if let Err(error) = conn.query_drop(lock).await {
            let known_rejected =
                super::server_code(&error).is_some() && !crate::error::is_query_interrupted(&error);
            let error = if known_rejected {
                map(error)
            } else {
                retired(error)
            };
            return (StepState::NotRun, Some(error), !known_rejected);
        }
        let checked = tokio::time::timeout(READ_TIMEOUT, async {
            let settings = SessionSettings::read(conn).await?;
            let locked = read_locked(conn, step.target.clone(), &settings).await?;
            verify_step(conn, &step, &locked).await?;
            // A trigger on another table can mention this target without locking it.
            // Inspect the visible trigger catalog just before sending the native DDL.
            if !system_locks.is_empty() {
                verify_trigger_visibility(conn).await?;
            }
            Ok::<(), Error>(())
        })
        .await;
        match checked {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                let failed = conn.query_drop("UNLOCK TABLES").await.is_err();
                return (StepState::NotRun, Some(error), failed);
            }
            Err(_) => {
                let timeout = Error::new(
                    RETIRE,
                    ErrorCategory::Timeout,
                    "MariaDB locked verification timed out",
                );
                return (StepState::NotRun, Some(timeout), true);
            }
        }
    }

    let (state, error, retire) = settle(crate::ddl::execute(conn, &step.sql, strict_create).await);
    if retire {
        return (state, error, retire);
    }
    // RENAME and DROP may have released the original target as part of DDL.
    // UNLOCK releases any remaining system or table locks either way.
    let cleanup_failed = lock_existing && conn.query_drop("UNLOCK TABLES").await.is_err();
    (state, error, cleanup_failed)
}

fn settle(acknowledgment: Acknowledgment) -> (StepState, Option<Error>, bool) {
    match acknowledgment {
        Acknowledgment::Confirmed => (StepState::Confirmed, None, false),
        Acknowledgment::Rejected(error) => (StepState::Rejected, Some(error), false),
        Acknowledgment::Unconfirmed(error) => (StepState::Unconfirmed, Some(error), true),
    }
}

async fn verify_step(conn: &mut Conn, step: &Step, observed: &Snapshot) -> Result<()> {
    if observed.target != step.target {
        return Err(schema::stale());
    }
    let inspection = inspect_observed(conn, &step.change, observed).await?;
    if observed.guard()? != step.guard {
        return Err(schema::stale());
    }
    if check_inspection(&step.change, &inspection, &crate::ddl::syntax())? != Effect::Apply {
        return Err(schema::unsupported());
    }
    Ok(())
}
