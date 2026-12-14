//! Bounded input validation for typed GUI drafts.

use std::collections::HashSet;

use sqarvo_common::{Error, ErrorCode, Result};
use sqarvo_driver_api::ddl::{Action, Column, ColumnType, Literal};
use sqarvo_driver_api::schema::{SchemaTarget, unsupported};

pub(crate) fn target(target: &SchemaTarget) -> Result<()> {
    identifier(&target.catalog)?;
    if let Some(schema) = &target.schema {
        identifier(schema)?;
    }
    identifier(&target.name)
}

pub(crate) fn identifier(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(invalid("Invalid structure identifier"));
    }
    Ok(())
}

pub(crate) fn identifier_key(name: &str, exact_identifiers: bool) -> String {
    if exact_identifiers {
        name.to_owned()
    } else {
        name.to_ascii_lowercase()
    }
}

pub(crate) fn action(action: &Action, exact_identifiers: bool) -> Result<()> {
    match action {
        Action::CreateTable {
            columns,
            primary_key,
            unique_constraints,
            if_not_exists: false,
        } => create(columns, primary_key, unique_constraints, exact_identifiers),
        Action::AddColumn { column } => {
            validate_column(column, false)?;
            if !column.nullable && column.default.is_none() {
                return Err(unsupported());
            }
            Ok(())
        }
        Action::DropColumn { column_name } => identifier(column_name),
        Action::RenameColumn {
            column_name,
            new_name,
        } => {
            identifier(column_name)?;
            if column_name == new_name
                || !exact_identifiers && column_name.eq_ignore_ascii_case(new_name)
            {
                return Err(invalid(
                    "The destination must differ from the original column",
                ));
            }
            identifier(new_name)
        }
        Action::RenameTable { new_table } => identifier(new_table),
        Action::DropTable { if_exists: false } | Action::DropView => Ok(()),
        Action::CreateIndex { index, columns, .. } => {
            identifier(index)?;
            key(columns, exact_identifiers)
        }
        Action::DropIndex { index } => identifier(index),
        Action::CreateView { query } | Action::AlterView { query }
            if !query.trim().is_empty() && query.len() <= 16 * 1024 =>
        {
            Ok(())
        }
        _ => Err(unsupported()),
    }
}

fn create(
    columns: &[Column],
    primary: &[String],
    unique: &[Vec<String>],
    exact_identifiers: bool,
) -> Result<()> {
    if columns.is_empty() || columns.len() > 64 || unique.len() > 16 {
        return Err(invalid("Invalid number of columns or keys"));
    }
    let mut seen = HashSet::new();
    for column in columns {
        if !seen.insert(identifier_key(&column.name, exact_identifiers)) {
            return Err(invalid("Duplicate column name"));
        }
        validate_column(column, primary.len() == 1 && primary[0] == column.name)?;
        if primary.contains(&column.name) && column.nullable {
            return Err(invalid("Primary key columns must be non-nullable"));
        }
    }
    for columns_in_key in unique
        .iter()
        .map(Vec::as_slice)
        .chain((!primary.is_empty()).then_some(primary))
    {
        key(columns_in_key, exact_identifiers)?;
        if columns_in_key
            .iter()
            .any(|name| !columns.iter().any(|col| col.name == *name))
        {
            return Err(invalid("A key references an unknown column"));
        }
    }
    Ok(())
}

fn key(columns: &[String], exact_identifiers: bool) -> Result<()> {
    let mut seen = HashSet::new();
    if columns.is_empty() || columns.len() > 16 {
        return Err(invalid("Invalid number of key columns"));
    }
    for name in columns {
        identifier(name)?;
        if !seen.insert(identifier_key(name, exact_identifiers)) {
            return Err(invalid("Duplicate key column"));
        }
    }
    Ok(())
}

fn validate_column(column: &Column, single_primary: bool) -> Result<()> {
    identifier(&column.name)?;
    match column.kind {
        ColumnType::Varchar(length) if !(1..=4096).contains(&length) => {
            return Err(invalid("Invalid character type length"));
        }
        ColumnType::Decimal { precision, scale }
            if !(1..=38).contains(&precision) || scale > precision =>
        {
            return Err(invalid("Invalid decimal precision or scale"));
        }
        _ => {}
    }
    if column.identity
        && (!single_primary
            || column.nullable
            || column.default.is_some()
            || !matches!(column.kind, ColumnType::Integer | ColumnType::Bigint))
    {
        return Err(invalid(
            "Identity requires a single integer primary key without a default",
        ));
    }
    if let Some(value) = &column.default
        && !valid_default(column, value)
    {
        return Err(invalid(
            "The default must be a constant matching the column type",
        ));
    }
    Ok(())
}

fn valid_default(column: &Column, value: &Literal) -> bool {
    match (value, &column.kind) {
        (Literal::Null, _) => column.nullable,
        (Literal::Integer(value), ColumnType::Integer) => i32::try_from(*value).is_ok(),
        (Literal::Integer(_), ColumnType::Bigint) | (Literal::Boolean(_), ColumnType::Boolean) => {
            true
        }
        (Literal::Text(value), ColumnType::Text | ColumnType::Varchar(_)) => {
            value.len() <= 1024
                && !value.chars().any(char::is_control)
                && !matches!(column.kind, ColumnType::Varchar(len) if value.chars().count() > usize::from(len))
        }
        (Literal::Decimal(value), ColumnType::Decimal { precision, scale }) => {
            let magnitude = value.strip_prefix('-').unwrap_or(value);
            let (whole, fraction) = magnitude.split_once('.').unwrap_or((magnitude, ""));
            value.len() <= 40
                && !whole.is_empty()
                && whole.bytes().all(|b| b.is_ascii_digit())
                && fraction.bytes().all(|b| b.is_ascii_digit())
                && (!magnitude.contains('.') || !fraction.is_empty())
                && whole.trim_start_matches('0').len() <= usize::from(precision - scale)
                && fraction.len() <= usize::from(*scale)
        }
        _ => false,
    }
}

fn invalid(message: &'static str) -> Error {
    Error::invalid_argument(ErrorCode::CONFIG_INVALID, message)
}
