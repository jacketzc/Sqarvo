//! Strict-create witnesses retained only by the actor that committed the DDL.

use rusqlite::Connection;
use sqarvo_common::SessionId;
use sqarvo_driver_api::schema::{SchemaTarget, Snapshot, Step};

use super::{MAIN_DATABASE, snapshot};

/// Proof captured under the write lock for at most one plan on a native connection.
pub(crate) struct CreationWitness {
    epoch: i64,
    objects: Vec<CreatedObject>,
}

struct CreatedObject {
    target: SchemaTarget,
    identity: String,
    fingerprint: String,
    evidence: String,
}

impl CreationWitness {
    pub(super) fn capture(
        connection: &Connection,
        steps: &[Step],
        uses_file_uri: bool,
    ) -> Option<Self> {
        let mut objects = Vec::new();
        for step in steps
            .iter()
            .filter(|step| step.change.action.is_strict_create())
        {
            // The same write transaction established absence and executed CREATE.
            let original = snapshot(connection, step.target.clone(), uses_file_uri).ok()?;
            if !original.exists || original.target != step.target {
                return None;
            }
            objects.push(CreatedObject {
                target: original.target.clone(),
                identity: original.identity_evidence()?,
                fingerprint: original.guard().ok()?.fingerprint,
                evidence: SessionId::new().to_string(),
            });
        }
        if objects.is_empty() {
            return None;
        }
        Some(Self {
            epoch: data_version(connection).ok()?,
            objects,
        })
    }

    pub(super) fn corroborate(
        witness: &mut Option<Self>,
        connection: &Connection,
        snapshot: &mut Snapshot,
    ) {
        let Some(created) = witness.as_ref() else {
            return;
        };
        // The read transaction already pinned the same snapshot as the structure.
        // Unlike schema_version, data_version cannot be set by an external SQL
        // writer. It detects external commits even when the catalog cookie repeats.
        if data_version(connection).ok() != Some(created.epoch) {
            *witness = None;
            return;
        }
        let Some(original) = created
            .objects
            .iter()
            .find(|object| object.target == snapshot.target)
        else {
            return;
        };
        if snapshot.identity_evidence().as_deref() == Some(&original.identity)
            && snapshot
                .guard()
                .is_ok_and(|guard| guard.fingerprint == original.fingerprint)
        {
            snapshot.creation_evidence = Some(original.evidence.clone());
        }
    }
}

fn data_version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.pragma_query_value(Some(MAIN_DATABASE), "data_version", |row| row.get(0))
}
