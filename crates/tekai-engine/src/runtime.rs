//! Bundled TeX data and native file lookup. Shared addition trees are read
//! without subprocesses; distribution data is pinned when the binary is built.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io;
use std::marker::{PhantomData, PhantomPinned};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

pub const BUNDLE_ID: &str = include_str!("../../../runtime/bundle-id.txt");
pub const FORMAT_ID: &str = include_str!("../../../formats/format-id.txt");
pub use crate::time::LocalPdfDateFormatter;
/// Owns one cache-root selection and its lazy installation result.
pub(crate) struct RuntimeSession {
    cache_root: PathBuf,
    root: RefCell<Option<Result<PathBuf, String>>>,
    _thread: PhantomData<Rc<()>>,
    _pinned: PhantomPinned,
}

thread_local! {
    static ACTIVE: Cell<Option<NonNull<RuntimeSession>>> = const { Cell::new(None) };
}

impl RuntimeSession {
    pub(crate) fn new() -> Pin<Box<Self>> {
        Box::pin(Self {
            cache_root: cache_root(),
            root: RefCell::new(None),
            _thread: PhantomData,
            _pinned: PhantomPinned,
        })
    }

    pub(crate) fn scope<T>(session: Pin<&mut Self>, action: impl FnOnce() -> T) -> T {
        struct Unregister {
            pointer: NonNull<RuntimeSession>,
            previous: Option<NonNull<RuntimeSession>>,
        }
        impl Drop for Unregister {
            fn drop(&mut self) {
                let _ = ACTIVE.try_with(|active| {
                    if active.get() == Some(self.pointer) {
                        active.set(self.previous);
                    }
                });
            }
        }
        // SAFETY The private guard stays inside this call, and the exclusive
        // pinned borrow keeps the owner alive until action and guard return.
        let pointer = NonNull::from(unsafe { session.get_unchecked_mut() });
        let previous = ACTIVE.with(|active| {
            if let Some(previous) = active.get() {
                assert!(
                    unsafe { previous.as_ref() }.root.try_borrow_mut().is_ok(),
                    "recursive runtime cache scope"
                );
            }
            active.replace(Some(pointer))
        });
        let _unregister = Unregister { pointer, previous };
        action()
    }
}

/// Request a fully unpacked distribution, including documentation and source.
pub fn texmf_root() -> io::Result<PathBuf> {
    crate::search::mode()?;
    install_bundle(&selected_cache_root(), false)
}

/// Prepare search metadata. Existing full installations remain usable.
pub fn input_root() -> io::Result<PathBuf> {
    crate::search::mode()?;
    ACTIVE.with(|active| {
        let Some(pointer) = active.get() else {
            // Utility calls have no invocation owner. The on-disk completion
            // receipt stays fast, but no previous environment root is retained.
            return install_bundle(&cache_root(), true);
        };
        // SAFETY Only the private closure scope registers this pinned owner.
        // Root storage uses RefCell and never exposes a borrowed path.
        let session = unsafe { pointer.as_ref() };
        let mut root = session
            .root
            .try_borrow_mut()
            .map_err(|_| io::Error::other("recursive runtime installation"))?;
        root.get_or_insert_with(|| {
            install_bundle(&session.cache_root, true).map_err(|error| error.to_string())
        })
        .as_ref()
        .cloned()
        .map_err(|error| io::Error::other(error.clone()))
    })
}

fn cache_root() -> PathBuf {
    if let Some(path) = crate::environment::var_os("TEKAI_ENGINE_CACHE") {
        return PathBuf::from(path);
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = crate::environment::var_os("HOME") {
            return PathBuf::from(home).join("Library/Caches/tekai/engine");
        }
    }
    if let Some(path) = crate::environment::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(path).join("tekai/engine");
    }
    if let Some(home) = crate::environment::var_os("HOME") {
        return PathBuf::from(home).join(".cache/tekai/engine");
    }
    std::env::temp_dir().join("tekai/engine")
}

pub(crate) fn selected_cache_root() -> PathBuf {
    ACTIVE.with(|active| {
        active
            .get()
            .map(|pointer| {
                // SAFETY Private scope retains the pinned owner's immutable root.
                unsafe { pointer.as_ref() }.cache_root.clone()
            })
            .unwrap_or_else(cache_root)
    })
}

const INDEXED: &str = "indexed-v1";

