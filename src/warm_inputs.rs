//! Batched freshness checks for a complete recorded input set.
//!
//! A warm build does nothing but prove that thousands of recorded facts still
//! hold. Asking the filesystem one question per fact makes that proof the
//! whole cost of the build, so facts that share an answer are asked together:
//! every "this output does not exist" choice in one directory is settled by a
//! single listing. The remaining independent checks run on a few threads.
//!
//! The batch gives exactly one positive answer, that every input is fresh. For
//! any other result the caller repeats its ordered per-input route, so stale
//! inputs, errors and auxiliary preflight keep their existing behavior.

use super::*;

/// Below this many independent checks, starting threads costs more than it saves.
const PARALLEL_THRESHOLD: usize = 256;
const MAX_WORKERS: usize = 4;
/// A small group is cheaper to check by name than by listing its directory.
const LISTING_THRESHOLD: usize = 8;
/// Content verified this soon after a change could still be followed by an
/// edit within the same timestamp tick, which metadata alone cannot reveal.
const SETTLED_AGE: Duration = Duration::from_secs(2);

/// Inputs whose bytes still match but whose recorded metadata is out of date,
/// for example after a branch switch, sync client or `touch`.
pub(super) type Reverified = Vec<(usize, FileMetadataFingerprint)>;

enum Observation {
    Fresh,
    Reverified(FileMetadataFingerprint),
    NotProven,
}

/// `Some` proves that every input is fresh. `None` proves nothing.
pub(super) fn all_fresh(inputs: &[FileFingerprint]) -> Option<Reverified> {
    let mut absent = HashMap::<&Path, Vec<&str>>::new();
    let mut independent = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        let grouped = input
            .path
            .strip_prefix(LOOKUP_ABSENT_FILE_PREFIX)
            .map(Path::new)
            .and_then(|path| Some((path.parent()?, path.file_name()?.to_str()?)));
        match grouped {
            Some((directory, name)) => absent.entry(directory).or_default().push(name),
            None => independent.push(index),
        }
    }
    if !absent
        .iter()
        .all(|(directory, names)| files_are_absent(directory, names))
    {
        return None;
    }

    let workers = if independent.len() < PARALLEL_THRESHOLD {
        1
    } else {
        thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_WORKERS)
    };
    let stop = AtomicBool::new(false);
    if workers == 1 {
        return observe_all(inputs, independent.into_iter(), &stop);
    }
    // Interleave large figures across workers without copying the index list.
    let share = |worker| independent.iter().copied().skip(worker).step_by(workers);
    thread::scope(|scope| {
        let handles = (1..workers)
            .map(|worker| {
                let indexes = share(worker);
                let stop = &stop;
                thread::Builder::new()
                    .spawn_scoped(scope, move || observe_all(inputs, indexes, stop))
            })
            .collect::<Vec<_>>();
        let mut reverified = observe_all(inputs, share(0), &stop);
        for handle in handles {
            // A worker that could not start or finish leaves its share unproven.
            let share = handle.ok().and_then(|handle| handle.join().ok()).flatten();
            reverified = reverified.zip(share).map(|(mut all, share)| {
                all.extend(share);
                all
            });
        }
        reverified
    })
}

fn observe_all(
    inputs: &[FileFingerprint],
    indexes: impl Iterator<Item = usize>,
    stop: &AtomicBool,
) -> Option<Reverified> {
    let mut reverified = Vec::new();
    for index in indexes {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        match observe(&inputs[index]) {
            Observation::Fresh => {}
            Observation::Reverified(metadata) => reverified.push((index, metadata)),
            Observation::NotProven => {
                stop.store(true, Ordering::Relaxed);
                return None;
            }
        }
    }
    Some(reverified)
}

fn observe(input: &FileFingerprint) -> Observation {
    // Capture metadata before reading any bytes. If the file changes while it
    // is being verified, the captured identity no longer matches next time.
    let before = if let Some(path) = input.path.strip_prefix(LOOKUP_DIRECTORY_PATH_PREFIX) {
        lookup_directory_metadata(Path::new(path)).ok().flatten()
    } else if is_virtual_fingerprint_path(&input.path) {
        None
    } else {
        file_metadata_fingerprint(Path::new(&input.path))
            .ok()
            .flatten()
    };
    if before.is_some_and(|metadata| metadata.matches(input)) {
        diagnostic_profile::count(
            if is_virtual_fingerprint_path(&input.path) {
                Counter::VirtualFreshnessChecks
            } else {
                Counter::MetadataMatches
            },
            1,
        );
        return Observation::Fresh;
    }
    match input_fingerprint_is_fresh(input) {
        Ok(true) => match before {
            Some(metadata) if input.metadata.is_some() => Observation::Reverified(metadata),
            _ => Observation::Fresh,
        },
        Ok(false) | Err(_) => Observation::NotProven,
    }
}

