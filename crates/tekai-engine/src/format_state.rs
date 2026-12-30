//! What a format file cannot hold.
//!
//! pdfTeX was built to dump a macro package, so its format omits most of the
//! state behind the PDF being written: `\pdfcatalog` entries, font map lines,
//! objects already in the output file and more. A document preamble does set
//! these. Dumping it anyway loses them without an error, in pdfTeX as well.
//!
//! A host that precompiles a preamble names a report file. The engine then
//! records each thing the format would lose, followed by [`COMPLETE`], and the
//! host uses only a format whose report is complete and otherwise empty.

use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::core_types::{Halfword, MemoryWord};
use crate::generated::pdftexextra::State;

const REPORT_ENV: &str = "TEKAI_ENGINE_FORMAT_REPORT";
const JOB_NAME_ENV: &str = "TEKAI_ENGINE_FORMAT_JOBNAME";
/// Last line of a report whose format was examined to the end.
pub const COMPLETE: &str = "complete";

/// Whatsit subtypes, as `pdf_colorstack_node` and `write_node` in pdftex.web.
const WHATSIT_NODE: i16 = 8;
const WRITE_NODE: i16 = 1;
const COLORSTACK_NODE: i16 = 40;
const COLORSTACK_PUSH: Halfword = 1;
/// `head_tab` lists that a format does restore: objects, forms and images.
const RESTORED_OBJECT_LISTS: std::ops::RangeInclusive<usize> = 7..=9;
/// Pool number of "pdftexspace", the font name set before any preamble runs.
const DEFAULT_SPACE_FONT_NAME: i32 = 1948;
const CLOSED: u8 = 2;

/// Record that the format being made would lose something. Does nothing unless
/// a host asked, so ordinary runs and kernel formats are unaffected.
pub(crate) fn note(lost: &str) {
    let Some(path) = crate::environment::var_os(REPORT_ENV) else {
        return;
    };
    let written = crate::working_directory::resolve(Path::new(&path)).and_then(|path| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(format!("{lost}\n").as_bytes())
    });
    // An incomplete report must not pass for an empty one.
    if let Err(error) = written {
        eprintln!("tekai: cannot write the format report: {error}");
        crate::stdio::exit(1);
    }
}

/// `\jobname` as the document will see it, while its preamble is compiled
/// under the cache's own file name.
pub(crate) fn document_job_name() -> Option<Vec<u8>> {
    crate::environment::var_os(JOB_NAME_ENV)
        .filter(|name| !name.is_empty())
        .map(|name| quoted_if_spaced(name.as_bytes()))
}

/// TeX Live's spelling of a job name, as `normalize_quotes` writes it.
fn quoted_if_spaced(name: &[u8]) -> Vec<u8> {
    let bare = name.iter().copied().filter(|&byte| byte != b'"');
    if name.contains(&b' ') {
        std::iter::once(b'"').chain(bare).chain([b'"']).collect()
    } else {
        bare.collect()
    }
}

/// Examine the state behind a dump that is about to be written.
pub(crate) unsafe fn report_before_dump() {
    if crate::environment::var_os(REPORT_ENV).is_none() {
        return;
    }
    unsafe {
        let tex = &*crate::generated::pdftexextra::state();
        for (tokens, lost) in [
            (tex.pdfinfotoks, r"\pdfinfo"),
            (tex.pdfcatalogtoks, r"\pdfcatalog"),
            (tex.pdfnamestoks, r"\pdfnames"),
            (tex.pdftrailertoks, r"\pdftrailer"),
            (tex.pdftraileridtoks, r"\pdftrailerid"),
        ] {
            if tokens != NULL {
                note(lost);
            }
        }
        if tex.pdfspacefontname != DEFAULT_SPACE_FONT_NAME {
            note(r"\pdfspacefont");
        }
        if objects_are_lost(tex) {
            note("PDF objects written before the document starts");
        }
        if fonts_are_lost(tex) {
            note("pdfTeX font settings");
        }
        if tex.readopen[..16].iter().any(|&state| state != CLOSED)
            || tex.writeopen[..16].iter().any(|&open| open != 0)
        {
            note("open files");
        }
    }
    note(COMPLETE);
}

