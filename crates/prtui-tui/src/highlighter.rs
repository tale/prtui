//! Colors files in the background before they are opened. Syntect cannot be
//! interrupted inside a file, so one worker bounds the cost.

use crate::app::Highlight;
use crate::renderer::{self, Scheme};
use prtui_core::ChangedFile;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// Colors for a file, with the patch and scheme they were made from.
pub struct Output {
    pub file: Arc<ChangedFile>,
    pub scheme: Scheme,
    pub styled: Highlight,
}

#[derive(Clone)]
struct Task {
    file: Arc<ChangedFile>,
    scheme: Scheme,
}

impl Task {
    fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.file, &other.file) && self.scheme == other.scheme
    }
}

#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    running: Option<Task>,
    is_closed: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self) -> Option<Task> {
        let mut queue = self.lock();
        queue.running = None;

        loop {
            if let Some(task) = queue.tasks.pop_front() {
                queue.running = Some(task.clone());
                return Some(task);
            }
            if queue.is_closed {
                return None;
            }
            queue = self
                .ready
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

pub struct Highlighter {
    shared: Arc<Shared>,
}

impl Highlighter {
    pub fn new(publish: impl Fn(Output) + Send + 'static) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();

        std::thread::spawn(move || {
            while let Some(Task { file, scheme }) = worker.take() {
                let styled =
                    renderer::highlight_file(&file.path, &file.lines, &scheme);
                publish(Output {
                    file,
                    scheme,
                    styled,
                });
            }
        });

        Self { shared }
    }

    /// Colors these files in order, replacing whatever was waiting. The file
    /// being colored right now is left to finish rather than started again.
    pub fn queue(&self, files: Vec<Arc<ChangedFile>>, scheme: Scheme) {
        let mut queue = self.shared.lock();
        let running = queue.running.clone();

        queue.tasks = files
            .into_iter()
            .map(|file| Task { file, scheme })
            .filter(|task| {
                !running.as_ref().is_some_and(|run| run.is_same(task))
            })
            .collect();

        drop(queue);
        self.shared.ready.notify_one();
    }
}

impl Drop for Highlighter {
    fn drop(&mut self) {
        let mut queue = self.shared.lock();
        queue.tasks.clear();
        queue.is_closed = true;

        drop(queue);
        self.shared.ready.notify_one();
    }
}