/// Keep only metadata old enough to outlive this process. The rest is valid
/// for the current build, whose own generation check covers later edits.
pub(super) fn settled(mut reverified: Reverified) -> Reverified {
    if !reverified.is_empty() {
        let now = SystemTime::now();
        reverified.retain(|(_, metadata)| is_settled(*metadata, now));
    }
    reverified
}

fn is_settled(metadata: FileMetadataFingerprint, now: SystemTime) -> bool {
    let Some((_, _, seconds, nanos)) = metadata.identity else {
        return false;
    };
    let (Ok(seconds), Ok(nanos)) = (u64::try_from(seconds), u32::try_from(nanos)) else {
        return false;
    };
    UNIX_EPOCH
        .checked_add(Duration::new(seconds, nanos))
        .and_then(|changed| now.duration_since(changed).ok())
        .is_some_and(|age| age >= SETTLED_AGE)
}

/// Adopt metadata whose content was just verified, so the next build can use
/// the metadata-only route again.
pub(super) fn apply_reverified(inputs: &mut [FileFingerprint], reverified: &Reverified) {
    for (index, metadata) in reverified {
        let input = &mut inputs[*index];
        input.modified_ns = metadata.modified_ns;
        input.metadata = Some(*metadata);
    }
}

/// Every name was recorded as absent from one directory. A missing directory
/// or a listing without a possible match settles the whole group.
fn files_are_absent(directory: &Path, names: &[&str]) -> bool {
    let absent = |name: &str| lookup_path_is_absent(&directory.join(name), true);
    let present = if names.len() < LISTING_THRESHOLD {
        None
    } else {
        match fs::read_dir(directory) {
            Ok(entries) => listed_names(entries, names.len().saturating_mul(4)),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                Some(HashSet::new())
            }
            Err(_) => None,
        }
    };
    diagnostic_profile::count(Counter::VirtualFreshnessChecks, names.len() as u64);
    let Some(present) = present else {
        return names.iter().all(|name| absent(name));
    };
    names.iter().all(|&name| {
        if !name.is_ascii() {
            return absent(name);
        }
        let possible = if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
            present.contains(&name.to_ascii_lowercase())
        } else {
            present.contains(name)
        };
        !possible || absent(name)
    })
}

