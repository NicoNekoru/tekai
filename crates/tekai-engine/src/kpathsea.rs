//! Minimal Rust-owned kpathsea ABI.
//!
//! This keeps pdfTeX's generated web2c boundary satisfied without linking the
//! native kpathsea archive. File lookup starts with explicit/local paths and
//! then uses shared addition trees and the embedded TeX data bundle. It never
//! imports a system distribution's kernel/format or runs kpsewhich.

use crate::generated::pdftexextra::{
    cache_entry, const_string, expansion_type, hash_table_type, kpathsea, kpathsea_instance,
    kpse_file_format_type, kpse_format_info_type, kpse_src_type, p_record_input, p_record_output,
    str_list_type, string, FILE,
};
use crate::openclose::{xmalloc, xstrdup};
use libc::{c_char, c_double, c_int, c_uint};
use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr};
use std::io;
use std::marker::{PhantomData, PhantomPinned};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::ptr;
use std::ptr::NonNull;
use std::rc::Rc;

#[path = "format_cache.rs"]
mod format_cache;

const TRUE: c_int = 1;
const FALSE: c_int = 0;
const KPSE_GF_FORMAT: c_uint = 0;
const KPSE_PK_FORMAT: c_uint = 1;
const KPSE_ANY_GLYPH_FORMAT: c_uint = 2;
const KPSE_TFM_FORMAT: c_uint = 3;
const KPSE_AFM_FORMAT: c_uint = 4;
const KPSE_BIB_FORMAT: c_uint = 6;
const KPSE_BST_FORMAT: c_uint = 7;
pub(crate) const KPSE_FMT_FORMAT: c_uint = 10;
const KPSE_FONTMAP_FORMAT: c_uint = 11;
const KPSE_TEX_FORMAT: c_uint = 26;
const KPSE_TEXPOOL_FORMAT: c_uint = 28;
const KPSE_TYPE1_FORMAT: c_uint = 32;
const KPSE_VF_FORMAT: c_uint = 33;
const KPSE_TRUETYPE_FORMAT: c_uint = 36;
const KPSE_WEB2C_FORMAT: c_uint = 38;
const KPSE_ENC_FORMAT: c_uint = 44;
const KPSE_SFD_FORMAT: c_uint = 46;
const KPSE_OPENTYPE_FORMAT: c_uint = 47;
const KPSE_PDFTEX_CONFIG_FORMAT: c_uint = 48;
const KPSE_GLYPH_SOURCE_NORMAL: c_uint = 0;

const ZERO_HASH: hash_table_type = hash_table_type {
    buckets: ptr::null_mut(),
    size: 0,
};
const ZERO_STR_LIST: str_list_type = str_list_type {
    length: 0,
    list: ptr::null_mut(),
};
const ZERO_FORMAT_INFO: kpse_format_info_type = kpse_format_info_type {
    type_0: ptr::null(),
    path: ptr::null_mut(),
    raw_path: ptr::null(),
    path_source: ptr::null(),
    override_path: ptr::null(),
    client_path: ptr::null(),
    cnf_path: ptr::null(),
    default_path: ptr::null(),
    suffix: ptr::null_mut(),
    alt_suffix: ptr::null_mut(),
    suffix_search_only: 0,
    program: ptr::null(),
    argc: 0,
    argv: ptr::null_mut(),
    program_enabled_p: 0,
    program_enable_level: 0,
    binmode: 0,
};

pub use crate::kpathsea_types::KpseGlyphFileType;

pub(crate) struct IndexSession {
    state: RefCell<IndexState>,
    _thread: PhantomData<Rc<()>>,
    _pinned: PhantomPinned,
}

#[derive(Default)]
struct IndexState {
    index: Option<FileIndex>,
    readable: HashMap<PathBuf, bool>,
}

thread_local! {
    static ACTIVE_INDEX: Cell<Option<NonNull<IndexSession>>> = const { Cell::new(None) };
}

impl IndexSession {
    pub(crate) fn new() -> Pin<Box<Self>> {
        Box::pin(Self {
            state: RefCell::new(IndexState::default()),
            _thread: PhantomData,
            _pinned: PhantomPinned,
        })
    }

    pub(crate) fn scope<T>(session: Pin<&mut Self>, action: impl FnOnce() -> T) -> T {
        struct Unregister {
            pointer: NonNull<IndexSession>,
            previous: Option<NonNull<IndexSession>>,
        }
        impl Drop for Unregister {
            fn drop(&mut self) {
                let _ = ACTIVE_INDEX.try_with(|active| {
                    if active.get() == Some(self.pointer) {
                        active.set(self.previous);
                    }
                });
            }
        }
        // SAFETY The private guard cannot be abandoned by action. The pinned
        // owner remains exclusively borrowed through normal return or unwind.
        let pointer = NonNull::from(unsafe { session.get_unchecked_mut() });
        let previous = ACTIVE_INDEX.with(|active| {
            if let Some(previous) = active.get() {
                assert!(
                    unsafe { previous.as_ref() }.state.try_borrow_mut().is_ok(),
                    "recursive bundled index scope"
                );
            }
            active.replace(Some(pointer))
        });
        let _guard = Unregister { pointer, previous };
        action()
    }
}

fn with_index<T>(action: impl FnOnce(&mut IndexState) -> T) -> T {
    ACTIVE_INDEX.with(|active| {
        if let Some(pointer) = active.get() {
            // SAFETY Private scope retains the owner; the short RefCell borrow
            // never escapes and catches reentrant index access.
            action(&mut unsafe { pointer.as_ref() }.state.borrow_mut())
        } else {
            // Standalone utility calls never remember a previous cache root.
            action(&mut IndexState::default())
        }
    })
}

const NO_FILE_INDEX: u32 = u32::MAX;

#[derive(Default)]
struct FileIndex {
    indexed_root: Option<PathBuf>,
    by_name: HashMap<Box<str>, FileIndexEntry>,
    directories: Vec<PathBuf>,
    files: Vec<IndexedFile>,
}

#[derive(Clone, Copy)]
struct FileIndexEntry {
    first: u32,
    last: u32,
}

struct IndexedFile {
    directory: u32,
    next: u32,
}

struct IndexedPaths<'a> {
    index: &'a FileIndex,
    name: &'a str,
    next: u32,
}

impl FileIndex {
    fn reserve_for_database(&mut self, byte_len: usize) {
        // TeX Live's ls-R averages roughly 30 bytes per unique runtime name,
        // 28 bytes per runtime file, and 600 bytes per runtime directory.
        // Reserving from the database size avoids repeated table growth while
        // leaving enough headroom for installations with a different mix.
        self.by_name.reserve(byte_len / 30);
        self.files.reserve(byte_len / 28);
        self.directories.reserve(byte_len / 600);
    }

    fn add_directory(&mut self, directory: PathBuf) -> u32 {
        let index = u32::try_from(self.directories.len()).expect("too many TeX Live directories");
        self.directories.push(directory);
        index
    }

    fn add_file(&mut self, name: &str, directory: u32) {
        let index = u32::try_from(self.files.len()).expect("too many TeX Live files");
        self.files.push(IndexedFile {
            directory,
            next: NO_FILE_INDEX,
        });
        match self.by_name.entry(name.into()) {
            Entry::Occupied(mut occupied) => {
                let entry = occupied.get_mut();
                self.files[entry.last as usize].next = index;
                entry.last = index;
            }
            Entry::Vacant(vacant) => {
                vacant.insert(FileIndexEntry {
                    first: index,
                    last: index,
                });
            }
        }
    }

