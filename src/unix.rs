use crate::errors::AppResult;

/// Table of standard signals
pub static SIGNAL_TABLE: [(&str, i32); 29] = [
    ("SIGHUP", libc::SIGHUP),
    ("SIGINT", libc::SIGINT),
    ("SIGQUIT", libc::SIGQUIT),
    ("SIGILL", libc::SIGILL),
    ("SIGTRAP", libc::SIGTRAP),
    ("SIGABRT", libc::SIGABRT),
    ("SIGBUS", libc::SIGBUS),
    ("SIGFPE", libc::SIGFPE),
    ("SIGKILL", libc::SIGKILL),
    ("SIGUSR1", libc::SIGUSR1),
    ("SIGSEGV", libc::SIGSEGV),
    ("SIGUSR2", libc::SIGUSR2),
    ("SIGPIPE", libc::SIGPIPE),
    ("SIGALRM", libc::SIGALRM),
    ("SIGTERM", libc::SIGTERM),
    ("SIGCHLD", libc::SIGCHLD),
    ("SIGCONT", libc::SIGCONT),
    ("SIGSTOP", libc::SIGSTOP),
    ("SIGTSTP", libc::SIGTSTP),
    ("SIGTTIN", libc::SIGTTIN),
    ("SIGTTOU", libc::SIGTTOU),
    ("SIGURG", libc::SIGURG),
    ("SIGXCPU", libc::SIGXCPU),
    ("SIGXFSZ", libc::SIGXFSZ),
    ("SIGVTALRM", libc::SIGVTALRM),
    ("SIGPROF", libc::SIGPROF),
    ("SIGWINCH", libc::SIGWINCH),
    ("SIGIO", libc::SIGIO),
    ("SIGSYS", libc::SIGSYS),
];

/// `SIGNAL_TABLE` without signals that cannot be caught or must not be forwarded
pub fn valid_signals() -> Vec<i32> {
    let mut signals = Vec::new();
    for (_name, signal) in SIGNAL_TABLE.into_iter() {
        match signal {
            libc::SIGKILL | libc::SIGSTOP | libc::SIGILL | libc::SIGFPE | libc::SIGSEGV => continue,
            // keep default actions for faults and terminal access like tini
            libc::SIGBUS
            | libc::SIGTRAP
            | libc::SIGABRT
            | libc::SIGSYS
            | libc::SIGTTIN
            | libc::SIGTTOU => continue,
            // reaper handles `SIGCHLD`; `SIGPIPE` is relevant for our own output
            libc::SIGCHLD | libc::SIGPIPE => continue,
            _ => signals.push(signal),
        }
    }
    signals
}

/// Send a signal to a process
#[allow(unsafe_code)]
pub async fn kill(pid: i32, sig: i32) -> AppResult<i32> {
    // SAFETY: safe because an invalid pid or signal will return an error
    let result = unsafe { libc::kill(pid, sig) };
    let error = std::io::Error::last_os_error();
    if result == -1 {
        return Err(error.into());
    }
    Ok(result)
}

/// Reap child process and return pid and exit code (or signal + 128 if killed)
#[allow(unsafe_code)]
pub fn reap_once() -> Option<(i32, i32)> {
    let mut status = 0;
    // SAFETY: `status` is a valid pointer and `WNOHANG` never blocks
    let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
    if pid <= 0 {
        return None;
    }
    let code = if libc::WIFSIGNALED(status) {
        libc::WTERMSIG(status) + 128
    } else {
        libc::WEXITSTATUS(status)
    };
    Some((pid, code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_signal_table() {
        assert_eq!(SIGNAL_TABLE.len(), 29);
        assert!(SIGNAL_TABLE.contains(&("SIGKILL", 9)));
    }

    #[test]
    fn test_valid_signals() {
        let signals = valid_signals();
        assert_eq!(signals.len(), 16);
        assert!(!signals.contains(&libc::SIGKILL));
        assert!(!signals.contains(&libc::SIGBUS));
        assert!(!signals.contains(&libc::SIGTTOU));
        assert!(!signals.contains(&libc::SIGCHLD));
        assert!(!signals.contains(&libc::SIGPIPE));
    }

    #[test]
    fn test_kill_ok() {
        let pid = std::process::id() as i32;
        crate::block_on(async {
            assert!(kill(pid, 0).await.is_ok());
        });
    }

    #[test]
    fn test_kill_err() {
        let pid = std::process::id() as i32;
        crate::block_on(async {
            assert!(kill(pid, 1337).await.is_err());
        });
    }
}
