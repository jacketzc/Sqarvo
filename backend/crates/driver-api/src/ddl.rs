//! Typed schema changes and shared compiler.

pub mod compiler;
mod postgresql;
pub mod view;

use serde::{Deserialize, Serialize};

/// One change in an explicitly identified catalog.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// Catalog containing the target.
    pub database: String,
    /// Target table.
    pub table: String,
    /// Single schema mutation.
    pub action: Action,
}

impl Change {
    /// Bind a managed change to the catalog and optional schema resolved by a session.
    #[must_use]
    pub fn for_target(target: &crate::schema::SchemaTarget, action: Action) -> Self {
        let action = match action {
            Action::InSchema(bound) => *bound.mutation,
            action => action,
        };
        let action = match &target.schema {
            Some(schema) => Action::InSchema(SchemaAction {
                schema: schema.clone(),
                mutation: Box::new(action),
            }),
            None => action,
        };
        Self {
            database: target.catalog.clone(),
            table: target.name.clone(),
            action,
        }
    }

    /// Schema in the target database, when the physical driver has a separate schema layer.
    #[must_use]
    pub fn schema(&self) -> Option<&str> {
        match &self.action {
            Action::InSchema(bound) => Some(&bound.schema),
            _ => None,
        }
    }

    /// The mutation, independent of the target namespace.
    #[must_use]
    pub fn action(&self) -> &Action {
        self.action.unscoped()
    }

    /// Whether this change addresses the complete observed target.
    #[must_use]
    pub fn matches_target(&self, target: &crate::schema::SchemaTarget) -> bool {
        self.database == target.catalog
            && self.schema() == target.schema.as_deref()
            && self.table == target.name
            && self.action().is_view() == (target.kind == crate::schema::SchemaKind::View)
    }
}

/// Schema binding for an in-process change resolved by the planning service.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SchemaAction {
    schema: String,
    mutation: Box<Action>,
}

/// Closed set of supported schema changes.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[allow(missing_docs)]
pub enum Action {
    CreateTable {
        columns: Vec<Column>,
        primary_key: Vec<String>,
        unique_constraints: Vec<Vec<String>>,
        if_not_exists: bool,
    },
    AddColumn {
        column: Column,
    },
    DropColumn {
        column_name: String,
    },
    RenameColumn {
        column_name: String,
        new_name: String,
    },
    RenameTable {
        new_table: String,
    },
    DropTable {
        if_exists: bool,
    },
    CreateIndex {
        index: String,
        columns: Vec<String>,
        unique: bool,
    },
    DropIndex {
        index: String,
    },
    // The MCP typed DDL input contract does not accept desktop view actions.
    #[serde(skip_deserializing)]
    CreateView {
        query: String,
    },
    #[serde(skip_deserializing)]
    AlterView {
        query: String,
    },
    #[serde(skip_deserializing)]
    DropView,
    // Namespace binding comes from the observed target. Legacy input still
    // accepts only an unqualified action and keeps its existing shape.
    #[serde(skip_deserializing)]
    InSchema(SchemaAction),
}

/// Normalized column definition. Table-level primary and unique constraints
/// are represented separately on the create action.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Column {
    /// Column name.
    pub name: String,
    /// Logical type including applicable dimensions.
    pub kind: ColumnType,
    /// Whether the column accepts NULL.
    pub nullable: bool,
    /// Constant default, when supplied.
    pub default: Option<Literal>,
    /// Driver-native integer identity requested on a single-column primary key.
    pub identity: bool,
}

/// Logical types in the DDL compiler's initial allowlist.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(missing_docs)]
pub enum ColumnType {
    Integer,
    Bigint,
    Varchar(u16),
    Text,
    Decimal { precision: u8, scale: u8 },
    Boolean,
    Date,
    Datetime,
    Timestamp,
    Blob,
}

/// Constant defaults only. These values must never enter audit records.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[allow(missing_docs)]
pub enum Literal {
    Null,
    Boolean(bool),
    Integer(i64),
    Decimal(String),
    Text(String),
}

/// Native grammar used for managed DDL, independent of engine identity and policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grammar {
    /// SQLite's main database grammar.
    Sqlite,
    /// Common DDL grammar for the MariaDB and MySQL driver identities.
    MySql,
    /// PostgreSQL grammar with separate catalog and schema.
    PostgreSql,
}

impl Grammar {
    /// Whether quoted DDL names use exact comparison in the shared planner.
    /// The SQLite and MySQL grammars retain the existing ASCII-folded checks.
    #[must_use]
    pub const fn exact_identifiers(self) -> bool {
        matches!(self, Self::PostgreSql)
    }

    fn parser(self) -> &'static dyn sqlparser::dialect::Dialect {
        use sqlparser::dialect::{MySqlDialect, PostgreSqlDialect, SQLiteDialect};

        match self {
            Self::Sqlite => &SQLiteDialect {},
            Self::MySql => &MySqlDialect {},
            Self::PostgreSql => &PostgreSqlDialect {},
        }
    }

    fn delimiter(self) -> char {
        match self {
            Self::MySql => '`',
            Self::Sqlite | Self::PostgreSql => '"',
        }
    }
}