    fn paths_for<'a>(&'a self, name: &'a str) -> IndexedPaths<'a> {
        IndexedPaths {
            index: self,
            name,
            next: self
                .by_name
                .get(name)
                .map_or(NO_FILE_INDEX, |entry| entry.first),
        }
    }
}

impl Iterator for IndexedPaths<'_> {
    type Item = PathBuf;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == NO_FILE_INDEX {
            return None;
        }
        let file = &self.index.files[self.next as usize];
        self.next = file.next;
        Some(self.index.directories[file.directory as usize].join(self.name))
    }
}

unsafe fn ensure_instance() {
    let __tekai_state_kpathsea: *mut crate::kpathsea::State = unsafe { crate::kpathsea::state() };

    unsafe {
        if (*__tekai_state_kpathsea).kpse_def.is_null() {
            (*__tekai_state_kpathsea).kpse_def = &raw mut (*__tekai_state_kpathsea).kpse_def_inst;
        }
    }
}

fn c_str_to_string(s: const_string) -> Option<String> {
    if s.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}

fn c_filename_to_string(s: const_string) -> Option<String> {
    if s.is_null() {
        return None;
    }
    match unsafe { CStr::from_ptr(s) }.to_str() {
        Ok(name) => Some(name.to_owned()),
        Err(_) => {
            eprintln!("tekai: kpathsea filename search requires valid UTF-8");
            None
        }
    }
}

unsafe fn alloc_bytes(bytes: &[u8]) -> string {
    unsafe {
        let out = xmalloc(bytes.len() + 1) as *mut u8;
        ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
        *out.add(bytes.len()) = 0;
        out as string
    }
}

unsafe fn alloc_string(value: &str) -> string {
    unsafe { alloc_bytes(value.as_bytes()) }
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn format_suffixes(format: c_uint) -> &'static [&'static str] {
    match format {
        KPSE_GF_FORMAT => &[".gf"],
        KPSE_PK_FORMAT | KPSE_ANY_GLYPH_FORMAT => &[".pk", ".gf"],
        KPSE_TFM_FORMAT => &[".tfm"],
        KPSE_AFM_FORMAT => &[".afm"],
        KPSE_ENC_FORMAT => &[".enc"],
        KPSE_SFD_FORMAT => &[".sfd"],
        KPSE_BIB_FORMAT => &[".bib"],
        KPSE_BST_FORMAT => &[".bst"],
        KPSE_FMT_FORMAT => &[".fmt"],
        KPSE_FONTMAP_FORMAT => &[".map"],
        KPSE_TEX_FORMAT => &[".tex", ".sty", ".cls", ".ltx", ".def", ".fd", ".cfg"],
        KPSE_TEXPOOL_FORMAT => &[".pool"],
        KPSE_TYPE1_FORMAT => &[".pfb", ".pfa"],
        KPSE_VF_FORMAT => &[".vf"],
        KPSE_TRUETYPE_FORMAT => &[".ttf", ".ttc"],
        KPSE_OPENTYPE_FORMAT => &[".otf"],
        KPSE_PDFTEX_CONFIG_FORMAT => &[".cfg", ".map"],
        _ => &[],
    }
}

fn with_candidate_names<T>(
    name: &str,
    format: c_uint,
    mut visit: impl FnMut(&str) -> Option<T>,
) -> Option<T> {
    if let Some(found) = visit(name) {
        return Some(found);
    }
    if let Some(extension) = Path::new(name).extension() {
        // A dot can be part of a TeX input basename. For example, lipsum
        // requests "lipsum.ltd" and ships "lipsum.ltd.tex". Keep the exact
        // match above and never add a second suffix to known TeX inputs.
        if format == KPSE_TEX_FORMAT
            && !matches!(
                extension.to_str(),
                Some("tex" | "sty" | "cls" | "fd" | "aux" | "bbl" | "def" | "clo" | "ldf")
            )
        {
            return visit(&format!("{name}.tex"));
        }
        return None;
    }

    let suffixes = format_suffixes(format);
    let max_suffix_len = suffixes
        .iter()
        .map(|suffix| suffix.len())
        .max()
        .unwrap_or(0);
    let mut candidate = String::with_capacity(name.len() + max_suffix_len);
    for suffix in suffixes {
        candidate.clear();
        candidate.push_str(name);
        candidate.push_str(suffix);
        if let Some(found) = visit(&candidate) {
            return Some(found);
        }
    }
    None
}

fn path_is_readable(path: &Path) -> bool {
    crate::working_directory::resolve(path)
        .and_then(std::fs::metadata)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

fn indexed_path_is_readable(path: &Path, cache: &mut HashMap<PathBuf, bool>) -> bool {
    if let Some(readable) = cache.get(path) {
        return *readable;
    }
    let readable = path_is_readable(path);
    cache.insert(path.to_path_buf(), readable);
    readable
}

fn check_direct_path(path: &Path) -> Option<PathBuf> {
    let path = crate::working_directory::resolve(path).ok()?;
    if path_is_readable(&path) {
        return Some(path);
    }
    let root = crate::runtime::installed_bundle_root()?;
    let result = crate::runtime::direct_input(&root, &path);
    require_input(&path.to_string_lossy(), result).then_some(path)
}

pub(crate) fn check_format_path(path: &Path) -> io::Result<Option<PathBuf>> {
    let path = match crate::working_directory::resolve(path) {
        Ok(path) => path,
        Err(_) => return Ok(None),
    };
    if path.extension() == Some(OsStr::new("fmt")) {
        if let Ok(raw) = format_cache::materialize_file(&path, &embedded_engine_cache_root()) {
            if raw != path && crate::invocation_state::is_active() {
                // The immutable raw entry remains readable after a source
                // replacement. During engine entry, keep the original format
                // in the recorder so build-cache freshness follows that
                // source. Stateless lookup utilities have no recorder owner.
                if let Ok(source) = CString::new(path.as_os_str().as_bytes()) {
                    unsafe { crate::openclose::recorder_record_input(source.as_ptr()) };
                }
            }
            return Ok(Some(raw));
        }
    }
    // Cache creation/publication is optional, source validation is not.
    // Exact format requests can have other extensions. The streaming engine
    // reader need not read beyond its last item, so closing it cannot substitute
    // for checking the gzip footer.
    if format_cache::validate_file(&path)? {
        Ok(Some(path))
    } else {
        Ok(None)
    }
}

fn embedded_pdflatex_format(name: &str) -> Option<PathBuf> {
    let basename = Path::new(name).file_name()?.to_str()?;
    if basename != "pdflatex" && basename != "pdflatex.fmt" {
        return None;
    }
    materialize_embedded_pdflatex_format().ok()
}

fn materialize_embedded_pdflatex_format() -> io::Result<PathBuf> {
    format_cache::materialize_embedded(
        crate::embedded::pdflatex_format_bytes(),
        crate::runtime::FORMAT_ID.trim(),
        &embedded_engine_cache_root(),
    )
}

/// Current format materialization cache policy. Invocation environment reads
/// and bundled index ownership follow the same invocation's cache selection.
pub fn engine_cache_root() -> PathBuf {
    crate::runtime::selected_cache_root()
}

fn embedded_engine_cache_root() -> PathBuf {
    let path = engine_cache_root();
    crate::working_directory::resolve(&path).unwrap_or(path)
}

/// Directories whose additions can change the format selected by the engine.
/// Rebuild the policy each time so build-cache validation follows current
/// environment overrides when the engine library is reused in one process.
pub fn format_search_paths() -> Vec<crate::search::SearchPath> {
    build_format_search_dirs()
        .into_iter()
        .map(|path| crate::search::SearchPath {
            // Format lookup joins literal directories rather than interpreting
            // kpathsea's recursive // syntax. Preserve that policy here.
            path: path
                .components()
                .collect::<PathBuf>()
                .to_string_lossy()
                .into_owned(),
            source: "format-search",
            bundled: false,
        })
        .collect()
}

fn build_format_search_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from(".")];
    for key in ["TEKAI_ENGINE_FORMATS", "TEXFORMATS"] {
        if let Some(paths) = crate::environment::var_os(key) {
            for item in std::env::split_paths(&paths) {
                if item.as_os_str().is_empty() {
                    continue;
                }
                dirs.push(item);
            }
        }
    }
    dirs.push(PathBuf::from("formats"));
    dirs.push(PathBuf::from("target/tekai-engine/formats"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            dirs.push(bin_dir.join("../tekai-engine/formats"));
            dirs.push(bin_dir.join("../share/tekai-engine/formats"));
        }
    }
    dirs
}

