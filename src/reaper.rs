use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
};

use crate::{errors::AppResult, unix};

thread_local! {
    /// Watchers for registered child processes keyed by pid
    static CHILDREN: RefCell<HashMap<i32, watch::Sender<Option<i32>>>> = RefCell::default();
    /// Shutdown signal received by this process, if any
    static SHUTDOWN: Cell<Option<i32>> = const { Cell::new(None) };
}

/// Register a child and return a watcher for its exit code
pub fn register(pid: i32) -> watch::Receiver<Option<i32>> {
    let (tx, rx) = watch::channel(None);
    CHILDREN.with_borrow_mut(|children| children.insert(pid, tx));
    rx
}

/// Send a signal to the process group of a registered child
pub async fn signal_child(pid: i32, sig: i32) -> AppResult<()> {
    if CHILDREN.with_borrow(|children| children.contains_key(&pid)) {
        unix::kill(-pid, sig).await?;
    }
    Ok(())
}

/// Check if the process has initiated shutdown
pub fn shutting_down() -> bool {
    SHUTDOWN.get().is_some()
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
pub async fn signal_all(sig: i32) {
    let pids: Vec<i32> = CHILDREN.with_borrow(|children| children.keys().copied().collect());
    for pid in pids {
        let _ = unix::kill(-pid, sig).await;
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
                signal_all(sig).await;
                if matches!(sig, libc::SIGTERM | libc::SIGINT) {
                    SHUTDOWN.set(Some(sig));
                    exit_if_done();
                }
            }
        });
    }
    Ok(())
}
