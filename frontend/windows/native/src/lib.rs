//! Versioned Windows C interface to the shared SQL editor algorithms.
mod analysis;

use analysis::{convert, profile, utf16_range};
use sqarvo_sql_analysis::{MAX_BYTES, Refusal, current_statement, format_ddl_for_display};
use std::{panic::catch_unwind, ptr, slice, str, sync::atomic::AtomicBool};

const OK: i32 = 0;
const REFUSED: i32 = 1;
const INVALID: i32 = 2;
const TOO_LARGE: i32 = 3;
const SHORT_BUFFER: i32 = 4;
const PANIC: i32 = 5;
const CANCELLED: i32 = 6;
const DIALECT: i32 = 7;
const COMPOUND: i32 = 8;
const NO_STATEMENT: i32 = 9;
const SYNTAX: i32 = 10;
const SPAN: i32 = 11;
const DRIFT: i32 = 12;
const NO_COMPLETION: i32 = 13;
const INVALID_CARET: i32 = 14;
const MAX_OUTPUT: usize = 1024 * 1024;

/// Start and length in UTF-16 code units, relative to the original snapshot.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SqlRange {
    start: usize,
    length: usize,
}

fn status(reason: Refusal) -> i32 {
    match reason {
        Refusal::Size => TOO_LARGE,
        Refusal::Cancelled => CANCELLED,
        Refusal::Dialect => DIALECT,
        Refusal::Compound => COMPOUND,
        Refusal::NoStatement => NO_STATEMENT,
        Refusal::Syntax => SYNTAX,
        Refusal::Span => SPAN,
        Refusal::Drift => DRIFT,
    }
}

fn boundary(operation: impl FnOnce() -> Result<(), i32> + std::panic::UnwindSafe) -> i32 {
    match catch_unwind(operation) {
        Ok(Ok(())) => OK,
        Ok(Err(code)) => code,
        Err(payload) => {
            // Unknown custom payloads may panic again in Drop.
            if !payload.is::<String>() && !payload.is::<&'static str>() {
                std::mem::forget(payload);
            }
            PANIC
        }
    }
}

/// # Safety
/// Nonempty input must be one readable immutable allocation for the returned borrow.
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
    // SAFETY: bounded length, non-null, and storage guaranteed by the caller.
    str::from_utf8(unsafe { slice::from_raw_parts(input, len) }).map_err(|_| INVALID)
}

/// # Safety
/// The input and destination must satisfy the header's lifetime and disjointness rules.
unsafe fn value_call<T: Copy + std::panic::RefUnwindSafe>(
    input: *const u8,
    len: usize,
    result: *mut T,
    compute: impl FnOnce(&str) -> Result<T, i32> + std::panic::UnwindSafe,
) -> i32 {
    boundary(|| {
        if result.is_null() || !result.is_aligned() {
            return Err(INVALID);
        }
        // SAFETY: caller keeps input valid for this call.
        let value = compute(unsafe { input_text(input, len)? })?;
        // SAFETY: caller provides a writable, independent slot. Publish only on success.
        unsafe { result.write(value) };
        Ok(())
    })
}

/// # Safety
/// All three buffers must satisfy the header's lifetime and disjointness rules.
unsafe fn text_call(
    input: *const u8,
    len: usize,
    output: *mut u8,
    capacity: usize,
    written: *mut usize,
    compute: impl FnOnce(&str) -> Result<String, i32> + std::panic::UnwindSafe,
) -> i32 {
    boundary(|| {
        if written.is_null() || !written.is_aligned() || (output.is_null() && capacity != 0) {
            return Err(INVALID);
        }
        // SAFETY: caller keeps input valid for this call.
        let text = compute(unsafe { input_text(input, len)? })?;
        if text.len() > MAX_OUTPUT {
            return Err(TOO_LARGE);
        }
        // SAFETY: written is aligned and points to an independent writable slot.
        unsafe { written.write(text.len()) };
        if capacity < text.len() {
            return Err(SHORT_BUFFER);
        }
        if !text.is_empty() {
            // SAFETY: capacity suffices, and the caller cannot alias this private String.
            unsafe { ptr::copy_nonoverlapping(text.as_ptr(), output, text.len()) };
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
extern "C" fn sqarvo_sql_abi_version() -> u32 {
    1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sqarvo_sql_profile_from_driver(
    driver: *const u8,
    len: usize,
    result: *mut u32,
) -> i32 {
    // SAFETY: pointers forwarded unchanged under sqarvo_sql_analysis.h.
    unsafe { value_call(driver, len, result, analysis::driver_profile) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sqarvo_sql_profile_from_maria_mode(
    mode: *const u8,
    len: usize,
    result: *mut u32,
) -> i32 {
    // SAFETY: pointers forwarded unchanged under sqarvo_sql_analysis.h.
    unsafe { value_call(mode, len, result, analysis::maria_profile) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sqarvo_sql_convert_offset(
    input: *const u8,
    len: usize,
    from: u32,
    to: u32,
    offset: usize,
    result: *mut usize,
) -> i32 {
    // SAFETY: pointers forwarded unchanged under sqarvo_sql_analysis.h.
    unsafe {
        value_call(input, len, result, |sql| {
            convert(sql, from as usize, to as usize, offset)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sqarvo_sql_current_statement(
    input: *const u8,
    len: usize,
    profile_id: u32,
    caret: usize,
    result: *mut SqlRange,
) -> i32 {
    // SAFETY: pointers forwarded unchanged under sqarvo_sql_analysis.h.
    unsafe {
        value_call(input, len, result, |sql| {
            let p = profile(profile_id)?;
            let byte = convert(sql, 1, 0, caret).map_err(|_| INVALID_CARET)?;
            let range = current_statement(sql, byte, p, &AtomicBool::new(false)).map_err(status)?;
            utf16_range(sql, range)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sqarvo_sql_completion(
    input: *const u8,
    len: usize,
    profile_id: u32,
    caret: usize,
    explicit_request: u32,
    output: *mut u8,
    capacity: usize,
    written: *mut usize,
) -> i32 {
    // SAFETY: pointers forwarded unchanged under sqarvo_sql_analysis.h.
    unsafe {
        text_call(input, len, output, capacity, written, |sql| {
            analysis::completion_json(sql, profile(profile_id)?, caret, explicit_request)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sqarvo_sql_completion_identifier(
    name: *const u8,
    len: usize,
    profile_id: u32,
    quote: u32,
    output: *mut u8,
    capacity: usize,
    written: *mut usize,
) -> i32 {
    // SAFETY: pointers forwarded unchanged under sqarvo_sql_analysis.h.
    unsafe {
        text_call(name, len, output, capacity, written, |name| {
            analysis::identifier(name, profile(profile_id)?, quote)
        })
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn sqarvo_sql_format_ddl(
    input: *const u8,
    len: usize,
    profile_id: u32,
    output: *mut u8,
    capacity: usize,
    written: *mut usize,
) -> i32 {
    // SAFETY: pointers forwarded unchanged under sqarvo_sql_analysis.h.
    unsafe {
        text_call(input, len, output, capacity, written, |sql| {
            format_ddl_for_display(sql, profile(profile_id)?).map_err(|_| REFUSED)
        })
    }
}

#[cfg(test)]
mod tests;
