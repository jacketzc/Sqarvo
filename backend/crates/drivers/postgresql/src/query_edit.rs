//! Native provenance and guarded writes for direct PostgreSQL query projections.

use std::collections::HashSet;

use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::table_data::invalid_change;
use sqarvo_driver_api::{
    ChangeOutcome, ColumnChange, ColumnDefault, ColumnMeta, ObjectKind, ObjectRef, PrimaryKey,
    PrimaryKeyColumn, QualifiedName, QueryEditTarget, QueryWriteGuard, RowKey, Value,
};
use sqarvo_sql_analysis::DirectProjection;
use tokio_postgres::{Client, Column, Row, Statement, types::Type};

use crate::catalog::quote;
use crate::session::Session;
use crate::value::{Bind, decode_row, describe, type_name};

// Resolve through the user's actual search_path with PostgreSQL's regclass
// lookup. Comparison operators are explicit even if pg_catalog is last in it.
const SOURCE: &str = r"
    SELECT pg_catalog.current_database()::pg_catalog.text, n.nspname::pg_catalog.text,
        c.relname::pg_catalog.text,
        pg_catalog.concat_ws(':', n.oid, n.xmin, c.xmin, pg_catalog.pg_relation_filenode(c.oid),
            i.indexrelid, i.xmin, con.oid, con.xmin),
        i.indnkeyatts, a.attnum, a.attname::pg_catalog.text, a.atttypid, a.atttypmod,
        NOT a.attnotnull, a.attgenerated::pg_catalog.text,
        pg_catalog.concat_ws(':', a.xmin, a.attcollation, d.oid, d.xmin),
        CASE WHEN slot.num OPERATOR(pg_catalog.<) i.indnkeyatts
            THEN slot.num OPERATOR(pg_catalog.+) 1 END,
        opc.opcdefault AND am.amname OPERATOR(pg_catalog.=) 'btree'
            AND opns.nspname OPERATOR(pg_catalog.=) 'pg_catalog'
            AND i.indcollation[slot.num] OPERATOR(pg_catalog.=) a.attcollation,
        pg_catalog.has_table_privilege(c.oid, 'DELETE')
    FROM pg_catalog.pg_class c
    JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
    JOIN pg_catalog.pg_am heap ON heap.oid OPERATOR(pg_catalog.=) c.relam
    JOIN pg_catalog.pg_index i ON i.indrelid OPERATOR(pg_catalog.=) c.oid
    JOIN pg_catalog.pg_constraint con ON con.conindid OPERATOR(pg_catalog.=) i.indexrelid
        AND con.conrelid OPERATOR(pg_catalog.=) c.oid AND con.contype OPERATOR(pg_catalog.=) 'p'
    JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) c.oid
    LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid OPERATOR(pg_catalog.=) c.oid
        AND d.adnum OPERATOR(pg_catalog.=) a.attnum
    CROSS JOIN LATERAL (SELECT pg_catalog.array_position(i.indkey, a.attnum) AS num) slot
    LEFT JOIN pg_catalog.pg_opclass opc ON opc.oid OPERATOR(pg_catalog.=) i.indclass[slot.num]
    LEFT JOIN pg_catalog.pg_namespace opns ON opns.oid OPERATOR(pg_catalog.=) opc.opcnamespace
    LEFT JOIN pg_catalog.pg_am am ON am.oid OPERATOR(pg_catalog.=) opc.opcmethod
    WHERE c.oid OPERATOR(pg_catalog.=) $2
      AND c.oid OPERATOR(pg_catalog.=) pg_catalog.to_regclass($1)::pg_catalog.oid
      AND c.relkind OPERATOR(pg_catalog.=) 'r'
      AND (c.relpersistence OPERATOR(pg_catalog.=) 'p' OR c.relpersistence OPERATOR(pg_catalog.=) 'u')
      AND heap.amname OPERATOR(pg_catalog.=) 'heap' AND NOT c.relhassubclass AND NOT c.relhasrules
      AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_inherits inh
        WHERE inh.inhrelid OPERATOR(pg_catalog.=) c.oid)
      AND pg_catalog.pg_relation_filenode(c.oid) IS NOT NULL
      AND n.nspname OPERATOR(pg_catalog.<>) 'information_schema'
      AND pg_catalog.left(n.nspname::pg_catalog.text, 3) OPERATOR(pg_catalog.<>) 'pg_'
      AND i.indisprimary AND i.indisunique AND i.indisvalid AND i.indisready
      AND i.indislive AND i.indimmediate AND con.convalidated AND NOT con.condeferrable
      AND a.attnum OPERATOR(pg_catalog.>) 0 AND NOT a.attisdropped
      AND pg_catalog.current_setting('transaction_read_only') OPERATOR(pg_catalog.=) 'off'
      AND pg_catalog.current_setting('transaction_isolation') OPERATOR(pg_catalog.=) 'read committed'
      AND pg_catalog.has_database_privilege(pg_catalog.current_database(), 'TEMP')
      AND pg_catalog.has_table_privilege(c.oid, 'UPDATE, DELETE')
      AND pg_catalog.has_any_column_privilege(c.oid, 'UPDATE')
    ORDER BY a.attnum USING OPERATOR(pg_catalog.<)
    LIMIT 1601
