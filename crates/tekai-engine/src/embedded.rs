//! Keep large immutable assets in object data, not Rust compiler metadata.
//! The assembler supplies read-only symbols and each asset's actual byte length.

include!(concat!(env!("OUT_DIR"), "/embedded_data.rs"));

use std::cmp::Ordering;
use std::path::Path;

/// Each pack contains a complete concatenated gzip stream, names, then
/// fixed-size directory records and a two-word footer. See pack_runtime.rs.
/// The index is part of the binary. No offsets come from the disk cache.
pub(super) struct Pack<'a> {
    bytes: &'a [u8],
    records: &'a [u8],
    pub tar_gz: &'a [u8],
}

fn word(bytes: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

impl<'a> Pack<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let footer = bytes.len() - 8;
        let count = word(bytes, footer + 4);
        Self {
            bytes,
            records: &bytes[footer - 16 * count..footer],
            tar_gz: &bytes[..word(bytes, footer)],
        }
    }

    pub fn member(&self, path: &Path) -> Option<&'a [u8]> {
        let key = path.as_os_str().as_encoded_bytes();
        let mut lo = 0;
        let mut hi = self.records.len() / 16;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let row = &self.records[mid * 16..];
            let name = &self.bytes[word(row, 0)..word(row, 4)];
            match name.cmp(key) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return self.tar_gz.get(word(row, 8)..word(row, 12)),
            }
        }
        None
    }
}

pub(super) fn packs() -> [Pack<'static>; 2] {
    [Pack::new(texmf_bytes()), Pack::new(font_outlines_bytes())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::bufread::{GzDecoder, MultiGzDecoder};
    use std::io::{BufReader, Read};

    #[test]
    fn embedded_bytes_match_checked_in_assets() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(
            pdflatex_format_bytes(),
            std::fs::read(root.join("formats/pdflatex.fmt")).unwrap()
        );
        for (pack, file) in packs().into_iter().zip(["texmf", "font-outlines"]) {
            let path = root.join(format!("runtime/{file}.tar.gz"));
            let mut original = GzDecoder::new(BufReader::new(std::fs::File::open(path).unwrap()));
            let mut embedded = MultiGzDecoder::new(pack.tar_gz);
            let mut expected = [0; 16384];
            let mut actual = [0; 16384];
            loop {
                let n = original.read(&mut expected).unwrap();
                if n == 0 {
                    break;
                }
                embedded.read_exact(&mut actual[..n]).unwrap();
                assert!(actual[..n] == expected[..n], "changed tar data in {file}");
            }
            assert_eq!(embedded.read(&mut actual).unwrap(), 0);
            assert!(pack.member(Path::new("not/a/member")).is_none());
            for row in pack.records.chunks_exact(16) {
                let name = &pack.bytes[word(row, 0)..word(row, 4)];
                let path = Path::new(std::str::from_utf8(name).unwrap());
                let member = pack.member(path).unwrap();
                assert_eq!(member.as_ptr(), pack.tar_gz[word(row, 8)..].as_ptr());
                assert_eq!(member.len(), word(row, 12) - word(row, 8));
            }
        }
    }
}
