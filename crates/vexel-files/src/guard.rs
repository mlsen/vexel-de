//! Panic containment for worker threads.
//!
//! Workers (directory scans, places, previews) loop over requests. If one request
//! panicked (a bad image decode, an unexpected file), the thread would die with it and
//! the UI would wait for its answer forever. [`catch`] runs one request so that a panic
//! is logged and turned into `None`: the caller answers with an error / empty result
//! and the thread goes on with the next request.

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Runs `work`; `None` (logged) if it panicked.
pub fn catch<T>(what: &str, work: impl FnOnce() -> T) -> Option<T> {
    // AssertUnwindSafe: on a panic the worker drops everything `work` touched and
    // reports a failure; no half-updated state is used afterwards.
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(v) => Some(v),
        Err(payload) => {
            tracing::error!(worker = what, panic = %message(payload.as_ref()), "worker request panicked");
            None
        }
    }
}

/// The panic message, for logs and error texts.
pub fn message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catch_passes_results_and_contains_panics() {
        assert_eq!(catch("test", || 7), Some(7));
        assert_eq!(catch("test", || -> u32 { panic!("bad decode") }), None);
        // The calling thread is still fine.
        assert_eq!(catch("test", || "next"), Some("next"));
    }
}
