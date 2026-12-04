use std::{
    collections::HashSet,
    sync::{Condvar, LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};

use crate::utils::pipeline_queue::PipelineControl;

static ACTIVE_NAMES: LazyLock<(Mutex<HashSet<String>>, Condvar)> =
    LazyLock::new(|| (Mutex::new(HashSet::new()), Condvar::new()));

pub(super) struct NdiName(String);

impl NdiName {
    pub(super) fn acquire(name: &str, control: &PipelineControl) -> Result<Self> {
        let key = name.trim().to_ascii_lowercase();
        let deadline = Instant::now() + Duration::from_secs(2);
        let (names, released) = &*ACTIVE_NAMES;
        let mut names = names.lock().unwrap_or_else(PoisonError::into_inner);

        loop {
            control.check()?;

            if !names.contains(&key) {
                names.insert(key.clone());

                return Ok(Self(key));
            }

            // Bound the wait for stale or independently configured senders and
            // notice shutdown even when the previous sender is still busy.
            let wait = deadline.saturating_duration_since(Instant::now());

            ensure!(!wait.is_zero(), "NDI source name {name:?} is still in use");

            names = released
                .wait_timeout(names, wait.min(Duration::from_millis(50)))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Drop for NdiName {
    fn drop(&mut self) {
        let (names, released) = &*ACTIVE_NAMES;

        names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
        released.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread};

    use super::*;

    #[test]
    fn replacement_waits_until_the_old_sender_releases_its_name() {
        let held = NdiName::acquire("Studio reservation", &PipelineControl::default()).unwrap();
        let (started, waiting) = mpsc::channel();
        let (acquired, result) = mpsc::channel();
        let replacement = thread::spawn(move || {
            started.send(()).unwrap();

            let lease = NdiName::acquire("STUDIO RESERVATION", &PipelineControl::default());

            acquired.send(lease.is_ok()).unwrap();
        });

        waiting.recv().unwrap();
        assert!(result.recv_timeout(Duration::from_millis(50)).is_err());

        drop(held);

        assert!(result.recv_timeout(Duration::from_secs(1)).unwrap());
        replacement.join().unwrap();
    }
}
