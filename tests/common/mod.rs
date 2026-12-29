use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Reserve a fresh test directory. The caller owns cleanup of the returned path.
///
/// Neither wall-clock resolution nor PID uniqueness establishes ownership:
/// `create_dir` must succeed before a fixture can write or remove anything.
pub fn unique_temp_dir(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    for _ in 0..1024 {
        let root = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::create_dir(&root) {
            Ok(()) => return root,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => panic!("cannot reserve fixture {}: {error}", root.display()),
        }
    }
    panic!("cannot reserve fixture {prefix:?} after 1024 attempts")
}
