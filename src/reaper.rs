use std::{cell::RefCell, collections::HashMap};

use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
};

use crate::{errors::AppResult, unix};

thread_local! {
    /// Watchers for registered child processes keyed by pid
    static CHILDREN: RefCell<HashMap<i32, watch::Sender<Option<i32>>>> = RefCell::default();
}

/// Register a child and return a watcher for its exit code
pub fn register(pid: i32) -> watch::Receiver<Option<i32>> {
    let (tx, rx) = watch::channel(None);
    CHILDREN.with_borrow_mut(|children| children.insert(pid, tx));
    rx
}

/// Send a signal only if the child is still registered
pub async fn signal_child(pid: i32, sig: i32) -> AppResult<()> {
    if CHILDREN.with_borrow(|children| children.contains_key(&pid)) {
        unix::kill(pid, sig).await?;
    }
    Ok(())
}

/// Reap terminated child processes and notify registered watchers
fn reap() {
    while let Some((pid, code)) = unix::reap_once() {
        if let Some(tx) = CHILDREN.with_borrow_mut(|children| children.remove(&pid)) {
            let _ = tx.send(Some(code));
        }
        // orphans are not registered and are simply reaped
    }
}

/// Start a background task to reap children when they terminate
pub fn start() -> AppResult<()> {
    let mut sigchld = signal(SignalKind::child())?;
    tokio::task::spawn_local(async move {
        loop {
            reap();
            sigchld.recv().await;
        }
    });
    Ok(())
}