/// Driver-selected grammar and rendering rules for simple schema changes.
///
/// The caller must verify schema dependencies and validate the generated SQL
/// before dispatch. Any required session settings are the driver's responsibility.
pub struct Syntax {
    /// Native statement grammar selected by the driver.
    pub grammar: Grammar,
    /// Whether DDL executes and commits in an explicit transaction.
    pub transactional: bool,
    /// Table suffix chosen by the driver.
    pub table_suffix: &'static str,
    /// Whether identity is rendered as inline primary key.
    pub inline_identity: bool,
    /// Identifier quoting used by the driver.
    pub quote: fn(&str) -> String,
    /// Logical column type mapping.
    pub column_type: fn(&ColumnType) -> String,
    /// Driver's identity declaration.
    pub identity: fn(&ColumnType) -> Option<&'static str>,
}

impl Syntax {
    /// PostgreSQL rendering rules. The physical driver verifies the catalog,
    /// object dependencies, write context and execution policy separately.
    #[must_use]
    pub fn postgresql() -> Self {
        postgresql::syntax()
    }
}

/// Result of a mutation after it has been accepted by the driver worker.
pub enum Acknowledgment {
    /// The database acknowledged the statement.
    Confirmed,
    /// The database explicitly returned an error for the statement.
    Rejected(sqarvo_common::Error),
    /// The final response is unavailable.
    Unconfirmed(sqarvo_common::Error),
}

/// A dispatched command's reply. Dropping it does not cancel the command.
pub type Dispatch = std::pin::Pin<Box<dyn std::future::Future<Output = Acknowledgment> + Send>>;

/// Bounded metadata from the session which will execute the mutation.
pub struct Inspection {
    /// Table metadata, absent if the target name is unused.
    pub table: Option<Table>,
    /// View existence, supplied only when the driver verified a view target.
    pub view_exists: Option<bool>,
    /// Whether the destination table or index name is occupied.
    pub destination_exists: bool,
    /// Whether the driver verified the dependency boundary for this exact change.
    pub dependencies_known: bool,
    /// The driver delegates additive schema changes to native database policy.
    /// Only CREATE TABLE and ordinary ADD COLUMN may use this inspection.
    pub native_additive: bool,
}

/// Metadata used by the DDL policy. Definition text is for internal vetting only.
pub struct Table {
    /// Original CREATE statement.
    pub definition: String,
    /// Table columns in declaration order.
    pub columns: Vec<TableColumn>,
    /// Table indexes.
    pub indexes: Vec<Index>,
}

/// Column metadata for a schema change.
pub struct TableColumn {
    /// Database column name.
    pub name: String,
    /// Declared database type.
    pub kind: String,
    /// Whether the column accepts NULL.
    pub nullable: bool,
    /// One-based key position, or zero for a non-key column.
    pub primary_key: u32,
}

/// Index metadata for a schema change.
pub struct Index {
    /// Database index name.
    pub name: String,
    /// Column sequence.
    pub columns: Vec<String>,
    /// Whether the index enforces uniqueness.
    pub unique: bool,
    /// Whether this is a plain, independent index.
    pub independent: bool,
}

impl Action {
    const fn unscoped(&self) -> &Self {
        match self {
            Self::InSchema(bound) => &bound.mutation,
            action => action,
        }
    }

    /// Stable operation name used in preview, execution, and audit.
    #[must_use]
    pub const fn operation(&self) -> &'static str {
        match self {
            Self::CreateTable { .. } => "create_table",
            Self::AddColumn { .. } => "add_column",
            Self::DropColumn { .. } => "drop_column",
            Self::RenameColumn { .. } => "rename_column",
            Self::RenameTable { .. } => "rename_table",
            Self::DropTable { .. } => "drop_table",
            Self::CreateIndex { .. } => "create_index",
            Self::DropIndex { .. } => "drop_index",
            Self::CreateView { .. } => "create_view",
            Self::AlterView { .. } => "alter_view",
            Self::DropView => "drop_view",
            Self::InSchema(bound) => bound.mutation.operation(),
        }
    }

    /// Whether this action addresses a view.
    pub const fn is_view(&self) -> bool {
        matches!(
            self.unscoped(),
            Self::CreateView { .. } | Self::AlterView { .. } | Self::DropView
        )
    }

    /// Create a fresh object with the database's normal name-conflict semantics.
    #[must_use]
    pub const fn is_strict_create(&self) -> bool {
        matches!(
            self.unscoped(),
            Self::CreateTable {
                if_not_exists: false,
                ..
            } | Self::CreateView { .. }
        )
    }

    /// Index affected by the action, if any.
    #[must_use]
    pub fn index(&self) -> Option<&str> {
        match self.unscoped() {
            Self::CreateIndex { index, .. } | Self::DropIndex { index } => Some(index),
            _ => None,
        }
    }
}
