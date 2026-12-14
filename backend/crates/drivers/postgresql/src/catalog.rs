use async_trait::async_trait;
use futures_util::TryStreamExt;
use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::metadata::{
    Constraint, ConstraintKind, DescribedColumn, ForeignKey, ForeignKeyColumn, IndexDetail,
    IndexPart, MetadataRead, NativeTableDdl, SchemaObjectPage, TableConstraints, TableStatistics,
};
use sqarvo_driver_api::{
    ColumnDefault, ColumnMeta, ColumnType, Ddl, MetadataProvider, NameMatch, ObjectFilter,
    ObjectKind, ObjectNode, ObjectRef, Page, PageRequest, PrimaryKey, PrimaryKeyColumn,
    QualifiedName,
};
use tokio_postgres::{
    Row,
    types::{ToSql, Type},
};

use crate::error::{postgres, unsupported};
use crate::session::Session;
use crate::value::{describe, raw_bytes, result_limit};

const DEFINITION_LIMIT: usize = sqarvo_driver_api::metadata::NATIVE_TABLE_DDL_LIMIT as usize;

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub(crate) fn transaction_command(sql: &str) -> Option<bool> {
    use sqlparser::{
        dialect::PostgreSqlDialect,
        tokenizer::{Token, Tokenizer},
    };
    let tokens = Tokenizer::new(&PostgreSqlDialect {}, sql).tokenize().ok()?;
    let mut significant = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_) | Token::SemiColon));
    let word = |token: &Token| match token {
        Token::Word(word) if word.quote_style.is_none() => Some(word.value.to_ascii_uppercase()),
        _ => None,
    };
    match significant.next().and_then(word)?.as_str() {
        "BEGIN" | "START" => Some(true),
        "COMMIT" | "END" | "ROLLBACK" | "ABORT" => {
            let tail = significant.filter_map(word).collect::<Vec<_>>();
            if tail
                .iter()
                .any(|word| matches!(word.as_str(), "TO" | "PREPARED"))
            {
                return None;
            }
            Some(
                tail.last().is_some_and(|word| word == "CHAIN")
                    && !tail.iter().any(|word| word == "NO"),
            )
        }
        "PREPARE" if significant.next().and_then(word).as_deref() == Some("TRANSACTION") => {
            Some(false)
        }
        _ => None,
    }
}

const DATABASES: &str = "
    SELECT datname::pg_catalog.text AS name, 'catalog' AS kind, oid
    FROM pg_catalog.pg_database
    WHERE datallowconn AND NOT datistemplate AND pg_catalog.has_database_privilege(oid, 'CONNECT')";

const SCHEMAS: &str = "
    SELECT nspname::pg_catalog.text AS name, 'schema' AS kind, oid
    FROM pg_catalog.pg_namespace
    WHERE pg_catalog.has_schema_privilege(oid, 'USAGE')
      AND (NOT pg_catalog.starts_with(nspname::pg_catalog.text, 'pg_temp_') OR oid = pg_catalog.pg_my_temp_schema())
      AND NOT pg_catalog.starts_with(nspname::pg_catalog.text, 'pg_toast')";

const VISIBLE_SCHEMA: &str = r#"
    SELECT oid AS schema_oid, nspname::pg_catalog.text AS schema_name
    FROM pg_catalog.pg_namespace
    WHERE nspname::pg_catalog.text COLLATE pg_catalog."C" = $1
      AND pg_catalog.has_schema_privilege(oid, 'USAGE')"#;

const OBJECTS: &str = "
    SELECT c.relname::pg_catalog.text AS name, CASE c.relkind
        WHEN 'r' THEN 'table' WHEN 'p' THEN 'table' WHEN 'f' THEN 'table'
        WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized_view'
        WHEN 'S' THEN 'sequence' ELSE 'index' END AS kind, c.oid
    FROM pg_catalog.pg_class c JOIN space s ON s.schema_oid = c.relnamespace
    LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
    WHERE CASE c.relkind
        WHEN 'S' THEN pg_catalog.has_sequence_privilege(c.oid, 'USAGE, SELECT, UPDATE')
        WHEN 'i' THEN pg_catalog.has_table_privilege(i.indrelid, 'SELECT, INSERT, UPDATE, DELETE')
        WHEN 'I' THEN pg_catalog.has_table_privilege(i.indrelid, 'SELECT, INSERT, UPDATE, DELETE')
        ELSE c.relkind IN ('r','p','f','v','m')
          AND (pg_catalog.has_table_privilege(c.oid, 'SELECT, INSERT, UPDATE, DELETE')
            OR pg_catalog.has_any_column_privilege(c.oid, 'SELECT, INSERT, UPDATE'))
        END
    UNION ALL
    SELECT p.proname::pg_catalog.text || '(' || pg_catalog.pg_get_function_identity_arguments(p.oid) || ')',
        CASE p.prokind WHEN 'p' THEN 'procedure' ELSE 'function' END, p.oid
    FROM pg_catalog.pg_proc p JOIN space s ON s.schema_oid = p.pronamespace
    WHERE p.prokind IN ('f','p','w') AND pg_catalog.has_function_privilege(p.oid, 'EXECUTE')
    UNION ALL
    SELECT pg_catalog.quote_ident(c.relname::pg_catalog.text) || '.' || pg_catalog.quote_ident(t.tgname::pg_catalog.text),
        'trigger', t.oid
    FROM pg_catalog.pg_trigger t JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid
    JOIN space s ON s.schema_oid = c.relnamespace
    WHERE NOT t.tgisinternal AND pg_catalog.has_table_privilege(c.oid, 'SELECT, INSERT, UPDATE, DELETE, TRIGGER')
    UNION ALL
    SELECT t.typname::pg_catalog.text, 'type', t.oid
    FROM pg_catalog.pg_type t JOIN space s ON s.schema_oid = t.typnamespace
    LEFT JOIN pg_catalog.pg_class c ON c.oid = t.typrelid
    WHERE t.typtype IN ('b','c','d','e','r','m') AND (c.oid IS NULL OR c.relkind = 'c')
      AND (t.typelem = 0 OR t.typlen <> -1) AND pg_catalog.has_type_privilege(t.oid, 'USAGE')";

