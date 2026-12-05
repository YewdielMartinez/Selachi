//! Working directory of another process: `PEB -> RTL_USER_PROCESS_PARAMETERS.CurrentDirectory`.
//!
//! Reads the target's memory with `ReadProcessMemory` (same-user processes only; protected or
//! foreign ones give `None`). The offsets are the 64-bit layout, so only a 64-bit target seen from
//! a 64-bit build is read: a WOW64 (32-bit) target gives `None`. Called only for the few listening
//! processes the panel shows, never for the whole machine.

use std::path::PathBuf;

#[cfg(target_pointer_width = "64")]
pub fn cwd_of(pid: u32) -> Option<PathBuf> {
    imp::cwd_of(pid)
}

#[cfg(not(target_pointer_width = "64"))]
pub fn cwd_of(_pid: u32) -> Option<PathBuf> {
    None
}

#[cfg(target_pointer_width = "64")]
mod imp {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use windows::Wdk::System::Threading::{NtQueryInformationProcess, PROCESSINFOCLASS};
    use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows::Win32::System::Threading::{PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};

    use crate::sys::{self, OwnedHandle};

    /// `ProcessBasicInformation`.
    const PROCESS_BASIC_INFORMATION_CLASS: PROCESSINFOCLASS = PROCESSINFOCLASS(0);
    /// `ProcessWow64Information`: non-zero when the target runs as a 32-bit process.
    const PROCESS_WOW64_INFORMATION_CLASS: PROCESSINFOCLASS = PROCESSINFOCLASS(26);
    /// x64 `PEB.ProcessParameters`.
    const PEB_PROCESS_PARAMETERS: u64 = 0x20;
    /// x64 `RTL_USER_PROCESS_PARAMETERS.CurrentDirectory` (a `CURDIR`: `DosPath` first).
    const PARAMS_CURRENT_DIRECTORY: u64 = 0x38;
    /// Longest path we accept, in bytes (Windows caps paths near 32 K UTF-16 units).
    const MAX_PATH_BYTES: usize = 64 * 1024;

    pub(super) fn cwd_of(pid: u32) -> Option<PathBuf> {
        if pid == 0 || pid == 4 {
            return None;
        }
        let h = sys::open_process(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ).ok()?;
        if is_wow64(&h)? {
            return None;
        }
        let peb = peb_address(&h)?;
        let params = read_u64(&h, peb + PEB_PROCESS_PARAMETERS)?;
        // CURDIR.DosPath: UNICODE_STRING { Length: u16, MaximumLength: u16, Buffer: *u16 }.
        let dos_path = read_bytes::<16>(&h, params + PARAMS_CURRENT_DIRECTORY)?;
        let len = usize::from(u16::from_le_bytes([dos_path[0], dos_path[1]]));
        let buffer = u64::from_le_bytes(dos_path[8..16].try_into().ok()?);
        if len == 0 || len > MAX_PATH_BYTES || len % 2 != 0 || buffer == 0 {
            return None;
        }
        let mut raw = vec![0u8; len];
        read_into(&h, buffer, &mut raw)?;
        let wide: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        Some(PathBuf::from(std::ffi::OsString::from_wide(&wide)))
    }

    /// `Some(true)` for a WOW64 process; `None` when the query itself fails.
    fn is_wow64(h: &OwnedHandle) -> Option<bool> {
        let mut value: u64 = 0;
        let mut ret = 0u32;
        // SAFETY: `value` is 8 bytes and the class returns a pointer-sized value.
        let st = unsafe {
            NtQueryInformationProcess(
                h.raw(),
                PROCESS_WOW64_INFORMATION_CLASS,
                std::ptr::from_mut(&mut value).cast::<c_void>(),
                size_of::<u64>() as u32,
                &mut ret,
            )
        };
        st.is_ok().then_some(value != 0)
    }

    /// `PROCESS_BASIC_INFORMATION` on x64 is 48 bytes; `PebBaseAddress` is the second word.
    fn peb_address(h: &OwnedHandle) -> Option<u64> {
        let mut pbi = [0u64; 6];
        let mut ret = 0u32;
        // SAFETY: `pbi` is 48 bytes, the size of PROCESS_BASIC_INFORMATION on x64.
        let st = unsafe {
            NtQueryInformationProcess(
                h.raw(),
                PROCESS_BASIC_INFORMATION_CLASS,
                pbi.as_mut_ptr().cast::<c_void>(),
                size_of::<[u64; 6]>() as u32,
                &mut ret,
            )
        };
        if st.is_err() || pbi[1] == 0 {
            return None;
        }
        Some(pbi[1])
    }

    fn read_u64(h: &OwnedHandle, addr: u64) -> Option<u64> {
        let b = read_bytes::<8>(h, addr)?;
        Some(u64::from_le_bytes(b))
    }

    fn read_bytes<const N: usize>(h: &OwnedHandle, addr: u64) -> Option<[u8; N]> {
        let mut out = [0u8; N];
        read_into(h, addr, &mut out)?;
        Some(out)
    }

    fn read_into(h: &OwnedHandle, addr: u64, out: &mut [u8]) -> Option<()> {
        let mut read = 0usize;
        // SAFETY: `out` is writable for `out.len()` bytes; the target address is only read.
        let ok = unsafe {
            ReadProcessMemory(
                h.raw(),
                addr as usize as *const c_void,
                out.as_mut_ptr().cast::<c_void>(),
                out.len(),
                Some(&mut read),
            )
        };
        (ok.is_ok() && read == out.len()).then_some(())
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_working_directory_of_this_process() {
        // Read-only: our own process, nothing is terminated.
        let here = std::env::current_dir().expect("cwd");
        let read = cwd_of(std::process::id()).expect("own cwd is readable");
        assert_eq!(
            read.to_string_lossy().to_lowercase().trim_end_matches('\\'),
            here.to_string_lossy().to_lowercase().trim_end_matches('\\')
        );
    }

    #[test]
    fn system_and_missing_processes_give_none() {
        assert_eq!(cwd_of(0), None);
        assert_eq!(cwd_of(4), None);
        assert_eq!(cwd_of(u32::MAX - 7), None);
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod child_tests {
    use super::*;

    #[test]
    fn reads_the_working_directory_of_a_child_we_started() {
        // The child exits by itself after a few seconds: nothing is terminated here.
        let dir = std::env::temp_dir();
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 4 127.0.0.1 >nul"])
            .current_dir(&dir)
            .spawn()
            .expect("spawn child");
        let read = cwd_of(child.id());
        child.wait().expect("child exits by itself");
        let read = read.expect("child cwd is readable");
        assert_eq!(
            read.to_string_lossy().to_lowercase().trim_end_matches('\\'),
            dir.to_string_lossy().to_lowercase().trim_end_matches('\\')
        );
    }
}
