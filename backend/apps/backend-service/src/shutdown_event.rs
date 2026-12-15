//! Windows launcher shutdown event validation and nonblocking polling.
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr;

const DUPLICATE_SAME_ACCESS: u32 = 2;
const OBJECT_TYPE_INFORMATION: u32 = 2;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> RawHandle;
    fn DuplicateHandle(
        source_process: RawHandle,
        source: RawHandle,
        target_process: RawHandle,
        target: *mut RawHandle,
        access: u32,
        inherit: i32,
        options: u32,
    ) -> i32;
    fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryObject(
        handle: RawHandle,
        class: u32,
        buffer: *mut c_void,
        length: u32,
        written: *mut u32,
    ) -> i32;
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

pub(super) struct ShutdownEvent(OwnedHandle);

impl ShutdownEvent {
    pub(super) fn open(value: usize) -> Option<Self> {
        // Reject null, tagged handles and pseudo handles before calling Win32.
        if value == 0 || value > isize::MAX as usize || value & 3 != 0 {
            return None;
        }

        let mut duplicate = ptr::null_mut();
        // SAFETY: Win32 resolves the input as an opaque handle table index.
        // The output points to writable storage. Only the duplicate is ours
        // to close. The supplied index could refer to another owner's handle.
        let success = unsafe {
            let process = GetCurrentProcess();
            DuplicateHandle(
                process,
                ptr::without_provenance_mut(value),
                process,
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if success == 0 {
            return None;
        }
        // SAFETY: DuplicateHandle succeeded and returned a new real handle.
        let event = Self(unsafe { OwnedHandle::from_raw_handle(duplicate) });
        // Verify the type before waiting, which could consume a semaphore
        // count or acquire a mutex if the launcher supplied the wrong object.
        if !event.is_event() || event.is_signaled().is_none() {
            return None;
        }
        Some(event)
    }

    fn is_event(&self) -> bool {
        // ObjectTypeInformation begins with a UNICODE_STRING whose text
        // points into the result buffer. No access beyond the handle is needed.
        let mut storage = [0usize; 128];
        let mut written = 0;
        // SAFETY: The handle is owned and the aligned output buffer and
        // return-length pointer are writable for the supplied sizes.
        let status = unsafe {
            NtQueryObject(
                self.0.as_raw_handle(),
                OBJECT_TYPE_INFORMATION,
                storage.as_mut_ptr().cast(),
                size_of_val(&storage) as u32,
                &mut written,
            )
        };
        let written = written as usize;
        if status < 0 || written < size_of::<UnicodeString>() || written > size_of_val(&storage) {
            return false;
        }
        // SAFETY: The successful query returned the initialized header in
        // suitably aligned storage. The embedded pointer is only read as an address.
        let name = unsafe { &*storage.as_ptr().cast::<UnicodeString>() };
        const EVENT: [u16; 5] = [69, 118, 101, 110, 116];
        if usize::from(name.length) != size_of_val(&EVENT) {
            return false;
        }
        let Some(offset) = name.buffer.addr().checked_sub(storage.as_ptr().addr()) else {
            return false;
        };
        if offset < size_of::<UnicodeString>()
            || offset > written - size_of_val(&EVENT)
            || offset % align_of::<u16>() != 0
        {
            return false;
        }
        // SAFETY: The text is aligned and entirely inside the initialized
        // result buffer. Derive its address from the storage allocation.
        let text = unsafe {
            std::slice::from_raw_parts(
                storage.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
                EVENT.len(),
            )
        };
        text == EVENT
    }

    /// A zero-timeout wait never blocks the async runtime.
    pub(super) fn is_signaled(&self) -> Option<bool> {
        // SAFETY: The owned handle stays open through the call.
        match unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) } {
            0 => Some(true),
            258 => Some(false),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> RawHandle;
        fn SetEvent(event: RawHandle) -> i32;
        fn CreateSemaphoreW(
            attributes: *const c_void,
            initial_count: i32,
            maximum_count: i32,
            name: *const u16,
        ) -> RawHandle;
    }

    #[test]
    fn anonymous_manual_reset_event() {
        // SAFETY: Null attributes and name request an anonymous event.
        let raw = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        assert!(!raw.is_null());
        // SAFETY: CreateEventW returned a fresh handle owned by this test.
        let launcher = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut inherited = ptr::null_mut();
        // SAFETY: The source is live and the output is writable. Model the
        // launcher giving the service a dedicated SYNCHRONIZE-only handle.
        assert_ne!(
            unsafe {
                let process = GetCurrentProcess();
                DuplicateHandle(
                    process,
                    launcher.as_raw_handle(),
                    process,
                    &mut inherited,
                    0x0010_0000,
                    1,
                    0,
                )
            },
            0
        );
        // SAFETY: DuplicateHandle returned a new real handle.
        let inherited = unsafe { OwnedHandle::from_raw_handle(inherited) };
        let receiver = ShutdownEvent::open(inherited.as_raw_handle().addr()).unwrap();
        drop(inherited);
        assert_eq!(receiver.is_signaled(), Some(false));
        // SAFETY: The launcher still owns a valid event with modify rights.
        assert_ne!(unsafe { SetEvent(launcher.as_raw_handle()) }, 0);
        drop(launcher);
        assert_eq!(receiver.is_signaled(), Some(true));
        assert_eq!(receiver.is_signaled(), Some(true));
    }

    #[test]
    fn rejects_non_event_without_consuming_signal() {
        // SAFETY: Null attributes and name request an anonymous semaphore.
        let raw = unsafe { CreateSemaphoreW(ptr::null(), 1, 1, ptr::null()) };
        assert!(!raw.is_null());
        // SAFETY: CreateSemaphoreW returned a fresh handle.
        let semaphore = unsafe { OwnedHandle::from_raw_handle(raw) };
        assert!(ShutdownEvent::open(semaphore.as_raw_handle().addr()).is_none());
        // SAFETY: The semaphore remains owned and open during the wait.
        assert_eq!(
            unsafe { WaitForSingleObject(semaphore.as_raw_handle(), 0) },
            0
        );
    }

    #[test]
    fn rejects_invalid_handles() {
        for value in [0, 1, isize::MAX as usize & !3, usize::MAX] {
            assert!(ShutdownEvent::open(value).is_none());
        }
    }
}