const RELATION: &str = r#"
    SELECT c.oid, c.relkind::pg_catalog.text,
        pg_catalog.has_table_privilege(c.oid, 'SELECT, INSERT, UPDATE, DELETE')
        OR pg_catalog.has_any_column_privilege(c.oid, 'SELECT, INSERT, UPDATE'), n.oid, c.relfilenode
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname::pg_catalog.text COLLATE pg_catalog."C" = $1
      AND c.relname::pg_catalog.text COLLATE pg_catalog."C" = $2 AND c.relkind IN ('r','p','f','v','m')
      AND pg_catalog.has_schema_privilege(n.oid, 'USAGE')"#;

const SCHEMA_RELATIONS: &str = r#"
    SELECT c.relname::pg_catalog.text AS name, CASE c.relkind
        WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized_view' ELSE 'table' END AS kind
    FROM pg_catalog.pg_class c
    WHERE c.relnamespace = space.schema_oid AND c.relkind IN ('r','p','f','v','m')
      AND c.relname::pg_catalog.text COLLATE pg_catalog."C" > $2
      AND (pg_catalog.cardinality($3::pg_catalog.text[]) = 0
        OR c.relname::pg_catalog.text COLLATE pg_catalog."C" = ANY($3))
      AND (pg_catalog.has_table_privilege(c.oid, 'SELECT, INSERT, UPDATE, DELETE')
        OR pg_catalog.has_any_column_privilege(c.oid, 'SELECT, INSERT, UPDATE'))
    ORDER BY c.relname::pg_catalog.text COLLATE pg_catalog."C" LIMIT $4"#;

const NAME_ORDER: &str = r#"name COLLATE pg_catalog."C""#;
const OBJECT_ORDER: &str = r#"name COLLATE pg_catalog."C", kind COLLATE pg_catalog."C", oid"#;

// The namespace lookup and object page share one statement snapshot. The left
// join distinguishes a visible schema with an empty page from a missing schema.
fn schema_page_sql(page_sql: &str, order: &str) -> String {
    format!(
        "WITH space AS ({VISIBLE_SCHEMA})
         SELECT objects.*, space.schema_name FROM space
         LEFT JOIN LATERAL ({page_sql}) AS objects ON true ORDER BY {order}"
    )
}

fn schema_page_rows<'a>(rows: &'a [Row], schema: &str) -> Result<&'a [Row]> {
    let first = rows
        .first()
        .ok_or_else(|| sqarvo_driver_api::metadata::object_not_found(schema))?;
    if get::<Option<&str>>(first, 0)?.is_none() {
        Ok(&[])
    } else {
        Ok(rows)
    }
}

const RELATION_STATISTICS: &str = "
    SELECT CASE WHEN c.relkind IN ('r', 'p', 'f', 'm')
        AND c.reltuples >= 0 AND c.reltuples < '9223372036854775808'::pg_catalog.float8
        THEN c.reltuples::pg_catalog.int8 END,
        CASE WHEN c.relkind IN ('r', 'm') THEN pg_catalog.pg_table_size(c.oid) END,
        CASE WHEN c.relkind IN ('r', 'm') THEN pg_catalog.pg_indexes_size(c.oid) END
    FROM pg_catalog.pg_class c WHERE c.oid = $1";

const COLUMNS: &str = "
    SELECT a.attname::pg_catalog.text, a.attnum::pg_catalog.int4, a.atttypid, a.atttypmod, NOT a.attnotnull,
        pg_catalog.format_type(a.atttypid, a.atttypmod),
        pg_catalog.left(pg_catalog.pg_get_expr(d.adbin, d.adrelid), 65537),
        CASE WHEN co.oid IS NOT NULL THEN pg_catalog.quote_ident(ns.nspname::pg_catalog.text) ||
            '.' || pg_catalog.quote_ident(co.collname::pg_catalog.text) END,
        a.attidentity::pg_catalog.text, a.attgenerated::pg_catalog.text,
        pg_catalog.left(pg_catalog.col_description(a.attrelid, a.attnum), 65537)
    FROM pg_catalog.pg_attribute a
    LEFT JOIN pg_catalog.pg_attrdef d ON (d.adrelid, d.adnum) = (a.attrelid, a.attnum)
    LEFT JOIN pg_catalog.pg_collation co ON co.oid = a.attcollation
    LEFT JOIN pg_catalog.pg_namespace ns ON ns.oid = co.collnamespace
    WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped
    ORDER BY a.attnum LIMIT 1601";

