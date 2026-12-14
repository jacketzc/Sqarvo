use serde_json::{Value, json};
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_connection::SessionHandle;
use sqarvo_driver_api::ddl::{Action, Syntax, Table};
use sqarvo_driver_api::schema::{
    self as structure, Atomicity, ConcurrencyProtection, SchemaKind, SchemaTarget, Step,
};
use tokio::time::timeout;

use super::{
    Call, EXECUTE, Outcome, PREFLIGHT, audit, authorize, gate, ledger, proposed_schema, risk,
    same_authorization, schema, stop_before, stopped, target, unsupported, warnings,
};
use crate::access::AuthorizedContext;
use crate::policy::ddl::{self as policy, Effect};
use crate::server::ServerContext;

struct Prepared {
    effect: Effect,
    syntax: Syntax,
    table: Option<Table>,
    redacted_sql: Option<String>,
    step: Option<Step>,
}

async fn prepare(
    server: &ServerContext,
    call: &Call,
    auth: &AuthorizedContext,
    handle: &SessionHandle,
    lease: &sqarvo_connection::SchemaLease<'_>,
) -> Result<Prepared> {
    let current = authorize(server, call).await?;
    same_authorization(auth, &current)?;
    let syntax = handle.ddl_syntax().ok_or_else(unsupported)?;
    let change = &call.request.change;
    let target = SchemaTarget {
        catalog: change.database.clone(),
        schema: None,
        kind: SchemaKind::Table,
        name: change.table.clone(),
    };
    let observed = lease.snapshot(target.clone()).await?;
    let inspection = lease.inspect(change.clone()).await?;
    if inspection.policy.atomicity != Atomicity::ImplicitCommit
        || !matches!(
            inspection.policy.protection,
            ConcurrencyProtection::NativeLock | ConcurrencyProtection::NativeConflict
        )
    {
        return Err(structure::unsupported());
    }
    let effect = policy::check_inspection(change, &inspection.metadata, &syntax)?;
    let (step, redacted_sql) = if matches!(effect, Effect::Apply) {
        let compiled = lease.compile(change, &observed, &inspection)?;
        (
            Some(Step {
                target,
                guard: observed.guard()?,
                policy: inspection.policy,
                change: change.clone(),
                sql: compiled.sql,
            }),
            Some(compiled.redacted_sql),
        )
    } else {
        (None, None)
    };
    Ok(Prepared {
        effect,
        syntax,
        table: inspection.metadata.table,
        redacted_sql,
        step,
    })
}

pub(super) async fn execute(
    server: &ServerContext,
    call: &Call,
    auth: &AuthorizedContext,
    handle: &SessionHandle,
) -> Outcome {
    if profile_read_only(auth) {
        return Outcome::rejected(
            "not_started",
            Error::failed_precondition(
                ErrorCode::SCHEMA_BLOCKED,
                "The selected MySQL profile is read-only",
            ),
        );
    }
    let preflight = stop_before(server, call, PREFLIGHT, async {
        let lease = handle.schema_lease(None).await?;
        let plan = prepare(server, call, auth, handle, &lease).await?;
        let marker = lease.recovery_marker().await?;
        Ok((lease, plan, marker))
    })
    .await;
    let (lease, plan, marker) = match preflight {
        Ok(prepared) => prepared,
        Err(error) => return Outcome::rejected("not_started", error),
    };
    let Some(step) = plan.step else {
        return match plan.effect {
            Effect::AlreadyExists => Outcome::completed("already_exists"),
            Effect::AlreadyAbsent => Outcome::completed("already_absent"),
            Effect::Apply => Outcome::rejected("not_started", unsupported()),
        };
    };
    let intent = Outcome {
        state: "not_started",
        effect: "none",
        error: None,
    };
    if !audit(server, call, "intent", &intent).await {
        return Outcome::rejected(
            "not_started",
            Error::internal("The DDL intent audit record was not persisted"),
        );
    }
    let dispatched = match gate(server, call, auth, || {
        lease.dispatch_apply(vec![step], marker)
    })
    .await
    {
        Ok(dispatched) => dispatched,
        Err(error) => return Outcome::rejected("not_started", error),
    };
    let reply = tokio::select! {
        biased;
        reply = timeout(EXECUTE, dispatched) => reply.ok(),
        () = stopped(server, call) => None,
    };
    match reply {
        Some(Ok(execution)) => match execution.outcome {
            structure::Outcome::Succeeded => Outcome::completed("applied"),
            structure::Outcome::Failed => Outcome::rejected(
                "failed",
                Error::failed_precondition(
                    ErrorCode::SCHEMA_BLOCKED,
                    "MySQL rejected the managed operation during native validation or execution",
                ),
            ),
            structure::Outcome::Partial | structure::Outcome::Unknown => Outcome::unknown(),
        },
        Some(Err(_)) | None => Outcome::unknown(),
    }
}

pub(super) async fn preview(
    server: &ServerContext,
    call: &Call,
    auth: &AuthorizedContext,
    handle: &SessionHandle,
) -> Result<Value> {
    let lease = handle.schema_lease(None).await?;
    let plan = prepare(server, call, auth, handle, &lease).await?;
    let current = plan
        .table
        .as_ref()
        .map_or(Value::Null, |table| schema(table, true));
    let proposed = if plan.step.is_some() {
        proposed_schema(call, &current)
    } else {
        current.clone()
    };
    let mut blockers = Vec::new();
    let operation = call.request.change.action.operation();
    let tool = match &call.request.change.action {
        Action::AddColumn { .. }
        | Action::DropColumn { .. }
        | Action::RenameColumn { .. }
        | Action::RenameTable { .. } => "alter_table",
        _ => operation,
    };
    if !server.config().tools().allows(tool) {
        blockers.push("tool_disabled");
    }
    if auth.read_only() {
        blockers.push("read_only");
    }
    if profile_read_only(auth) {
        blockers.push("profile_read_only");
    }
    let directory = server.audit().dir().to_owned();
    match tokio::task::spawn_blocking(move || ledger::has_unresolved(&directory)).await {
        Ok(Ok(false)) => {}
        Ok(Ok(true)) => blockers.push("mcp.ddl_unresolved"),
        _ => blockers.push("ddl_state_unavailable"),
    }
    Ok(json!({
        "operation": operation, "target": target(call), "driver": "mysql",
        "current_schema": current, "proposed_schema": proposed,
        "generated_sql": plan.redacted_sql, "generated_sql_redacted": plan.step.is_some(),
        "risk_level": risk(call), "transactional_ddl": false, "implicit_commit": true,
        "reversible": false, "warnings": warnings(call, Some(&plan.syntax)),
        "can_execute": blockers.is_empty(), "blockers": blockers,
    }))
}

fn profile_read_only(auth: &AuthorizedContext) -> bool {
    auth.profile
        .as_ref()
        .and_then(|profile| profile.params.properties.get("read_only"))
        .is_some_and(|value| value.trim() == "1" || value.trim().eq_ignore_ascii_case("true"))
}
