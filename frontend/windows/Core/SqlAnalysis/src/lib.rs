use sqarvo_sql_analysis::{MAX_BYTES, Profile, format_ddl_for_display};
use std::{panic::catch_unwind, ptr, slice, str};

const OK: i32 = 0;
const REFUSED: i32 = 1;
const INVALID: i32 = 2;
const TOO_LARGE: i32 = 3;
const SHORT_BUFFER: i32 = 4;
const PANIC: i32 = 5;

fn boundary(operation: impl FnOnce() -> Result<(), i32> + std::panic::UnwindSafe) -> i32 {
    match catch_unwind(operation) {
        Ok(Ok(())) => OK,
        Ok(Err(status)) => status,
        Err(payload) => {
            // A custom panic payload can itself panic in Drop.
            std::mem::forget(payload);
            PANIC
        }
    }
}

/// # Safety
/// Nonempty input must be readable and immutable for the returned borrow.
unsafe fn input_text<'a>(input: *const u8, len: usize) -> Result<&'a str, i32> {
    if len > MAX_BYTES {
        return Err(TOO_LARGE);
    }
    if len == 0 {
        return Ok("");
    }
    if input.is_null() {
        return Err(INVALID);
    }
    // SAFETY: The caller guarantees a single readable allocation for len bytes.
    str::from_utf8(unsafe { slice::from_raw_parts(input, len) }).map_err(|_| INVALID)
}

/// Format DDL for read-only display into a caller-owned buffer.
///
/// # Safety
/// Follow the pointer, alignment, lifetime and non-overlap contract in the C header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqarvo_sql_format_ddl(
    input: *const u8,
    len: usize,
    profile: u32,
    output: *mut u8,
    capacity: usize,
    written: *mut usize,
) -> i32 {
    boundary(|| {
        if written.is_null() || (output.is_null() && capacity != 0) {
            return Err(INVALID);
        }
        let profile = match profile {
            0 => Profile::Ansi,
            1 => Profile::SQLite,
            2 => Profile::PostgreSql,
            3 => Profile::SqlServer,
            4 => Profile::MariaDefault,
            5 => Profile::MariaUnknown,
            _ => return Err(INVALID),
        };
        // SAFETY: The input range satisfies the public pointer contract.
        let sql = unsafe { input_text(input, len)? };
        let formatted = format_ddl_for_display(sql, profile).map_err(|_| REFUSED)?;
        // SAFETY: written is valid, aligned and distinct from input and output.
        unsafe { written.write(formatted.len()) };
        if capacity < formatted.len() {
            return Err(SHORT_BUFFER);
        }
        if !formatted.is_empty() {
            // SAFETY: Capacity suffices and the caller's buffer cannot overlap this String.
            unsafe { ptr::copy_nonoverlapping(formatted.as_ptr(), output, formatted.len()) };
        }
        Ok(())
    })
}

/// Convert an offset at a Unicode scalar boundary.
///
/// # Safety
/// Follow the pointer, alignment, lifetime and non-overlap contract in the C header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sqarvo_sql_convert_offset(
    input: *const u8,
    len: usize,
    from: u32,
    to: u32,
    offset: usize,
    result: *mut usize,
) -> i32 {
    boundary(|| {
        if from > 2 || to > 2 || result.is_null() {
            return Err(INVALID);
        }
        // SAFETY: The input range satisfies the public pointer contract.
        let text = unsafe { input_text(input, len)? };
        let from = from as usize;
        let to = to as usize;
        let mut position = [0; 3];
        for scalar in text.chars() {
            if position[from] >= offset {
                break;
            }
            position[0] += scalar.len_utf8();
            position[1] += scalar.len_utf16();
            position[2] += 1;
        }
        if position[from] != offset {
            return Err(INVALID);
        }
        // SAFETY: result is valid, aligned and distinct from input.
        unsafe { result.write(position[to]) };
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_panic_and_remains_callable() {
        assert_eq!(boundary(|| panic!("synthetic panic")), PANIC);
        assert_eq!(boundary(|| Ok(())), OK);
    }
}
