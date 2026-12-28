//! Owned mutation of the Type1 backend's 256-slot built-in encoding.
//!
//! Slot copies share immutable names. Replacing a slot releases its old owner,
//! including when the new name is `.notdef`. Intervals snapshot source owners
//! before replacing any target, so self-copy and overlapping copies preserve
//! the original source values.
//!
//! The font descriptor owns the exported names until every font dictionary
//! sharing it has written its ToUnicode map. The invocation arena covers
//! early exits. A Rust-owned CString or Rc never enters `allocation::free`.
//! https://www.adobe.com/jp/print/postscript/pdfs/PLRM.pdf

#![warn(clippy::all)]

use crate::allocation;
use crate::backend_grammar::{encoding_assignment, encoding_copy, encoding_interval};
use crate::backend_parse::{checked_span, FieldError};
use std::ffi::{c_char, CStr, CString};
use std::mem::{self, size_of};
use std::ptr::{self, NonNull};
use std::rc::Rc;

pub(crate) const SLOTS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EncodingError {
    Index,
    Interval,
    InteriorNul,
    Allocation,
}

impl EncodingError {
    pub(crate) fn message(self) -> &'static CStr {
        match self {
            Self::Index => c"invalid pfb, encoding index out of range",
            Self::Interval => c"invalid pfb, encoding interval out of range",
            Self::InteriorNul => c"invalid pfb, encoding name contains an embedded NUL",
            Self::Allocation => c"invalid pfb, cannot allocate encoding names",
        }
    }
}

fn slot(index: i32) -> Result<usize, EncodingError> {
    usize::try_from(index)
        .ok()
        .filter(|&index| index < SLOTS)
        .ok_or(EncodingError::Index)
}

fn field<T>(result: Result<T, FieldError>) -> Result<Option<T>, &'static CStr> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(FieldError::NoMatch) => Ok(None),
        Err(FieldError::Overflow) => Err(c"invalid pfb, integer field out of range"),
    }
}

fn after<'a>(
    line: &'a [u8],
    suffix: &[u8],
    missing: &'static CStr,
) -> Result<&'a [u8], &'static CStr> {
    let at = memchr::memmem::find(line, suffix).ok_or(missing)?;
    Ok(&line[at + suffix.len()..])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LiteralError {
    UnterminatedLine,
    MultipleLines,
    UnexpectedToken,
    InvalidClosing,
}

impl LiteralError {
    pub(crate) fn message(self) -> &'static CStr {
        match self {
            Self::UnterminatedLine => c"invalid pfb, unterminated encoding line",
            Self::MultipleLines => c"invalid pfb, invalid encoding physical-line span",
            Self::UnexpectedToken | Self::InvalidClosing => {
                c"invalid pfb, a name or `] def' or `] readonly def' expected"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LiteralStep<'a> {
    Name(&'a [u8]),
    NextLine,
    End,
}

fn literal_whitespace(byte: u8) -> bool {
    // PLRM 3.2 explicitly includes NUL, but not vertical tab. A NUL in the
    // initialized span is whitespace, not a terminator or a name character.
    matches!(byte, 0 | b'\t' | b'\n' | 12 | b'\r' | b' ')
}

fn literal_regular(byte: u8) -> bool {
    !literal_whitespace(byte)
        && !matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

/// Borrow tokens from one exact, initialized, normalized physical-line span.
/// The initial span begins after `[`. Later spans start at the next line's
/// first byte. The line reader's trailing C NUL must not be included.
///
/// Newline terminates a name and completes the physical line. Missing or
/// interior newlines are errors, so an incomplete fragment is never extended
/// by scanning unwritten capacity or fetching another line. Name lengths are
/// bounded only by the supplied line, not by the dup-assignment word width.
///
/// This recognizes the backend's literal vector, not general PostScript array
/// programs. The supported closing operators remain `] def` and `] readonly
/// def` on the same physical line. Their trailing input is left unexamined,
/// as it is by the existing backend. Comments end at newline or form feed.
pub(crate) struct LiteralLine<'a> {
    bytes: &'a [u8],
    at: usize,
    finished: bool,
    #[cfg(test)]
    inspections: usize,
}

impl<'a> LiteralLine<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Result<Self, LiteralError> {
        let Some(body) = bytes.strip_suffix(b"\n") else {
            return Err(LiteralError::UnterminatedLine);
        };
        if body.contains(&b'\n') {
            return Err(LiteralError::MultipleLines);
        }
        Ok(Self {
            bytes,
            at: 0,
            finished: false,
            #[cfg(test)]
            inspections: bytes.len(),
        })
    }

    fn current(&mut self) -> Option<u8> {
        let byte = self.bytes.get(self.at).copied();
        #[cfg(test)]
        if byte.is_some() {
            self.inspections += 1;
        }
        byte
    }

    fn skip_horizontal_whitespace(&mut self) {
        while self
            .current()
            .is_some_and(|byte| byte != b'\n' && literal_whitespace(byte))
        {
            self.at += 1;
        }
    }

    fn skip_comments_and_whitespace(&mut self) {
        loop {
            self.skip_horizontal_whitespace();
            if self.current() != Some(b'%') {
                return;
            }
            self.at += 1;
            while self
                .current()
                .is_some_and(|byte| byte != b'\n' && byte != 12)
            {
                self.at += 1;
            }
        }
    }

    fn regular_word(&mut self) -> &'a [u8] {
        let start = self.at;
        while self.current().is_some_and(literal_regular) {
            self.at += 1;
        }
        &self.bytes[start..self.at]
    }

    /// Every name borrows the original initialized span. Assign it to the
    /// encoding before asking the translated reader to replace its line buffer.
    /// A completed line yields NextLine or End once, followed by None.
    pub(crate) fn next_step(&mut self) -> Result<Option<LiteralStep<'a>>, LiteralError> {
        if self.finished {
            return Ok(None);
        }
        self.skip_comments_and_whitespace();
        match self.current() {
            Some(b'/') => {
                self.at += 1;
                Ok(Some(LiteralStep::Name(self.regular_word())))
            }
            Some(b'\n') => {
                self.at += 1;
                self.finished = true;
                Ok(Some(LiteralStep::NextLine))
            }
            Some(b']') => {
                self.at += 1;
                self.skip_horizontal_whitespace();
                let mut word = self.regular_word();
                if word == b"readonly" {
                    self.skip_horizontal_whitespace();
                    word = self.regular_word();
                }
                if word != b"def" {
                    self.finished = true;
                    return Err(LiteralError::InvalidClosing);
                }
                self.finished = true;
                Ok(Some(LiteralStep::End))
            }
            None => {
                self.finished = true;
                Err(LiteralError::UnterminatedLine)
            }
            Some(_) => {
                self.finished = true;
                Err(LiteralError::UnexpectedToken)
            }
        }
    }
}

