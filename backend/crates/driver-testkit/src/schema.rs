//! Managed DDL policy conformance through the public driver session.

use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::DriverSession;
use sqarvo_driver_api::ddl::{Action, Change};
use sqarvo_driver_api::schema::{
    Atomicity, Availability, ConcurrencyProtection, ExecutionPolicy, SchemaTarget, Step,
};

/// Compile an eligible fixture change and reject altered guarantees as unsupported before dispatch.
///
/// The caller supplies an isolated, quiescent fixture and the guarantees documented by the driver.
/// The returned valid step is available for a separate native execution assertion.
pub async fn schema_policy_is_enforced(
    session: &dyn DriverSession,
    target: SchemaTarget,
    action: Action,
    expected: ExecutionPolicy,
) -> Result<Step> {
    let original = session.schema_snapshot(target).await?;
    if original.actions.get(action.operation()) != Some(&Availability::Available) {
        return Err(Error::internal(
            "Managed DDL policy fixture must offer the requested change",
        ));
    }
    let change = Change {
        database: original.target.catalog.clone(),
        table: original.target.name.clone(),
        action,
    };
    let inspection = session.schema_inspect(change.clone()).await?;
    if inspection.policy != expected || expected.protection == ConcurrencyProtection::Unsupported {
        return Err(Error::internal(
            "Managed DDL inspection did not report the expected supported policy",
        ));
    }
    let sql = session.schema_compile(&change, &original, &inspection)?.sql;
    let step = Step {
        guard: original.guard()?,
        target: original.target,
        change,
        policy: inspection.policy,
        sql,
    };
    let marker = session.schema_recovery_marker().await?;
    let opposite_atomicity = match expected.atomicity {
        Atomicity::Transactional => Atomicity::ImplicitCommit,
        Atomicity::ImplicitCommit => Atomicity::Transactional,
    };
    let forged_protection = if expected.protection == ConcurrencyProtection::NativeLock {
        ConcurrencyProtection::Optimistic
    } else {
        ConcurrencyProtection::NativeLock
    };
    for policy in [
        ExecutionPolicy {
            protection: ConcurrencyProtection::Unsupported,
            ..expected
        },
        ExecutionPolicy {
            protection: forged_protection,
            ..expected
        },
        ExecutionPolicy {
            atomicity: opposite_atomicity,
            ..expected
        },
    ] {
        let forged = Step {
            policy,
            ..step.clone()
        };
        match session.schema_apply(vec![forged], marker.clone()).await {
            Err(error) if error.code() == ErrorCode::CAPABILITY_UNSUPPORTED => {}
            Err(error) => {
                return Err(Error::internal(
                    "Managed DDL rejected a forged policy with the wrong error code",
                )
                .with_source(error));
            }
            Ok(_) => {
                return Err(Error::internal(
                    "Managed DDL did not reject a forged execution policy before dispatch",
                ));
            }
        }
        let current = session.schema_snapshot(step.target.clone()).await?;
        if current.target != step.target || current.guard()? != step.guard {
            return Err(Error::internal(
                "Managed DDL changed the target structure after rejecting a forged policy",
            ));
        }
    }
    Ok(step)
}