const PRIMARY_KEY: &str = "
    SELECT a.attname::pg_catalog.text, i.indexrelid
    FROM pg_catalog.pg_index i
    CROSS JOIN LATERAL pg_catalog.unnest(i.indkey) WITH ORDINALITY AS k(attnum, position)
    JOIN pg_catalog.pg_attribute a ON (a.attrelid, a.attnum) = (i.indrelid, k.attnum)
    WHERE i.indrelid = $1 AND i.indisprimary AND i.indisvalid AND k.position <= i.indnkeyatts
    ORDER BY k.position";

const INDEXES: &str = r#"
    SELECT c.relname::pg_catalog.text, i.indisunique, i.indisprimary, am.amname::pg_catalog.text,
        a.attname::pg_catalog.text, (i.indoption[k.pos::pg_catalog.int4 - 1] & 1) <> 0, k.pos <= i.indnkeyatts
    FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class c ON c.oid = i.indexrelid
    JOIN pg_catalog.pg_am am ON am.oid = c.relam
    CROSS JOIN LATERAL pg_catalog.unnest(i.indkey) WITH ORDINALITY AS k(attnum, pos)
    LEFT JOIN pg_catalog.pg_attribute a ON (a.attrelid, a.attnum) = (i.indrelid, k.attnum)
    WHERE i.indrelid = $1 ORDER BY c.relname COLLATE pg_catalog."C", k.pos LIMIT 2049"#;

const FOREIGN_KEYS: &str = "
    SELECT con.conname::pg_catalog.text, n.nspname::pg_catalog.text, c.relname::pg_catalog.text,
        con.confupdtype::pg_catalog.text, con.confdeltype::pg_catalog.text,
        local_att.attname::pg_catalog.text, remote_att.attname::pg_catalog.text
    FROM pg_catalog.pg_constraint con
    JOIN pg_catalog.pg_class c ON c.oid = con.confrelid
    JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    CROSS JOIN LATERAL pg_catalog.unnest(con.conkey) WITH ORDINALITY AS k(attnum, pos)
    JOIN pg_catalog.pg_attribute local_att ON (local_att.attrelid, local_att.attnum) = (con.conrelid, k.attnum)
    JOIN pg_catalog.pg_attribute remote_att ON remote_att.attrelid = con.confrelid
        AND remote_att.attnum = con.confkey[k.pos::pg_catalog.int4]
    WHERE con.contype = 'f' AND con.conrelid = $1 ORDER BY con.oid, k.pos LIMIT 2049";

const CONSTRAINTS: &str = "
    SELECT co.conname::pg_catalog.text, co.contype::pg_catalog.text,
        ARRAY(SELECT a.attname::pg_catalog.text
              FROM pg_catalog.unnest(co.conkey) WITH ORDINALITY AS k(attnum, pos)
              JOIN pg_catalog.pg_attribute a ON (a.attrelid, a.attnum) = (co.conrelid, k.attnum)
              ORDER BY k.pos)
    FROM pg_catalog.pg_constraint co WHERE co.conrelid = $1 AND co.contype <> 'f'
    ORDER BY co.oid LIMIT 513";

// Join key columns in the catalog snapshot. pg_get_constraintdef can resolve
// local column names and referenced relations through newer system cache entries.
const KEY_CONSTRAINT_DDL: &str = r#"
    SELECT co.conname::pg_catalog.text, pg_catalog.format('%s (%s)%s',
        CASE co.contype WHEN 'p' THEN 'PRIMARY KEY'
             ELSE CASE WHEN idx.indnullsnotdistinct THEN 'UNIQUE NULLS NOT DISTINCT' ELSE 'UNIQUE' END END,
        pg_catalog.string_agg(pg_catalog.quote_ident(a.attname::pg_catalog.text), ', ' ORDER BY k.pos),
        CASE WHEN co.condeferred THEN ' DEFERRABLE INITIALLY DEFERRED'
             WHEN co.condeferrable THEN ' DEFERRABLE INITIALLY IMMEDIATE' ELSE '' END)
    FROM pg_catalog.pg_constraint co
    JOIN pg_catalog.pg_index idx ON idx.indexrelid = co.conindid
    CROSS JOIN LATERAL pg_catalog.unnest(co.conkey) WITH ORDINALITY AS k(num, pos)
    JOIN pg_catalog.pg_attribute a ON (a.attrelid, a.attnum) = (co.conrelid, k.num)
    WHERE co.conrelid = $1 AND co.contype IN ('p', 'u')
      AND idx.indnkeyatts = idx.indnatts
      AND NOT coalesce((pg_catalog.to_jsonb(co) OPERATOR(pg_catalog.->>) 'conperiod')::pg_catalog.bool, false)
      AND coalesce((pg_catalog.to_jsonb(co) OPERATOR(pg_catalog.->>) 'conenforced')::pg_catalog.bool, true)
    GROUP BY co.oid, idx.indnullsnotdistinct
    HAVING pg_catalog.count(*) = pg_catalog.cardinality(co.conkey)
    ORDER BY co.conname COLLATE pg_catalog."C" LIMIT 513"#;