/// None denotes the shared `.notdef` value, rather than a borrowed raw pointer.
/// This owner has no dependency on translated font descriptor layouts.
/// At rest, at most 256 name buffers are retained. Assignment may temporarily
/// retain one additional replacement buffer. Copies and interval snapshots
/// retain references only, without duplicating character bytes. Equal names
/// assigned independently to different slots need not share an allocation.
/// No fixed total character-byte limit is imposed by the slot count.
#[derive(Debug)]
pub(crate) struct Type1Encoding {
    names: [Option<Rc<CString>>; SLOTS],
}

impl Default for Type1Encoding {
    fn default() -> Self {
        Self {
            names: std::array::from_fn(|_| None),
        }
    }
}

impl Type1Encoding {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Consume the initialized part of a literal vector on this line. Names
    /// must be owned before the reader reuses or grows its buffer.
    pub(crate) fn literal_line(
        &mut self,
        bytes: &[u8],
        next: &mut i32,
    ) -> Result<bool, &'static CStr> {
        let mut line = LiteralLine::new(bytes).map_err(LiteralError::message)?;
        while let Some(step) = line.next_step().map_err(LiteralError::message)? {
            match step {
                LiteralStep::Name(name) => {
                    if *next == SLOTS as i32 {
                        return Err(c"encoding vector contains more than 256 names");
                    }
                    self.assign(*next, name).map_err(EncodingError::message)?;
                    *next += 1;
                }
                LiteralStep::NextLine => break,
                LiteralStep::End => return Ok(true),
            }
        }
        Ok(false)
    }

    /// Apply the supported dup operations, leaving the usual array initializer
    /// alone (all slots already start as .notdef). Keep the backend's bounded
    /// word and numeric grammars, but never advance outside the current line.
    pub(crate) fn program_line(&mut self, bytes: &[u8]) -> Result<bool, &'static CStr> {
        let line = bytes
            .strip_suffix(b"\n")
            .ok_or(c"invalid pfb, unterminated encoding line")?;
        let mut rest = line.split(|&b| b == b'%').next().unwrap_or_default();
        loop {
            rest = rest.trim_ascii_start();
            if rest.is_empty() {
                return Ok(false);
            }
            if rest.trim_ascii_end() == b"def" {
                return Ok(true);
            }
            if let Some(op) =
                field(encoding_assignment(rest))?.filter(|op| op.name.starts_with(b"/"))
            {
                rest = after(rest, b" put", c"invalid pfb, no put found in dup")?;
                self.assign(op.index, &op.name[1..])
                    .map_err(EncodingError::message)?;
            } else if let Some(op) = field(encoding_copy(rest))? {
                rest = after(
                    rest,
                    b" get put",
                    c"invalid pfb, no get put found in dup dup",
                )?;
                self.copy(op.source, op.target)
                    .map_err(EncodingError::message)?;
            } else if let Some(op) = field(encoding_interval(rest))? {
                rest = after(
                    rest,
                    b" putinterval",
                    c"invalid pfb, no putinterval found in dup dup",
                )?;
                self.copy_interval(op.source, op.count, op.target)
                    .map_err(EncodingError::message)?;
            } else {
                let end = rest
                    .iter()
                    .position(u8::is_ascii_whitespace)
                    .unwrap_or(rest.len());
                rest = &rest[end..];
            }
        }
    }

    pub(crate) fn name(&self, code: u8) -> &CStr {
        self.names[usize::from(code)]
            .as_ref()
            .map_or(c".notdef", |name| name.as_c_str())
    }

    /// Assign the bare name after its leading slash has been removed. Empty
    /// names and non-UTF-8 bytes retain the old storage behavior. The caller's
    /// parser owns field-width and token rules, so this owner adds no name cap.
    /// A rejected index, embedded NUL or failed byte reservation changes no slot.
    pub(crate) fn assign(&mut self, index: i32, name: &[u8]) -> Result<(), EncodingError> {
        let index = slot(index)?;
        if name == b".notdef" {
            self.names[index] = None;
            return Ok(());
        }
        if self.names[index]
            .as_ref()
            .is_some_and(|current| current.as_bytes() == name)
        {
            return Ok(());
        }
        if name.contains(&0) {
            return Err(EncodingError::InteriorNul);
        }
        let capacity = name.len().checked_add(1).ok_or(EncodingError::Allocation)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| EncodingError::Allocation)?;
        bytes.extend_from_slice(name);
        let owned = CString::new(bytes).map_err(|_| EncodingError::InteriorNul)?;
        // Rc allocation follows Rust's usual allocation-failure policy. Byte
        // reservation and the legacy export below report recoverable failures.
        self.names[index] = Some(Rc::new(owned));
        Ok(())
    }

    /// Clone the source owner before replacing the target. Both indices are
    /// checked first. A self-copy keeps the same allocation and `.notdef`
    /// copies clear a previously named target.
    pub(crate) fn copy(&mut self, source: i32, target: i32) -> Result<(), EncodingError> {
        let source = slot(source)?;
        let target = slot(target)?;
        let name = self.names[source].clone();
        self.names[target] = name;
        Ok(())
    }

    /// Check both complete ranges before mutation and snapshot at most 256
    /// references. Empty intervals may start one past the final slot. A full
    /// 256-element interval is valid when both starts are zero.
    pub(crate) fn copy_interval(
        &mut self,
        source: i32,
        count: i32,
        target: i32,
    ) -> Result<(), EncodingError> {
        let source = checked_span(i64::from(source), i64::from(count), SLOTS)
            .ok_or(EncodingError::Interval)?;
        let target = checked_span(i64::from(target), i64::from(count), SLOTS)
            .ok_or(EncodingError::Interval)?;
        if source.is_empty() || source == target {
            return Ok(());
        }
        let mut snapshot: [Option<Rc<CString>>; SLOTS] = std::array::from_fn(|_| None);
        let count = source.len();
        for (saved, name) in snapshot[..count].iter_mut().zip(&self.names[source]) {
            *saved = name.clone();
        }
        for (name, saved) in self.names[target].iter_mut().zip(&mut snapshot[..count]) {
            *name = saved.take();
        }
        Ok(())
    }

    /// Copy final values into the translated Rust allocator. Each named slot
    /// receives an independent allocation, even when its Rust owner is shared,
    /// so legacy destruction can release slots separately without aliasing.
    /// The returned guard releases partial output after an allocation failure.
    ///
    /// # Safety
    /// `notdef` must point to the backend's unowned, NUL-terminated `.notdef`
    /// sentinel. It must remain valid until the exported table is released,
    /// including after ownership is transferred with `into_raw`.
    pub(crate) unsafe fn export_legacy(
        &self,
        notdef: *mut c_char,
    ) -> Result<LegacyEncoding, EncodingError> {
        let bytes = SLOTS * size_of::<*mut c_char>();
        let table = NonNull::new(unsafe { allocation::malloc(bytes) }.cast::<*mut c_char>())
            .ok_or(EncodingError::Allocation)?;
        for index in 0..SLOTS {
            unsafe { table.as_ptr().add(index).write(notdef) };
        }
        let output = LegacyEncoding { table, notdef };
        for (index, name) in self.names.iter().enumerate() {
            let Some(name) = name else {
                continue;
            };
            let bytes = name.as_bytes_with_nul();
            let owned = NonNull::new(unsafe { allocation::malloc(bytes.len()) }.cast::<c_char>())
                .ok_or(EncodingError::Allocation)?;
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), owned.as_ptr().cast::<u8>(), bytes.len());
                output.table.as_ptr().add(index).write(owned.as_ptr());
            }
        }
        Ok(output)
    }
}