fn load_index() -> io::Result<FileIndex> {
    let root = crate::runtime::input_root()?;
    let text = std::fs::read_to_string(root.join("ls-R"))?;
    let mut index = FileIndex::default();
    index.reserve_for_database(text.len());
    parse_ls_r_text(&root, &text, &mut index);
    if crate::runtime::is_indexed(&root) {
        index.indexed_root = Some(root);
    }
    Ok(index)
}

fn parse_ls_r_text(root: &Path, text: &str, index: &mut FileIndex) {
    let mut current_dir = Some(index.add_directory(root.to_path_buf()));
    for line in text.lines() {
        if line.is_empty() || line.starts_with('%') {
            continue;
        }
        if let Some(dir) = line.strip_suffix(':') {
            let dir = dir.strip_prefix("./").unwrap_or(dir);
            current_dir = is_runtime_ls_r_dir(dir).then(|| index.add_directory(root.join(dir)));
            continue;
        }
        if let Some(directory) = current_dir {
            index.add_file(line, directory);
        }
    }
}

fn is_runtime_ls_r_dir(dir: &str) -> bool {
    !dir.split('/').any(|part| part == "doc" || part == "source")
}

fn find_in_index(candidate: &str, format: c_uint) -> io::Result<Option<PathBuf>> {
    with_index(|state| {
        if state.index.is_none() {
            state.index = Some(load_index()?);
        }
        let index = state.index.as_ref().unwrap();
        let readable = &mut state.readable;
        let key = basename(candidate);
        let selected = index
            .paths_for(key)
            .filter(|path| candidate == key || path.ends_with(candidate))
            .filter(|path| index_path_is_runtime(path, format))
            .filter(|path| index.indexed_root.is_some() || indexed_path_is_readable(path, readable))
            .min_by_key(|path| index_path_rank(path, format));
        // Resolve precedence before doing I/O. A write or decode failure must
        // not silently select a lower-priority package or look like a miss.
        if let (Some(root), Some(path)) = (&index.indexed_root, &selected) {
            if !indexed_path_is_readable(path, readable) {
                crate::runtime::materialize(root, path)?;
                readable.insert(path.clone(), true);
            }
        }
        Ok(selected)
    })
}

fn index_path_is_runtime(path: &Path, format: c_uint) -> bool {
    if !matches!(
        format,
        KPSE_TEX_FORMAT
            | KPSE_TEXPOOL_FORMAT
            | KPSE_WEB2C_FORMAT
            | KPSE_BIB_FORMAT
            | KPSE_BST_FORMAT
            | KPSE_TFM_FORMAT
            | KPSE_AFM_FORMAT
            | KPSE_ENC_FORMAT
            | KPSE_SFD_FORMAT
            | KPSE_GF_FORMAT
            | KPSE_PK_FORMAT
            | KPSE_ANY_GLYPH_FORMAT
            | KPSE_TYPE1_FORMAT
            | KPSE_VF_FORMAT
            | KPSE_TRUETYPE_FORMAT
            | KPSE_OPENTYPE_FORMAT
            | KPSE_FONTMAP_FORMAT
            | KPSE_PDFTEX_CONFIG_FORMAT
    ) {
        return true;
    }
    let path = path.to_string_lossy();
    !(path.contains("/doc/") || path.contains("/source/"))
}

fn index_path_rank(path: &Path, format: c_uint) -> (u8, u8, usize) {
    let path = path.to_string_lossy();
    let rank = if path.contains("/doc/") || path.contains("/source/") {
        200
    } else {
        match format {
            KPSE_TEX_FORMAT => {
                if path.contains("/tex/latex/") {
                    0
                } else if path.contains("/tex/generic/") {
                    1
                } else if path.contains("/tex/plain/") {
                    2
                } else if path.contains("/tex/") {
                    3
                } else {
                    80
                }
            }
            KPSE_TEXPOOL_FORMAT | KPSE_WEB2C_FORMAT => {
                if path.contains("/web2c/") {
                    0
                } else {
                    80
                }
            }
            KPSE_BIB_FORMAT | KPSE_BST_FORMAT => {
                if path.contains("/bibtex/") {
                    0
                } else {
                    80
                }
            }
            KPSE_TFM_FORMAT
            | KPSE_AFM_FORMAT
            | KPSE_ENC_FORMAT
            | KPSE_SFD_FORMAT
            | KPSE_GF_FORMAT
            | KPSE_PK_FORMAT
            | KPSE_ANY_GLYPH_FORMAT
            | KPSE_TYPE1_FORMAT
            | KPSE_VF_FORMAT
            | KPSE_TRUETYPE_FORMAT
            | KPSE_OPENTYPE_FORMAT => {
                if path.contains("/fonts/") {
                    0
                } else {
                    80
                }
            }
            KPSE_FONTMAP_FORMAT | KPSE_PDFTEX_CONFIG_FORMAT => {
                if path.contains("/fonts/map/") {
                    0
                } else if path.contains("/web2c/") {
                    1
                } else if path.contains("/tex/") {
                    2
                } else {
                    80
                }
            }
            _ => 50,
        }
    };
    (rank, texlive_tree_rank(&path), path.len())
}

fn texlive_tree_rank(path: &str) -> u8 {
    if path.contains("/texmf-config/") {
        0
    } else if path.contains("/texmf-var/") {
        1
    } else if path.contains("/texmf-dist/") {
        2
    } else {
        3
    }
}

fn find_format_path(name: &str) -> io::Result<Option<PathBuf>> {
    let requested = Path::new(name);
    if requested.is_absolute()
        || name.starts_with("./")
        || name.starts_with("../")
        || name.contains('/')
    {
        return with_candidate_names(name, KPSE_FMT_FORMAT, |candidate| {
            check_format_path(Path::new(candidate)).transpose()
        })
        .transpose();
    }

    for dir in build_format_search_dirs() {
        if let Some(found) = with_candidate_names(name, KPSE_FMT_FORMAT, |candidate| {
            check_format_path(&dir.join(candidate)).transpose()
        }) {
            return found.map(Some);
        }
    }
    Ok(embedded_pdflatex_format(name))
}

