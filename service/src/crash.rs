//! Fault-injection hook for the test harness.
//! CRASH_POINT=<name> and CRASH_AT=<n>: the process SIGKILLs itself the n-th
//! time execution reaches that point. No effect when the variables are unset.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

static HITS: AtomicU64 = AtomicU64::new(0);
static CFG: OnceLock<Option<(String, u64)>> = OnceLock::new();

fn cfg() -> &'static Option<(String, u64)> {
    CFG.get_or_init(|| {
        let p = std::env::var("CRASH_POINT").ok()?;
        let n = std::env::var("CRASH_AT").ok()?.parse().ok()?;
        Some((p, n))
    })
}

pub fn point(name: &str) {
    if let Some((p, n)) = cfg() {
        if p == name && HITS.fetch_add(1, Ordering::SeqCst) + 1 == *n {
            eprintln!("{{\"event\":\"crash_injected\",\"point\":\"{name}\"}}");
            unsafe {
                libc::kill(libc::getpid(), libc::SIGKILL);
            }
        }
    }
}