/// Own a fully initialized legacy pointer table until an explicit handoff.
/// Its storage belongs to `allocation`, never to CString or Rc.
#[derive(Debug)]
pub(crate) struct LegacyEncoding {
    table: NonNull<*mut c_char>,
    notdef: *mut c_char,
}

impl LegacyEncoding {
    pub(crate) fn as_ptr(&self) -> *const *mut c_char {
        self.table.as_ptr().cast_const()
    }

    /// Transfer the table and all named-slot allocations to existing backend
    /// ownership. The names remain live independently of Type1Encoding.
    /// The descriptor retains them through later ToUnicode generation.
    pub(crate) fn into_raw(self) -> *mut *mut c_char {
        let table = self.table.as_ptr();
        mem::forget(self);
        table
    }

    /// Reclaim a previously transferred table after its last consumer.
    /// A null table has no ownership to reclaim.
    ///
    /// # Safety
    /// A non-null `table` must be a live, fully initialized 256-slot allocation
    /// returned by `into_raw`, with its ownership transferred exactly once.
    /// Every slot must still hold `notdef` or its own distinct live allocation
    /// from `allocation`. No external references may outlive this owner, and
    /// `notdef` must be the same unowned sentinel used during export.
    pub(crate) unsafe fn from_raw(table: *mut *mut c_char, notdef: *mut c_char) -> Option<Self> {
        NonNull::new(table).map(|table| Self { table, notdef })
    }
}