fn require_input<T>(candidate: &str, result: io::Result<T>) -> T {
    result.unwrap_or_else(|error| {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr().lock(),
            "tekai: cannot load input {candidate:?}: {error}"
        );
        crate::termination::exit(1);
    })
}

fn find_file_path(name: &str, format: c_uint) -> Option<PathBuf> {
    assert_ne!(
        format, KPSE_FMT_FORMAT,
        "format lookup requires typed source errors"
    );
    let requested = Path::new(name);
    if requested.is_absolute() || name.starts_with("./") || name.starts_with("../") {
        return with_candidate_names(name, format, |candidate| {
            check_direct_path(Path::new(candidate))
        });
    }

    let base = crate::working_directory::current().ok()?;
    with_candidate_names(name, format, |candidate| {
        let result = search_input(&base, candidate, format, search_paths(format));
        require_input(candidate, result).map(|found| found.path)
    })
}

fn format_search_variables(format: c_uint) -> &'static [&'static str] {
    match format {
        KPSE_BIB_FORMAT => &["BIBINPUTS"],
        KPSE_BST_FORMAT => &["BSTINPUTS"],
        KPSE_TFM_FORMAT => &["TFMFONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_AFM_FORMAT => &["AFMFONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_ENC_FORMAT => &["ENCFONTS", "TEXINPUTS"],
        KPSE_SFD_FORMAT => &["SFDFONTS", "TEXINPUTS"],
        KPSE_PK_FORMAT | KPSE_ANY_GLYPH_FORMAT => &["PKFONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_GF_FORMAT => &["GFFONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_VF_FORMAT => &["VFFONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_TYPE1_FORMAT => &["T1FONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_TRUETYPE_FORMAT => &["TTFONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_OPENTYPE_FORMAT => &["OPENTYPEFONTS", "TEXFONTS", "TEXINPUTS"],
        KPSE_FONTMAP_FORMAT => &["TEXFONTMAPS", "TEXINPUTS"],
        KPSE_WEB2C_FORMAT | KPSE_PDFTEX_CONFIG_FORMAT => &["WEB2C", "TEXINPUTS"],
        _ => &["TEXINPUTS"],
    }
}

fn search_paths(format: c_uint) -> Vec<crate::search::SearchPath> {
    let subdirs: &[&str] = match format {
        KPSE_BIB_FORMAT => &["bibtex/bib"],
        KPSE_BST_FORMAT => &["bibtex/bst"],
        KPSE_TFM_FORMAT => &["fonts/tfm"],
        KPSE_AFM_FORMAT => &["fonts/afm"],
        KPSE_ENC_FORMAT => &["fonts/enc"],
        KPSE_SFD_FORMAT => &["fonts/sfd"],
        KPSE_VF_FORMAT => &["fonts/vf"],
        KPSE_TYPE1_FORMAT => &["fonts/type1"],
        KPSE_TRUETYPE_FORMAT => &["fonts/truetype"],
        KPSE_OPENTYPE_FORMAT => &["fonts/opentype"],
        KPSE_FONTMAP_FORMAT => &["fonts/map/pdftex", "fonts/map/dvips", "fonts/map"],
        KPSE_PK_FORMAT | KPSE_GF_FORMAT | KPSE_ANY_GLYPH_FORMAT => &["fonts/pk", "fonts/gf"],
        KPSE_WEB2C_FORMAT | KPSE_PDFTEX_CONFIG_FORMAT => &["web2c"],
        _ => &["tex/latex", "tex/generic", "tex"],
    };
    crate::search::paths(format_search_variables(format), subdirs)
}

#[derive(Debug)]
pub struct InputLocation {
    pub path: PathBuf,
    pub source: &'static str,
}

fn search_input(
    base: &Path,
    candidate: &str,
    format: c_uint,
    paths: Vec<crate::search::SearchPath>,
) -> io::Result<Option<InputLocation>> {
    for entry in paths {
        let found = if entry.bundled {
            find_in_index(candidate, format)?
        } else {
            crate::lookup::find_search_path(base, candidate, &entry)
        };
        if let Some(path) = found {
            return Ok(Some(InputLocation {
                path,
                source: entry.source,
            }));
        }
    }
    Ok(None)
}

fn input_format(extension: &str) -> c_uint {
    match extension {
        "bib" => KPSE_BIB_FORMAT,
        "bst" => KPSE_BST_FORMAT,
        "tfm" => KPSE_TFM_FORMAT,
        "afm" => KPSE_AFM_FORMAT,
        "enc" => KPSE_ENC_FORMAT,
        "sfd" => KPSE_SFD_FORMAT,
        "pk" => KPSE_PK_FORMAT,
        "gf" => KPSE_GF_FORMAT,
        "vf" => KPSE_VF_FORMAT,
        "pfb" | "pfa" => KPSE_TYPE1_FORMAT,
        "ttf" | "ttc" => KPSE_TRUETYPE_FORMAT,
        "otf" => KPSE_OPENTYPE_FORMAT,
        "map" => KPSE_FONTMAP_FORMAT,
        _ => KPSE_TEX_FORMAT,
    }
}

pub fn input_search_paths(extension: &str) -> Vec<crate::search::SearchPath> {
    if extension == "ist" {
        crate::search::paths(&["TEXINDEXSTYLE", "INDEXSTYLE"], &["makeindex"])
    } else {
        search_paths(input_format(extension))
    }
}

/// Exact mutable path families used by the engine and scheduler.
///
/// Compiler cache coverage must not infer resolver formats from file suffixes.
/// In particular, WEB2C has a typed route but `cnf` is not a scheduler input
/// suffix. Keep all ABI format slots here so a new typed policy is covered
/// automatically, together with the scheduler's makeindex and format routes.
pub fn cache_dependency_search_paths() -> Vec<crate::search::SearchPath> {
    let mut paths = (0..59).flat_map(search_paths).collect::<Vec<_>>();
    paths.extend(input_search_paths("ist"));
    paths.extend(format_search_paths());
    paths.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.bundled.cmp(&right.bundled))
            .then_with(|| left.source.cmp(right.source))
    });
    paths.dedup_by(|left, right| {
        left.path == right.path && left.bundled == right.bundled && left.source == right.source
    });
    paths
}

/// Resolve a scheduler input using the same search paths as the engine.
/// The caller supplies a base directory, so concurrent builds never chdir.
/// Start a mutable-tree session with `lookup::reset` before a new build.
pub fn resolve_input(
    doc_dir: &Path,
    candidate: &str,
    extension: &str,
) -> io::Result<Option<PathBuf>> {
    Ok(locate_in_session(doc_dir, candidate, extension)?.map(|found| found.path))
}

pub fn locate_input(
    doc_dir: &Path,
    candidate: &str,
    extension: &str,
) -> io::Result<Option<InputLocation>> {
    crate::lookup::reset();
    locate_in_session(doc_dir, candidate, extension)
}

fn locate_in_session(
    doc_dir: &Path,
    candidate: &str,
    extension: &str,
) -> io::Result<Option<InputLocation>> {
    let doc_dir = crate::working_directory::resolve(doc_dir)?;
    let root = crate::runtime::input_root()?;
    let requested = Path::new(candidate);
    if requested.is_absolute() || candidate.starts_with("./") || candidate.starts_with("../") {
        let path = doc_dir.join(requested);
        let found = path.is_file() || crate::runtime::direct_input(&root, &path)?;
        return Ok(found.then_some(InputLocation {
            path,
            source: "direct",
        }));
    }
    search_input(
        &doc_dir,
        candidate,
        input_format(extension),
        input_search_paths(extension),
    )
}

pub(crate) unsafe fn kpse_set_program_name(argv0: const_string, progname: const_string) {
    let __tekai_state_kpathsea: *mut crate::kpathsea::State = unsafe { crate::kpathsea::state() };

    unsafe {
        ensure_instance();
        let invocation = c_str_to_string(argv0).unwrap_or_else(|| "tekai-engine".to_owned());
        let short = basename(&invocation).to_owned();
        let program = c_str_to_string(progname).unwrap_or_else(|| short.clone());
        (*__tekai_state_kpathsea).kpse_def_inst.invocation_name = alloc_string(&short);
        (*__tekai_state_kpathsea)
            .kpse_def_inst
            .invocation_short_name = alloc_string(&short);
        (*__tekai_state_kpathsea).kpse_def_inst.program_name = alloc_string(&program);
    }
}

pub(crate) unsafe fn kpse_reset_program_name(progname: const_string) {
    let __tekai_state_kpathsea: *mut crate::kpathsea::State = unsafe { crate::kpathsea::state() };

    unsafe {
        ensure_instance();
        if let Some(program) = c_str_to_string(progname) {
            (*__tekai_state_kpathsea).kpse_def_inst.program_name = alloc_string(&program);
        }
    }
}

pub(crate) unsafe fn kpse_init_prog(_: const_string, _: c_uint, _: const_string, _: const_string) {
    unsafe {
        ensure_instance();
    }
}

pub(crate) unsafe fn kpse_set_program_enabled(
    fmt: kpse_file_format_type,
    value: c_int,
    level: kpse_src_type,
) {
    let __tekai_state_kpathsea: *mut crate::kpathsea::State = unsafe { crate::kpathsea::state() };

    unsafe {
        ensure_instance();
        if let Some(info) = (*__tekai_state_kpathsea)
            .kpse_def_inst
            .format_info
            .get_mut(fmt as usize)
        {
            info.program_enabled_p = value;
            info.program_enable_level = level;
        }
    }
}

pub(crate) unsafe fn kpse_maketex_option(_: const_string, _: c_int) {}

pub(crate) unsafe fn kpathsea_cnf_line_env_progname(_: kpathsea, line: string) {
    if line.is_null() {
        return;
    }
    let line = unsafe { CStr::from_ptr(line) }.to_bytes();
    let Some(separator) = line.iter().position(|&byte| byte == b'=') else {
        return;
    };
    let key = OsStr::from_bytes(line[..separator].trim_ascii());
    let value = OsStr::from_bytes(line[separator + 1..].trim_ascii());
    if let Err(error) = crate::environment::set_cnf(key, value) {
        crate::environment::report(&error);
    }
}

pub(crate) unsafe fn kpse_var_value(var: const_string) -> string {
    if var.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(var) }.to_bytes();
    let name = OsStr::from_bytes(bytes);
    if let Some(value) =
        crate::environment::var_os(name).or_else(|| crate::environment::cnf_value(name))
    {
        return unsafe { alloc_bytes(value.as_bytes()) };
    }
    let key = String::from_utf8_lossy(bytes);
    let fallback = match key.as_ref() {
        "shell_escape" => Some("f"),
        "shell_escape_commands" => Some(""),
        "file_line_error_style" => Some("f"),
        "parse_first_line" => Some("f"),
        "output_comment" => Some(""),
        "main_memory" => Some("5000000"),
        "extra_mem_top" => Some("0"),
        "extra_mem_bot" => Some("0"),
        "pool_size" => Some("6250000"),
        "string_vacancies" => Some("90000"),
        "pool_free" => Some("47500"),
        "max_strings" => Some("500000"),
        "strings_free" => Some("100"),
        "font_mem_size" => Some("8000000"),
        "font_max" => Some("9000"),
        "trie_size" => Some("1100000"),
        "hyph_size" => Some("8191"),
        "buf_size" => Some("200000"),
        "nest_size" => Some("1000"),
        "max_in_open" => Some("15"),
        "param_size" => Some("20000"),
        "save_size" => Some("200000"),
        "stack_size" => Some("10000"),
        "dvi_buf_size" => Some("16384"),
        "error_line" => Some("79"),
        "half_error_line" => Some("50"),
        "max_print_line" => Some("79"),
        "hash_extra" => Some("600000"),
        "expand_depth" => Some("10000"),
        "pk_dpi" => Some("72"),
        "TEXMFOUTPUT" => None,
        _ => None,
    };
    fallback.map_or(ptr::null_mut(), |value| unsafe { alloc_string(value) })
}

