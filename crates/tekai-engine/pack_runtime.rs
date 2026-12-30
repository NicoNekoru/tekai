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
    // Adjacent small inputs often share most of their contents (font
    // metrics, encodings, language definitions). Share one deflate window
    // without making a lookup decode an unbounded run of unrelated files.
    const BLOCK_LIMIT: u64 = 64 * 1024;
    let mut header = [0u8; 512];
    input.read_exact(&mut header)?;
    while header != [0; 512] {
        let start = output.stream_position()?;
        let mut gzip = GzEncoder::new(&mut output, compression);
        let first = rows.len();
        let mut total = 0;
        while header != [0; 512] {
            let entry = tar::Header::from_byte_slice(&header);
            let path = entry.path()?.into_owned();
            if !entry.entry_type().is_file()
                || path
                    .components()
                    .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(io::Error::other("unexpected runtime tar member"));
            }
            let size = entry.size()?.div_ceil(512) * 512;
            // install_index unpacks whole members. Keep the database and
            // all top-level manifests and notices in individual members.
            let shared = path.starts_with("texmf-dist") && path != Path::new("texmf-dist/ls-R");
            if total != 0 && (!shared || total + 512 + size > BLOCK_LIMIT) {
                break;
            }
            gzip.write_all(&header)?;
            if io::copy(&mut input.by_ref().take(size), &mut gzip)? != size {
                return Err(io::Error::other("truncated runtime tar member"));
            }
            rows.push((path, start, 0));
            total += 512 + size;
            input.read_exact(&mut header)?;
            if !shared || total >= BLOCK_LIMIT {
                break;
            }
        }
        gzip.finish()?;
        let stop = output.stream_position()?;
        for row in &mut rows[first..] {
            row.2 = stop;
        }
    }
    // Preserve the end markers and check the original gzip checksum.
    let mut tail = GzEncoder::new(&mut output, compression);
    tail.write_all(&header)?;
    io::copy(&mut input, &mut tail)?;
    tail.finish()?;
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
