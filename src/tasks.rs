//! Background threads, kept track of so the Explorer add-in can tell when none is left: a DLL
//! must not be unloaded while a thread is still running its code.

use std::sync::{Mutex, MutexGuard};
use std::thread::{Builder, JoinHandle};

static STARTED: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Run `work` on a new thread with `stack` bytes of stack.
pub fn spawn(
    name: &str,
    stack: usize,
    work: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    let thread = Builder::new()
        .name(name.into())
        .stack_size(stack)
        .spawn(work)?;
    let mut started = lock();
    drop_ended(&mut started);
    started.push(thread);
    Ok(())
}

/// True once every thread started here has ended completely.
pub fn all_ended() -> bool {
    let mut started = lock();
    drop_ended(&mut started);
    started.is_empty()
}

fn drop_ended(started: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < started.len() {
        if started[i].is_finished() {
            // Its work has returned; joining waits out the thread's own last instructions.
            let _ = started.swap_remove(i).join();
        } else {
            i += 1;
        }
    }
}

fn lock() -> MutexGuard<'static, Vec<JoinHandle<()>>> {
    STARTED.lock().unwrap_or_else(|e| e.into_inner())
}