pub(crate) unsafe fn kpse_absolute_p(filename: const_string, relative_ok: c_int) -> c_int {
    if filename.is_null() {
        return FALSE;
    }
    let bytes = unsafe { CStr::from_ptr(filename) }.to_bytes();
    if bytes.starts_with(b"/") || bytes.starts_with(b"~") {
        return TRUE;
    }
    if relative_ok != 0 && (bytes.starts_with(b"./") || bytes.starts_with(b"../")) {
        return TRUE;
    }
    FALSE
}

pub(crate) unsafe fn kpse_in_name_ok(_: const_string) -> c_int {
    TRUE
}

pub(crate) unsafe fn kpse_out_name_ok(_: const_string) -> c_int {
    TRUE
}

pub(crate) unsafe fn kpse_readable_file(name: string) -> string {
    if name.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    if path_is_readable(Path::new(OsStr::from_bytes(bytes))) {
        return unsafe { xstrdup(name as const_string) };
    }
    ptr::null_mut()
}

/// Filename search currently uses UTF-8 search expressions. Invalid UTF-8
/// requests return no match rather than searching a replacement spelling.
/// Direct file/decoder interfaces preserve byte paths independently.
pub(crate) unsafe fn kpse_find_file(
    name: const_string,
    format: kpse_file_format_type,
    _: c_int,
) -> string {
    let Some(name) = c_filename_to_string(name) else {
        return ptr::null_mut();
    };
    let found = if format == KPSE_FMT_FORMAT {
        match find_format_path(&name) {
            Ok(found) => found,
            Err(error) => {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "tekai: cannot read format {name:?}: {error}"
                );
                crate::termination::exit(1);
            }
        }
    } else {
        find_file_path(&name, format)
    };
    match found {
        Some(path) => unsafe { alloc_bytes(path.as_os_str().as_bytes()) },
        None => ptr::null_mut(),
    }
}

