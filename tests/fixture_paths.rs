mod common;

use std::collections::HashSet;
use std::fs;
use std::sync::{Arc, Barrier};
use std::thread;

#[test]
fn fixture_directories_are_exclusive_under_collisions_and_concurrency() {
    let prefix = "tekai-fixture-ownership";
    let stale = std::env::temp_dir().join(format!("{prefix}-{}-0", std::process::id()));
    // A distinct prefix and this test's only call site make the first candidate
    // deterministic. An existing directory must never become ours to clean up.
    let owns_stale = match fs::create_dir(&stale) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => panic!("cannot create collision fixture: {error}"),
    };
    if owns_stale {
        fs::write(stale.join("owner"), b"existing fixture").unwrap();
    }
    let root = common::unique_temp_dir(prefix);
    assert_ne!(root, stale);
    if owns_stale {
        assert_eq!(fs::read(stale.join("owner")).unwrap(), b"existing fixture");
    }
    fs::remove_dir_all(root).unwrap();

    let ready = Arc::new(Barrier::new(16));
    let threads = (0..16)
        .map(|_| {
            let ready = ready.clone();
            thread::spawn(move || {
                ready.wait();
                (0..16)
                    .map(|_| {
                        let path = common::unique_temp_dir(prefix);
                        fs::write(path.join("owner"), path.as_os_str().as_encoded_bytes()).unwrap();
                        path
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>();
    let paths = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(paths.iter().collect::<HashSet<_>>().len(), 256);
    for path in paths {
        assert_eq!(
            fs::read(path.join("owner")).unwrap(),
            path.as_os_str().as_encoded_bytes()
        );
        fs::remove_dir_all(path).unwrap();
    }
    if owns_stale {
        assert_eq!(fs::read(stale.join("owner")).unwrap(), b"existing fixture");
        fs::remove_dir_all(stale).unwrap();
    }
}
