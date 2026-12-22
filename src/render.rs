//! Background render workers. Each renders the latest job it was handed with sculta's
//! CPU renderer, decodes the frame and delivers it. A newer job replaces one still
//! waiting, so a slow frame never builds a backlog.
//!
//! A worker thread exits once it has been idle for a moment. sculta keeps its framebuffer
//! in a thread-local, so this also hands that memory back while the view sits still.

use crate::png::{self, Image};
use crate::tasks;
use sculta_core::render::{render_camera_png_bytes, Camera};
use sculta_core::PolyMesh;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const IDLE_EXIT: Duration = Duration::from_millis(1500);
const STACK: usize = 2 << 20;

pub struct Job {
    /// Which camera state this frame shows; the window drops frames it has moved past.
    pub view: u64,
    pub camera: Camera,
    pub mesh: Arc<PolyMesh>,
    /// Full mesh at the window's full resolution: nothing better will follow.
    pub full_quality: bool,
}

pub struct Frame {
    pub view: u64,
    pub full_quality: bool,
    pub image: Result<Image, String>,
    pub millis: f64,
}

/// Takes finished frames, on the worker's thread.
type Deliver = dyn Fn(Frame) + Send + Sync;

pub struct Worker {
    shared: Arc<Shared>,
    deliver: Arc<Deliver>,
}

struct Shared {
    slot: Mutex<Slot>,
    wake: Condvar,
}

struct Slot {
    job: Option<Job>,
    running: bool,
    /// The worker was dropped, so its thread should end without waiting to be idle.
    closed: bool,
}

impl Worker {
    pub fn new(deliver: impl Fn(Frame) + Send + Sync + 'static) -> Self {
        let slot = Slot {
            job: None,
            running: false,
            closed: false,
        };
        let shared = Arc::new(Shared {
            slot: Mutex::new(slot),
            wake: Condvar::new(),
        });
        Self {
            shared,
            deliver: Arc::new(deliver),
        }
    }

    /// Render `job` next, replacing any job still waiting.
    pub fn submit(&self, job: Job) {
        let mut slot = lock(&self.shared.slot);
        slot.job = Some(job);
        if slot.running {
            self.shared.wake.notify_one();
            return;
        }
        slot.running = true;
        drop(slot);
        let (shared, deliver) = (Arc::clone(&self.shared), Arc::clone(&self.deliver));
        if tasks::spawn("render", STACK, move || run(&shared, &*deliver)).is_err() {
            lock(&self.shared.slot).running = false;
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut slot = lock(&self.shared.slot);
        slot.job = None;
        slot.closed = true;
        self.shared.wake.notify_one();
    }
}

fn run(shared: &Shared, deliver: &Deliver) {
    loop {
        let job = {
            let mut slot = lock(&shared.slot);
            loop {
                if let Some(job) = slot.job.take() {
                    break job;
                }
                if slot.closed {
                    return;
                }
                let (guard, wait) = shared
                    .wake
                    .wait_timeout(slot, IDLE_EXIT)
                    .unwrap_or_else(|e| e.into_inner());
                slot = guard;
                if wait.timed_out() && slot.job.is_none() {
                    slot.running = false;
                    return;
                }
            }
        };
        let start = Instant::now();
        let image = catch_unwind(AssertUnwindSafe(|| {
            render_camera_png_bytes(&job.mesh, &job.camera)
                .and_then(|bytes| png::decode::<3>(&bytes))
        }))
        .unwrap_or_else(|_| Err("the renderer stopped unexpectedly".into()));
        deliver(Frame {
            view: job.view,
            full_quality: job.full_quality,
            image,
            millis: start.elapsed().as_secs_f64() * 1e3,
        });
    }
}

fn lock(m: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