const FOREIGN_KEY_DDL: &str = r#"
    SELECT co.conname::pg_catalog.text, pg_catalog.format(
        'FOREIGN KEY (%s) REFERENCES %I.%I (%s)%s ON UPDATE %s ON DELETE %s%s%s%s',
        pg_catalog.string_agg(pg_catalog.quote_ident(src.attname::pg_catalog.text), ', ' ORDER BY k.pos),
        ns.nspname, dst.relname,
        pg_catalog.string_agg(pg_catalog.quote_ident(ref.attname::pg_catalog.text), ', ' ORDER BY k.pos),
        CASE co.confmatchtype WHEN 'f' THEN ' MATCH FULL' ELSE '' END,
        CASE co.confupdtype WHEN 'a' THEN 'NO ACTION' WHEN 'r' THEN 'RESTRICT'
            WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' WHEN 'd' THEN 'SET DEFAULT' END,
        CASE co.confdeltype WHEN 'a' THEN 'NO ACTION' WHEN 'r' THEN 'RESTRICT'
            WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' WHEN 'd' THEN 'SET DEFAULT' END,
        coalesce((SELECT ' (' || pg_catalog.string_agg(pg_catalog.quote_ident(attr.attname::pg_catalog.text), ', ' ORDER BY cols.pos) || ')'
            FROM pg_catalog.unnest(co.confdelsetcols) WITH ORDINALITY AS cols(num, pos)
            JOIN pg_catalog.pg_attribute attr ON (attr.attrelid, attr.attnum) = (co.conrelid, cols.num)), ''),
        CASE WHEN co.condeferred THEN ' DEFERRABLE INITIALLY DEFERRED'
             WHEN co.condeferrable THEN ' DEFERRABLE INITIALLY IMMEDIATE' ELSE '' END,
        CASE WHEN co.convalidated THEN '' ELSE ' NOT VALID' END)
    FROM pg_catalog.pg_constraint co
    JOIN pg_catalog.pg_class dst ON dst.oid = co.confrelid
    JOIN pg_catalog.pg_namespace ns ON ns.oid = dst.relnamespace
    CROSS JOIN LATERAL pg_catalog.unnest(co.conkey) WITH ORDINALITY AS k(num, pos)
    JOIN pg_catalog.pg_attribute src ON (src.attrelid, src.attnum) = (co.conrelid, k.num)
    JOIN pg_catalog.pg_attribute ref ON (ref.attrelid, ref.attnum) = (co.confrelid, co.confkey[k.pos::pg_catalog.int4])
    WHERE co.conrelid = $1 AND co.contype = 'f'
      AND NOT coalesce((pg_catalog.to_jsonb(co) OPERATOR(pg_catalog.->>) 'conperiod')::pg_catalog.bool, false)
      AND coalesce((pg_catalog.to_jsonb(co) OPERATOR(pg_catalog.->>) 'conenforced')::pg_catalog.bool, true)
    GROUP BY co.oid, ns.nspname, dst.relname
    HAVING pg_catalog.count(*) = pg_catalog.cardinality(co.conkey)
    ORDER BY co.conname COLLATE pg_catalog."C" LIMIT 513"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NativeRelation {
    pub(crate) oid: u32,
    pub(crate) schema_oid: u32,
    pub(crate) storage_oid: u32,
    pub(crate) kind: String,
}

impl Session {
    async fn catalog_rows(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
        limit: usize,
    ) -> Result<Vec<Row>> {
        self.bounded(async {
            let stream = self.client.query_raw(sql, params.iter().copied()).await?;
            let mut stream = std::pin::pin!(stream);
            let mut output = Vec::new();
            let mut bytes = 0;
            while let Some(row) = stream.as_mut().try_next().await? {
                let size = match raw_bytes(&row) {
                    Ok(size) => size,
                    Err(error) => return Ok(Err(error)),
                };
                bytes += size;
                if bytes > DEFINITION_LIMIT || output.len() == limit {
                    return Ok(Err(result_limit()));
                }
                output.push(row);
            }
            Ok(Ok(output))
        })
        .await?
    }

    async fn read_foreign_keys(&self, oid: u32) -> Result<Vec<ForeignKey>> {
        let rows = self.catalog_rows(FOREIGN_KEYS, &[&oid], 2048).await?;
        let mut keys = Vec::<ForeignKey>::new();
        for row in rows {
            let name: String = get(&row, 0)?;
            if keys.last().and_then(|key| key.name.as_ref()) != Some(&name) {
                keys.push(ForeignKey {
                    name: Some(name),
                    target: QualifiedName::new(
                        Some(self.database.clone()),
                        Some(get(&row, 1)?),
                        get::<String>(&row, 2)?,
                    ),
                    columns: Vec::new(),
                    on_update: foreign_key_action(get(&row, 3)?).to_owned(),
                    on_delete: foreign_key_action(get(&row, 4)?).to_owned(),
                });
            }
            keys.last_mut()
                .expect("nonempty after inserting foreign key")
                .columns
                .push(ForeignKeyColumn {
                    local: get(&row, 5)?,
                    referenced: Some(get(&row, 6)?),
                });
        }
        Ok(keys)
    }

    fn validate_ref(&self, object: &ObjectRef) -> Result<()> {
        let name = &object.qualified_name;
        let bound = if object.kind == ObjectKind::Catalog {
            name.name == self.database && name.catalog.is_none() && name.schema.is_none()
        } else {
            name.catalog.as_deref() == Some(&self.database)
        };
        if self.id != object.session_id || !bound {
            return Err(invalid_scope(
                "PostgreSQL object does not belong to this physical database session",
            ));
        }
        Ok(())
    }