pub(crate) fn is_indexed(root: &Path) -> bool {
    root.ancestors()
        .nth(2)
        .is_some_and(|dir| dir.ends_with(INDEXED))
}

fn private_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_dir() {
                Ok(())
            } else {
                Err(io::Error::other("invalid TeX input cache directory"))
            }
        }
        Err(e) => Err(e),
    }
}

fn member_bytes(name: &Path) -> io::Result<&'static [u8]> {
    crate::embedded::packs()
        .iter()
        .find_map(|pack| pack.member(name))
        .ok_or_else(|| io::Error::other(format!("missing bundled input {}", name.display())))
}

/// An explicitly named sibling of a previously resolved package may not
/// have been extracted yet. Only known pack members are candidates.
pub(crate) fn direct_input(root: &Path, path: &Path) -> io::Result<bool> {
    if !is_indexed(root) {
        return Ok(false);
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return Ok(false);
    };
    if member_bytes(&Path::new("texmf-dist").join(relative)).is_err() {
        return Ok(false);
    }
    materialize(root, path)?;
    Ok(true)
}

fn install_index(staging: &Path) -> io::Result<()> {
    private_directory(&staging.join(".receipts"))?;
    // The filename database drives exactly the same ranking as the full tree.
    // Keep the notices and manifests available outside TeX's search paths.
    for name in [
        "texmf-dist/ls-R",
        "packages.lock.json",
        "font-build.lock.json",
        "README.Tekai",
        "LICENSE.TeX-Live",
    ] {
        unpack_bundle(member_bytes(Path::new(name))?, staging)?;
    }
    Ok(())
}

/// Copy a single verified member, preserving the timestamp used by TeX.
/// The paths on disk are never interpreted as archive offsets.
fn decode_file(bytes: &[u8], name: &Path, file: &mut fs::File) -> io::Result<()> {
    let decoder = flate2::bufread::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(io::BufReader::with_capacity(32 * 1024, decoder));
    let mut found = false;
    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            return Err(io::Error::other("invalid runtime member"));
        }
        if entry.path()?.as_ref() != name {
            continue;
        }
        let mtime = entry.header().mtime()?.max(1);
        let size = entry.size();
        if io::copy(&mut entry, file)? != size {
            return Err(io::Error::other("short runtime member"));
        }
        file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(mtime))?;
        found = true;
        break;
    }
    if !found {
        return Err(io::Error::other("missing file in runtime member"));
    }
    // Drain the entire block, including any later files, to check its CRC.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(())
}

fn receipt_name((dev, inode, secs, nanos): crate::file_identity::ChangeIdentity) -> String {
    format!("{dev:x}-{inode:x}-{secs:x}-{nanos:x}")
}

