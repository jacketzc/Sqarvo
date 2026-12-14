//! Type mapping and bounded, ordered ODBC row reads.

use std::num::NonZeroUsize;

use odbc_api::handles::{ColumnDescription, DataType, Statement};
use odbc_api::parameter::{InputParameter, VarBinaryBox, VarWCharBox, WithDataType};
use odbc_api::{Bit, Nullable};
use sqarvo_common::{Error, Result};
use sqarvo_driver_api::{
    Cell, ColumnDefault, ColumnMeta, ColumnType, DEFAULT_MAX_CELL_BYTES, Decimal, Row, Value,
};
use time::macros::format_description;
use time::{Date, PrimitiveDateTime, Time, UtcOffset};
use uuid::Uuid;

use crate::native::{Operation, StatementHandle, check, invalid, limit, type_name};
use crate::value::{decimal_value, money_value};

const MAX_COLUMNS: u16 = 256;
const ROW_PAYLOAD_BYTES: usize = 256 * 1024;
pub(super) const PAGE_BYTES: usize = 1024 * 1024;

pub(super) fn columns(handle: &mut StatementHandle<'_>) -> Result<Vec<ColumnMeta>> {
    let count = check(handle.stmt.num_result_cols(), &handle.stmt)?;
    let count =
        u16::try_from(count).map_err(|_| Error::internal("Invalid SQL Server column count"))?;
    if count > MAX_COLUMNS {
        return Err(limit());
    }
    (1..=count)
        .map(|index| {
            let mut desc = ColumnDescription {
                name: Vec::with_capacity(256),
                ..Default::default()
            };
            check(handle.stmt.describe_col(index, &mut desc), &handle.stmt)?;
            let original = type_name(&mut handle.stmt, index)?;
            let size = desc
                .data_type
                .column_size()
                .and_then(|n| u32::try_from(n.get()).ok());
            let scale = i32::from(desc.data_type.decimal_digits());
            Ok(ColumnMeta {
                name: desc.name_to_string().map_err(|_| conversion())?,
                ordinal: u32::from(index),
                column_type: column_type(&original, size, scale),
                nullable: desc.could_be_nullable(),
                original_type_name: Some(original),
                default_value: ColumnDefault::Unspecified,
                character_set: None,
                collation: None,
            })
        })
        .collect()
}

pub(super) fn column_type(original: &str, size: Option<u32>, scale: i32) -> ColumnType {
    let length = size.filter(|size| *size <= 8000);
    let integer = |bits, unsigned| ColumnType::Integer { bits, unsigned };
    let type_name = original.to_ascii_lowercase();
    // Driver 18 appends this suffix to result type names. The caller retains the full name.
    let base = match type_name.strip_suffix(" identity") {
        Some(base @ ("tinyint" | "smallint" | "int" | "bigint" | "decimal" | "numeric")) => base,
        Some("decimal()") => "decimal",
        Some("numeric()") => "numeric",
        _ => type_name.as_str(),
    };
    match base {
        "bit" => ColumnType::Boolean,
        "tinyint" => integer(8, true),
        "smallint" => integer(16, false),
        "int" => integer(32, false),
        "bigint" => integer(64, false),
        "real" => ColumnType::Float { bits: 32 },
        "float" => ColumnType::Float { bits: 64 },
        "decimal" | "numeric" => ColumnType::Decimal {
            precision: size,
            scale: Some(scale),
        },
        "money" => ColumnType::Decimal {
            precision: Some(19),
            scale: Some(4),
        },
        "smallmoney" => ColumnType::Decimal {
            precision: Some(10),
            scale: Some(4),
        },
        "char" | "varchar" | "nchar" | "nvarchar" => ColumnType::Text { length },
        "text" | "ntext" | "xml" => ColumnType::Text { length: None },
        "binary" | "varbinary" => ColumnType::Binary { length },
        "image" => ColumnType::Binary { length: None },
        "timestamp" | "rowversion" => ColumnType::Binary { length: Some(8) },
        "date" => ColumnType::Date,
        "time" => ColumnType::Time {
            with_time_zone: false,
        },
        "smalldatetime" | "datetime" | "datetime2" => ColumnType::DateTime,
        "datetimeoffset" => ColumnType::Timestamp {
            with_time_zone: true,
        },
        "uniqueidentifier" => ColumnType::Uuid,
        "json" => ColumnType::Json,
        _ => ColumnType::Unsupported {
            type_name: original.to_owned(),
        },
    }
}

