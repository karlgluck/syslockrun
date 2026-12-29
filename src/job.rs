//! Ties the command's whole process tree to this process, so that a lock is never free
//! while the job it guarded is still running.

/// Keeps the tie in place. Call [`Tie::release`] when the command has ended on its own.
pub struct Tie {
    #[cfg(windows)]
    job: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
mod imp {
    use super::Tie;
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::ptr::null;
    use windows_sys::Win32::Foundation::TRUE;
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    use windows_sys::core::BOOL;

    fn set_limit(job: windows_sys::Win32::Foundation::HANDLE, flags: u32) -> io::Result<()> {
        // SAFETY: the structure is plain data, fully initialised by `zeroed`, and the call
        // is given its true size.
        unsafe {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = flags;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    impl Tie {
        /// Puts this process in a new job that ends every member when this process ends.
        /// Processes started afterwards join the job by inheritance.
        pub fn new() -> io::Result<Tie> {
            // SAFETY: plain calls with valid arguments; the handle is checked before use.
            unsafe {
                let job = CreateJobObjectW(null(), null());
                if job.is_null() {
                    return Err(io::Error::last_os_error());
                }
                set_limit(job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
                if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Tie { job })
            }
        }

        /// Lets whatever the command left running keep running after this process exits.
        pub fn release(self) {
            // If this fails the stragglers are ended at exit, which is the safe side.
            let _ = set_limit(self.job, 0);
        }
    }

    unsafe extern "system" fn swallow(_event: u32) -> BOOL {
        TRUE
    }

    /// Leaves Ctrl+C and Ctrl+Break to the command: this process keeps waiting for it.
    pub fn leave_interrupts_to_the_command() {
        // SAFETY: `swallow` is a valid handler for the life of the process.
        unsafe {
            SetConsoleCtrlHandler(Some(swallow), TRUE);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Tie;
    use std::io;

    impl Tie {
        /// Not built for this system yet: the command's tree is not ended with this process.
        pub fn new() -> io::Result<Tie> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "ending the command with syslockrun is not built for this system",
            ))
        }

        pub fn release(self) {}
    }

    pub fn leave_interrupts_to_the_command() {}
}

pub use imp::leave_interrupts_to_the_command;