/// Glyph filename search has the same UTF-8 request limitation as
/// `kpse_find_file`. A matched filesystem path is returned byte-for-byte.
pub(crate) unsafe fn kpse_find_glyph(
    font_name: const_string,
    dpi: c_uint,
    format: kpse_file_format_type,
    glyph_file: *mut KpseGlyphFileType,
) -> string {
    let Some(name) = c_filename_to_string(font_name) else {
        return ptr::null_mut();
    };
    let candidates = if format == KPSE_GF_FORMAT {
        vec![format!("{name}.{dpi}gf"), format!("{name}.gf")]
    } else {
        vec![format!("{name}.{dpi}pk"), format!("{name}.pk")]
    };
    for candidate in candidates {
        if let Some(path) = find_file_path(&candidate, format) {
            let out = unsafe { alloc_bytes(path.as_os_str().as_bytes()) };
            if !glyph_file.is_null() {
                unsafe {
                    (*glyph_file).name = font_name;
                    (*glyph_file).dpi = dpi;
                    (*glyph_file).format = format;
                    (*glyph_file).source = KPSE_GLYPH_SOURCE_NORMAL;
                }
            }
            return out;
        }
    }
    ptr::null_mut()
}

pub(crate) unsafe fn kpse_bitmap_tolerance(actual: c_double, expected: c_double) -> c_int {
    ((actual - expected).abs() <= 1.0) as c_int
}

