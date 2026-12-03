//! Input validation for the structured DDL tools.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Map, Value};
use sqarvo_common::{Error, ErrorCode, Result};
pub(crate) use sqarvo_driver_api::ddl::compiler::{Effect, check_inspection, compile};
use sqarvo_driver_api::ddl::{Action, Change, Column, ColumnType, Literal};
use uuid::Uuid;

const MAX_INPUT: usize = 32 * 1024;
const MAX_COLUMNS: usize = 64;
const MAX_KEYS: usize = 16;

#[derive(Debug)]
pub(crate) struct Request {
    pub alias: String,
    pub id: Option<Uuid>,
    pub change: Change,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Input {
    CreateTable {
        columns: Vec<ColumnInput>,
        #[serde(default)]
        primary_key: Vec<String>,
        #[serde(default)]
        unique_constraints: Vec<Vec<String>>,
        #[serde(default)]
        foreign_keys: Vec<Value>,
        #[serde(default)]
        if_not_exists: bool,
    },
    AddColumn {
        column: ColumnInput,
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
        #[serde(default)]
        if_exists: bool,
    },
    CreateIndex {
        index: String,
        columns: Vec<String>,
        #[serde(default)]
        unique: bool,
    },
    DropIndex {
        index: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ColumnInput {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    length: Option<u16>,
    precision: Option<u8>,
    scale: Option<u8>,
    nullable: Option<bool>,
    #[serde(default, deserialize_with = "constant")]
    default: Option<Value>,
    #[serde(default)]
    primary_key: bool,
    #[serde(default)]
    unique: bool,
    #[serde(default, alias = "identity")]
    auto_increment: bool,
}

fn constant<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(input).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preview {
    operation: String,
    arguments: Map<String, Value>,
}

pub(crate) fn decode(tool: &str, arguments: Map<String, Value>) -> Result<Request> {
    if serde_json::to_vec(&arguments).map_or(true, |json| json.len() > MAX_INPUT) {
        return Err(invalid("DDL arguments exceed the size limit"));
    }
    let (tool, mut arguments, preview) = if tool == "preview_schema_change" {
        let input: Preview = serde_json::from_value(Value::Object(arguments))
            .map_err(|_| invalid("Invalid DDL preview arguments"))?;
        (input.operation, input.arguments, true)
    } else {
        (tool.to_owned(), arguments, false)
    };
    let id = if preview {
        if arguments.contains_key("operation_id") {
            return Err(invalid("A preview does not accept operation_id"));
        }
        None
    } else {
        Some(
            take_string(&mut arguments, "operation_id")?
                .parse::<Uuid>()
                .ok()
                .filter(|id| {
                    id.get_version_num() == 7 && id.get_variant() == uuid::Variant::RFC4122
                })
                .ok_or_else(|| invalid("operation_id must be a UUIDv7"))?,
        )
    };
    let alias = take_string(&mut arguments, "connection_alias")?;
    if alias.trim() != alias || alias.len() > 256 || alias.chars().any(char::is_control) {
        return Err(invalid("Invalid connection_alias"));
    }
    let database = take_string(&mut arguments, "database")?;
    let table = take_string(&mut arguments, "table")?;
    if arguments.get("new_table").and_then(Value::as_str) == Some(table.as_str()) {
        return Err(invalid(
            "The new DDL object name must differ from the current name",
        ));
    }
    name(&database)?;
    name(&table)?;
    match tool.as_str() {
        "alter_table" => {
            let action = arguments.get("action").and_then(Value::as_str);
            if !matches!(
                action,
                Some("add_column" | "drop_column" | "rename_column" | "rename_table")
            ) {
                return Err(unsupported("This ALTER TABLE action is not supported"));
            }
        }
        "create_table" | "drop_table" | "create_index" | "drop_index" => {
            if arguments
                .insert("action".into(), Value::String(tool))
                .is_some()
            {
                return Err(invalid("DDL arguments contain an unexpected action field"));
            }
        }
        _ => return Err(unsupported("This DDL tool is not supported")),
    }
    let input = serde_json::from_value(Value::Object(arguments))
        .map_err(|_| invalid("DDL arguments do not match the structured contract"))?;
    Ok(Request {
        alias,
        id,
        change: Change {
            database,
            table,
            action: normalize(input)?,
        },
    })
}

fn normalize(input: Input) -> Result<Action> {
    Ok(match input {
        Input::CreateTable {
            columns,
            primary_key,
            unique_constraints,
            foreign_keys,
            if_not_exists,
        } => {
            return normalize_create(
                columns,
                primary_key,
                unique_constraints,
                &foreign_keys,
                if_not_exists,
            );
        }
        Input::AddColumn { column } => {
            if column.primary_key
                || column.unique
                || column.auto_increment
                || column.default.is_some()
                || column.nullable == Some(false)
            {
                return Err(unsupported(
                    "Only ordinary nullable columns without a default value can be added",
                ));
            }
            Action::AddColumn {
                column: column.normalize(false)?,
            }
        }
        Input::DropColumn { column_name } => {
            name(&column_name)?;
            Action::DropColumn { column_name }
        }
        Input::RenameColumn {
            column_name,
            new_name,
        } => {
            rename(&column_name, &new_name)?;
            Action::RenameColumn {
                column_name,
                new_name,
            }
        }
        Input::RenameTable { new_table } => {
            name(&new_table)?;
            Action::RenameTable { new_table }
        }
        Input::DropTable { if_exists } => Action::DropTable { if_exists },
        Input::CreateIndex {
            index,
            columns,
            unique,
        } => {
            name(&index)?;
            check_key(&columns, None)?;
            Action::CreateIndex {
                index,
                columns,
                unique,
            }
        }
        Input::DropIndex { index } => {
            name(&index)?;
            Action::DropIndex { index }
        }
    })
}

fn normalize_create(
    columns: Vec<ColumnInput>,
    mut primary_key: Vec<String>,
    mut unique_constraints: Vec<Vec<String>>,
    foreign_keys: &[Value],
    if_not_exists: bool,
) -> Result<Action> {
    if !foreign_keys.is_empty() {
        return Err(unsupported("Creating foreign keys is not supported yet"));
    }
    if columns.is_empty() || columns.len() > MAX_COLUMNS {
        return Err(invalid("DDL column count is out of range"));
    }
    let inline: Vec<_> = columns.iter().filter(|column| column.primary_key).collect();
    if !inline.is_empty() {
        if inline.len() != 1 || !primary_key.is_empty() {
            return Err(invalid("Conflicting primary key declarations"));
        }
        primary_key.push(inline[0].name.clone());
    }
    unique_constraints.extend(
        columns
            .iter()
            .filter(|column| column.unique)
            .map(|column| vec![column.name.clone()]),
    );
    if unique_constraints.len() > MAX_KEYS {
        return Err(invalid("Too many unique constraints"));
    }
    let names: HashSet<_> = columns.iter().map(|column| column.name.as_str()).collect();
    if names.len() != columns.len() {
        return Err(invalid("Duplicate column name"));
    }
    let mut constraints = HashSet::new();
    if !primary_key.is_empty() {
        check_key(&primary_key, Some(&names))?;
        constraints.insert(key_members(&primary_key));
    }
    for key in &unique_constraints {
        check_key(key, Some(&names))?;
        if !constraints.insert(key_members(key)) {
            return Err(invalid("Duplicate primary key or unique constraint"));
        }
    }
    let columns = columns
        .into_iter()
        .map(|column| {
            let primary = primary_key.contains(&column.name);
            if column.auto_increment && (!primary || primary_key.len() != 1) {
                return Err(invalid(
                    "Auto-increment requires a single integer primary key column",
                ));
            }
            column.normalize(primary)
        })
        .collect::<Result<_>>()?;
    Ok(Action::CreateTable {
        columns,
        primary_key,
        unique_constraints,
        if_not_exists,
    })
}

impl ColumnInput {
    fn normalize(self, primary: bool) -> Result<Column> {
        name(&self.name)?;
        let kind = match (self.kind.as_str(), self.length, self.precision, self.scale) {
            ("integer", None, None, None) => ColumnType::Integer,
            ("bigint", None, None, None) => ColumnType::Bigint,
            ("varchar", Some(length @ 1..=4096), None, None) => ColumnType::Varchar(length),
            ("text", None, None, None) => ColumnType::Text,
            ("decimal", None, Some(precision @ 1..=38), Some(scale)) if scale <= precision => {
                ColumnType::Decimal { precision, scale }
            }
            ("boolean", None, None, None) => ColumnType::Boolean,
            ("date", None, None, None) => ColumnType::Date,
            ("datetime", None, None, None) => ColumnType::Datetime,
            ("timestamp", None, None, None) => ColumnType::Timestamp,
            ("blob", None, None, None) => ColumnType::Blob,
            _ => return Err(invalid("Invalid DDL column type or size")),
        };
        if primary && self.nullable == Some(true) {
            return Err(invalid("A primary key column cannot be nullable"));
        }
        let nullable = !primary && self.nullable.unwrap_or(true);
        if self.auto_increment
            && (!matches!(kind, ColumnType::Integer | ColumnType::Bigint) || self.default.is_some())
        {
            return Err(invalid(
                "Auto-increment requires an integer column without a default value",
            ));
        }
        let default = self
            .default
            .as_ref()
            .map(|value| normalize_default(&kind, nullable, value))
            .transpose()?;
        Ok(Column {
            name: self.name,
            kind,
            nullable,
            default,
            identity: self.auto_increment,
        })
    }
}

fn normalize_default(kind: &ColumnType, nullable: bool, value: &Value) -> Result<Literal> {
    if value.is_null() && nullable {
        return Ok(Literal::Null);
    }
    let field = |name| {
        value
            .as_object()
            .filter(|object| object.len() == 1)
            .and_then(|object| object.get(name))
            .and_then(Value::as_str)
    };
    match kind {
        ColumnType::Integer | ColumnType::Bigint => {
            let integer = value
                .as_i64()
                .filter(|value| value.unsigned_abs() <= 9_007_199_254_740_991)
                .or_else(|| {
                    field("integer").and_then(|text| {
                        text.parse::<i64>()
                            .ok()
                            .filter(|number| number.to_string() == text)
                    })
                });
            if let Some(integer) = integer
                && (*kind == ColumnType::Bigint || i32::try_from(integer).is_ok())
            {
                return Ok(Literal::Integer(integer));
            }
        }
        ColumnType::Boolean => {
            if let Some(value) = value.as_bool() {
                return Ok(Literal::Boolean(value));
            }
        }
        ColumnType::Text | ColumnType::Varchar(_) => {
            if let Some(value) = value.as_str()
                && value.len() <= 1024
                && !value.chars().any(char::is_control)
                && !matches!(kind, ColumnType::Varchar(length) if value.chars().count() > usize::from(*length))
            {
                return Ok(Literal::Text(value.to_owned()));
            }
        }
        ColumnType::Decimal { precision, scale } => {
            if let Some(text) = field("decimal")
                && decimal_fits(text, *precision, *scale)
            {
                return Ok(Literal::Decimal(text.to_owned()));
            }
        }
        _ => {}
    }
    Err(invalid(
        "The DDL default value must be a constant matching the column type",
    ))
}

fn decimal_fits(text: &str, precision: u8, scale: u8) -> bool {
    let magnitude = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = magnitude.split_once('.').unwrap_or((magnitude, ""));
    !whole.is_empty()
        && whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction.bytes().all(|byte| byte.is_ascii_digit())
        && (!magnitude.contains('.') || !fraction.is_empty())
        && whole.trim_start_matches('0').len() <= usize::from(precision - scale)
        && fraction.len() <= usize::from(scale)
}

fn key_members(key: &[String]) -> Vec<&str> {
    let mut sorted: Vec<_> = key.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted
}

fn check_key(key: &[String], columns: Option<&HashSet<&str>>) -> Result<()> {
    if key.is_empty() || key.len() > MAX_KEYS {
        return Err(invalid("The number of key columns is out of range"));
    }
    let mut seen = HashSet::new();
    for column in key {
        name(column)?;
        if !seen.insert(column) || columns.is_some_and(|names| !names.contains(column.as_str())) {
            return Err(invalid(
                "The key references duplicate or nonexistent columns",
            ));
        }
    }
    Ok(())
}

fn take_string(arguments: &mut Map<String, Value>, field: &'static str) -> Result<String> {
    match arguments.remove(field) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value),
        _ => Err(invalid("A required DDL string argument is missing")),
    }
}

fn rename(old: &str, new: &str) -> Result<()> {
    name(old)?;
    name(new)?;
    if old == new {
        return Err(invalid(
            "The new DDL object name must differ from the current name",
        ));
    }
    Ok(())
}

fn name(value: &str) -> Result<()> {
    let mut bytes = value.bytes();
    if !matches!(bytes.next(), Some(b'a'..=b'z' | b'_'))
        || value.len() > 64
        || !bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || value.starts_with("sqlite_")
    {
        return Err(invalid("The DDL identifier is invalid or reserved"));
    }
    Ok(())
}

fn invalid(message: &'static str) -> Error {
    Error::invalid_argument(ErrorCode::MCP_INVALID_ARGUMENT, message)
}

fn unsupported(message: &'static str) -> Error {
    Error::unsupported(ErrorCode::CAPABILITY_UNSUPPORTED, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn preview(operation: &str, fields: Value) -> Result<Request> {
        let Value::Object(mut arguments) = fields else {
            panic!("expected test object");
        };
        arguments.extend(
            json!({"connection_alias":"dev","database":"main","table":"users"})
                .as_object()
                .expect("common fields")
                .clone(),
        );
        decode(
            "preview_schema_change",
            json!({"operation":operation, "arguments":arguments})
                .as_object()
                .expect("preview")
                .clone(),
        )
    }

    #[test]
    fn decodes_typed_defaults_and_normalizes_primary_key() {
        let request = preview("create_table", json!({"columns":[
            {"name":"id","type":"integer","primary_key":true,"identity":true},
            {"name":"note","type":"text","default":"x'; DROP TABLE users; --"},
            {"name":"price","type":"decimal","precision":5,"scale":2,"default":{"decimal":"-123.45"}}
        ]})).expect("constant text stays data");
        assert_eq!(request.alias, "dev");
        assert!(request.id.is_none());
        let Action::CreateTable {
            columns,
            primary_key,
            ..
        } = request.change.action
        else {
            panic!("expected CREATE TABLE");
        };
        assert_eq!(primary_key, ["id"]);
        assert!(columns[0].identity && !columns[0].nullable);
        assert_eq!(columns[2].default, Some(Literal::Decimal("-123.45".into())));
    }

    #[test]
    fn rejects_unknown_fields_and_unsafe_shapes() {
        for column in [
            json!({"name":"a.b","type":"text"}),
            json!({"name":"a","type":"text","default":{"sql":"now()"}}),
            json!({"name":"a","type":"blob","length":12}),
            json!({"name":"a","type":"mystery"}),
            json!({"name":"a","type":"integer","identity":true,"auto_increment":true}),
            json!({"name":"a","type":"integer","primary_key":true,"nullable":true}),
        ] {
            assert!(preview("create_table", json!({"columns":[column]})).is_err());
        }
        assert!(preview("drop_table", json!({"sql":"DROP TABLE users"})).is_err());
        assert!(
            preview(
                "alter_table",
                json!({"action":"drop_table","if_exists":true})
            )
            .is_err()
        );
        assert!(preview("create_index", json!({"index":"i","columns":["a","a"]})).is_err());
    }
}
