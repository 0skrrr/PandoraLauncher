use std::fmt::{Debug, Display};

#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
pub struct PandoraExitStatus(pub(crate) u32);

#[cfg(windows)]
impl Display for PandoraExitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 & 0x80000000 != 0 {
            f.write_fmt(format_args!("exitcode=0x{:#x}", self.0))
        } else {
            f.write_fmt(format_args!("exitcode={}", self.0))
        }
    }
}

#[cfg(unix)]
#[derive(Clone, Copy)]
pub struct PandoraExitStatus(pub(crate) libc::c_int);

#[cfg(unix)]
impl Display for PandoraExitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if libc::WIFEXITED(self.0) {
            f.write_fmt(format_args!("exitcode={}", libc::WEXITSTATUS(self.0)))
        } else if libc::WIFSIGNALED(self.0) {
            f.write_fmt(format_args!("signal={}", libc::WTERMSIG(self.0)))
        } else {
            f.write_fmt(format_args!("unknownwait=0x{:#x}", self.0))
        }
    }
}

#[cfg(unix)]
impl Debug for PandoraExitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("PandoraExitStatus");
        debug.field("raw", &self.0);
        if libc::WIFEXITED(self.0) {
            debug.field("exitcode", &libc::WEXITSTATUS(self.0));
        }
        if libc::WIFSIGNALED(self.0) {
            debug.field("signal", &libc::WTERMSIG(self.0));
        }
        debug.finish()
    }
}

impl PandoraExitStatus {
    /// Whether the process ended with an error, rather than normally or because someone stopped it.
    pub fn is_crash(&self) -> bool {
        #[cfg(windows)]
        {
            const STATUS_CONTROL_C_EXIT: u32 = 0xC000013A;
            !matches!(self.0, 0 | STATUS_CONTROL_C_EXIT)
        }
        #[cfg(unix)]
        {
            // Java exits with 128 + the signal when it's stopped by one.
            const STOPPED: [libc::c_int; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGKILL];
            if libc::WIFSIGNALED(self.0) {
                !STOPPED.contains(&libc::WTERMSIG(self.0))
            } else {
                let code = libc::WEXITSTATUS(self.0);
                code != 0 && !STOPPED.contains(&(code - 128))
            }
        }
    }
}
