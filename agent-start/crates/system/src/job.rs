//! A Windows job object around one child this app started, so that ending it also ends whatever it started itself.
//! Nothing is found by name or pid: only a child whose handle the caller holds is put in, before its first
//! instruction runs, and only what is in the job is ended. Closing the job (also when this app dies) ends it too.

use std::os::windows::io::AsRawHandle;
use std::process::Child;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject,
};

/// Creation flag: the child's first thread waits for [`Job::adopt`].
pub const CREATE_SUSPENDED: u32 = 0x0000_0004;

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
}

pub struct Job(HANDLE);

impl Job {
    pub fn new() -> Option<Self> {
        // SAFETY: an unnamed job with default security; the handle is owned by the returned value.
        let job = Self(unsafe { CreateJobObjectW(None, windows::core::PCWSTR::null()) }.ok()?);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: info is the structure this class takes, passed with its own size; job.0 is open.
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .ok()?;
        Some(job)
    }

    /// Put a child started with [`CREATE_SUSPENDED`] into the job, then let it run. False: it is not in the job or
    /// does not run; the caller ends it through its handle.
    pub fn adopt(&self, child: &Child) -> bool {
        let h = HANDLE(child.as_raw_handle());
        // SAFETY: both handles are open (child keeps its own); the child has run nothing yet.
        unsafe { AssignProcessToJobObject(self.0, h).is_ok() && NtResumeProcess(h) >= 0 }
    }

    /// End everything in the job.
    pub fn end(&self) {
        // SAFETY: the job handle is open; only this job's processes are ended.
        let _ = unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle made in new(), closed once. The last handle closing ends what is still in the job.
        let _ = unsafe { CloseHandle(self.0) };
    }
}
