//! The process a held lock is kept for: `syslockrun hold` lets go when it ends.

use std::io;

/// A watch on another process.
pub struct Owner {
    pub pid: u32,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
mod imp {
    use super::Owner;
    use std::io;
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    /// The process that started this one.
    pub fn parent_pid() -> io::Result<u32> {
        // SAFETY: the snapshot handle is checked and closed; the entry is plain data with
        // its size set as the calls require.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let me = GetCurrentProcessId();
            let mut entry: PROCESSENTRY32W = zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut found = None;
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 {
                if entry.th32ProcessID == me {
                    found = Some(entry.th32ParentProcessID);
                    break;
                }
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
            found.ok_or_else(|| io::Error::other("this process is not in the process list"))
        }
    }

    impl Owner {
        /// Starts watching `pid`. Fails when no such process is running, or it may not be
        /// watched.
        pub fn watch(pid: u32) -> io::Result<Owner> {
            // SAFETY: a plain call; the handle is checked before use.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Owner { pid, handle })
        }

        /// Returns when the process has ended.
        pub fn wait(&self) {
            // SAFETY: the handle is open for as long as `self` lives.
            unsafe {
                WaitForSingleObject(self.handle, INFINITE);
            }
        }
    }

    impl Drop for Owner {
        fn drop(&mut self) {
            // SAFETY: the handle is ours and is closed once.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Owner;
    use std::io;

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "watching another process is not built for this system",
        )
    }

    pub fn parent_pid() -> io::Result<u32> {
        Err(unsupported())
    }

    impl Owner {
        pub fn watch(_pid: u32) -> io::Result<Owner> {
            Err(unsupported())
        }

        pub fn wait(&self) {}
    }
}

/// Watches `pid`, or with none given the process that started this one.
pub fn watch(pid: Option<u32>) -> io::Result<Owner> {
    let pid = match pid {
        Some(pid) => pid,
        None => imp::parent_pid()?,
    };
    Owner::watch(pid)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_running_process_can_be_watched_and_a_missing_one_cannot() {
        // The test runner started this process and is still running.
        let owner = watch(None).unwrap();
        assert_ne!(owner.pid, std::process::id());
        assert!(watch(Some(u32::MAX - 1)).is_err());
    }

    #[test]
    fn the_wait_ends_when_the_process_does() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit 0"])
            .spawn()
            .unwrap();
        let owner = watch(Some(child.id())).unwrap();
        child.wait().unwrap();
        owner.wait();
    }
}