/// Case-folded entry names. `None` when a listing would cost more than asking
/// by name, or when a non-ASCII entry could equal an ASCII name under the
/// filesystem's own case and normalization rules (macOS volumes fold both).
fn listed_names(entries: fs::ReadDir, limit: usize) -> Option<HashSet<String>> {
    let mut names = HashSet::new();
    for entry in entries {
        let mut name = entry.ok()?.file_name().into_string().ok()?;
        if names.len() >= limit || !name.is_ascii() {
            return None;
        }
        name.make_ascii_lowercase();
        names.insert(name);
    }
    Some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "tekai-warm-inputs-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root.canonicalize().unwrap())
        }

        fn file(&self, name: &str, source: &str) -> FileFingerprint {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, source).unwrap();
            fingerprint_path_reusing(&path, None).unwrap().unwrap()
        }

        fn absent(&self, directory: &str, count: usize) -> Vec<FileFingerprint> {
            (0..count)
                .map(|index| {
                    let path = self.0.join(directory).join(format!("choice-{index}.sty"));
                    lookup_absence_fingerprint(&path, true)
                })
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn grouped_absences_detect_every_kind_of_new_file() {
        let fixture = Fixture::new("absent");
        for directory in ["missing", "present"] {
            for count in [1, LISTING_THRESHOLD, 200] {
                if directory == "present" {
                    fs::create_dir_all(fixture.0.join(directory)).unwrap();
                    fs::write(fixture.0.join(directory).join("unrelated.log"), "").unwrap();
                }
                let inputs = fixture.absent(directory, count);
                assert!(all_fresh(&inputs).is_some(), "{directory} {count}");
                let created = fixture.0.join(directory).join("choice-0.sty");
                fs::create_dir_all(created.parent().unwrap()).unwrap();
                fs::write(&created, "").unwrap();
                assert!(all_fresh(&inputs).is_none(), "{directory} {count}");
                fs::remove_file(&created).unwrap();
                // A directory with the recorded name is not a readable input.
                fs::create_dir(&created).unwrap();
                assert!(all_fresh(&inputs).is_some(), "{directory} {count}");
                fs::remove_dir(&created).unwrap();
                #[cfg(unix)]
                {
                    std::os::unix::fs::symlink(fixture.0.join("later"), &created).unwrap();
                    assert!(all_fresh(&inputs).is_some(), "dangling link");
                    fs::write(fixture.0.join("later"), "").unwrap();
                    assert!(all_fresh(&inputs).is_none(), "link gained a target");
                    fs::remove_file(fixture.0.join("later")).unwrap();
                    fs::remove_file(&created).unwrap();
                }
            }
            let _ = fs::remove_dir_all(fixture.0.join(directory));
        }
    }

    #[test]
    fn unusual_listings_fall_back_to_exact_names() {
        let fixture = Fixture::new("listing");
        let directory = fixture.0.join("output");
        fs::create_dir(&directory).unwrap();
        // The Kelvin sign folds to an ASCII letter on some filesystems.
        fs::write(directory.join("\u{212a}.sty"), "").unwrap();
        assert!(listed_names(fs::read_dir(&directory).unwrap(), 100).is_none());
        fs::remove_file(directory.join("\u{212a}.sty")).unwrap();
        for index in 0..5 {
            fs::write(directory.join(format!("Entry-{index}.TEX")), "").unwrap();
        }
        assert!(listed_names(fs::read_dir(&directory).unwrap(), 4).is_none());
        let names = listed_names(fs::read_dir(&directory).unwrap(), 5).unwrap();
        assert!(names.contains("entry-3.tex"));
    }

    #[test]
    fn a_stale_input_anywhere_in_a_large_set_is_never_reported_fresh() {
        let fixture = Fixture::new("stale");
        let mut inputs = (0..PARALLEL_THRESHOLD * 2)
            .map(|index| fixture.file(&format!("tree/{index}.tex"), &format!("source {index}")))
            .collect::<Vec<_>>();
        inputs.extend(fixture.absent("build", 50));
        assert_eq!(all_fresh(&inputs), Some(Vec::new()));
        for index in [0, 1, 2, 3, PARALLEL_THRESHOLD, PARALLEL_THRESHOLD * 2 - 1] {
            let path = PathBuf::from(&inputs[index].path);
            let original = fs::read(&path).unwrap();
            fs::write(&path, "changed").unwrap();
            assert!(all_fresh(&inputs).is_none(), "edited {index}");
            fs::remove_file(&path).unwrap();
            assert!(all_fresh(&inputs).is_none(), "removed {index}");
            fs::write(&path, original).unwrap();
            assert!(all_fresh(&inputs).is_some(), "restored {index}");
        }
    }

    #[test]
    fn interleaved_checks_return_each_original_input_index_once() {
        let fixture = Fixture::new("interleaved");
        let original = fixture.file("same.tex", "before");
        let mut inputs = vec![original; PARALLEL_THRESHOLD + 3];
        for input in &mut inputs {
            input.metadata.as_mut().unwrap().identity = None;
        }
        let mut mixed = fixture.absent("build", LISTING_THRESHOLD);
        let offset = mixed.len();
        mixed.extend(inputs);
        let mut observed = all_fresh(&mixed).unwrap();
        observed.sort_unstable_by_key(|(index, _)| *index);
        let indexes = observed.iter().map(|(index, _)| *index);
        assert!(indexes.eq(offset..mixed.len()));
    }

    #[test]
    fn content_identical_rewrites_persist_only_after_they_settle() {
        let fixture = Fixture::new("reverified");
        let mut inputs = vec![
            fixture.file("a.tex", "same bytes"),
            fixture.file("b.tex", "other bytes"),
        ];
        let path = PathBuf::from(&inputs[0].path);
        fs::remove_file(&path).unwrap();
        fs::write(&path, "same bytes").unwrap();
        let recent = all_fresh(&inputs).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(settled(recent), Vec::new(), "too recent to persist");
        // Change time cannot be set, so wait past the settled boundary once.
        thread::sleep(SETTLED_AGE + Duration::from_millis(100));
        let reverified = settled(all_fresh(&inputs).unwrap());
        assert_eq!(reverified.len(), 1);
        assert_eq!(reverified[0].0, 0);
        apply_reverified(&mut inputs, &reverified);
        assert_eq!(all_fresh(&inputs), Some(Vec::new()), "metadata now matches");
        fs::write(&path, "same-bytes").unwrap();
        assert!(
            all_fresh(&inputs).is_none(),
            "refreshing hides no later edit"
        );
    }
}
