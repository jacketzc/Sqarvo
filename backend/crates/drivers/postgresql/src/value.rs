use std::fmt::Write as _;

use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use postgres_protocol::types::array_from_sql;
use sqarvo_common::{Error, ErrorCategory, ErrorCode, Result};
use sqarvo_driver_api::{
    Cell, ColumnDefault, ColumnMeta, ColumnType, DEFAULT_MAX_CELL_BYTES, Decimal, Row, Value,
    truncate_text,
};
use time::{Date, OffsetDateTime, PrimitiveDateTime, Time};
use tokio_postgres::types::{Format, FromSql, IsNull, Kind, ToSql, Type};
use uuid::Uuid;

use crate::error::{BindEncoding, invalid_value, postgres};

pub(crate) const PAGE_BYTES: usize = 2 * 1024 * 1024;
const ARRAY_ELEMENTS: usize = 1024;

pub(crate) fn result_limit() -> Error {
    Error::new(
        ErrorCode::QUERY_LIMIT_REACHED,
        ErrorCategory::ResourceExhausted,
        "PostgreSQL result exceeds the driver data budget",
    )
}

pub(crate) fn describe(ty: &Type, modifier: i32) -> ColumnType {
    match *ty {
        Type::BOOL => ColumnType::Boolean,
        Type::INT2 => integer(16, false),
        Type::INT4 => integer(32, false),
        Type::INT8 => integer(64, false),
        Type::OID => integer(32, true),
        Type::FLOAT4 => ColumnType::Float { bits: 32 },
        Type::FLOAT8 => ColumnType::Float { bits: 64 },
        Type::NUMERIC => {
            let precision =
                (modifier >= 4).then(|| u32::try_from((modifier - 4) >> 16).unwrap_or_default());
            // PostgreSQL 15+ stores a signed eleven-bit scale in the type modifier.
            let scale = (modifier >= 4).then(|| (((modifier - 4) & 0x7ff) ^ 0x400) - 0x400);
            ColumnType::Decimal { precision, scale }
        }
        Type::TEXT | Type::NAME | Type::UNKNOWN => ColumnType::Text { length: None },
        Type::VARCHAR | Type::BPCHAR => ColumnType::Text {
            length: modifier
                .checked_sub(4)
                .and_then(|length| u32::try_from(length).ok()),
        },
        Type::BYTEA => ColumnType::Binary { length: None },
        Type::DATE => ColumnType::Date,
        Type::TIME => ColumnType::Time {
            with_time_zone: false,
        },
        Type::TIMETZ => ColumnType::Time {
            with_time_zone: true,
        },
        Type::TIMESTAMP => ColumnType::DateTime,
        Type::TIMESTAMPTZ => ColumnType::Timestamp {
            with_time_zone: true,
        },
        Type::JSON | Type::JSONB => ColumnType::Json,
        Type::UUID => ColumnType::Uuid,
        _ => match ty.kind() {
            Kind::Array(element) => ColumnType::Array(Box::new(describe(element, modifier))),
            Kind::Domain(inner) => describe(inner, modifier),
            _ => ColumnType::Unsupported {
                type_name: type_name(ty),
            },
        },
    }
}

const fn integer(bits: u16, unsigned: bool) -> ColumnType {
    ColumnType::Integer { bits, unsigned }
}

pub(crate) fn type_name(ty: &Type) -> String {
    if ty.schema() == "pg_catalog" {
        ty.name().to_owned()
    } else {
        format!(
            "{}.{}",
            crate::catalog::quote(ty.schema()),
            crate::catalog::quote(ty.name())
        )
    }
}

pub(crate) fn columns(statement: &tokio_postgres::Statement) -> Vec<ColumnMeta> {
    statement
        .columns()
        .iter()
        .enumerate()
        .map(|(index, column)| ColumnMeta {
            name: column.name().to_owned(),
            ordinal: u32::try_from(index).unwrap_or(u32::MAX),
            column_type: describe(column.type_(), column.type_modifier()),
            nullable: true,
            original_type_name: Some(type_name(column.type_())),
            default_value: ColumnDefault::Unspecified,
            character_set: None,
            collation: None,
        })
        .collect()
}

struct Raw<'a>(&'a [u8]);

impl<'a> FromSql<'a> for Raw<'a> {
    fn from_sql(
        _: &Type,
        raw: &'a [u8],
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Self(raw))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

pub(crate) fn raw_bytes(row: &tokio_postgres::Row) -> Result<usize> {
    let mut total = 0;
    for index in 0..row.len() {
        let raw: Option<Raw<'_>> = row.try_get(index).map_err(|error| postgres(&error))?;
        total += raw.map_or(0, |raw| raw.0.len()) + 32;
    }
    Ok(total)
}

