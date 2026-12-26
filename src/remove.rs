//! `d` / `D` on their own thread, so a large folder does not freeze the screen.
//!
//! The progress of a permanent delete comes from counting what is left while
//! `remove_dir_all` works. Deleting entry by entry here would report it more
//! cheaply, but would lose the standard library's protection against a folder
//! being swapped for a link while it is being deleted.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::platform;

/// `platform::trash` or `platform::delete`; tests pass fakes.
pub type Remover = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// How far it is: entries for a permanent delete, marked items for the trash.
#[derive(Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

impl Progress {
    pub fn counts(&self) -> (u64, u64) {
        (self.done.load(Relaxed), self.total.load(Relaxed))
    }
}

#[derive(Default)]
pub struct Outcome {
    pub gone: Vec<PathBuf>,
    /// The first error.
    pub failed: Option<String>,
}

pub struct Removing {
    pub permanent: bool,
    pub progress: Arc<Progress>,
    job: JoinHandle<Outcome>,
}

impl Removing {
    pub fn start(paths: Vec<PathBuf>, permanent: bool, act: Remover) -> Self {
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        let job = thread::spawn(move || run(paths, permanent, &act, &shared));
        Removing {
            permanent,
            progress,
            job,
        }
    }

    pub fn is_finished(&self) -> bool {
        self.job.is_finished()
    }

    pub fn join(self) -> Outcome {
        self.job.join().unwrap_or_else(|_| Outcome {
            gone: Vec::new(),
            failed: Some("the deletion stopped unexpectedly".to_owned()),
        })
    }
}

fn run(paths: Vec<PathBuf>, permanent: bool, act: &Remover, progress: &Progress) -> Outcome {
    let sizes: Vec<u64> = paths
        .iter()
        .map(|p| if permanent { platform::count(p) } else { 1 })
        .collect();
    progress.total.store(sizes.iter().sum(), Relaxed);
    let mut outcome = Outcome::default();
    let mut before = 0;
    for (path, size) in paths.into_iter().zip(sizes) {
        let result = if permanent {
            watched(&path, act, |left| {
                let done = before + size.saturating_sub(left);
                progress.done.store(done, Relaxed);
            })
        } else {
            act(&path)
        };
        before += size;
        progress.done.store(before, Relaxed);
        match result {
            Ok(()) => outcome.gone.push(path),
            Err(e) => {
                let error = format!("cannot delete {}: {e}", path.display());
                outcome.failed.get_or_insert(error);
            }
        }
    }
    outcome
}

/// Runs `act` on `path`, telling `left` now and then how many entries remain.
fn watched(path: &Path, act: &Remover, mut left: impl FnMut(u64)) -> io::Result<()> {
    thread::scope(|scope| {
        let job = scope.spawn(|| act(path));
        // A delete over before this needs no update, and counting would only slow
        // it down.
        let mut next = Instant::now() + Duration::from_millis(500);
        while !job.is_finished() {
            thread::sleep(Duration::from_millis(5));
            if Instant::now() >= next {
                let start = Instant::now();
                left(platform::count(path));
                // Counting competes with the deletion: keep it a small share.
                let pause = (start.elapsed() * 9).max(Duration::from_millis(200));
                next = Instant::now() + pause;
            }
        }
        job.join()
            .unwrap_or_else(|_| Err(io::Error::other("stopped unexpectedly")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_permanent_delete_counts_every_entry_up_to_the_total() {
        let dir = std::env::temp_dir().join(format!("spacejunk-remove-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("a/b/f"), "f").unwrap();
        fs::write(dir.join("g"), "g").unwrap();
        let paths = vec![dir.join("a"), dir.join("g"), dir.join("missing")];
        let job = Removing::start(paths, true, Arc::new(platform::delete));
        let progress = job.progress.clone();
        let outcome = job.join();
        assert_eq!(outcome.gone, [dir.join("a"), dir.join("g")]);
        assert!(outcome.failed.unwrap().contains("missing"));
        assert_eq!(progress.counts(), (4, 4), "a, b, f and g");
        fs::remove_dir_all(&dir).unwrap();
    }
}