// A build can observe a newly published package after it took its generation
// timestamp. Record the final inode identity from the publisher's open file,
// after removing the staging link. Later edits and replacements invalidate it.
fn record_publication(root: &Path, relative: &Path, file: &fs::File) -> io::Result<()> {
    use rustix::fs::{open, openat, Mode, OFlags};
    use std::io::Write;
    let Some(id) = crate::file_identity::change_identity(&file.metadata()?) else {
        return Ok(());
    };
    let dir = open(
        root.with_file_name(".receipts"),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    let fd = openat(
        dir,
        receipt_name(id),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?;
    fs::File::from(fd).write_all(relative.as_os_str().as_encoded_bytes())
}

/// Check only newly published, exact members of this invocation's bundle.
/// A location under the cache or a matching filename alone is insufficient.
pub fn published_input(path: &Path, id: crate::file_identity::ChangeIdentity) -> bool {
    if !path.iter().any(|part| part == INDEXED) {
        return false;
    }
    let Ok(root) = input_root() else {
        return false;
    };
    let Ok(relative) = path.strip_prefix(&root) else {
        return false;
    };
    if !is_indexed(&root) || member_bytes(&Path::new("texmf-dist").join(relative)).is_err() {
        return false;
    }
    let receipt = root.with_file_name(".receipts").join(receipt_name(id));
    let expected = relative.as_os_str().as_encoded_bytes();
    fs::symlink_metadata(&receipt)
        .is_ok_and(|meta| meta.is_file() && meta.len() == expected.len() as u64)
        && fs::read(receipt).is_ok_and(|bytes| bytes == expected)
}

/// Publish only complete files. Traverse each directory relative to its
/// already-open parent so a symlink cannot redirect writes out of the tree.
pub(crate) fn materialize(root: &Path, path: &Path) -> io::Result<()> {
    use rustix::fs::{linkat, mkdirat, open, openat, unlinkat, AtFlags, Mode, OFlags};
    use rustix::io::Errno;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| io::Error::other("input outside bundled tree"))?;
    if !relative
        .components()
        .all(|p| matches!(p, Component::Normal(_)))
    {
        return Err(io::Error::other("invalid bundled input path"));
    }
    let name = Path::new("texmf-dist").join(relative);
    let bytes = member_bytes(&name)?;
    let directory = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut parent = open(root, directory, Mode::empty())?;
    for part in relative.parent().unwrap().iter() {
        parent = match openat(&parent, part, directory, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => {
                match mkdirat(&parent, part, Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(e) => return Err(e.into()),
                }
                openat(&parent, part, directory, Mode::empty())?
            }
            Err(e) => return Err(e.into()),
        };
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let create = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let leaf = relative.file_name().unwrap();
    for attempt in 0..100 {
        let tmp = format!(".input-{}-{nonce}-{attempt}", std::process::id());
        let tmp = tmp.as_str();
        let fd = match openat(&parent, tmp, create, Mode::from_raw_mode(0o644)) {
            Ok(fd) => fd,
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        };
        let mut file = fs::File::from(fd);
        let decoded = decode_file(bytes, &name, &mut file);
        let result = decoded.and_then(|()| {
            let link = linkat(&parent, tmp, &parent, leaf, AtFlags::empty());
            match link {
                Ok(()) => Ok(true),
                Err(Errno::EXIST) if fs::symlink_metadata(path)?.is_file() => Ok(false),
                Err(e) => Err(io::Error::from(e)),
            }
        });
        let cleanup = unlinkat(&parent, tmp, AtFlags::empty());
        let published = result?;
        cleanup?;
        if published {
            record_publication(root, relative, &file)?;
        }
        return Ok(());
    }
    Err(io::Error::other("cannot reserve a TeX input staging file"))
}

fn install_bundle(cache: &Path, indexed: bool) -> io::Result<PathBuf> {
    let cache = crate::working_directory::resolve(cache)?;
    fs::create_dir_all(&cache)?;
    // Absolute paths keep lookups valid after a child changes its working dir.
    let cache = cache.canonicalize()?;
    let name = format!("texmf-{}", BUNDLE_ID.trim());
    let cache = if indexed {
        let full = cache.join(&name);
        if bundle_is_complete(&full) {
            return Ok(full.join("texmf-dist"));
        }
        let version = cache.join(INDEXED);
        private_directory(&version)?;
        version
    } else {
        cache
    };
    let destination = cache.join(name);
    if bundle_is_complete(&destination) {
        return Ok(destination.join("texmf-dist"));
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let staging = cache.join(format!(".texmf-{}-{nonce}", std::process::id()));
    fs::create_dir(&staging)?;
    let result = (|| {
        if indexed {
            install_index(&staging)?;
        } else {
            let [core, fonts] = crate::embedded::packs();
            unpack_runtime(core.tar_gz, fonts.tar_gz, &staging)?;
        }
        fs::write(staging.join(".complete"), BUNDLE_ID)?;
        match fs::rename(&staging, &destination) {
            Ok(()) => {}
            Err(_) if bundle_is_complete(&destination) => {
                // A concurrent build finished installing the same bundle.
            }
            Err(error) => return Err(error),
        }
        Ok(destination.join("texmf-dist"))
    })();
    // Only our newly created staging directory is removed, never user data.
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn bundle_is_complete(root: &Path) -> bool {
    fs::read_to_string(root.join(".complete")).is_ok_and(|id| id == BUNDLE_ID)
        && root.join("texmf-dist/ls-R").is_file()
}

fn unpack_runtime(core: &[u8], fonts: &[u8], staging: &Path) -> io::Result<()> {
    // bundle_tex_runtime.py partitions regular files into two disjoint archives.
    // Both readers must finish before the caller can publish or remove staging.
    std::thread::scope(|scope| {
        let builder = std::thread::Builder::new();
        let worker = builder.spawn_scoped(scope, || unpack_bundle(fonts, staging));
        let core_result = unpack_bundle(core, staging);
        match worker {
            Ok(worker) => {
                let fonts_result = worker
                    .join()
                    .map_err(|_| io::Error::other("font installation worker panicked"))?;
                core_result.and(fonts_result)
            }
            // A thread limit shouldn't prevent installation.
            Err(_) => core_result.and_then(|()| unpack_bundle(fonts, staging)),
        }
    })
}

fn unpack_bundle(bytes: &[u8], destination: &Path) -> io::Result<()> {
    let decoder = flate2::bufread::MultiGzDecoder::new(bytes);
    // Tar reads headers and padding in tiny pieces. Buffer decoded bytes so
    // these reads do not each re-enter the inflater. Keep the outer reader
    // through the final drain, including buffered bytes and gzip validation.
    let mut archive = tar::Archive::new(io::BufReader::with_capacity(64 * 1024, decoder));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?;
        if !entry.header().entry_type().is_file()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(io::Error::other("unsafe file in embedded TeX bundle"));
        }
        if !entry.unpack_in(destination)? {
            return Err(io::Error::other("invalid path in embedded TeX bundle"));
        }
    }
    // tar stops at its end marker before gzip necessarily checks its footer.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(())
}

pub(crate) fn find_in_path(base: &Path, candidate: &str, entry: &Path) -> Option<PathBuf> {
    crate::lookup::find(base, candidate, entry)
}

pub(crate) fn installed_bundle_root() -> Option<PathBuf> {
    // Installing lazily on the first classification/lookup keeps compiler
    // policy owners consistent even if preparation occurred outside a scope.
    ACTIVE
        .with(|active| active.get().is_some())
        .then(input_root)?
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct UnpackFixture(PathBuf);

    impl UnpackFixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "tekai-unpack-buffer-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for UnpackFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn compressed_files(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for &(name, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(1);
            header.set_cksum();
            archive.append_data(&mut header, name, bytes).unwrap();
        }
        let tar = archive.into_inner().unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn shared_member_extracts_only_the_requested_file_and_checks_the_tail() {
        let fixture = UnpackFixture::new();
        let output = fixture.0.join("out");
        let padding = vec![42; 34000];
        let mut block = compressed_files(&[
            ("a", b"first"),
            ("b", b"second"),
            ("nested/c", &padding),
            ("d", b"last"),
        ]);
        for (name, expected) in [("a", "first"), ("b", "second"), ("d", "last")] {
            let mut file = fs::File::create(&output).unwrap();
            decode_file(&block, Path::new(name), &mut file).unwrap();
            assert_eq!(fs::read_to_string(&output).unwrap(), expected);
        }
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
        let mut file = fs::File::create(&output).unwrap();
        assert!(decode_file(&block, Path::new("missing"), &mut file).is_err());
        let crc = block.len() - 8;
        block[crc] ^= 1;
        assert!(decode_file(&block, Path::new("a"), &mut file).is_err());
    }

    #[test]
    fn decoded_buffer_preserves_nested_files_across_header_and_buffer_boundaries() {
        let fixture = UnpackFixture::new();
        let sizes = [
            0, 1, 2, 3, 7, 511, 512, 513, 8191, 8192, 8193, 65535, 65536, 65537,
        ];
        let files: Vec<_> = sizes
            .into_iter()
            .enumerate()
            .map(|(index, size)| {
                let name = format!("texmf-dist/nested{index}/file{index}");
                let bytes: Vec<_> = (0..size)
                    .map(|offset| (offset * 37 + index * 19) as u8)
                    .collect();
                (name, bytes)
            })
            .collect();
        let borrowed: Vec<_> = files
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        unpack_bundle(&compressed_files(&borrowed), &fixture.0).unwrap();
        for (name, bytes) in files {
            assert_eq!(fs::read(fixture.0.join(name)).unwrap(), bytes);
        }
    }

    proptest! {
        #[test]
        fn decoded_buffer_preserves_arbitrary_regular_file_bytes(payload in prop::collection::vec(any::<u8>(), 0..4097)) {
            let fixture = UnpackFixture::new();
            let files = [("texmf-dist/empty", &[][..]), ("texmf-dist/nested/payload", payload.as_slice()),
                         ("texmf-dist/last", &b"last"[..])];
            unpack_bundle(&compressed_files(&files), &fixture.0).unwrap();
            for (name, bytes) in files {
                prop_assert_eq!(fs::read(fixture.0.join(name)).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn scoped_roots_restore_after_nesting_and_unwind_without_retaining_paths() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        let mut first = RuntimeSession::new();
        let mut second = RuntimeSession::new();
        let first_path = PathBuf::from("/first/texmf-dist");
        let second_path = PathBuf::from("/second/texmf-dist");
        first.root.replace(Some(Ok(first_path.clone())));
        second.root.replace(Some(Ok(second_path.clone())));
        let owned = RuntimeSession::scope(first.as_mut(), || {
            assert_eq!(input_root().unwrap(), first_path);
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                RuntimeSession::scope(second.as_mut(), || {
                    assert_eq!(installed_bundle_root(), Some(second_path.clone()));
                    panic!("partial invocation");
                });
            }));
            assert!(outcome.is_err());
            assert_eq!(installed_bundle_root(), Some(first_path.clone()));
            input_root().unwrap()
        });
        assert!(ACTIVE.with(Cell::get).is_none());
        drop(first);
        drop(second);
        assert_eq!(owned, first_path);
        assert_eq!(installed_bundle_root(), None);
    }

    #[test]
    fn selected_cache_root_is_consistent_with_format_cache_within_an_invocation() {
        let mut environment = crate::environment::EnvironmentSession::new().unwrap();
        crate::environment::EnvironmentSession::scope(environment.as_mut(), || {
            crate::environment::set(
                std::ffi::OsStr::new("TEKAI_ENGINE_CACHE"),
                std::ffi::OsStr::new("first-cache"),
            )
            .unwrap();
            let mut owner = RuntimeSession::new();
            RuntimeSession::scope(owner.as_mut(), || {
                crate::environment::set(
                    std::ffi::OsStr::new("TEKAI_ENGINE_CACHE"),
                    std::ffi::OsStr::new("second-cache"),
                )
                .unwrap();
                assert_eq!(selected_cache_root(), Path::new("first-cache"));
                assert_eq!(
                    crate::kpathsea::engine_cache_root(),
                    Path::new("first-cache")
                );
            });
            assert_eq!(selected_cache_root(), Path::new("second-cache"));
        })
        .unwrap();
    }

    #[test]
    fn explicit_paths_support_recursive_search_and_suffixes() {
        let root = std::env::temp_dir().join(format!("tekai-native-search-{}", std::process::id()));
        let child = root.join("tree/deep/tex");
        fs::create_dir_all(&child).unwrap();
        let root = root.canonicalize().unwrap();
        let child = child.canonicalize().unwrap();
        fs::write(child.join("shared.sty"), "test").unwrap();
        assert_eq!(
            find_in_path(&root, "shared.sty", Path::new("tree//tex")),
            Some(child.join("shared.sty"))
        );
        assert_eq!(
            find_in_path(&root, "shared.sty", Path::new("!!tree//")),
            None
        );
        fs::write(root.join("tree/ls-R"), "./deep/tex:\nshared.sty\n").unwrap();
        assert_eq!(
            find_in_path(&root, "shared.sty", Path::new("!!tree//")),
            Some(child.join("shared.sty"))
        );
        assert_eq!(
            find_in_path(&root, "shared.sty", Path::new("!!tree//tex//")),
            Some(child.join("shared.sty"))
        );
        assert_eq!(
            find_in_path(&root, "shared.sty", Path::new("tree//tex//")),
            Some(child.join("shared.sty"))
        );
        assert_eq!(find_in_path(&root, "shared.sty", Path::new("tree")), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn both_runtime_archives_must_finish_and_validate() {
        let core = compressed_files(&[("texmf-dist/fonts/core", b"core")]);
        let fonts = compressed_files(&[("texmf-dist/fonts/outlines", b"fonts")]);
        let root = UnpackFixture::new();
        unpack_runtime(&core, &fonts, &root.0).unwrap();
        let dir = root.0.join("texmf-dist/fonts");
        assert_eq!(fs::read(dir.join("core")).unwrap(), b"core");
        assert_eq!(fs::read(dir.join("outlines")).unwrap(), b"fonts");

        let truncated = &fonts[..fonts.len() - 1];
        let root = UnpackFixture::new();
        assert!(unpack_runtime(&core, truncated, &root.0).is_err());
        let root = UnpackFixture::new();
        assert!(unpack_runtime(truncated, &core, &root.0).is_err());
    }

    #[test]
    fn corrupt_gzip_footer_is_rejected() {
        let root =
            std::env::temp_dir().join(format!("tekai-corrupt-bundle-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&[0; 1024]).unwrap();
        let bytes = encoder.finish().unwrap();
        for offset in [8, 4] {
            let mut corrupt = bytes.clone();
            let index = corrupt.len() - offset;
            corrupt[index] ^= 1;
            assert!(unpack_bundle(&corrupt, &root).is_err());
        }
        assert!(unpack_bundle(&bytes[..bytes.len() - 1], &root).is_err());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn indexed_install_publishes_only_requested_inputs() {
        let cache = UnpackFixture::new();
        let root = install_bundle(&cache.0, true).unwrap();
        assert!(is_indexed(&root));
        assert!(root.join("ls-R").is_file());
        let article = root.join("tex/latex/base/article.cls");
        let font = root.join("fonts/tfm/public/cm/cmr10.tfm");
        assert!(!article.exists());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| materialize(&root, &article).unwrap());
            }
        });
        assert!(!font.exists());
        assert!(direct_input(&root, &font).unwrap());
        assert!(font.is_file());
        assert!(!direct_input(&root, &root.join("unknown")).unwrap());
        let body = fs::read_to_string(&article).unwrap();
        assert!(body.contains("ProvidesClass"));
        assert!(materialize(&root, &root.join("../escape")).is_err());
        assert!(materialize(&root, &cache.0.join("escape")).is_err());
        assert!(materialize(&root, &root.join("tex/unknown.sty")).is_err());
        assert!(fs::read_dir(article.parent().unwrap())
            .unwrap()
            .all(|entry| entry.unwrap().path() == article));
    }

    #[test]
    fn publication_proof_is_specific_to_the_installed_file_and_change_time() {
        let cache = UnpackFixture::new();
        let mut environment = crate::environment::EnvironmentSession::new().unwrap();
        crate::environment::EnvironmentSession::scope(environment.as_mut(), || {
            crate::environment::set(
                std::ffi::OsStr::new("TEKAI_ENGINE_CACHE"),
                cache.0.as_os_str(),
            )
            .unwrap();
            let root = input_root().unwrap();
            let path = root.join("tex/latex/base/article.cls");
            let font = root.join("fonts/tfm/public/cm/cmr10.tfm");
            materialize(&root, &path).unwrap();
            let identity = |p: &Path| {
                crate::file_identity::change_identity(&fs::metadata(p).unwrap()).unwrap()
            };
            let initial = identity(&path);
            assert!(published_input(&path, initial));
            assert!(!published_input(&font, initial));
            let replacement = root.join("replacement");
            fs::copy(&path, &replacement).unwrap();
            fs::rename(replacement, &path).unwrap();
            assert!(!published_input(&path, identity(&path)));
            fs::write(&path, b"edited").unwrap();
            assert!(!published_input(&path, identity(&path)));
        });
    }

    #[test]
    fn indexed_install_rejects_redirected_directories_and_bad_members() {
        use std::os::unix::fs::symlink;
        let cache = UnpackFixture::new();
        let other = UnpackFixture::new();
        let root = install_bundle(&cache.0, true).unwrap();
        symlink(&other.0, root.join("tex")).unwrap();
        let article = Path::new("texmf-dist/tex/latex/base/article.cls");
        assert!(materialize(&root, &root.join("tex/latex/base/article.cls")).is_err());
        assert_eq!(fs::read_dir(&other.0).unwrap().count(), 0);
        let mut file = fs::File::create(other.0.join("out")).unwrap();
        let bytes = member_bytes(article).unwrap();
        assert!(decode_file(&bytes[..bytes.len() - 1], article, &mut file).is_err());
        assert!(decode_file(bytes, Path::new("wrong"), &mut file).is_err());
    }

    #[test]
    fn bundle_contains_packages_fonts_and_notices() {
        let root = texmf_root().unwrap();
        assert!(root.join("tex/latex/base/article.cls").is_file());
        assert!(root.join("fonts/tfm/public/cm/cmr10.tfm").is_file());
        assert!(root.parent().unwrap().join("packages.lock.json").is_file());
        assert!(root.join("source/latex/base").is_dir());
    }
}