pub(super) fn next_row(
    handle: &mut StatementHandle<'_>,
    op: &Operation,
    columns: &[ColumnMeta],
) -> Result<Option<Row>> {
    if !handle.fetch(op)? {
        return Ok(None);
    }
    let budget = DEFAULT_MAX_CELL_BYTES.min(ROW_PAYLOAD_BYTES / columns.len().max(1));
    (1_u16..)
        .zip(columns)
        .map(|(index, column)| cell(handle, op, index, column, budget))
        .collect::<Result<Row>>()
        .map(Some)
}

pub(super) fn row_bytes(row: &Row) -> usize {
    row.iter()
        .map(|cell| {
            let payload = match &cell.value {
                Value::Text(value) | Value::Json(value) => value.len(),
                Value::Bytes(value) => value.len(),
                Value::Unsupported { type_name, text } => type_name.len() + text.len(),
                Value::Decimal(value) => value.unscaled().len(),
                _ => 0,
            };
            std::mem::size_of::<Cell>() + payload
        })
        .sum()
}

fn conversion() -> Error {
    Error::internal("SQL Server returned a value outside its declared type")
}

fn fixed<T: Copy + Default>(
    handle: &mut StatementHandle<'_>,
    op: &Operation,
    index: u16,
    map: impl FnOnce(T) -> Value,
) -> Result<Cell>
where
    Nullable<T>: odbc_api::handles::CDataMut,
{
    let mut buffer = Nullable::null();
    if handle.get(op, index, &mut buffer)? {
        return Err(conversion());
    }
    Ok(Cell::new(buffer.into_opt().map_or(Value::Null, map)))
}

fn cell(
    handle: &mut StatementHandle<'_>,
    op: &Operation,
    index: u16,
    column: &ColumnMeta,
    budget: usize,
) -> Result<Cell> {
    let ty = &column.column_type;
    match ty {
        ColumnType::Boolean => return fixed(handle, op, index, |v: Bit| Value::Bool(v.as_bool())),
        ColumnType::Integer { unsigned: true, .. } => {
            return fixed(handle, op, index, |v: u8| Value::UInt(u64::from(v)));
        }
        ColumnType::Integer { .. } => return fixed(handle, op, index, Value::Int),
        ColumnType::Float { .. } => return fixed(handle, op, index, Value::Float),
        ColumnType::Binary { .. } => {
            let mut buffer = VarBinaryBox::from_buffer(
                vec![0; budget].into_boxed_slice(),
                odbc_api::buffers::Indicator::Null,
            );
            let truncated = handle.get(op, index, &mut buffer)? || !buffer.is_complete();
            return Ok(buffer.as_bytes().map_or_else(
                || Cell::new(Value::Null),
                |bytes| Cell {
                    value: Value::Bytes(bytes.to_vec()),
                    truncated,
                },
            ));
        }
        _ => {}
    }
    let variable = matches!(
        ty,
        ColumnType::Text { .. } | ColumnType::Json | ColumnType::Unsupported { .. }
    );
    let units = if variable { budget + 1 } else { 128 };
    let mut buffer = VarWCharBox::from_buffer(
        vec![0; units].into_boxed_slice(),
        odbc_api::buffers::Indicator::Null,
    );
    let native_cut = handle.get(op, index, &mut buffer)? || !buffer.is_complete();
    let Some(raw) = buffer.as_slice() else {
        return Ok(Cell::new(Value::Null));
    };
    if !variable && native_cut {
        return Err(conversion());
    }
    let (text, truncated) = bounded_text(raw, native_cut, budget)?;
    let value = match ty {
        ColumnType::Text { .. } => Value::Text(text),
        ColumnType::Json => Value::Json(text),
        ColumnType::Unsupported { type_name } => Value::Unsupported {
            type_name: type_name.clone(),
            text,
        },
        _ => scalar(&text, column)?,
    };
    Ok(Cell { value, truncated })
}

