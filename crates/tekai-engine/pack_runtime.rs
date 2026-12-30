//! Convert each pinned USTAR stream to independently seekable gzip members.
//! The unpacked tar stream, including headers, padding and end markers, stays
//! byte-identical. Only the small directory at the end is specific to Tekai.
use flate2::{bufread::GzDecoder, write::GzEncoder, Compression};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Component, Path};

fn word(n: u64) -> [u8; 4] {
    u32::try_from(n)
        .expect("runtime pack exceeds 4 GiB")
        .to_le_bytes()
}

pub fn pack(source: &Path, target: &Path) -> io::Result<()> {
    // Both packs ship inside the executable, including for launches that
    // never touch TeX. Spend more time compressing them for distribution.
    // Cargo sets PROFILE for the target even when build.rs is unoptimized.
    let compression = if std::env::var("PROFILE").as_deref() == Ok("release") {
        Compression::default()
    } else {
        Compression::fast()
    };
    let input = GzDecoder::new(BufReader::new(File::open(source)?));
    let mut input = BufReader::with_capacity(128 * 1024, input);
    let mut output = BufWriter::with_capacity(128 * 1024, File::create(target)?);
    let mut rows = Vec::new();
    loop {
        let mut header = [0u8; 512];
        input.read_exact(&mut header)?;
        let start = output.stream_position()?;
        let mut gzip = GzEncoder::new(&mut output, compression);
        gzip.write_all(&header)?;
        if header == [0; 512] {
            // Read to EOF also checks the original gzip checksum and length.
            io::copy(&mut input, &mut gzip)?;
            gzip.finish()?;
            break;
        }
        let entry = tar::Header::from_byte_slice(&header);
        let path = entry.path()?;
        if !entry.entry_type().is_file()
            || path
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(io::Error::other("unexpected runtime tar member"));
        }
        let size = entry.size()?.div_ceil(512) * 512;
        if io::copy(&mut input.by_ref().take(size), &mut gzip)? != size {
            return Err(io::Error::other("truncated runtime tar member"));
        }
        gzip.finish()?;
        rows.push((path.into_owned(), start, output.stream_position()?));
    }
    rows.sort_unstable_by(|a, b| a.0.as_os_str().cmp(b.0.as_os_str()));
    assert!(rows.windows(2).all(|pair| pair[0].0 != pair[1].0));
    let end = output.stream_position()?;
    let mut offset = end;
    for (path, _, _) in &rows {
        output.write_all(path.as_os_str().as_encoded_bytes())?;
    }
    // Sorted 16-byte records contain absolute name and member byte ranges.
    for (path, start, stop) in &rows {
        output.write_all(&word(offset))?;
        offset += path.as_os_str().len() as u64;
        output.write_all(&word(offset))?;
        output.write_all(&word(*start))?;
        output.write_all(&word(*stop))?;
    }
    output.write_all(&word(end))?;
    output.write_all(&word(rows.len() as u64))?;
    output.flush()
}