impl Drop for LegacyEncoding {
    fn drop(&mut self) {
        unsafe {
            for index in 0..SLOTS {
                let name = *self.table.as_ptr().add(index);
                if name != self.notdef {
                    allocation::free(name.cast());
                }
            }
            allocation::free(self.table.as_ptr().cast());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn bytes(encoding: &Type1Encoding, code: u8) -> &[u8] {
        encoding.name(code).to_bytes()
    }

    fn abc() -> Type1Encoding {
        let mut encoding = Type1Encoding::new();
        for (index, name) in [b"A".as_slice(), b"B", b"C"].into_iter().enumerate() {
            encoding.assign(index as i32, name).unwrap();
        }
        encoding
    }

    #[test]
    fn program_checks_ranges_and_suffixes_before_changing_a_slot() {
        let mut names = abc();
        for (line, expected) in [
            (
                b"dup 256 /bad put\n".as_slice(),
                EncodingError::Index.message(),
            ),
            (
                b"dup dup -1 exch 1 get put\n",
                EncodingError::Index.message(),
            ),
            (
                b"dup dup 0 exch 256 get put\n",
                EncodingError::Index.message(),
            ),
            (
                b"dup dup 1 256 getinterval 0 exch putinterval\n",
                EncodingError::Interval.message(),
            ),
            (
                b"dup dup 0 -1 getinterval 1 exch putinterval\n",
                EncodingError::Interval.message(),
            ),
            (b"dup 0 /bad % put\n", c"invalid pfb, no put found in dup"),
            (
                b"dup dup 1 exch 0\n",
                c"invalid pfb, no get put found in dup dup",
            ),
            (
                b"dup dup 0 1 getinterval 1 exch\n",
                c"invalid pfb, no putinterval found in dup dup",
            ),
            (
                b"dup 2147483648 /bad put\n",
                c"invalid pfb, integer field out of range",
            ),
        ] {
            assert_eq!(names.program_line(line), Err(expected));
        }
        assert!(!names
            .program_line(b"dup dup 0 256 getinterval 0 exch putinterval\n")
            .unwrap());
        assert!(names
            .program_line(b"dup dup 256 0 getinterval 256 exch putinterval readonly def % done\n")
            .unwrap());
        assert_eq!(
            [bytes(&names, 0), bytes(&names, 1), bytes(&names, 2)],
            [b"A", b"B", b"C"]
        );
    }

    #[test]
    fn literal_limit_is_shared_across_lines_including_notdef() {
        let mut names = Type1Encoding::new();
        let mut next = 0;
        let line = format!("{}\n", "/.notdef".repeat(255));
        assert!(!names.literal_line(line.as_bytes(), &mut next).unwrap());
        assert_eq!(
            names.literal_line(b"/Z/extra] def\n", &mut next),
            Err(c"encoding vector contains more than 256 names")
        );
        assert_eq!(names.name(255), c"Z");
        assert_eq!(next, 256);
    }

    #[test]
    fn literal_tokens_borrow_long_names_and_preserve_empty_and_non_utf8_names() {
        let long = vec![0xff; 65536];
        let mut input = Vec::new();
        input.push(b'/');
        input.extend_from_slice(&long);
        input.extend_from_slice(b" / /A/B/.notdef] readonly def\n");
        let mut line = LiteralLine::new(&input).unwrap();
        let Some(LiteralStep::Name(name)) = line.next_step().unwrap() else {
            panic!("expected the long borrowed name");
        };
        assert_eq!(name, long);
        assert_eq!(name.as_ptr(), unsafe { input.as_ptr().add(1) });
        for expected in [b"".as_slice(), b"A", b"B", b".notdef"] {
            assert_eq!(line.next_step().unwrap(), Some(LiteralStep::Name(expected)));
        }
        assert_eq!(line.next_step().unwrap(), Some(LiteralStep::End));
        assert_eq!(line.next_step().unwrap(), None);
        assert!(line.inspections <= 6 * input.len() + 32);
    }

    #[test]
    fn literal_nul_is_whitespace_and_comments_end_at_physical_line_or_form_feed() {
        let input = b"\0 /Alpha\0/Beta% /ignored\0[()]\x0c/Gamma\x0b\n";
        let mut line = LiteralLine::new(input).unwrap();
        for expected in [b"Alpha".as_slice(), b"Beta", b"Gamma\x0b"] {
            assert_eq!(line.next_step().unwrap(), Some(LiteralStep::Name(expected)));
        }
        assert_eq!(line.next_step().unwrap(), Some(LiteralStep::NextLine));
        assert_eq!(line.next_step().unwrap(), None);
        let mut comment = LiteralLine::new(b"% /ignored /ignored ] def\n").unwrap();
        assert_eq!(comment.next_step().unwrap(), Some(LiteralStep::NextLine));
    }

    #[test]
    fn literal_names_end_at_every_postscript_delimiter() {
        for delimiter in b"()<>[]{}%/" {
            let input = [b'/', b'A', *delimiter, b'\n'];
            let mut line = LiteralLine::new(&input).unwrap();
            assert_eq!(line.next_step().unwrap(), Some(LiteralStep::Name(b"A")));
            match delimiter {
                b'%' => assert_eq!(line.next_step().unwrap(), Some(LiteralStep::NextLine)),
                b'/' => assert_eq!(line.next_step().unwrap(), Some(LiteralStep::Name(b""))),
                b']' => assert_eq!(line.next_step(), Err(LiteralError::InvalidClosing)),
                _ => assert_eq!(line.next_step(), Err(LiteralError::UnexpectedToken)),
            }
        }
    }

    #[test]
    fn literal_line_and_closing_errors_are_bounded_and_do_not_join_tokens() {
        for bytes in [b"".as_slice(), b"/Name", b"/Name] def", b"% comment"] {
            assert!(matches!(
                LiteralLine::new(bytes),
                Err(LiteralError::UnterminatedLine)
            ));
        }
        assert!(matches!(
            LiteralLine::new(b"/One\n/Two\n"),
            Err(LiteralError::MultipleLines)
        ));
        for bytes in [
            b"]\n".as_slice(),
            b"] readonly\n",
            b"] defsuffix\n",
            b"] readonlydef\n",
            b"] %comment\n",
        ] {
            let mut line = LiteralLine::new(bytes).unwrap();
            assert_eq!(line.next_step(), Err(LiteralError::InvalidClosing));
            assert_eq!(line.next_step().unwrap(), None);
        }
        for bytes in [b"]def\n".as_slice(), b"] \t\0readonly\x0c def /trailing\n"] {
            let mut line = LiteralLine::new(bytes).unwrap();
            assert_eq!(line.next_step().unwrap(), Some(LiteralStep::End));
            assert_eq!(line.next_step().unwrap(), None);
        }
        let mut complete_name = LiteralLine::new(b"/Name\n").unwrap();
        assert_eq!(
            complete_name.next_step().unwrap(),
            Some(LiteralStep::Name(b"Name"))
        );
        assert_eq!(
            complete_name.next_step().unwrap(),
            Some(LiteralStep::NextLine)
        );
    }

    #[test]
    fn full_literal_vector_has_linear_token_work_without_an_intermediate_word_buffer() {
        let mut input = Vec::new();
        for code in 0..SLOTS {
            input.push(b'/');
            input.extend(std::iter::repeat_n(b'A' + (code % 26) as u8, 4096));
            input.push(b' ');
        }
        input.extend_from_slice(b"] def\n");
        let mut line = LiteralLine::new(&input).unwrap();
        let mut encoding = Type1Encoding::new();
        for code in 0..SLOTS {
            let Some(LiteralStep::Name(name)) = line.next_step().unwrap() else {
                panic!("expected the next vector name");
            };
            assert_eq!(name.len(), 4096);
            encoding.assign(code as i32, name).unwrap();
        }
        assert_eq!(line.next_step().unwrap(), Some(LiteralStep::End));
        assert!(line.inspections <= 6 * input.len() + 32);
        for code in 0..SLOTS {
            assert_eq!(
                encoding.name(code as u8).to_bytes(),
                &input[code * 4098 + 1..code * 4098 + 4097]
            );
        }
    }

    #[test]
    fn self_copy_and_repeated_identical_assignment_keep_the_same_owner() {
        let mut encoding = Type1Encoding::new();
        encoding.assign(7, b"Alpha").unwrap();
        let before = Rc::as_ptr(encoding.names[7].as_ref().unwrap());
        encoding.copy(7, 7).unwrap();
        encoding.assign(7, b"Alpha").unwrap();
        assert_eq!(bytes(&encoding, 7), b"Alpha");
        assert_eq!(Rc::as_ptr(encoding.names[7].as_ref().unwrap()), before);
        assert_eq!(Rc::strong_count(encoding.names[7].as_ref().unwrap()), 1);
    }

    #[test]
    fn replacements_and_notdef_copies_release_unreferenced_names() {
        let mut encoding = Type1Encoding::new();
        for operation in 0..4096 {
            encoding
                .assign(4, operation.to_string().as_bytes())
                .unwrap();
            let old = Rc::downgrade(encoding.names[4].as_ref().unwrap());
            encoding.assign(4, b"replacement").unwrap();
            assert!(old.upgrade().is_none());
        }
        let old = Rc::downgrade(encoding.names[4].as_ref().unwrap());
        encoding.assign(4, b".notdef").unwrap();
        assert!(old.upgrade().is_none());
        assert_eq!(bytes(&encoding, 4), b".notdef");
        encoding.assign(4, b"Named").unwrap();
        let old = Rc::downgrade(encoding.names[4].as_ref().unwrap());
        encoding.copy(5, 4).unwrap();
        assert!(old.upgrade().is_none());
        assert_eq!(bytes(&encoding, 4), b".notdef");
    }

    #[test]
    fn every_slot_can_share_one_long_name_without_duplicate_character_storage() {
        let mut encoding = Type1Encoding::new();
        let name = vec![0xff; 4096];
        encoding.assign(0, &name).unwrap();
        for index in 1..SLOTS {
            encoding.copy(0, index as i32).unwrap();
        }
        let shared = encoding.names[0].as_ref().unwrap();
        assert_eq!(Rc::strong_count(shared), SLOTS);
        assert!(encoding
            .names
            .iter()
            .all(|slot| { Rc::ptr_eq(shared, slot.as_ref().unwrap()) }));
        let weak = Rc::downgrade(shared);
        encoding.copy_interval(0, 255, 1).unwrap();
        assert_eq!(Rc::strong_count(encoding.names[0].as_ref().unwrap()), SLOTS);
        for index in 0..SLOTS {
            encoding.assign(index as i32, b".notdef").unwrap();
            assert_eq!(weak.strong_count(), SLOTS - index - 1);
        }
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn intervals_keep_original_values_in_both_overlap_directions() {
        let mut right = abc();
        right.copy_interval(0, 2, 1).unwrap();
        assert_eq!(
            [bytes(&right, 0), bytes(&right, 1), bytes(&right, 2)],
            [b"A", b"A", b"B"]
        );
        let mut left = abc();
        left.copy_interval(1, 2, 0).unwrap();
        assert_eq!(
            [bytes(&left, 0), bytes(&left, 1), bytes(&left, 2)],
            [b"B", b"C", b"C"]
        );
        let before = Rc::as_ptr(left.names[0].as_ref().unwrap());
        left.copy_interval(0, 256, 0).unwrap();
        assert_eq!(Rc::as_ptr(left.names[0].as_ref().unwrap()), before);
        left.copy_interval(256, 0, 256).unwrap();
    }

    #[test]
    fn invalid_mutations_leave_all_existing_values_unchanged() {
        let mut encoding = abc();
        for index in [-1, 256, i32::MIN, i32::MAX] {
            assert_eq!(encoding.assign(index, b"New"), Err(EncodingError::Index));
            assert_eq!(encoding.copy(index, 0), Err(EncodingError::Index));
            assert_eq!(encoding.copy(0, index), Err(EncodingError::Index));
        }
        assert_eq!(
            encoding.assign(0, b"New\0name"),
            Err(EncodingError::InteriorNul)
        );
        for (source, count, target) in [
            (255, 2, 0),
            (0, 2, 255),
            (-1, 1, 0),
            (0, -1, 0),
            (0, 1, -1),
            (0, 257, 0),
            (257, 0, 0),
            (0, 0, 257),
        ] {
            assert_eq!(
                encoding.copy_interval(source, count, target),
                Err(EncodingError::Interval)
            );
        }
        assert_eq!(
            [
                bytes(&encoding, 0),
                bytes(&encoding, 1),
                bytes(&encoding, 2)
            ],
            [b"A", b"B", b"C"]
        );
        encoding.assign(3, b"").unwrap();
        assert_eq!(bytes(&encoding, 3), b"");
    }

    #[test]
    fn legacy_export_outlives_rust_names_and_uses_independent_slot_allocations() {
        let notdef = c".notdef".as_ptr().cast_mut();
        let raw = {
            let mut encoding = Type1Encoding::new();
            encoding.assign(0, b"Alpha").unwrap();
            encoding.copy(0, 1).unwrap();
            encoding.assign(2, b"").unwrap();
            // The static sentinel outlives the exported table and every slot.
            unsafe { encoding.export_legacy(notdef) }
                .unwrap()
                .into_raw()
        };
        // Ownership transfers exactly once, after the simulated descriptor's
        // last consumer. Rust name storage has already been dropped above.
        let exported = unsafe { LegacyEncoding::from_raw(raw, notdef) }.unwrap();
        unsafe {
            assert_eq!(CStr::from_ptr(*exported.as_ptr()).to_bytes(), b"Alpha");
            assert_eq!(
                CStr::from_ptr(*exported.as_ptr().add(1)).to_bytes(),
                b"Alpha"
            );
            assert_ne!(*exported.as_ptr(), *exported.as_ptr().add(1));
            assert_eq!(CStr::from_ptr(*exported.as_ptr().add(2)).to_bytes(), b"");
            assert_ne!(*exported.as_ptr().add(2), notdef);
            assert_eq!(*exported.as_ptr().add(3), notdef);
        }
        assert!(unsafe { LegacyEncoding::from_raw(ptr::null_mut(), notdef) }.is_none());
    }

    fn model_slot(index: i32) -> Option<usize> {
        (0..256).contains(&index).then_some(index as usize)
    }

    fn model_interval(source: i32, count: i32, target: i32) -> Option<(usize, usize, usize)> {
        if source < 0 || count < 0 || target < 0 || source > 256 || target > 256 {
            return None;
        }
        if count > 256 - source || count > 256 - target {
            return None;
        }
        Some((source as usize, count as usize, target as usize))
    }

    fn name_strategy() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            Just(b".notdef".to_vec()),
            prop::collection::vec(1_u8..=255, 0..80)
        ]
    }

    fn literal_name_strategy() -> impl Strategy<Value = Vec<u8>> {
        // Rejecting delimiters per byte exhausts proptest's rejection budget
        // on full vectors. Sample the allowed alphabet directly.
        let alphabet: Vec<_> = (0..=255).filter(|&byte| literal_regular(byte)).collect();
        prop::collection::vec(prop::sample::select(alphabet), 0..128)
    }

    proptest! {
        #[test]
        fn borrowed_literal_tokens_match_generated_names_without_width_truncation(
            names in prop::collection::vec(literal_name_strategy(), 0..=SLOTS),
            separators in prop::collection::vec(0_u8..4, SLOTS),
            readonly in any::<bool>(),
        ) {
            let mut input = Vec::new();
            for (index, name) in names.iter().enumerate() {
                input.push(b'/');
                input.extend_from_slice(name);
                input.extend_from_slice(match separators[index] {
                    0 => b" ".as_slice(),
                    1 => b"\0\t",
                    2 => b"% ignored /not-a-name\x0c",
                    _ => b"\x0c\r ",
                });
            }
            input.extend_from_slice(if readonly { b"] readonly def\n".as_slice() } else { b"] def\n" });
            let mut line = LiteralLine::new(&input).unwrap();
            for expected in &names {
                let actual = line.next_step().unwrap();
                prop_assert_eq!(actual, Some(LiteralStep::Name(expected)));
            }
            prop_assert_eq!(line.next_step().unwrap(), Some(LiteralStep::End));
            prop_assert_eq!(line.next_step().unwrap(), None);
            prop_assert!(line.inspections <= 6 * input.len() + 32);
        }

        #[test]
        fn arbitrary_initialized_literal_spans_never_walk_capacity_or_repeat_tokens(
            mut input in prop::collection::vec(any::<u8>(), 0..4096),
        ) {
            input.push(b'\n');
            let Ok(mut line) = LiteralLine::new(&input) else {
                prop_assert!(input[..input.len() - 1].contains(&b'\n'));
                return Ok(());
            };
            loop {
                let before = line.at;
                match line.next_step() {
                    Ok(Some(LiteralStep::Name(name))) => {
                        prop_assert!(line.at > before);
                        prop_assert!(name.iter().copied().all(literal_regular));
                        prop_assert!(name.as_ptr().addr() >= input.as_ptr().addr());
                        prop_assert!(name.as_ptr().addr() + name.len() <= input.as_ptr().addr() + input.len());
                    }
                    Ok(Some(LiteralStep::End | LiteralStep::NextLine)) | Err(_) => {
                        prop_assert!(line.finished);
                    }
                    Ok(None) => break,
                }
                prop_assert!(line.at <= input.len());
            }
            prop_assert!(line.inspections <= 6 * input.len() + 32);
        }

        #[test]
        fn mutation_sequences_match_independent_value_snapshots(
            operations in prop::collection::vec((0_u8..3, any::<u16>(), any::<u16>(), any::<u16>(), name_strategy()), 0..64),
        ) {
            let mut encoding = Type1Encoding::new();
            let mut model: [Vec<u8>; SLOTS] = std::array::from_fn(|_| b".notdef".to_vec());
            for (operation, source, target, count, name) in operations {
                let source = i32::from(source % 258) - 1;
                let target = i32::from(target % 258) - 1;
                let count = i32::from(count % 259) - 1;
                let (actual, expected) = match operation {
                    0 => {
                        let expected = if let Some(index) = model_slot(source) {
                            model[index] = name.clone();
                            Ok(())
                        } else { Err(EncodingError::Index) };
                        (encoding.assign(source, &name), expected)
                    }
                    1 => {
                        let expected = if let (Some(source), Some(target)) = (model_slot(source), model_slot(target)) {
                            model[target] = model[source].clone();
                            Ok(())
                        } else { Err(EncodingError::Index) };
                        (encoding.copy(source, target), expected)
                    }
                    _ => {
                        let expected = if let Some((source, count, target)) = model_interval(source, count, target) {
                            let snapshot = model[source..source + count].to_vec();
                            model[target..target + count].clone_from_slice(&snapshot);
                            Ok(())
                        } else { Err(EncodingError::Interval) };
                        (encoding.copy_interval(source, count, target), expected)
                    }
                };
                prop_assert_eq!(actual, expected);
                for (index, expected) in model.iter().enumerate() {
                    prop_assert_eq!(encoding.name(index as u8).to_bytes(), expected);
                }
            }
        }

        #[test]
        fn legacy_handoff_preserves_every_final_value_after_owner_drop(
            assignments in prop::collection::vec((any::<u8>(), name_strategy()), 0..64),
        ) {
            let notdef = c".notdef".as_ptr().cast_mut();
            let mut expected: [Vec<u8>; SLOTS] = std::array::from_fn(|_| b".notdef".to_vec());
            let raw = {
                let mut encoding = Type1Encoding::new();
                for (code, name) in assignments {
                    encoding.assign(i32::from(code), &name).unwrap();
                    expected[usize::from(code)] = name;
                }
                // The static sentinel remains valid through reclamation below.
                unsafe { encoding.export_legacy(notdef) }.unwrap().into_raw()
            };
            // The table came from this exact export and has no other owner.
            let exported = unsafe { LegacyEncoding::from_raw(raw, notdef) }.unwrap();
            for (index, expected) in expected.iter().enumerate() {
                let name = unsafe { *exported.as_ptr().add(index) };
                prop_assert_eq!(unsafe { CStr::from_ptr(name) }.to_bytes(), expected);
                prop_assert_eq!(name == notdef, expected == b".notdef");
            }
        }
    }
}