/// TeX is about to end, or to dump, with material still waiting for a page. It
/// makes room by letting the output routine have it, and a preamble's output
/// routine discards it. In a normal run it lands on the first page.
pub(crate) unsafe fn note_page_material() {
    if crate::environment::var_os(REPORT_ENV).is_none() {
        return;
    }
    unsafe {
        let tex = &*crate::generated::pdftexextra::state();
        let page_head = tex.memtop as Halfword - 2;
        if !(material_is_redundant(tex, page_head)
            && material_is_redundant(tex, tex.curlist.headfield))
        {
            note("page material before the document starts");
        }
    }
}

const NULL: Halfword = -268_435_455;

unsafe fn objects_are_lost(tex: &State) -> bool {
    let written = |object: i32| unsafe { (*tex.objtab.offset(object as isize)).int2 } > -1;
    tex.pdffirstoutline != 0
        || tex.pdfdestnamesptr != 0
        || (1..tex.headtab.len())
            .filter(|list| !RESTORED_OBJECT_LISTS.contains(list))
            .any(|list| tex.headtab[list] != 0)
        || (1..=tex.sysobjptr).any(written)
}

unsafe fn fonts_are_lost(tex: &State) -> bool {
    (1..=tex.fontptr as isize).any(|font| unsafe {
        *tex.pdffonttype.offset(font) != 0
            || *tex.pdffontattr.offset(font) != EMPTY_STRING
            || *tex.pdffontnobuiltintounicode.offset(font) != 0
            || *tex.pdffontautoexpand.offset(font) != 0
            || *tex.pdffontblink.offset(font) != 0
            || *tex.pdffontelink.offset(font) != 0
            || [
                tex.pdffontstretch,
                tex.pdffontshrink,
                tex.pdffontstep,
                tex.pdffontexpandratio,
                tex.pdffontlpbase,
                tex.pdffontrpbase,
                tex.pdffontefbase,
                tex.pdffontknbsbase,
                tex.pdffontstbsbase,
                tex.pdffontshbsbase,
                tex.pdffontknbcbase,
                tex.pdffontknacbase,
            ]
            .iter()
            .any(|setting| *setting.offset(font) != 0)
    })
}

const EMPTY_STRING: i32 = 345;

/// Whether losing this list changes nothing in the document. Two nodes that
/// common packages leave behind qualify: a `\write` with no text, and selecting
/// black, which is what every page starts with.
unsafe fn material_is_redundant(tex: &State, head: Halfword) -> bool {
    let word =
        |pointer: Halfword| -> &MemoryWord { unsafe { &*tex.zmem.offset(pointer as isize) } };
    let link = |pointer: Halfword| unsafe { word(pointer).hh.v.RH };
    let info = |pointer: Halfword| unsafe { word(pointer).hh.v.LH };
    let mut node = link(head);
    while node != NULL {
        let kind = unsafe { word(node).hh.u };
        let redundant = kind.B0 == WHATSIT_NODE
            && match kind.B1 {
                WRITE_NODE => link(link(node + 1)) == NULL,
                COLORSTACK_NODE => {
                    link(node + 1) == 0
                        && info(node + 1) == COLORSTACK_PUSH
                        && token_characters(link(link(node + 2)), &link, &info) == b"0 g 0 G"
                }
                _ => false,
            };
        if !redundant {
            return false;
        }
        node = link(node);
    }
    true
}

fn token_characters(
    mut token: Halfword,
    link: &impl Fn(Halfword) -> Halfword,
    info: &impl Fn(Halfword) -> Halfword,
) -> Vec<u8> {
    let mut characters = Vec::new();
    while token != NULL {
        characters.push((info(token) & 0xff) as u8);
        token = link(token);
    }
    characters
}

#[cfg(test)]
mod tests {
    use super::quoted_if_spaced;

    #[test]
    fn job_names_are_spelled_as_tex_live_spells_them() {
        assert_eq!(quoted_if_spaced(b"main"), b"main");
        assert_eq!(quoted_if_spaced(b"my paper"), b"\"my paper\"");
        assert_eq!(quoted_if_spaced(b"\"my paper\""), b"\"my paper\"");
        assert_eq!(quoted_if_spaced(b"\"main\""), b"main");
    }
}
