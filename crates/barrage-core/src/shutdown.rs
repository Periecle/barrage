//! Cross-thread shutdown signal. Cloned freely, set once.
//!
//! The orchestrator (main thread) triggers it on Ctrl-C / SIGTERM. WorkerCores
//! poll `is_triggered` between iterations.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct ShutdownToken {
    flag: Arc<AtomicBool>,
}

impl ShutdownToken {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn trigger(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_triggered(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_untriggered() {
        let t = ShutdownToken::new();
        assert!(!t.is_triggered());
    }

    #[test]
    fn trigger_is_observable_in_clone() {
        let t = ShutdownToken::new();
        let c = t.clone();
        t.trigger();
        assert!(c.is_triggered());
    }

    #[test]
    fn is_triggered_across_threads() {
        let t = ShutdownToken::new();
        let c = t.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            c.trigger();
        });
        let start = std::time::Instant::now();
        while !t.is_triggered() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(1),
                "timeout"
            );
            std::thread::yield_now();
        }
        h.join().unwrap();
    }
}