    pub(crate) fn relation_scope<'a>(&self, object: &'a ObjectRef) -> Result<(&'a str, &'a str)> {
        self.validate_ref(object)?;
        if !matches!(
            object.kind,
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
        ) {
            return Err(sqarvo_driver_api::metadata::object_kind_unsupported(
                &object.kind,
                "PostgreSQL relation lookup",
            ));
        }
        let qualified = &object.qualified_name;
        let schema = qualified
            .schema
            .as_deref()
            .filter(|name| valid_name(name))
            .ok_or_else(|| invalid_scope("PostgreSQL relation requires its native schema"))?;
        if !valid_name(&qualified.name) {
            return Err(invalid_scope("Invalid PostgreSQL relation name"));
        }
        Ok((schema, &qualified.name))
    }

    pub(crate) async fn relation(&self, object: &ObjectRef) -> Result<(u32, String)> {
        let relation = self.native_relation(object).await?;
        Ok((relation.oid, relation.kind))
    }

    pub(crate) async fn native_relation(&self, object: &ObjectRef) -> Result<NativeRelation> {
        let (schema, name) = self.relation_scope(object)?;
        let row = self
            .bounded(self.client.query_opt(RELATION, &[&schema, &name]))
            .await?
            .ok_or_else(|| sqarvo_driver_api::metadata::object_not_found(name))?;
        let kind: String = get(&row, 1)?;
        let actual = match kind.as_str() {
            "v" => ObjectKind::View,
            "m" => ObjectKind::MaterializedView,
            _ => ObjectKind::Table,
        };
        if actual != object.kind {
            return Err(sqarvo_driver_api::metadata::object_not_found(name));
        }
        if !get::<bool>(&row, 2)? {
            return Err(sqarvo_driver_api::metadata::metadata_permission_denied(
                name,
            ));
        }
        Ok(NativeRelation {
            oid: get(&row, 0)?,
            schema_oid: get(&row, 3)?,
            storage_oid: get(&row, 4)?,
            kind,
        })
    }

    pub(crate) async fn describe_relation(&self, oid: u32) -> Result<Vec<DescribedColumn>> {
        let rows = self.catalog_rows(COLUMNS, &[&oid], 1600).await?;
        rows.iter()
            .map(|row| {
                let expression: Option<String> = get(row, 6)?;
                let comment: Option<String> = get(row, 10)?;
                for value in [&expression, &comment].into_iter().flatten() {
                    if value.len() > 65_536 {
                        return Err(result_limit());
                    }
                }
                describe_column(row, expression, comment)
            })
            .collect()
    }

    pub(crate) async fn read_primary_key(&self, oid: u32) -> Result<(PrimaryKey, Option<u32>)> {
        let rows = self
            .bounded(self.client.query(PRIMARY_KEY, &[&oid]))
            .await?;
        let columns = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                Ok(PrimaryKeyColumn {
                    name: get(row, 0)?,
                    position: u32::try_from(index + 1).map_err(|_| result_limit())?,
                })
            })
            .collect::<Result<_>>()?;
        let index_oid = rows.first().map(|row| get(row, 1)).transpose()?;
        Ok((PrimaryKey::new(columns), index_oid))
    }

    async fn list(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        filter.validate()?;
        let _state = self.idle().await?;
        let (source, schema, scope) = match parent.as_ref() {
            None => (DATABASES, None, "catalogs"),
            Some(parent) => {
                self.validate_ref(parent)?;
                let name = parent.qualified_name.name.as_str();
                if !valid_name(name) {
                    return Err(invalid_scope("Invalid PostgreSQL object scope"));
                }
                match parent.kind {
                    ObjectKind::Catalog => (SCHEMAS, None, "schemas"),
                    ObjectKind::Schema if parent.qualified_name.schema.is_none() => {
                        (OBJECTS, Some(name), name)
                    }
                    _ => {
                        return Err(unsupported(
                            "PostgreSQL children are available for databases and schemas",
                        ));
                    }
                }
            }
        };
        let kinds = filter
            .kinds
            .iter()
            .map(ObjectKind::as_str)
            .collect::<Vec<_>>();
        let filter_name = filter.name.as_ref().map_or("", NameMatch::value);
        let filter_mode = filter.name.as_ref().map_or("", NameMatch::as_str);
        let filter_tag = sqarvo_metadata::filter_tag(filter);
        let tag = sqarvo_driver_api::schema::hash(
            &serde_json::to_vec(&(
                self.id.to_string(),
                &self.database,
                scope,
                schema,
                filter_tag,
            ))
            .map_err(|_| Error::internal("Could not encode PostgreSQL catalog scope"))?,
        );
        let (after_name, after_kind, after_oid) = page_key(page, &tag)?;
        let limit = i64::from(page.effective_page_size()) + 1;
        let count = page.effective_page_size() as usize;
        let offset = usize::from(schema.is_some());
        let n = |arg| arg + offset;
        let page_sql = format!(
            "SELECT name, kind, oid FROM ({source}) AS objects
             WHERE (name COLLATE pg_catalog.\"C\", kind COLLATE pg_catalog.\"C\", oid) > (${}, ${}, ${})
               AND (pg_catalog.cardinality(${}::pg_catalog.text[]) = 0 OR kind = ANY(${}))
               AND CASE ${}::pg_catalog.text
                   WHEN 'exact' THEN name COLLATE pg_catalog.\"C\" = ${}
                   WHEN 'contains' THEN pg_catalog.strpos(name, ${}) > 0
                   ELSE true END
             ORDER BY {OBJECT_ORDER} LIMIT ${}",
            n(1), n(2), n(3), n(4), n(4), n(5), n(6), n(6), n(7),
        );
        let mut args: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> = Vec::with_capacity(8);
        let sql = if schema.is_some() {
            args.push(&schema);
            schema_page_sql(&page_sql, OBJECT_ORDER)
        } else {
            page_sql
        };
        args.extend([
            &after_name as &(dyn tokio_postgres::types::ToSql + Sync),
            &after_kind,
            &after_oid,
            &kinds,
            &filter_mode,
            &filter_name,
            &limit,
        ]);
        let rows = self.catalog_rows(&sql, &args, count + 1).await?;
        let rows = if let Some(schema) = schema {
            schema_page_rows(&rows, schema)?
        } else {
            &rows
        };
        let items = rows
            .iter()
            .take(count)
            .map(|row| {
                let schema = schema.map(|_| get(row, 3)).transpose()?;
                self.node(schema, row)
            })
            .collect::<Result<_>>()?;
        Ok(Page {
            items,
            next_page_token: next_object_page_token(rows, count, &tag)?,
            truncated: page.page_size > sqarvo_driver_api::metadata::MAX_PAGE_SIZE,
        })
    }

    fn node(&self, schema: Option<&str>, row: &Row) -> Result<ObjectNode> {
        let name: String = get(row, 0)?;
        let kind = match get::<&str>(row, 1)? {
            "catalog" => ObjectKind::Catalog,
            "schema" => ObjectKind::Schema,
            "table" => ObjectKind::Table,
            "view" => ObjectKind::View,
            "materialized_view" => ObjectKind::MaterializedView,
            "index" => ObjectKind::Index,
            "sequence" => ObjectKind::Sequence,
            "function" => ObjectKind::Function,
            "procedure" => ObjectKind::Procedure,
            "trigger" => ObjectKind::Trigger,
            "type" => ObjectKind::Type,
            _ => return Err(Error::internal("Unknown PostgreSQL catalog object kind")),
        };
        let catalog = (kind != ObjectKind::Catalog).then(|| self.database.clone());
        Ok(ObjectNode {
            qualified_name: QualifiedName::new(catalog, schema.map(str::to_owned), name.clone()),
            display_name: name,
            has_children: matches!(kind, ObjectKind::Catalog | ObjectKind::Schema),
            kind,
            comment: None,
            list_metadata: None,
        })
    }

    async fn relation_ddl(&self, object: &ObjectRef) -> Result<Ddl> {
        let (schema, name) = self.relation_scope(object)?;
        let (oid, kind) = self.relation(object).await?;
        let qualified = format!("{}.{}", quote(schema), quote(name));
        let (text, detail) = if matches!(kind.as_str(), "v" | "m") {
            let row = self.bounded(self.client.query_one(
                "SELECT pg_catalog.left(pg_catalog.pg_get_viewdef($1::pg_catalog.oid, false), 1048577)",
                &[&oid],
            )).await?;
            let query: String = get(&row, 0)?;
            let view_kind = if kind == "m" {
                "MATERIALIZED VIEW"
            } else {
                "VIEW"
            };
            (
                format!("CREATE {view_kind} {qualified} AS\n{query}"),
                "Reconstructed from pg_get_viewdef. Concurrent changes can affect deparsed dependency names. Storage, view options, privileges and dependency setup may be absent.",
            )
        } else {
            let columns = self.describe_relation(oid).await?;
            let mut fields = columns.iter().map(column_ddl).collect::<Result<Vec<_>>>()?;
            let mut constraints = self.catalog_rows(KEY_CONSTRAINT_DDL, &[&oid], 512).await?;
            let remaining = 512 - constraints.len();
            constraints.extend(
                self.catalog_rows(FOREIGN_KEY_DDL, &[&oid], remaining)
                    .await?,
            );
            let mut size = fields.iter().map(String::len).sum::<usize>();
            for row in constraints {
                let name = quote(get(&row, 0)?);
                let definition: String = get(&row, 1)?;
                size += name.len() + definition.len();
                if definition.len() > 65_536 || size > DEFINITION_LIMIT {
                    return Err(result_limit());
                }
                fields.push(format!("CONSTRAINT {name} {definition}"));
            }
            (
                format!(
                    "CREATE TABLE {qualified} (\n    {}\n);",
                    fields.join(",\n    ")
                ),
                "Partial reconstruction from PostgreSQL catalogs. It omits check and exclusion constraints, keys with INCLUDE, temporal keys and unenforced keys. Partitioning, foreign-table configuration, inheritance, index definitions, storage, identity sequence options, privileges and triggers are outside this definition.",
            )
        };
        if text.len() > DEFINITION_LIMIT {
            return Err(result_limit());
        }
        Ok(Ddl::synthesized(text, detail, env!("CARGO_PKG_VERSION")))
    }
}