pub(crate) unsafe fn kpse_magstep_fix(dpi: c_uint, _: c_uint, _: *mut c_int) -> c_uint {
    dpi
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_utf8_search_requests_do_not_select_replacement_spelling_files() {
        let fixture = std::env::temp_dir().join(format!(
            "tekai-byte-search-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&fixture).unwrap();
        let raw = fixture.join(OsStr::from_bytes(b"input-\xff.tex"));
        let replacement = fixture.join("input-\u{fffd}.tex");
        std::fs::write(&replacement, b"must not select this file").unwrap();
        let request = CString::new(raw.as_os_str().as_bytes()).unwrap();
        assert!(unsafe { kpse_find_file(request.as_ptr(), KPSE_TEX_FORMAT, TRUE) }.is_null());
        let raw_font = fixture.join(OsStr::from_bytes(b"font-\xff"));
        let replacement_font = fixture.join("font-\u{fffd}.72pk");
        std::fs::write(&replacement_font, b"must not select this font").unwrap();
        let request = CString::new(raw_font.as_os_str().as_bytes()).unwrap();
        assert!(
            unsafe { kpse_find_glyph(request.as_ptr(), 72, KPSE_PK_FORMAT, ptr::null_mut()) }
                .is_null()
        );
        assert_eq!(
            std::fs::read(replacement).unwrap(),
            b"must not select this file"
        );
        assert_eq!(
            std::fs::read(replacement_font).unwrap(),
            b"must not select this font"
        );
        assert!(!crate::invocation_state::is_active());
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn relative_direct_input_utilities_use_owned_directory() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let parent = std::env::current_dir().unwrap();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture = std::env::temp_dir().join(format!(
            "tekai-owned-direct-input-{}-{nonce}",
            std::process::id()
        ));
        let cache = fixture.join("cache");
        let bundle = cache.join(format!("texmf-{}", crate::runtime::BUNDLE_ID.trim()));
        std::fs::create_dir_all(bundle.join("texmf-dist")).unwrap();
        std::fs::write(bundle.join(".complete"), crate::runtime::BUNDLE_ID).unwrap();
        std::fs::write(bundle.join("texmf-dist/ls-R"), b"").unwrap();
        std::fs::create_dir(fixture.join("sub")).unwrap();
        let input = fixture.join("unique-é.tex");
        std::fs::write(&input, b"owned input").unwrap();
        let mut directory =
            crate::working_directory::WorkingDirectory::new(Some(fixture.clone())).unwrap();
        let mut environment = crate::environment::EnvironmentSession::new().unwrap();
        crate::environment::EnvironmentSession::scope(environment.as_mut(), || {
            crate::environment::set(OsStr::new("TEKAI_ENGINE_CACHE"), cache.as_os_str()).unwrap();
            crate::environment::set(OsStr::new("TEKAI_TEXMF_MODE"), OsStr::new("bundled")).unwrap();
            directory
                .as_mut()
                .scope(|| {
                    crate::lookup::with_lookup_session(|| {
                        let located = locate_input(Path::new("."), "./unique-é.tex", "tex")
                            .unwrap()
                            .unwrap();
                        assert_eq!(located.source, "direct");
                        assert_eq!(located.path, fixture.join("./unique-é.tex"));
                        let resolved = resolve_input(Path::new("sub"), "../unique-é.tex", "tex")
                            .unwrap()
                            .unwrap();
                        assert_eq!(std::fs::read(resolved).unwrap(), b"owned input");
                        assert_eq!(std::env::current_dir().unwrap(), parent);
                        assert!(!crate::invocation_state::is_active());
                    });
                })
                .unwrap();
        })
        .unwrap();
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn compressed_format_materialization_does_not_require_core_state() {
        use std::io::Write;
        use std::time::{SystemTime, UNIX_EPOCH};

        assert!(!crate::invocation_state::is_active());
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture = std::env::temp_dir().join(format!(
            "tekai-stateless-format-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&fixture).unwrap();
        let source = fixture.join("utility.fmt");
        let cache = fixture.join("cache");
        let bytes = b"stateless compressed format contents";
        let mut encoder = flate2::write::GzEncoder::new(
            std::fs::File::create(&source).unwrap(),
            flate2::Compression::fast(),
        );
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap();

        let mut environment = crate::environment::EnvironmentSession::new().unwrap();
        crate::environment::EnvironmentSession::scope(environment.as_mut(), || {
            crate::environment::set(OsStr::new("TEKAI_ENGINE_CACHE"), cache.as_os_str()).unwrap();
            let materialized = check_format_path(&source).unwrap().unwrap();
            assert_ne!(materialized, source);
            assert!(materialized.starts_with(cache.canonicalize().unwrap()));
            assert_eq!(std::fs::read(&materialized).unwrap(), bytes);
            assert_eq!(check_format_path(&source).unwrap(), Some(materialized));
            assert!(!crate::invocation_state::is_active());
        })
        .unwrap();
        assert!(!crate::invocation_state::is_active());
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn format_materialization_fallback_requires_valid_readable_source() {
        use std::io::Write;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture = std::env::temp_dir().join(format!(
            "tekai-format-fallback-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&fixture).unwrap();
        let source = fixture.join("valid.fmt");
        let raw = fixture.join("raw.fmt");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder
            .write_all(b"validated fallback format contents")
            .unwrap();
        let compressed = encoder.finish().unwrap();
        std::fs::write(&source, &compressed).unwrap();
        std::fs::write(&raw, b"uncompressed fallback format contents").unwrap();
        let alternative_source = fixture.join("valid.fmt.gz");
        let alternative_raw = fixture.join("raw.fmt.gz");
        std::fs::write(&alternative_source, &compressed).unwrap();
        std::fs::write(&alternative_raw, b"uncompressed fallback format contents").unwrap();

        for cache_available in [true, false] {
            let cache = fixture.join(if cache_available {
                "cache"
            } else {
                "blocked-cache"
            });
            if !cache_available {
                std::fs::write(&cache, b"not a directory").unwrap();
                assert!(format_cache::materialize_file(&source, &cache).is_err());
            }
            let mut environment = crate::environment::EnvironmentSession::new().unwrap();
            crate::environment::EnvironmentSession::scope(environment.as_mut(), || {
                crate::environment::set(OsStr::new("TEKAI_ENGINE_CACHE"), cache.as_os_str())
                    .unwrap();
                let located = check_format_path(&source).unwrap().unwrap();
                if cache_available {
                    assert_ne!(located, source);
                    assert_eq!(
                        std::fs::read(located).unwrap(),
                        b"validated fallback format contents"
                    );
                } else {
                    assert_eq!(located, source);
                }
                assert_eq!(check_format_path(&raw).unwrap(), Some(raw.clone()));
                assert_eq!(
                    find_format_path(alternative_source.to_str().unwrap()).unwrap(),
                    Some(alternative_source.clone())
                );
                assert_eq!(
                    check_format_path(&alternative_raw).unwrap(),
                    Some(alternative_raw.clone())
                );

                for extension in ["fmt", "fmt.gz"] {
                    for offset in [8, 4] {
                        let invalid = fixture.join(format!("invalid-footer-{offset}.{extension}"));
                        let mut bytes = compressed.clone();
                        let index = bytes.len() - offset;
                        bytes[index] ^= 1;
                        std::fs::write(&invalid, bytes).unwrap();
                        assert!(find_format_path(invalid.to_str().unwrap()).is_err());
                    }
                    let truncated = fixture.join(format!("truncated.{extension}"));
                    std::fs::write(&truncated, &compressed[..compressed.len() - 3]).unwrap();
                    assert!(find_format_path(truncated.to_str().unwrap()).is_err());
                    let truncated_header = fixture.join(format!("truncated-header.{extension}"));
                    std::fs::write(&truncated_header, &compressed[..2]).unwrap();
                    assert!(find_format_path(truncated_header.to_str().unwrap()).is_err());
                }
                assert!(check_format_path(&fixture.join("missing.fmt"))
                    .unwrap()
                    .is_none());
                let directory = fixture.join("directory.fmt");
                if !directory.exists() {
                    std::fs::create_dir(&directory).unwrap();
                }
                assert!(check_format_path(&directory).unwrap().is_none());
                assert!(!crate::invocation_state::is_active());
            })
            .unwrap();
            if !cache_available {
                assert_eq!(std::fs::read(&cache).unwrap(), b"not a directory");
            }
        }
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn invalid_named_format_stops_before_valid_lower_priority_sources() {
        use std::io::Write;
        let fixture = std::env::temp_dir().join(format!(
            "tekai-format-priority-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let higher = fixture.join("higher");
        let lower = fixture.join("lower");
        std::fs::create_dir_all(&higher).unwrap();
        std::fs::create_dir(&lower).unwrap();
        let blocked_cache = fixture.join("blocked-cache");
        std::fs::write(&blocked_cache, b"not a directory").unwrap();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(b"format contents").unwrap();
        let compressed = encoder.finish().unwrap();
        let mut corrupt = compressed.clone();
        let crc = corrupt.len() - 8;
        corrupt[crc] ^= 1;

        let mut environment = crate::environment::EnvironmentSession::new().unwrap();
        crate::environment::EnvironmentSession::scope(environment.as_mut(), || {
            crate::environment::set(OsStr::new("TEKAI_ENGINE_CACHE"), blocked_cache.as_os_str())
                .unwrap();
            crate::environment::set(OsStr::new("TEKAI_ENGINE_FORMATS"), OsStr::new("")).unwrap();
            crate::environment::set(OsStr::new("TEXFORMATS"), lower.as_os_str()).unwrap();
            let mut directory =
                crate::working_directory::WorkingDirectory::new(Some(higher.clone())).unwrap();
            directory
                .as_mut()
                .scope(|| {
                    for extension in ["fmt", "fmt.gz"] {
                        let name = format!("priority-format.{extension}");
                        let selected = higher.join(&name);
                        let alternate = lower.join(&name);
                        std::fs::write(&selected, &corrupt).unwrap();
                        std::fs::write(&alternate, &compressed).unwrap();
                        assert_eq!(
                            check_format_path(&alternate).unwrap(),
                            Some(alternate.clone())
                        );
                        assert!(find_format_path(&name).is_err());
                        if extension == "fmt" {
                            assert!(find_format_path("priority-format").is_err());
                            let request = CString::new(name.as_bytes()).unwrap();
                            let stopped = crate::termination::catch(|| unsafe {
                                kpse_find_file(request.as_ptr(), KPSE_FMT_FORMAT, TRUE)
                            });
                            if let Ok(pointer) = stopped {
                                unsafe { crate::allocation::free(pointer.cast()) };
                            }
                            assert!(matches!(stopped, Err(crate::EngineCompletion::Errors)));
                        }

                        // A missing or nonregular first candidate may still select
                        // the valid lower path. Cache unavailability is harmless.
                        std::fs::remove_file(&selected).unwrap();
                        assert_eq!(find_format_path(&name).unwrap(), Some(alternate.clone()));
                        std::fs::create_dir(&selected).unwrap();
                        assert_eq!(find_format_path(&name).unwrap(), Some(alternate));
                    }
                })
                .unwrap();
        })
        .unwrap();
        assert_eq!(std::fs::read(blocked_cache).unwrap(), b"not a directory");
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn invocation_indices_follow_current_cache_roots_and_restore_nested_owners() {
        use std::panic::{catch_unwind, AssertUnwindSafe};
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fixture =
            std::env::temp_dir().join(format!("tekai-index-owner-{}-{nonce}", std::process::id()));
        let cache_a = fixture.join("a");
        let cache_b = fixture.join("b");
        let prepare = |cache: &Path| {
            let bundle = cache.join(format!("texmf-{}", crate::runtime::BUNDLE_ID.trim()));
            let root = bundle.join("texmf-dist");
            std::fs::create_dir_all(root.join("tex/latex/test")).unwrap();
            std::fs::write(bundle.join(".complete"), crate::runtime::BUNDLE_ID).unwrap();
            std::fs::write(root.join("ls-R"), "./tex/latex/test:\nsame.sty\n").unwrap();
            std::fs::write(root.join("tex/latex/test/same.sty"), "test").unwrap();
            root.join("tex/latex/test/same.sty").canonicalize().unwrap()
        };
        let same = || find_in_index("same.sty", KPSE_TEX_FORMAT).unwrap();
        let a = prepare(&cache_a);
        let b = prepare(&cache_b);
        let mut environment = crate::environment::EnvironmentSession::new().unwrap();
        crate::environment::EnvironmentSession::scope(environment.as_mut(), || {
            crate::environment::set(OsStr::new("TEKAI_ENGINE_CACHE"), cache_a.as_os_str()).unwrap();
            crate::lookup::with_lookup_policy(Vec::new(), || {
                assert_eq!(same(), Some(a.clone()));
                with_index(|state| assert_eq!(state.readable.len(), 1));
                crate::environment::set(OsStr::new("TEKAI_ENGINE_CACHE"), cache_b.as_os_str())
                    .unwrap();
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    crate::lookup::with_lookup_policy(Vec::new(), || {
                        assert_eq!(same(), Some(b.clone()));
                        assert_eq!(same(), Some(b.clone()));
                        with_index(|state| assert_eq!(state.readable.len(), 1));
                        panic!("partial nested preflight");
                    });
                }));
                assert!(outcome.is_err());
                assert_eq!(same(), Some(a.clone()));
            });
            assert!(ACTIVE_INDEX.with(Cell::get).is_none());
            crate::lookup::with_lookup_policy(Vec::new(), || {
                assert_eq!(same(), Some(b.clone()));
            });
        })
        .unwrap();
        std::fs::remove_dir_all(fixture).unwrap();
    }

    #[test]
    fn magstep_fix_uses_the_callers_unsigned_resolution_and_integer_pointer_types() {
        let fix: unsafe fn(c_uint, c_uint, *mut c_int) -> c_uint = kpse_magstep_fix;
        let _: unsafe fn(c_uint, c_uint, *mut c_int) -> c_uint =
            crate::generated::backend::writet3::kpse_magstep_fix;
        for dpi in [
            0,
            1,
            300,
            c_int::MAX as c_uint,
            c_int::MAX as c_uint + 1,
            c_uint::MAX,
        ] {
            let mut magstep = 17;
            assert_eq!(unsafe { fix(dpi, 300, &mut magstep) }, dpi);
            assert_eq!(magstep, 17);
            assert_eq!(unsafe { fix(dpi, 300, ptr::null_mut()) }, dpi);
        }
    }

    #[test]
    fn cache_dependency_paths_cover_web2c_and_scheduler_routes() {
        let paths = cache_dependency_search_paths();
        for required in search_paths(KPSE_WEB2C_FORMAT)
            .into_iter()
            .chain(search_paths(KPSE_PDFTEX_CONFIG_FORMAT))
            .chain(input_search_paths("ist"))
            .chain(format_search_paths())
        {
            assert!(
                paths
                    .iter()
                    .any(|path| { path.path == required.path && path.bundled == required.bundled }),
                "missing typed dependency route {}",
                required.path
            );
        }
        assert_eq!(
            format_search_variables(KPSE_WEB2C_FORMAT),
            &["WEB2C", "TEXINPUTS"]
        );
    }

    #[test]
    fn compact_file_index_preserves_match_order_and_skips_nonruntime_trees() {
        let root = Path::new("/texlive/texmf-dist");
        let mut index = FileIndex::default();
        parse_ls_r_text(
            root,
            "./tex/latex/first:\nshared.sty\nunique.sty\n\
             ./doc/latex/first:\nmanual.pdf\n\
             ./source/latex/first:\nsource.dtx\n\
             ./tex/latex/second:\nshared.sty\n",
            &mut index,
        );

        assert_eq!(index.by_name.len(), 2);
        assert_eq!(index.files.len(), 3);
        assert_eq!(
            index.paths_for("shared.sty").collect::<Vec<_>>(),
            vec![
                root.join("tex/latex/first/shared.sty"),
                root.join("tex/latex/second/shared.sty"),
            ]
        );
        assert!(index.paths_for("manual.pdf").next().is_none());
        assert!(index.paths_for("source.dtx").next().is_none());
    }

    #[test]
    fn embedded_pdflatex_format_is_gzip_data() {
        use sha2::Digest;
        let bytes = crate::embedded::pdflatex_format_bytes();
        assert_eq!(&bytes[..2], &[0x1f, 0x8b]);
        assert!(bytes.len() > 1_000_000);
        let source_id = sha2::Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(source_id, crate::runtime::FORMAT_ID.trim());
    }
}

pub(crate) struct State {
    pub(crate) kpathsea_version_string: *const c_char,
    pub(crate) kpse_def_inst: kpathsea_instance,
    pub(crate) kpse_def: kpathsea,
}

#[inline(always)]
fn __tekai_require_copy<T: Copy>() {}

pub(crate) struct StateInitialization {
    destination: *mut State,
    initialized: [bool; 3],
}
#[inline]
unsafe fn drop_initialized<T>(pointer: *mut T) {
    if core::mem::needs_drop::<T>() {
        unsafe { core::ptr::drop_in_place(pointer) };
    }
}

impl Drop for StateInitialization {
    fn drop(&mut self) {
        unsafe {
            if self.initialized[2] {
                drop_initialized(core::ptr::addr_of_mut!((*self.destination).kpse_def));
            }
            if self.initialized[1] {
                drop_initialized(core::ptr::addr_of_mut!((*self.destination).kpse_def_inst));
            }
            if self.initialized[0] {
                drop_initialized(core::ptr::addr_of_mut!(
                    (*self.destination).kpathsea_version_string
                ));
            }
        }
    }
}
impl StateInitialization {
    pub(crate) unsafe fn begin(destination: *mut State) -> Self {
        Self {
            destination,
            initialized: [false; 3],
        }
    }
    pub(crate) fn disarm(&mut self) {
        self.initialized.fill(false);
    }
    pub(crate) unsafe fn initialize_fields(
        &mut self,
        invocation: *const crate::invocation_state::Storage,
    ) {
        let destination = self.destination;
        let _ = invocation;
        const {
            assert!(core::mem::size_of::<*const c_char>() <= 16 * 1024);
        }
        core::ptr::addr_of_mut!((*destination).kpathsea_version_string)
            .write(b"kpathsea version 6.4.3/dev\0" as *const u8 as *const c_char);
        self.initialized[0] = true;
        const {
            assert!(core::mem::size_of::<kpathsea_instance>() <= 16 * 1024);
        }
        core::ptr::addr_of_mut!((*destination).kpse_def_inst).write(kpathsea_instance {
            record_input: None as p_record_input,
            record_output: None as p_record_output,
            cnf_hash: ZERO_HASH,
            doing_cnf_init: 0,
            db: ZERO_HASH,
            alias_db: ZERO_HASH,
            db_dir_list: ZERO_STR_LIST,
            debug: 0,
            link_table: ZERO_HASH,
            the_cache: ptr::null_mut::<cache_entry>(),
            cache_length: 0,
            map: ZERO_HASH,
            map_path: ptr::null(),
            debug_hash_lookup_int: 0,
            elt: ptr::null_mut(),
            elt_alloc: 0,
            path: ptr::null(),
            followup_search: 0,
            log_file: ptr::null_mut::<FILE>(),
            log_opened: 0,
            invocation_name: ptr::null_mut(),
            invocation_short_name: ptr::null_mut(),
            program_name: ptr::null_mut(),
            ll_verbose: 0,
            fallback_font: ptr::null(),
            fallback_resolutions_string: ptr::null(),
            fallback_resolutions: ptr::null_mut(),
            format_info: [ZERO_FORMAT_INFO; 59],
            make_tex_discard_errors: 0,
            missfont: ptr::null_mut::<FILE>(),
            expansions: ptr::null_mut::<expansion_type>(),
            expansion_len: 0,
            saved_env: ptr::null_mut(),
            saved_count: 0,
        });
        self.initialized[1] = true;
        const {
            assert!(core::mem::size_of::<kpathsea>() <= 16 * 1024);
        }
        core::ptr::addr_of_mut!((*destination).kpse_def).write(ptr::null_mut());
        self.initialized[2] = true;
    }
    pub(crate) unsafe fn initialize_fixups(
        &mut self,
        invocation: *const crate::invocation_state::Storage,
    ) {
        let destination = self.destination;
        let _ = invocation;
    }
}
pub(crate) unsafe fn state() -> *mut State {
    core::cell::UnsafeCell::raw_get(core::ptr::addr_of!(
        (*crate::invocation_state::current()).kpathsea
    ))
}
#[cfg(test)]
pub(crate) unsafe fn check_state_construction(phase: u8) {
    let invocation = crate::invocation_state::current();
    let destination = state();
    assert!(!destination.is_null());
    let _ = (invocation, phase);
}