";

struct Attribute {
    number: i16,
    name: String,
    type_oid: u32,
    modifier: i32,
    nullable: bool,
    generated: String,
    version: String,
    key_position: Option<i32>,
    native_key: Option<bool>,
}

impl Attribute {
    fn read(row: &Row) -> std::result::Result<Self, tokio_postgres::Error> {
        Ok(Self {
            number: row.try_get(5)?,
            name: row.try_get(6)?,
            type_oid: row.try_get(7)?,
            modifier: row.try_get(8)?,
            nullable: row.try_get(9)?,
            generated: row.try_get(10)?,
            version: row.try_get(11)?,
            key_position: row.try_get(12)?,
            native_key: row.try_get(13)?,
        })
    }

    fn editable(&self) -> bool {
        self.generated.is_empty()
            && Type::from_oid(self.type_oid).is_some_and(|ty| {
                key_type(&ty) || matches!(ty, Type::TIME | Type::JSON | Type::JSONB)
            })
    }

    fn definition(&self) -> impl std::fmt::Debug + '_ {
        (
            self.number,
            &self.name,
            self.type_oid,
            self.modifier,
            self.nullable,
            &self.generated,
            &self.version,
            self.key_position,
        )
    }

    fn column(&self) -> ColumnMeta {
        let ty = Type::from_oid(self.type_oid);
        ColumnMeta {
            name: self.name.clone(),
            ordinal: u32::try_from(self.number).unwrap_or_default(),
            column_type: ty.as_ref().map_or_else(
                || sqarvo_driver_api::ColumnType::Unsupported {
                    type_name: String::new(),
                },
                |ty| describe(ty, self.modifier),
            ),
            nullable: self.nullable,
            original_type_name: ty.as_ref().map(type_name),
            default_value: ColumnDefault::Unspecified,
            character_set: None,
            collation: None,
        }
    }
}

fn key_type(ty: &Type) -> bool {
    matches!(
        *ty,
        Type::BOOL
            | Type::INT2
            | Type::INT4
            | Type::INT8
            | Type::OID
            | Type::TEXT
            | Type::VARCHAR
            | Type::BPCHAR
            | Type::NAME
            | Type::BYTEA
            | Type::UUID
            | Type::NUMERIC
            | Type::FLOAT4
            | Type::FLOAT8
            | Type::DATE
            | Type::TIMESTAMP
            | Type::TIMESTAMPTZ
    )
}

struct Source {
    object: ObjectRef,
    attributes: Vec<Attribute>,
    primary_key: PrimaryKey,
    version: String,
    can_delete: bool,
}

