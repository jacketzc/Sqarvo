//! Complete PostgreSQL view option evidence and rendering.

use std::collections::BTreeMap;

use sqarvo_common::Result;
use sqlparser::ast::{CreateTableOptions, Expr, SqlOption, Value};

use crate::schema::{Availability, SchemaKind, Snapshot, unsupported};

const COVERAGE: &str = "postgresql_view_reloptions";
const KEYS: [&str; 3] = ["security_invoker", "security_barrier", "check_option"];

/// Record the complete `pg_class.reloptions` of the observed ordinary view.
/// An empty list means that the native source confirmed the absence of options.
/// Call again on the locked native snapshot before dispatching a replacement.
/// Unknown, invalid or duplicate options invalidate the replacement evidence.
pub fn record_postgresql_view_options(
    snapshot: &mut Snapshot,
    reloptions: &[String],
) -> Result<()> {
    snapshot.coverage.remove(COVERAGE);
    if !snapshot.exists || snapshot.target.kind != SchemaKind::View || reloptions.len() > KEYS.len()
    {
        return Err(unsupported());
    }
    let mut options = ViewOptions::default();
    for entry in reloptions {
        let (key, value) = entry.split_once('=').ok_or_else(unsupported)?;
        options.insert(key, value).ok_or_else(unsupported)?;
    }
    for key in KEYS {
        snapshot.options.remove(key);
    }
    snapshot.options.extend(
        options
            .0
            .iter()
            .map(|(&key, &value)| (key.into(), value.into())),
    );
    snapshot
        .options
        .insert("security_type".into(), options.security_type().into());
    snapshot
        .coverage
        .insert(COVERAGE.into(), Availability::Available);
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ViewOptions(BTreeMap<&'static str, &'static str>);

impl ViewOptions {
    pub(super) fn invoker() -> Self {
        Self(BTreeMap::from([("security_invoker", "true")]))
    }

    pub(super) fn from_snapshot(snapshot: &Snapshot) -> Option<Self> {
        if snapshot.coverage.get(COVERAGE) != Some(&Availability::Available) {
            return None;
        }
        let mut options = Self::default();
        for key in KEYS {
            if let Some(value) = snapshot.options.get(key) {
                options.insert(key, value)?;
            }
        }
        (snapshot.options.get("security_type").map(String::as_str) == Some(options.security_type()))
            .then_some(options)
    }

    pub(super) fn from_ast(options: &CreateTableOptions) -> Option<Self> {
        let mut output = Self::default();
        let options = match options {
            CreateTableOptions::None => return Some(output),
            CreateTableOptions::With(options) => options,
            _ => return None,
        };
        for option in options {
            let SqlOption::KeyValue { key, value } = option else {
                return None;
            };
            let [part] = key.0.as_slice() else {
                return None;
            };
            let key = &part.as_ident()?.value;
            let value = match value {
                Expr::Value(value) => match &value.value {
                    Value::Boolean(true) => "true",
                    Value::Boolean(false) => "false",
                    Value::SingleQuotedString(value) => value,
                    _ => return None,
                },
                _ => return None,
            };
            output.insert(key, value)?;
        }
        Some(output)
    }

    pub(super) fn contains(&self, declared: &Self) -> bool {
        declared
            .0
            .iter()
            .all(|(key, value)| self.0.get(key) == Some(value))
    }

    pub(super) fn sql_suffix(&self) -> String {
        if self.0.is_empty() {
            return String::new();
        }
        let options = self
            .0
            .iter()
            .map(|(&key, &value)| {
                if key == "check_option" {
                    format!("{key} = '{value}'")
                } else {
                    format!("{key} = {value}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(" WITH ({options})")
    }

    fn insert(&mut self, key: &str, value: &str) -> Option<()> {
        let key = KEYS.into_iter().find(|candidate| *candidate == key)?;
        let value = match (key, value) {
            ("check_option", "local") => "local",
            ("check_option", "cascaded") => "cascaded",
            ("check_option", _) => return None,
            (_, "true" | "on" | "yes" | "1") => "true",
            (_, "false" | "off" | "no" | "0") => "false",
            _ => return None,
        };
        self.0.insert(key, value).is_none().then_some(())
    }

    fn security_type(&self) -> &'static str {
        if self.0.get("security_invoker") == Some(&"true") {
            "INVOKER"
        } else {
            "DEFINER"
        }
    }
}