fn column_ddl(meta: &DescribedColumn) -> Result<String> {
    use std::fmt::Write as _;
    let name = quote(&meta.column.name);
    let ty = meta
        .column
        .original_type_name
        .as_deref()
        .ok_or_else(|| Error::internal("PostgreSQL column type is missing"))?;
    let mut field = format!("{name} {ty}");
    if let Some(collation) = &meta.column.collation {
        let _ = write!(field, " COLLATE {collation}");
    }
    match meta.identity {
        Some("always") => field.push_str(" GENERATED ALWAYS AS IDENTITY"),
        Some(_) => field.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
        None => {
            if meta.generation_expression.is_some() {
                return Err(unsupported(
                    "Generated column DDL requires its native generation mode",
                ));
            }
            if let ColumnDefault::Expression(expression) = &meta.column.default_value {
                let _ = write!(field, " DEFAULT {expression}");
            }
        }
    }
    if !meta.column.nullable {
        field.push_str(" NOT NULL");
    }
    Ok(field)
}

fn describe_column(
    row: &Row,
    expression: Option<String>,
    comment: Option<String>,
) -> Result<DescribedColumn> {
    let oid = get(row, 2)?;
    let modifier = get(row, 3)?;
    let identity = match get::<&str>(row, 8)? {
        "a" => Some("always"),
        "d" => Some("by_default"),
        _ => None,
    };
    let generated = !get::<&str>(row, 9)?.is_empty();
    let original_type_name: String = get(row, 5)?;
    let column_type = Type::from_oid(oid).map_or_else(
        || ColumnType::Unsupported {
            type_name: original_type_name.clone(),
        },
        |ty| describe(&ty, modifier),
    );
    let (default_value, generation_expression) = if generated {
        (ColumnDefault::NoDefault, expression)
    } else {
        (
            expression.map_or(ColumnDefault::NoDefault, ColumnDefault::Expression),
            None,
        )
    };
    Ok(DescribedColumn {
        column: ColumnMeta {
            name: get(row, 0)?,
            ordinal: get::<i32>(row, 1)?.try_into().map_err(|_| result_limit())?,
            column_type,
            nullable: get(row, 4)?,
            original_type_name: Some(original_type_name),
            default_value,
            character_set: None,
            collation: get(row, 7)?,
        },
        identity,
        generated: Some(generated),
        generation_expression,
        comment,
    })
}