impl Source {
    async fn read(
        session: &Session,
        oid: u32,
        lookup: &str,
    ) -> std::result::Result<Option<Self>, tokio_postgres::Error> {
        let rows = session.client.query(SOURCE, &[&lookup, &oid]).await?;
        let Some(head) = rows.first() else {
            return Ok(None);
        };
        if !grid_write_safe(session, oid).await? {
            return Ok(None);
        }
        let database: String = head.try_get(0)?;
        if database != session.database || rows.len() > 1600 {
            return Ok(None);
        }
        let object = ObjectRef {
            session_id: session.id,
            qualified_name: QualifiedName::new(
                Some(database),
                Some(head.try_get(1)?),
                head.try_get::<_, String>(2)?,
            ),
            kind: ObjectKind::Table,
        };
        let relation_version: String = head.try_get(3)?;
        let key_size: i16 = head.try_get(4)?;
        let attributes = rows
            .iter()
            .map(Attribute::read)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let Some(primary_key) = primary_key(&attributes, key_size) else {
            return Ok(None);
        };
        // A relfilenode change rejects TRUNCATE/rewrites. Tuple generations also
        // catch structural changes that retain the table OID and its storage.
        let definition = {
            let attributes = attributes
                .iter()
                .map(Attribute::definition)
                .collect::<Vec<_>>();
            format!("{relation_version}\n{attributes:?}")
        };
        let version = format!(
            "{oid}:{}",
            sqarvo_driver_api::schema::hash(definition.as_bytes())
        );
        Ok(Some(Self {
            object,
            attributes,
            primary_key,
            version,
            can_delete: head.try_get(14)?,
        }))
    }

    fn target(self, origins: &[String]) -> Option<QueryEditTarget> {
        let schema = self
            .attributes
            .iter()
            .map(Attribute::column)
            .collect::<Vec<_>>();
        if origins.iter().any(|name| {
            !self
                .attributes
                .iter()
                .any(|attribute| attribute.name == *name && attribute.editable())
        }) {
            return None;
        }
        let mut target = QueryEditTarget::from_origins(
            self.object,
            &schema,
            self.primary_key,
            origins,
            self.version,
        )?;
        target.can_delete &= self.can_delete;
        Some(target)
    }
}

fn primary_key(attributes: &[Attribute], size: i16) -> Option<PrimaryKey> {
    let mut columns = Vec::new();
    for attribute in attributes {
        let Some(position) = attribute.key_position else {
            continue;
        };
        if attribute.nullable
            || attribute.native_key != Some(true)
            || !Type::from_oid(attribute.type_oid).is_some_and(|ty| key_type(&ty))
        {
            return None;
        }
        columns.push(PrimaryKeyColumn {
            name: attribute.name.clone(),
            position: u32::try_from(position).ok()?,
        });
    }
    columns.sort_unstable_by_key(|column| column.position);
    if columns.is_empty()
        || columns.len() != usize::try_from(size).ok()?
        || !(1..)
            .zip(&columns)
            .all(|(position, column)| position == column.position)
    {
        return None;
    }
    Some(PrimaryKey::new(columns))
}

/// Candidate bound to the catalog generation and the server's prepared columns.
pub(crate) struct Candidate {
    target: QueryEditTarget,
    statement: Statement,
}

impl Candidate {
    /// Confirm the descriptor from the execution packet. A changed result
    /// shape is unreadable with the metadata from the initial native Parse.
    pub(crate) fn observe(self, executed: &[Column]) -> Result<Option<QueryEditTarget>> {
        let native = self.statement.columns();
        if executed.len() != native.len()
            || executed.iter().zip(native).any(|(actual, expected)| {
                actual.type_() != expected.type_()
                    || actual.type_modifier() != expected.type_modifier()
                    || actual.name() != expected.name()
            })
        {
            return Err(crate::error::invalid_value());
        }
        let same_origins = executed.iter().zip(native).all(|(actual, expected)| {
            actual.table_oid() == expected.table_oid() && actual.column_id() == expected.column_id()
        });
        Ok(same_origins.then_some(self.target))
    }
}