fn bounded_text(raw: &[u16], native_cut: bool, budget: usize) -> Result<(String, bool)> {
    let mut text = String::with_capacity(raw.len().min(budget));
    let mut truncated = native_cut;
    let raw = if native_cut
        && raw
            .last()
            .is_some_and(|last| (0xd800..=0xdbff).contains(last))
    {
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    for ch in char::decode_utf16(raw.iter().copied()) {
        let ch = ch.map_err(|_| conversion())?;
        if text.len() + ch.len_utf8() > budget {
            truncated = true;
            break;
        }
        text.push(ch);
    }
    Ok((text, truncated))
}

const DATE: &[time::format_description::BorrowedFormatItem<'_>] =
    format_description!("[year]-[month]-[day]");
const TIME: &[time::format_description::BorrowedFormatItem<'_>] =
    format_description!("[hour]:[minute]:[second][optional [.[subsecond]]]");
const OFFSET: &[time::format_description::BorrowedFormatItem<'_>] =
    format_description!("[offset_hour sign:mandatory]:[offset_minute]");

fn datetime(text: &str) -> Result<PrimitiveDateTime> {
    let (date, time) = text.split_once([' ', 'T']).ok_or_else(conversion)?;
    Ok(PrimitiveDateTime::new(
        Date::parse(date, DATE).map_err(|_| conversion())?,
        Time::parse(time, TIME).map_err(|_| conversion())?,
    ))
}

fn exact(text: &str, scale: i32, money: bool) -> Result<Value> {
    let scale = u8::try_from(scale).map_err(|_| conversion())?;
    if scale > 38 {
        return Err(conversion());
    }
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = whole.strip_prefix(['-', '+']).unwrap_or(whole);
    if fraction.len() > usize::from(scale)
        || (digits.is_empty() && fraction.is_empty())
        || !digits
            .bytes()
            .chain(fraction.bytes())
            .all(|ch| ch.is_ascii_digit())
    {
        return Err(conversion());
    }
    let coefficient: i128 = format!(
        "{}{}{:0<width$}",
        if whole.starts_with('-') { "-" } else { "" },
        digits,
        fraction,
        width = usize::from(scale)
    )
    .parse()
    .map_err(|_| conversion())?;
    if money {
        money_value(Some(i64::try_from(coefficient).map_err(|_| conversion())?))
    } else {
        decimal_value(Some(coefficient), scale)
    }
}

fn scalar(text: &str, column: &ColumnMeta) -> Result<Value> {
    let text = text.trim();
    match column.column_type {
        ColumnType::Decimal {
            scale: Some(scale), ..
        } => exact(
            text,
            scale,
            matches!(
                column.original_type_name.as_deref(),
                Some("money" | "smallmoney")
            ),
        ),
        ColumnType::Date => Date::parse(text, DATE)
            .map(Value::Date)
            .map_err(|_| conversion()),
        ColumnType::Time { .. } => Time::parse(text, TIME)
            .map(Value::Time)
            .map_err(|_| conversion()),
        ColumnType::DateTime => datetime(text).map(Value::DateTime),
        ColumnType::Timestamp { .. } => {
            let at = text
                .get(10..)
                .and_then(|suffix| suffix.find(['+', '-']))
                .ok_or_else(conversion)?
                + 10;
            let (date, offset) = text.split_at(at);
            let offset = UtcOffset::parse(offset, OFFSET).map_err(|_| conversion())?;
            Ok(Value::Timestamp(
                datetime(date.trim_end())?.assume_offset(offset),
            ))
        }
        ColumnType::Uuid => Uuid::parse_str(text)
            .map(Value::Uuid)
            .map_err(|_| conversion()),
        _ => Err(conversion()),
    }
}

fn bind_decimal(value: &Decimal) -> Result<Box<dyn InputParameter>> {
    let scale = i16::try_from(value.scale())
        .map_err(|_| invalid("SQL Server decimal scale is outside 0 to 38"))?;
    let digits = value.unscaled().trim_start_matches('-').len();
    let precision = digits
        .max(usize::try_from(scale).map_err(|_| invalid("SQL Server decimal scale is negative"))?);
    if precision > 38 {
        return Err(invalid("SQL Server decimal precision exceeds 38"));
    }
    Ok(Box::new(WithDataType {
        value: VarWCharBox::from_str_slice(&value.to_string()),
        data_type: DataType::Decimal { precision, scale },
    }))
}

pub(super) fn bind(values: Vec<Value>) -> Result<Vec<Box<dyn InputParameter>>> {
    if values.len() > 2100 {
        return Err(limit());
    }
    let mut bytes = 0usize;
    values
        .into_iter()
        .map(|value| {
            bytes = bytes.saturating_add(match &value {
                Value::Text(text) | Value::Json(text) => text.len(),
                Value::Bytes(bytes) => bytes.len(),
                Value::Decimal(decimal) => decimal.unscaled().len(),
                _ => 64,
            });
            if bytes > PAGE_BYTES {
                return Err(limit());
            }
            bind_one(value)
        })
        .collect()
}

fn bind_one(value: Value) -> Result<Box<dyn InputParameter>> {
    let wide = |text: &str| Box::new(VarWCharBox::from_str_slice(text)) as Box<dyn InputParameter>;
    Ok(match value {
        Value::Null => Box::new(WithDataType {
            value: VarWCharBox::null(),
            data_type: DataType::WVarchar {
                length: NonZeroUsize::new(1),
            },
        }),
        Value::Bool(v) => Box::new(Bit::from_bool(v)),
        Value::Int(v) => Box::new(v),
        Value::UInt(v) => {
            let v = Decimal::new(v.to_string(), 0).map_err(Error::internal)?;
            return bind_decimal(&v);
        }
        Value::Float(v) if v.is_finite() => Box::new(v),
        Value::Decimal(v) => return bind_decimal(&v),
        Value::Text(v) | Value::Json(v) => wide(&v),
        Value::Bytes(v) => Box::new(VarBinaryBox::from_vec(v)),
        Value::Date(v) => wide(&v.to_string()),
        Value::Time(v) => wide(&v.format(TIME).map_err(|_| conversion())?),
        Value::DateTime(v) => wide(&format!(
            "{} {}",
            v.date(),
            v.time().format(TIME).map_err(|_| conversion())?
        )),
        Value::Timestamp(v) if v.offset().seconds_past_minute() == 0 => wide(&format!(
            "{} {} {}",
            v.date(),
            v.time().format(TIME).map_err(|_| conversion())?,
            v.offset().format(OFFSET).map_err(|_| conversion())?
        )),
        Value::Uuid(v) => wide(&v.to_string()),
        _ => return Err(invalid("SQL Server cannot bind this value")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_native_identity_names_to_their_exact_base_types() {
        for (name, bits, unsigned) in [
            ("tinyint identity", 8, true),
            ("smallint identity", 16, false),
            ("int identity", 32, false),
            ("BIGINT IDENTITY", 64, false),
        ] {
            assert_eq!(
                column_type(name, None, 0),
                ColumnType::Integer { bits, unsigned }
            );
        }
        for native in ["numeric identity", "numeric() identity"] {
            assert_eq!(
                column_type(native, Some(38), 0),
                ColumnType::Decimal {
                    precision: Some(38),
                    scale: Some(0)
                }
            );
        }
        assert_eq!(
            column_type("custom identity", None, 0),
            ColumnType::Unsupported {
                type_name: "custom identity".into()
            }
        );
    }

    #[test]
    fn utf16_and_utf8_cut_only_at_complete_characters() {
        assert_eq!(
            bounded_text(&[0x6c49, 0xd83d], true, 128).unwrap(),
            ("汉".into(), true)
        );
        assert_eq!(
            bounded_text(&[0x6c49, 0xd83d, 0xde00], false, 6).unwrap(),
            ("汉".into(), true)
        );
        assert_eq!(
            bounded_text(&[0, 0x6c49], false, 4).unwrap(),
            ("\0汉".into(), false)
        );
        assert!(bounded_text(&[0xd83d], false, 32).is_err());
    }

    #[test]
    fn parses_driver18_decimal_and_timestamp_text() {
        let Value::Decimal(decimal) =
            exact(".99999999999999999999999999999999999999", 38, false).unwrap()
        else {
            panic!("expected exact decimal")
        };
        assert_eq!(
            decimal.to_string(),
            "0.99999999999999999999999999999999999999"
        );
        assert_eq!(
            exact("-922337203685477.5808", 4, true).unwrap(),
            money_value(Some(i64::MIN)).unwrap()
        );
        for invalid in ["--1", "1.001", "1,0", "1e1", ""] {
            assert!(exact(invalid, 2, false).is_err());
        }
        assert_eq!(
            datetime("2026-10-16 12:34:56.1234567")
                .unwrap()
                .nanosecond(),
            123_456_700
        );
    }
}
