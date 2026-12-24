use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    time::Duration,
};

use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
};

use crate::{errors::AppResult, unix};

/// Time to wait for child processes to exit before sending SIGKILL
const GRACE_PERIOD: Duration = Duration::from_secs(10);

thread_local! {
    /// Watchers for registered child processes keyed by pid
    static CHILDREN: RefCell<HashMap<i32, watch::Sender<Option<i32>>>> = RefCell::default();
    /// Shutdown signal received by this process, if any
    static SHUTDOWN: Cell<Option<i32>> = const { Cell::new(None) };
    /// Whether shutdown has begun after script completion
    static STOPPING: Cell<bool> = const { Cell::new(false) };
}

/// Register a child and return a watcher for its exit code
pub fn register(pid: i32) -> watch::Receiver<Option<i32>> {
    let (tx, rx) = watch::channel(None);
    CHILDREN.with_borrow_mut(|children| children.insert(pid, tx));
    rx
}

/// Send a signal to the process group of a registered child
pub fn signal_child(pid: i32, sig: i32) -> AppResult<()> {
    if CHILDREN.with_borrow(|children| children.contains_key(&pid)) {
        unix::kill(-pid, sig)?;
    }
    Ok(())
}

/// Check if the process has initiated shutdown
pub fn shutting_down() -> bool {
    STOPPING.get() || SHUTDOWN.get().is_some()
}

/// Exit with signal + 128 once shutdown has no registered children
fn exit_if_done() {
    if let Some(sig) = SHUTDOWN.get()
        && CHILDREN.with_borrow(|children| children.is_empty())
    {
        std::process::exit(sig + 128);
    }
}

/// Reap terminated child processes and notify registered watchers
fn reap() {
    while let Some((pid, code)) = unix::reap_once() {
        if let Some(tx) = CHILDREN.with_borrow_mut(|children| children.remove(&pid)) {
            let _ = tx.send(Some(code));
        }
        // orphans are not registered and are simply reaped
    }
    exit_if_done();
}

/// Send a signal to the process groups of all registered child processes
pub fn signal_all(sig: i32) {
    CHILDREN.with_borrow(|children| {
        for pid in children.keys() {
            let _ = unix::kill(-pid, sig);
        }
    });
}

/// Wait for child processes to exit gracefully before forcing termination
pub async fn terminate() {
    STOPPING.set(true);
    signal_all(libc::SIGTERM);
    let children: Vec<_> =
        CHILDREN.with_borrow(|children| children.values().map(watch::Sender::subscribe).collect());
    let wait = async {
        for mut status in children {
            let _ = status.wait_for(Option::is_some).await;
        }
    };
    if tokio::time::timeout(GRACE_PERIOD, wait).await.is_err() {
        signal_all(libc::SIGKILL);
    }
}

/// Start child reaping and signal forwarding tasks
pub fn start() -> AppResult<()> {
    let mut sigchld = signal(SignalKind::child())?;
    tokio::task::spawn_local(async move {
        loop {
            reap();
            sigchld.recv().await;
        }
    });
    for sig in unix::valid_signals() {
        let mut signals = signal(SignalKind::from_raw(sig))?;
        tokio::task::spawn_local(async move {
            while signals.recv().await.is_some() {
                signal_all(sig);
                if matches!(sig, libc::SIGTERM | libc::SIGINT) {
                    SHUTDOWN.set(Some(sig));
                    exit_if_done();
                }
            }
        });
    }
    Ok(())
}