fn next_object_page_token(rows: &[Row], count: usize, tag: &str) -> Result<Option<String>> {
    if rows.len() <= count {
        return Ok(None);
    }
    let row = &rows[count - 1];
    let key = (
        tag,
        get::<&str>(row, 0)?,
        get::<&str>(row, 1)?,
        get::<u32>(row, 2)?,
    );
    serde_json::to_string(&key)
        .map(Some)
        .map_err(|_| Error::internal("Could not encode PostgreSQL catalog cursor"))
}

fn page_key(page: &PageRequest, tag: &str) -> Result<(String, String, u32)> {
    if let Some(token) = &page.page_token {
        if token.len() <= 64 * 1024
            && let Ok((prior, name, kind, oid)) =
                serde_json::from_str::<(String, String, String, u32)>(token)
            && prior == tag
            && kind.len() < 32
            && !name.contains('\0')
            && !kind.contains('\0')
        {
            return Ok((name, kind, oid));
        }
        return Err(invalid_scope(
            "Invalid or mismatched PostgreSQL catalog page token",
        ));
    }
    Ok((String::new(), String::new(), 0))
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 1024 && !name.contains('\0')
}

pub(crate) fn invalid_scope(message: &'static str) -> Error {
    Error::invalid_argument(ErrorCode::CONFIG_INVALID, message)
}

pub(crate) fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    index: usize,
) -> Result<T> {
    row.try_get(index).map_err(|error| postgres(&error))
}

#[async_trait]
impl MetadataProvider for Session {
    async fn list_children(
        &self,
        parent: Option<ObjectRef>,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list(parent, &ObjectFilter::none(), page).await
    }

    async fn list_children_filtered(
        &self,
        parent: Option<ObjectRef>,
        filter: &ObjectFilter,
        page: &PageRequest,
    ) -> Result<Page<ObjectNode>> {
        self.list(parent, filter, page).await
    }

    async fn schema_objects(
        &self,
        schema: &ObjectRef,
        page: &SchemaObjectPage,
        read: &MetadataRead,
    ) -> Result<Vec<ObjectNode>> {
        if read.is_cancelled() {
            return Err(crate::error::cancelled());
        }
        page.validate()?;
        self.validate_ref(schema)?;
        if schema.kind != ObjectKind::Schema || schema.qualified_name.schema.is_some() {
            return Err(invalid_scope(
                "PostgreSQL catalog pagination requires a schema",
            ));
        }
        let schema = schema.qualified_name.name.as_str();
        if !valid_name(schema) {
            return Err(invalid_scope("Invalid PostgreSQL schema name"));
        }
        let _state = self.idle().await?;
        let after = page.after.as_deref().unwrap_or("");
        let sql = schema_page_sql(SCHEMA_RELATIONS, NAME_ORDER);
        let rows = self
            .catalog_rows(
                &sql,
                &[&schema, &after, &page.tables, &i64::from(page.limit)],
                page.limit as usize,
            )
            .await?;
        schema_page_rows(&rows, schema)?
            .iter()
            .map(|row| self.node(Some(get(row, 2)?), row))
            .collect()
    }

    async fn columns(&self, object: &ObjectRef) -> Result<Vec<ColumnMeta>> {
        let _state = self.idle().await?;
        let (oid, _) = self.relation(object).await?;
        Ok(self
            .describe_relation(oid)
            .await?
            .into_iter()
            .map(|column| column.column)
            .collect())
    }