pub(crate) fn decode_row(row: &tokio_postgres::Row) -> Result<(Row, usize)> {
    let mut size = 0;
    let mut cells = Vec::with_capacity(row.len());
    for (index, column) in row.columns().iter().enumerate() {
        let raw: Option<Raw<'_>> = row.try_get(index).map_err(|e| postgres(&e))?;
        let (cell, bytes) = match raw {
            Some(raw) => decode(column.type_(), raw.0)?,
            None => (Cell::new(Value::Null), 0),
        };
        size += bytes + std::mem::size_of::<Cell>();
        if size > PAGE_BYTES {
            return Err(result_limit());
        }
        cells.push(cell);
    }
    Ok((cells, size))
}

#[allow(clippy::too_many_lines)] // PostgreSQL type dispatch and truncation share one cell budget.
fn decode(ty: &Type, raw: &[u8]) -> Result<(Cell, usize)> {
    fn parse<'a, T: FromSql<'a>>(ty: &Type, raw: &'a [u8]) -> Result<T> {
        T::from_sql(ty, raw).map_err(|_| invalid_value())
    }
    let (value, truncated, bytes) = match *ty {
        Type::BOOL => (Value::Bool(parse(ty, raw)?), false, 1),
        Type::INT2 => (Value::Int(i64::from(parse::<i16>(ty, raw)?)), false, 2),
        Type::INT4 => (Value::Int(i64::from(parse::<i32>(ty, raw)?)), false, 4),
        Type::INT8 => (Value::Int(parse(ty, raw)?), false, 8),
        Type::OID => (Value::UInt(u64::from(parse::<u32>(ty, raw)?)), false, 4),
        Type::FLOAT4 => (Value::Float(f64::from(parse::<f32>(ty, raw)?)), false, 4),
        Type::FLOAT8 => (Value::Float(parse(ty, raw)?), false, 8),
        Type::NUMERIC => return numeric(raw),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => {
            return text(raw, Value::Text);
        }
        Type::BYTEA => {
            let len = raw.len().min(DEFAULT_MAX_CELL_BYTES);
            (Value::Bytes(raw[..len].to_vec()), len < raw.len(), len)
        }
        Type::DATE | Type::TIMESTAMP | Type::TIMESTAMPTZ => return Ok(temporal(ty, raw)),
        Type::TIME => {
            let micros = i64::from_be_bytes(raw.try_into().map_err(|_| invalid_value())?);
            match micros {
                86_400_000_000 => (
                    Value::Unsupported {
                        type_name: "time".to_owned(),
                        text: "24:00:00".to_owned(),
                    },
                    false,
                    8,
                ),
                0..86_400_000_000 => (Value::Time(parse::<Time>(ty, raw)?), false, 8),
                _ => return Err(invalid_value()),
            }
        }
        Type::JSON => return text(raw, Value::Json),
        Type::JSONB => {
            let raw = raw.strip_prefix(&[1]).ok_or_else(invalid_value)?;
            return text(raw, Value::Json);
        }
        Type::UUID => (Value::Uuid(parse::<Uuid>(ty, raw)?), false, 16),
        _ => match ty.kind() {
            Kind::Domain(inner) => return decode(inner, raw),
            Kind::Array(element) => return array(ty, element, raw),
            Kind::Enum(_) => {
                return text(raw, |text| Value::Unsupported {
                    type_name: type_name(ty),
                    text,
                });
            }
            _ => return Ok(hex_value(ty, raw)),
        },
    };
    let cell = if truncated {
        Cell::truncated(value)
    } else {
        Cell::new(value)
    };
    Ok((cell, bytes))
}

fn text(raw: &[u8], value: impl FnOnce(String) -> Value) -> Result<(Cell, usize)> {
    let raw = std::str::from_utf8(raw).map_err(|_| invalid_value())?;
    let (text, truncated) = truncate_text(raw, DEFAULT_MAX_CELL_BYTES);
    let bytes = text.len();
    Ok((
        if truncated {
            Cell::truncated(value(text))
        } else {
            Cell::new(value(text))
        },
        bytes,
    ))
}

fn temporal(ty: &Type, raw: &[u8]) -> (Cell, usize) {
    let infinity = match raw {
        [0x7f, rest @ ..] if rest.iter().all(|byte| *byte == 0xff) => Some("infinity"),
        [0x80, rest @ ..] if rest.iter().all(|byte| *byte == 0) => Some("-infinity"),
        _ => None,
    };
    let value = match (ty.clone(), infinity) {
        (_, Some(text)) => Value::Unsupported {
            type_name: type_name(ty),
            text: text.to_owned(),
        },
        (Type::DATE, _) => {
            Date::from_sql(ty, raw).map_or_else(|_| hex_value(ty, raw).0.value, Value::Date)
        }
        (Type::TIMESTAMP, _) => PrimitiveDateTime::from_sql(ty, raw)
            .map_or_else(|_| hex_value(ty, raw).0.value, Value::DateTime),
        _ => OffsetDateTime::from_sql(ty, raw)
            .map_or_else(|_| hex_value(ty, raw).0.value, Value::Timestamp),
    };
    (Cell::new(value), raw.len() * 2)
}