/// Preflight on the idle execution connection under its current operation budget.
/// Issue a proof only after observing the independent native execution descriptor.
pub(crate) async fn prepare(
    session: &Session,
    projection: DirectProjection,
    statement: &Statement,
) -> std::result::Result<Option<Candidate>, tokio_postgres::Error> {
    let columns = statement.columns();
    let Some(oid) = columns.first().and_then(Column::table_oid) else {
        return Ok(None);
    };
    let mut output_names = HashSet::new();
    if !columns.iter().all(|column| {
        column.table_oid() == Some(oid)
            && column.column_id().is_some_and(|id| id > 0)
            && output_names.insert(column.name())
    }) {
        return Ok(None);
    }
    let lookup = qualified(projection.catalog.as_deref(), &projection.table);
    let Some(source) = Source::read(session, oid, &lookup).await? else {
        return Ok(None);
    };
    let actual = &source.object.qualified_name;
    if actual.name != projection.table
        || projection
            .catalog
            .as_ref()
            .is_some_and(|schema| actual.schema.as_ref() != Some(schema))
    {
        return Ok(None);
    }
    let origins = columns
        .iter()
        .map(|column| {
            let attribute = source
                .attributes
                .iter()
                .find(|attribute| Some(attribute.number) == column.column_id())?;
            (column.type_().oid() == attribute.type_oid
                && column.type_modifier() == attribute.modifier)
                .then(|| attribute.name.clone())
        })
        .collect::<Option<Vec<_>>>();
    let Some(origins) = origins else {
        return Ok(None);
    };
    if projection
        .columns
        .as_ref()
        .is_some_and(|names| *names != origins)
        || (projection.columns.is_none()
            && !source
                .attributes
                .iter()
                .map(|attribute| &attribute.name)
                .eq(&origins))
    {
        return Ok(None);
    }
    Ok(source.target(&origins).map(|target| Candidate {
        target,
        statement: statement.clone(),
    }))
}

fn qualified(schema: Option<&str>, table: &str) -> String {
    schema.map_or_else(
        || quote(table),
        |schema| format!("{}.{}", quote(schema), quote(table)),
    )
}

/// Catalog identity used by the connection manager's existing table action scope.
pub(crate) fn table_oid(target: &QueryEditTarget) -> Option<u32> {
    target.version.split_once(':')?.0.parse().ok()
}

pub(crate) fn validate_object(object: &ObjectRef, guard: &QueryWriteGuard) -> Result<()> {
    if *object != guard.target.object {
        return Err(stale());
    }
    Ok(())
}

/// A grid batch needs each submitted key to keep its identity until its statement runs.
pub(crate) async fn grid_write_safe(
    session: &Session,
    oid: u32,
) -> std::result::Result<bool, tokio_postgres::Error> {
    session
        .client
        .query_one(
            "SELECT NOT pg_catalog.row_security_active($1::pg_catalog.oid)
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_trigger
               WHERE tgrelid = $1 AND tgenabled <> 'D' AND NOT tgisinternal
                 AND (tgtype & 28) <> 0)
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_rewrite
               WHERE ev_class = $1 AND ev_enabled <> 'D')
           AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint
               WHERE confrelid = $1 AND contype = 'f'
                 AND (confupdtype NOT IN ('a', 'r') OR confdeltype NOT IN ('a', 'r')))",
            &[&oid],
        )
        .await?
        .try_get(0)
}

pub(crate) fn grid_write_side_effects() -> Error {
    Error::failed_precondition(
        ErrorCode::TABLE_DATA_READ_ONLY,
        "PostgreSQL grid editing cannot prove row identity for this table's triggers, rules, cascading references or row security. Use native SQL for intentional writes.",
    )
}

/// Catalog SELECTs can retain stale metadata in a fixed-snapshot transaction,
/// while the native parser and relcache already use the new table definition.
/// Gate the actual write scope, including transactions using a session default.
pub(crate) async fn ensure_write_isolation(session: &Session) -> Result<()> {
    let row = session
        .bounded(session.client.query_one(
            "SELECT pg_catalog.current_setting('transaction_isolation')",
            &[],
        ))
        .await?;
    if crate::catalog::get::<&str>(&row, 0)? != "read committed" {
        return Err(Error::failed_precondition(
            ErrorCode::TABLE_DATA_READ_ONLY,
            "PostgreSQL grid editing requires Read Committed for current table metadata",
        ));
    }
    Ok(())
}

/// Lock through the verified security-invoker view to cover its exact base
/// OID. This excludes concurrent table definition changes while allowing
/// ordinary row writes to contend at the original-value check.
pub(crate) async fn lock_pinned(session: &Session, view: &str) -> Result<()> {
    let sql = format!("LOCK TABLE {view} IN SHARE UPDATE EXCLUSIVE MODE");
    session.bounded(session.client.batch_execute(&sql)).await
}