    async fn describe_columns(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<DescribedColumn>> {
        if read.is_cancelled() {
            return Err(crate::error::cancelled());
        }
        let _state = self.idle().await?;
        let (oid, _) = self.relation(object).await?;
        self.describe_relation(oid).await
    }

    async fn primary_key(&self, object: &ObjectRef) -> Result<PrimaryKey> {
        let _state = self.idle().await?;
        let (oid, _) = self.relation(object).await?;
        self.read_primary_key(oid).await.map(|(key, _)| key)
    }

    async fn index_details(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<IndexDetail>> {
        if read.is_cancelled() {
            return Err(crate::error::cancelled());
        }
        let _state = self.idle().await?;
        let (oid, _) = self.relation(object).await?;
        let rows = self.catalog_rows(INDEXES, &[&oid], 2048).await?;
        let mut indexes = Vec::<IndexDetail>::new();
        for row in rows {
            let name: String = get(&row, 0)?;
            if indexes.last().is_none_or(|index| index.name != name) {
                indexes.push(IndexDetail {
                    name,
                    unique: get(&row, 1)?,
                    primary: get(&row, 2)?,
                    index_type: Some(get(&row, 3)?),
                    origin: None,
                    parts: Vec::new(),
                });
            }
            let current = indexes.last_mut().expect("nonempty after inserting index");
            let name: Option<String> = get(&row, 4)?;
            let descending: Option<bool> = get(&row, 5)?;
            let key: bool = get(&row, 6)?;
            current.parts.push(IndexPart {
                kind: if !key {
                    "included"
                } else if name.is_some() {
                    "column"
                } else {
                    "expression"
                },
                name,
                sort_order: if current.index_type.as_deref() == Some("btree") && key {
                    descending.map(|descending| if descending { "desc" } else { "asc" })
                } else {
                    None
                },
                prefix_length: None,
            });
        }
        Ok(indexes)
    }

    async fn foreign_keys(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<Vec<ForeignKey>> {
        if read.is_cancelled() {
            return Err(crate::error::cancelled());
        }
        let _state = self.idle().await?;
        let (oid, _) = self.relation(object).await?;
        self.read_foreign_keys(oid).await
    }

    async fn table_constraints(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<TableConstraints> {
        if read.is_cancelled() {
            return Err(crate::error::cancelled());
        }
        let _state = self.idle().await?;
        let (oid, _) = self.relation(object).await?;
        let rows = self.catalog_rows(CONSTRAINTS, &[&oid], 512).await?;
        let constraints = rows
            .iter()
            .map(|row| {
                let code: &str = get(row, 1)?;
                let kind = match code {
                    "p" => ConstraintKind::PrimaryKey,
                    "u" => ConstraintKind::Unique,
                    "c" => ConstraintKind::Check,
                    "x" => ConstraintKind::Other("exclude".to_owned()),
                    "n" => ConstraintKind::Other("not_null".to_owned()),
                    other => ConstraintKind::Other(other.to_owned()),
                };
                let columns: Vec<String> = get(row, 2)?;
                Ok(Constraint {
                    name: Some(get(row, 0)?),
                    kind,
                    columns: (!columns.is_empty()).then_some(columns),
                    // Expression deparsing can use column names newer than the catalog snapshot.
                    check_expression: None,
                })
            })
            .collect::<Result<_>>()?;
        Ok(TableConstraints {
            constraints,
            foreign_keys: self.read_foreign_keys(oid).await?,
            warnings: Vec::new(),
        })
    }

    async fn ddl(&self, object: &ObjectRef) -> Result<Ddl> {
        let _state = self.idle().await?;
        self.relation_ddl(object).await
    }

    async fn native_table_ddl(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<NativeTableDdl> {
        if read.is_cancelled() {
            return Err(crate::error::cancelled());
        }
        let _state = self.idle().await?;
        let kind = match object.kind {
            ObjectKind::Table => "table",
            ObjectKind::View => "view",
            ObjectKind::MaterializedView => "materialized_view",
            _ => return Err(unsupported("Unsupported PostgreSQL definition target")),
        };
        Ok(NativeTableDdl {
            kind,
            dialect: "postgresql",
            ddl: Some(self.relation_ddl(object).await?),
            complete: false,
        })
    }

    async fn table_statistics(
        &self,
        object: &ObjectRef,
        read: &MetadataRead,
    ) -> Result<TableStatistics> {
        if read.is_cancelled() {
            return Err(crate::error::cancelled());
        }
        let _state = self.idle().await?;
        let (oid, _) = self.relation(object).await?;
        let row = self
            .bounded(self.client.query_opt(RELATION_STATISTICS, &[&oid]))
            .await?
            .ok_or_else(|| {
                sqarvo_driver_api::metadata::object_not_found(&object.qualified_name.name)
            })?;
        let nonnegative = |index| -> Result<Option<u64>> {
            Ok(get::<Option<i64>>(&row, index)?.and_then(|bytes| u64::try_from(bytes).ok()))
        };
        Ok(TableStatistics {
            row_count: nonnegative(0)?,
            row_count_exact: false,
            data_bytes: nonnegative(1)?,
            index_bytes: nonnegative(2)?,
            source: "pg_class",
        })
    }
}

fn foreign_key_action(code: &str) -> &'static str {
    match code {
        "a" => "NO ACTION",
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => "UNKNOWN",
    }
}