fn hex_value(ty: &Type, raw: &[u8]) -> (Cell, usize) {
    let max_raw = (DEFAULT_MAX_CELL_BYTES - 2) / 2;
    let mut text = String::from("\\x");
    for byte in raw.iter().take(max_raw) {
        let _ = write!(text, "{byte:02x}");
    }
    let bytes = text.len();
    let value = Value::Unsupported {
        type_name: type_name(ty),
        text,
    };
    (
        if raw.len() > max_raw {
            Cell::truncated(value)
        } else {
            Cell::new(value)
        },
        bytes,
    )
}

fn array(ty: &Type, element: &Type, raw: &[u8]) -> Result<(Cell, usize)> {
    if raw.len() > DEFAULT_MAX_CELL_BYTES {
        return Ok(hex_value(ty, raw));
    }
    let parsed = array_from_sql(raw).map_err(|_| invalid_value())?;
    let mut dimensions = parsed.dimensions();
    let first = dimensions.next().map_err(|_| invalid_value())?;
    // Value::Array has no dimensions or bounds. Keep the complete binary value
    // (or a marked prefix) for shapes the SPI cannot represent accurately.
    if dimensions.next().map_err(|_| invalid_value())?.is_some()
        || first.is_some_and(|dim| {
            dim.lower_bound != 1 || dim.len > i32::try_from(ARRAY_ELEMENTS).unwrap_or_default()
        })
    {
        return Ok(hex_value(ty, raw));
    }
    let mut values = parsed.values();
    let mut items = Vec::new();
    let mut size = 0;
    while let Some(raw_value) = values.next().map_err(|_| invalid_value())? {
        let (cell, bytes) =
            raw_value.map_or(Ok((Cell::new(Value::Null), 0)), |raw| decode(element, raw))?;
        size += bytes + std::mem::size_of::<Value>();
        if cell.truncated || size > DEFAULT_MAX_CELL_BYTES {
            return Ok(hex_value(ty, raw));
        }
        items.push(cell.value);
    }
    Ok((Cell::new(Value::Array(items)), size))
}

/// PostgreSQL stores numeric digits in groups of four; weight identifies the
/// position of the leading group and dscale preserves trailing fractional zeroes.
fn numeric(raw: &[u8]) -> Result<(Cell, usize)> {
    let [n0, n1, w0, w1, sign0, sign1, s0, s1, digits @ ..] = raw else {
        return Err(invalid_value());
    };
    let count = usize::from(u16::from_be_bytes([*n0, *n1]));
    let weight = i32::from(i16::from_be_bytes([*w0, *w1]));
    let scale = u16::from_be_bytes([*s0, *s1]);
    let sign = u16::from_be_bytes([*sign0, *sign1]);
    if digits.len() != count * 2 || scale > 16_383 {
        return Err(invalid_value());
    }
    let special = match sign {
        0xc000 => Some("NaN"),
        0xd000 => Some("Infinity"),
        0xf000 => Some("-Infinity"),
        0 | 0x4000 => None,
        _ => return Err(invalid_value()),
    };
    if let Some(text) = special {
        return Ok((
            Cell::new(Value::Unsupported {
                type_name: "numeric".to_owned(),
                text: text.to_owned(),
            }),
            text.len(),
        ));
    }
    if digits
        .as_chunks::<2>()
        .0
        .iter()
        .any(|pair| u16::from_be_bytes(*pair) > 9999)
    {
        return Err(invalid_value());
    }
    let whole = usize::try_from(weight + 1).unwrap_or_default().max(1) * 4;
    let scale_len = usize::from(scale);
    if whole + scale_len > DEFAULT_MAX_CELL_BYTES {
        return Err(result_limit());
    }
    let mut unscaled = String::with_capacity(whole + scale_len + 5);
    let fraction_groups = (i32::from(scale) + 3) / 4;
    for group in (-fraction_groups..=weight.max(0)).rev() {
        let digit = usize::try_from(weight - group)
            .ok()
            .filter(|index| *index < count)
            .map_or(0, |index| {
                u16::from_be_bytes([digits[index * 2], digits[index * 2 + 1]])
            });
        let _ = write!(unscaled, "{digit:04}");
    }
    unscaled.truncate(whole + scale_len);
    let significant = unscaled.trim_start_matches('0').len();
    unscaled.drain(..unscaled.len() - significant);
    if significant == 0 {
        unscaled.push('0');
    } else if sign == 0x4000 {
        unscaled.insert(0, '-');
    }
    let size = unscaled.len() + scale_len;
    let value = Decimal::new(unscaled, i32::from(scale)).map_err(|_| invalid_value())?;
    Ok((Cell::new(Value::Decimal(value)), size))
}

