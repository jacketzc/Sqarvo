//! The table grid's bounded, lossless text clipboard format.

pub(crate) const MAX_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_ROWS: usize = 500;
pub(crate) const MAX_COLUMNS: usize = 128;
pub(crate) const MAX_CELLS: usize = 4096;
pub(super) const MAX_FIELD: usize = 64 * 1024;
const NULL: &str = r"\N";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Bytes,
    Shape,
    FieldSize,
    Malformed,
    Ragged,
}

impl Error {
    pub(crate) fn message(self) -> String {
        crate::l10n::t(match self {
            Self::Bytes => "data_page.clipboard_bytes",
            Self::Shape => "data_page.clipboard_shape",
            Self::FieldSize => "data_page.clipboard_field_size",
            Self::Malformed => "data_page.clipboard_malformed",
            Self::Ragged => "data_page.clipboard_ragged",
        })
        .to_owned()
    }
}

pub(crate) fn check_shape(rows: usize, columns: usize) -> Result<(), Error> {
    if rows > MAX_ROWS || columns > MAX_COLUMNS || rows.saturating_mul(columns) > MAX_CELLS {
        return Err(Error::Shape);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Field {
    text: String,
    quoted: bool,
}

impl Field {
    pub(crate) fn value(&self) -> Option<&str> {
        (self.quoted || self.text != NULL).then_some(self.text.as_str())
    }
}

pub(crate) fn append_field(
    output: &mut String,
    separator: &str,
    value: Option<&str>,
) -> Result<(), Error> {
    let text = value.unwrap_or(NULL);
    if text.len() > MAX_FIELD {
        return Err(Error::FieldSize);
    }
    if text.contains('\0') {
        return Err(Error::Malformed);
    }
    let quoted = value.is_some()
        && (text.is_empty() || text == NULL || text.contains(['\t', '\r', '\n', '"']));
    let extra = if quoted {
        2 + text.bytes().filter(|&byte| byte == b'"').count()
    } else {
        0
    };
    if output.len() + separator.len() + text.len() + extra > MAX_BYTES {
        return Err(Error::Bytes);
    }
    output.push_str(separator);
    if quoted {
        output.push('"');
        for piece in text.split_inclusive('"') {
            output.push_str(piece);
            if piece.ends_with('"') {
                output.push('"');
            }
        }
        output.push('"');
    } else {
        output.push_str(text);
    }
    Ok(())
}

fn parse_field(input: &[u8], cursor: &mut usize) -> Result<Field, Error> {
    let quoted = input.get(*cursor) == Some(&b'"');
    *cursor += usize::from(quoted);
    let mut text = Vec::new();
    loop {
        let Some(&byte) = input.get(*cursor) else {
            if quoted {
                return Err(Error::Malformed);
            }
            break;
        };
        match byte {
            b'"' if quoted => {
                *cursor += 1;
                if input.get(*cursor) != Some(&b'"') {
                    break;
                }
            }
            b'"' | 0 => return Err(Error::Malformed),
            b'\t' | b'\r' | b'\n' if !quoted => break,
            _ => {}
        }
        if text.len() == MAX_FIELD {
            return Err(Error::FieldSize);
        }
        text.push(byte);
        *cursor += 1;
    }
    // Separators and quotes are ASCII, so slices and escaped quotes retain UTF-8.
    let text = String::from_utf8(text).map_err(|_| Error::Malformed)?;
    Ok(Field { text, quoted })
}

pub(crate) fn parse(input: &[u8]) -> Result<Vec<Vec<Field>>, Error> {
    if input.len() > MAX_BYTES {
        return Err(Error::Bytes);
    }
    let mut cursor = 0;
    let mut rows: Vec<Vec<Field>> = Vec::new();
    let mut row = Vec::new();
    let mut cells = 0;
    loop {
        if rows.len() == MAX_ROWS || row.len() == MAX_COLUMNS || cells == MAX_CELLS {
            return Err(Error::Shape);
        }
        row.push(parse_field(input, &mut cursor)?);
        cells += 1;
        match input.get(cursor..) {
            Some([b'\t', ..]) => {
                cursor += 1;
                continue;
            }
            Some([b'\n', ..]) => cursor += 1,
            Some([b'\r', b'\n', ..]) => cursor += 2,
            Some([]) => {}
            _ => return Err(Error::Malformed),
        }
        if rows.first().is_some_and(|first| first.len() != row.len()) {
            return Err(Error::Ragged);
        }
        rows.push(std::mem::take(&mut row));
        if cursor == input.len() {
            return Ok(rows);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn special_fields_round_trip_with_external_crlf_and_trailing_empty_fields() {
        let values = [
            None,
            Some(r"\N"),
            Some(""),
            Some("NULL"),
            Some("x\ty\rz\n中\""),
            Some(""),
        ];
        let mut text = String::new();
        for (column, value) in values.into_iter().enumerate() {
            append_field(&mut text, if column == 0 { "" } else { "\t" }, value).unwrap();
        }
        assert_eq!(text, "\\N\t\"\\N\"\t\"\"\tNULL\t\"x\ty\rz\n中\"\"\"\t\"\"");
        let input = format!("{text}\r\n{text}\r\n");
        let rows = parse(input.as_bytes()).unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.iter().map(Field::value).collect::<Vec<_>>(), values);
            assert!(!row[0].quoted);
            assert!(row[1].quoted);
        }
        let rows = parse(b"a\t\n\t\n").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][1].value(), Some(""));
        assert_eq!(rows[1][0].value(), Some(""));
        assert_eq!(parse(b"\n\n").unwrap().len(), 2);
        assert_eq!(parse(b"").unwrap()[0][0].value(), Some(""));
    }

    #[test]
    fn rejects_invalid_records_and_each_resource_limit() {
        for input in [&b"a\"b"[..], b"\"a", b"\"a\"b", b"a\rb", b"\0", b"\xff"] {
            assert_eq!(parse(input), Err(Error::Malformed));
        }
        assert_eq!(parse(b"a\tb\nc"), Err(Error::Ragged));
        assert!(parse(&vec![b'x'; MAX_FIELD]).is_ok());
        assert_eq!(parse(&vec![b'x'; MAX_FIELD + 1]), Err(Error::FieldSize));
        assert_eq!(parse(&vec![b'x'; MAX_BYTES + 1]), Err(Error::Bytes));
        assert_eq!(parse(&vec![b'\n'; MAX_ROWS + 1]), Err(Error::Shape));
        assert_eq!(parse(&[b'\t'; MAX_COLUMNS]), Err(Error::Shape));
        let record = format!("{}\n", "\t".repeat(MAX_COLUMNS - 1));
        assert!(parse(record.repeat(MAX_CELLS / MAX_COLUMNS).as_bytes()).is_ok());
        assert_eq!(
            parse(record.repeat(1 + MAX_CELLS / MAX_COLUMNS).as_bytes()),
            Err(Error::Shape)
        );
        let mut output = "x".repeat(MAX_BYTES - 1);
        assert_eq!(append_field(&mut output, "\t", None), Err(Error::Bytes));
        assert_eq!(output.len(), MAX_BYTES - 1);
    }
}