/// Call after the existing DML target is pinned to its native OID within the
/// write scope. The acquired relation protection must outlive the guarded DML.
pub(crate) async fn verify_pinned(
    session: &Session,
    guard: &QueryWriteGuard,
    pinned_oid: u32,
) -> Result<()> {
    let target = &guard.target;
    if table_oid(target) != Some(pinned_oid) {
        return Err(stale());
    }
    let (schema, name) = session.relation_scope(&target.object)?;
    let lookup = qualified(Some(schema), name);
    let source = session
        .bounded(Source::read(session, pinned_oid, &lookup))
        .await?;
    let origins = target
        .columns
        .iter()
        .map(|column| column.name.clone())
        .collect::<Vec<_>>();
    if source.and_then(|source| source.target(&origins)).as_ref() != Some(target) {
        return Err(stale());
    }
    Ok(())
}

fn stale() -> Error {
    Error::failed_precondition(
        ErrorCode::SCHEMA_STALE,
        "PostgreSQL query edit target or primary key changed. Run the query again before editing",
    )
}

/// Use the same native equality for both the lock read and its follow-up DML.
pub(crate) fn key_predicate(key: &PrimaryKey, offset: usize) -> String {
    key.columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            format!(
                "{} OPERATOR(pg_catalog.=) ${}",
                quote(&column.name),
                offset + index + 1
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Read the original projection through the already pinned DML target. Hold
/// the row lock until the caller has settled the guarded change.
pub(crate) async fn compare_original(
    session: &Session,
    pinned_sql: &str,
    primary_key: &PrimaryKey,
    key: &RowKey,
    originals: &[ColumnChange],
) -> Result<Option<ChangeOutcome>> {
    if !key.matches(primary_key)
        || key
            .values
            .iter()
            .any(|value| value.is_null() || !lossless(value))
    {
        return Err(invalid_change(
            "PostgreSQL query edit requires a complete native primary key",
        ));
    }
    let columns = originals
        .iter()
        .map(|column| quote(&column.column))
        .collect::<Vec<_>>()
        .join(", ");
    let predicate = key_predicate(primary_key, 0);
    let sql = format!("SELECT {columns} FROM {pinned_sql} WHERE {predicate} FOR UPDATE");
    let statement = session.bounded(session.client.prepare(&sql)).await?;
    if statement.params().len() != key.values.len() {
        return Err(invalid_change("PostgreSQL query edit key shape changed"));
    }
    let binds = key
        .values
        .iter()
        .zip(statement.params())
        .map(|(value, ty)| Bind::checked(value, ty))
        .collect::<Result<Vec<_>>>()?;
    let bindings = binds
        .iter()
        .map(|param| param as &(dyn tokio_postgres::types::ToSql + Sync))
        .collect::<Vec<_>>();
    let Some(row) = session
        .bounded(session.client.query_opt(&statement, &bindings))
        .await?
    else {
        return Ok(Some(ChangeOutcome::RowNotFound));
    };
    let (actual, _) = decode_row(&row)?;
    let matches = actual.len() == originals.len()
        && actual.iter().zip(originals).all(|(cell, old)| {
            !cell.truncated
                && lossless(&cell.value)
                && match (&cell.value, &old.value) {
                    (Value::Float(left), Value::Float(right)) => left.to_bits() == right.to_bits(),
                    (left, right) => left == right,
                }
        });
    Ok((!matches).then_some(ChangeOutcome::Conflict {
        expected: 1,
        actual: 0,
    }))
}

fn lossless(value: &Value) -> bool {
    !matches!(value, Value::Unsupported { .. } | Value::Array(_))
        && !matches!(value, Value::Float(number) if number.is_nan())
}

// The execution hook uses query_typed_raw to obtain native origins in the
// executing Parse/Bind exchange, with types already fetched by native prepare.
pub(crate) async fn execute(
    client: &Client,
    sql: &str,
    statement: &Statement,
    binds: Vec<Bind<'_>>,
) -> std::result::Result<tokio_postgres::RowStream, tokio_postgres::Error> {
    client
        .query_typed_raw(
            sql,
            binds.into_iter().zip(statement.params().iter().cloned()),
        )
        .await
}