pub(crate) struct Bind<'a>(&'a Value);

impl std::fmt::Debug for Bind<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PostgreSQL parameter")
    }
}

type EncodeError = Box<dyn std::error::Error + Sync + Send>;

impl<'a> Bind<'a> {
    pub(crate) fn checked(value: &'a Value, ty: &Type) -> Result<Self> {
        let supported = matches!(
            (value, underlying(ty)),
            (Value::Null, _)
                | (Value::Bool(_), &Type::BOOL)
                | (Value::Int(_), &Type::INT2 | &Type::INT4 | &Type::INT8)
                | (Value::UInt(_), &Type::OID)
                | (Value::Float(_), &Type::FLOAT4 | &Type::FLOAT8)
                | (Value::Decimal(_), &Type::NUMERIC)
                | (
                    Value::Text(_),
                    &Type::VARCHAR | &Type::BPCHAR | &Type::TEXT | &Type::NAME | &Type::UNKNOWN,
                )
                | (Value::Bytes(_), &Type::BYTEA)
                | (Value::Date(_), &Type::DATE)
                | (Value::Time(_), &Type::TIME)
                | (Value::DateTime(_), &Type::TIMESTAMP)
                | (Value::Timestamp(_), &Type::TIMESTAMPTZ)
                | (Value::Uuid(_), &Type::UUID)
                | (Value::Json(_), &Type::JSON | &Type::JSONB)
        );
        if supported {
            Ok(Self(value))
        } else {
            Err(invalid_value())
        }
    }
}

fn underlying(ty: &Type) -> &Type {
    match ty.kind() {
        Kind::Domain(inner) => underlying(inner),
        _ => ty,
    }
}

impl Bind<'_> {
    fn encode(&self, ty: &Type, out: &mut BytesMut) -> std::result::Result<IsNull, EncodeError> {
        let ty = underlying(ty);
        match self.0 {
            Value::Null => Ok(IsNull::Yes),
            Value::Bool(value) => value.to_sql(ty, out),
            Value::Int(value) => match *ty {
                Type::INT2 => i16::try_from(*value)?.to_sql(ty, out),
                Type::INT4 => i32::try_from(*value)?.to_sql(ty, out),
                _ => value.to_sql(ty, out),
            },
            Value::UInt(value) => u32::try_from(*value)?.to_sql(ty, out),
            Value::Float(value) if *ty == Type::FLOAT4 => {
                // FLOAT4 input must round trip from its widened representation.
                #[allow(clippy::cast_possible_truncation)]
                let narrowed = *value as f32;
                if f64::from(narrowed).to_bits() != value.to_bits() {
                    return Err("PostgreSQL float4 parameter would lose precision".into());
                }
                narrowed.to_sql(ty, out)
            }
            Value::Float(value) => value.to_sql(ty, out),
            Value::Decimal(value)
                if value.unscaled().len() <= DEFAULT_MAX_CELL_BYTES
                    && usize::try_from(value.scale())? <= DEFAULT_MAX_CELL_BYTES =>
            {
                out.extend_from_slice(value.to_string().as_bytes());
                Ok(IsNull::No)
            }
            Value::Json(value) => {
                out.extend_from_slice(value.as_bytes());
                Ok(IsNull::No)
            }
            Value::Text(value) => value.to_sql(ty, out),
            Value::Bytes(value) => value.to_sql(ty, out),
            Value::Date(value) => value.to_sql(ty, out),
            Value::Time(value) => {
                check_microseconds(value.nanosecond())?;
                value.to_sql(ty, out)
            }
            Value::DateTime(value) => {
                check_microseconds(value.nanosecond())?;
                value.to_sql(ty, out)
            }
            Value::Timestamp(value) => {
                check_microseconds(value.nanosecond())?;
                value.to_sql(ty, out)
            }
            Value::Uuid(value) => value.to_sql(ty, out),
            _ => Err("Unsupported PostgreSQL parameter".into()),
        }
    }
}

impl ToSql for Bind<'_> {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> std::result::Result<IsNull, EncodeError> {
        // tokio-postgres preserves this cause from its synchronous Bind
        // encoder. Classify it without parsing the library error string.
        self.encode(ty, out)
            .map_err(|_| Box::new(BindEncoding) as EncodeError)
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        match self.0 {
            Value::Decimal(_) | Value::Json(_) => Format::Text,
            _ => Format::Binary,
        }
    }

    tokio_postgres::types::to_sql_checked!();
}

fn check_microseconds(nanos: u32) -> std::result::Result<(), &'static str> {
    if nanos.is_multiple_of(1000) {
        Ok(())
    } else {
        Err("PostgreSQL parameter would lose sub-microsecond precision")
    }
}
