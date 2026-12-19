use std::fs::OpenOptions;
use std::io::Write;
use std::panic::UnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Once;

use explorer_tags_core::TagsStore;

const PANIC_CIRCUIT_THRESHOLD: u32 = 3;

static PANIC_HOOK_ONCE: Once = Once::new();
static GLASS_DISABLED: AtomicBool = AtomicBool::new(false);
static CONSECUTIVE_PANICS: AtomicU32 = AtomicU32::new(0);

fn append_panic_log(line: &str) {
    let dir = TagsStore::app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("shell_panic.log");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(file, "{line}");
    }
}

pub fn install_shell_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            append_panic_log(&format!("[PANIC] {info}"));
            prev(info);
        }));
    });
}

pub fn is_glass_disabled() -> bool {
    GLASS_DISABLED.load(Ordering::Acquire)
}

pub fn trigger_kill_switch(reason: &str) {
    let was_disabled = GLASS_DISABLED.swap(true, Ordering::AcqRel);
    if !was_disabled {
        append_panic_log(&format!("[KILL_SWITCH] {reason}"));
    }
}

pub fn reset_kill_switch() {
    GLASS_DISABLED.store(false, Ordering::Release);
    CONSECUTIVE_PANICS.store(0, Ordering::Release);
}

pub fn guard_hook<T, F, G>(hook_name: &str, f: F, fallback: G) -> T
where
    F: FnOnce() -> T + UnwindSafe,
    G: FnOnce() -> T,
{
    match std::panic::catch_unwind(f) {
        Ok(val) => {
            CONSECUTIVE_PANICS.store(0, Ordering::Relaxed);
            val
        }
        Err(_) => {
            let count = CONSECUTIVE_PANICS.fetch_add(1, Ordering::AcqRel) + 1;
            append_panic_log(&format!(
                "[HOOK_PANIC] {hook_name} panicked (consecutive={count})"
            ));
            if count >= PANIC_CIRCUIT_THRESHOLD {
                trigger_kill_switch(&format!(
                    "circuit breaker tripped after {count} panics in {hook_name}"
                ));
            }
            fallback()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_guard_hook_circuit_breaker_triggers_kill_switch() {
        reset_kill_switch();
        assert!(!is_glass_disabled());

        for _ in 0..PANIC_CIRCUIT_THRESHOLD {
            let res = guard_hook(
                "test_hook",
                || -> i32 {
                    panic!("simulated hook failure");
                },
                || -1,
            );
            assert_eq!(res, -1);
        }

        assert!(is_glass_disabled());
        reset_kill_switch();
    }
}
