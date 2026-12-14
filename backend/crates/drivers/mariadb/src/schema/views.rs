//! Native view alteration with an optimistic check on the structure connection.

use std::time::Duration;

use mysql_async::{Conn, prelude::Queryable};
use sqarvo_common::{Error, ErrorCategory, Result};
use sqarvo_driver_api::ddl::compiler::Compiled;
use sqarvo_driver_api::ddl::view::{compile_snapshot_alter, mariadb_merge_source};
use sqarvo_driver_api::ddl::{Action, Change};
use sqarvo_driver_api::schema::{self, Availability, SchemaKind, SchemaTarget, Snapshot, Step};

use super::{
    READ_TIMEOUT, RETIRE, SessionSettings, map, preview, read_locked, recovery_marker, retired,
    validate_target, verified_write_settings, writes,
};

pub(super) async fn stamp(
    conn: &mut Conn,
    snapshot: &mut Snapshot,
    settings: &SessionSettings,
) -> Result<()> {
    let (availability, reason) = eligibility(conn, snapshot, settings).await?;
    snapshot.actions.insert("alter_view".into(), availability);
    if let Some(reason) = reason {
        snapshot
            .options
            .insert("alter_view_reason".into(), reason.into());
    }
    Ok(())
}

async fn eligibility(
    conn: &mut Conn,
    snapshot: &mut Snapshot,
    settings: &SessionSettings,
) -> Result<(Availability, Option<&'static str>)> {
    use Availability::{Available, PermissionDenied, Unknown, Unsupported};

    let grants = writes::view_alter_rights(conn, &snapshot.target).await?;
    if grants == PermissionDenied {
        return Ok((PermissionDenied, None));
    }
    let (Some(query), Some(definer)) = (
        snapshot.view_query.as_deref(),
        snapshot.options.get("definer"),
    ) else {
        return Ok((Unsupported, Some("native_definition")));
    };
    let Some((account, collation)) = conn
        .query_first::<(String, String), _>("SELECT CURRENT_USER(), @@collation_connection")
        .await
        .map_err(map)?
    else {
        return Ok((Unknown, Some("session")));
    };
    if account != *definer {
        return Ok((PermissionDenied, None));
    }
    let Some(context) = verified_write_settings(conn, &snapshot.target, settings).await? else {
        return Ok((Unknown, Some("session")));
    };
    if grants != Available
        || snapshot
            .options
            .get("character_set_client")
            .map(String::as_str)
            != Some("utf8mb4")
        || snapshot.options.get("collation_connection") != Some(&collation)
    {
        return Ok((Unknown, Some("session")));
    }
    let change = Change {
        database: snapshot.target.catalog.clone(),
        table: snapshot.target.name.clone(),
        action: Action::AlterView {
            query: query.into(),
        },
    };
    if compile_snapshot_alter(&change, &crate::ddl::syntax(), snapshot).is_err() {
        return Ok((Unsupported, Some("native_definition")));
    }
    let marker = recovery_marker(conn).await?;
    let revision = format!(
        "mariadb-view-v1:{}:{context}:{}",
        marker.scope,
        snapshot.guard()?.fingerprint
    );
    snapshot.revision_identity = Some(schema::hash(revision.as_bytes()));
    Ok((Available, None))
}

/// Validate the candidate without preparing or evaluating the user's draft query.
pub(super) async fn inspect_candidate(
    conn: &mut Conn,
    change: &Change,
    observed: &Snapshot,
) -> Result<Compiled> {
    let compiled = compile_snapshot_alter(change, &crate::ddl::syntax(), observed)?;
    let Action::AlterView { query } = &change.action else {
        return Err(schema::unsupported());
    };
    if observed
        .options
        .get("algorithm")
        .is_some_and(|value| value == "MERGE")
    {
        let source = mariadb_merge_source(query, &change.database)?;
        let target = SchemaTarget {
            catalog: change.database.clone(),
            schema: None,
            kind: SchemaKind::Table,
            name: source.name,
        };
        validate_target(&target)?;
        preview::require_local_table(conn, &target).await?;
    }
    // The native ALTER has an explicit published column list. The server checks
    // arity and reference permissions before applying it.
    Ok(compiled)
}

pub(super) async fn verify_before_dispatch(conn: &mut Conn, step: &Step) -> Result<()> {
    tokio::time::timeout(READ_TIMEOUT + Duration::from_secs(1), async {
        let settings = SessionSettings::read(conn).await?;
        settings.idle()?;
        conn.query_drop("START TRANSACTION READ ONLY")
            .await
            .map_err(retired)?;
        let result = async {
            let observed = read_locked(conn, step.target.clone(), &settings).await?;
            if !observed.exists || observed.target != step.target {
                return Err(schema::stale());
            }
            super::writes::require_action(&observed, &step.change)?;
            if observed.guard()? != step.guard {
                return Err(schema::stale());
            }
            let compiled = inspect_candidate(conn, &step.change, &observed).await?;
            if compiled.sql != step.sql {
                return Err(schema::stale());
            }
            Ok(())
        }
        .await;
        // The native ALTER has its own implicit commit. The final comparison
        // is optimistic once this private metadata read transaction releases.
        conn.query_drop("ROLLBACK AND NO CHAIN NO RELEASE")
            .await
            .map_err(retired)?;
        result
    })
    .await
    .map_err(|_| {
        Error::new(
            RETIRE,
            ErrorCategory::Timeout,
            "MariaDB did not complete the final view check before its deadline",
        )
    })?
}
