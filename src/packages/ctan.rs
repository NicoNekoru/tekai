//! Fetch only TeX Live runtime containers, using the same CTAN mirror and
//! checksum scheme as tools/bundle_tex_runtime.py. Never run installer code.
use super::{package_extension, safe_name};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use lzma_rust2::XzReader;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MIRROR: &str = "https://ctan.math.illinois.edu/systems/texlive/tlnet";
const MAX_ARCHIVE: u64 = 64 << 20;
const MAX_UNPACKED: u64 = 256 << 20;
const INDEX_TTL: Duration = Duration::from_secs(24 * 60 * 60);

pub(super) struct Repository {
    network_env: Vec<(&'static str, OsString)>,
}

impl Repository {
    pub(super) fn new() -> Self {
        let network_env = [
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
            "CURL_CA_BUNDLE",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ]
        .into_iter()
        .filter_map(|key| std::env::var_os(key).map(|value| (key, value)))
        .collect();
        Self { network_env }
    }

    fn download(&self, path: &str, destination: &Path, limit: u64) -> Result<File> {
        let mut file = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(destination)?;
        // Use macOS's HTTPS client without a shell, PATH search, user curlrc,
        // or the project's [build.env]. Keep the normal cancellation policy.
        let status = crate::process_runner::status(
            Command::new("/usr/bin/curl")
                .env_clear()
                .envs(self.network_env.iter().map(|(key, value)| (key, value)))
                .args([
                    "-q",
                    "--fail",
                    "--silent",
                    "--show-error",
                    "--proto",
                    "=https",
                    "--connect-timeout",
                    "10",
                    "--max-time",
                    "90",
                    "--max-filesize",
                ])
                .arg(limit.to_string())
                .arg(format!("{MIRROR}/{path}"))
                .stdin(Stdio::null())
                .stdout(file.try_clone()?),
        )
        .context("could not start /usr/bin/curl to download from CTAN")?;
        ensure!(
            status.success(),
            "CTAN download failed for {path} ({status})"
        );
        ensure!(file.metadata()?.len() <= limit, "CTAN download too large");
        file.rewind()?;
        Ok(file)
    }

    fn index(&self, cache: &Path, stage: &Path) -> Result<Vec<Package>> {
        if let Ok(file) = File::open(cache)
            && file
                .metadata()?
                .modified()?
                .elapsed()
                .is_ok_and(|age| age < INDEX_TTL)
            && let Ok(index) =
                serde_json::from_reader(BufReader::new(GzDecoder::new(file).take(16 << 20)))
        {
            return Ok(index);
        }
        eprintln!("Fetching CTAN package index…");
        let db = self.download("tlpkg/texlive.tlpdb.xz", &stage.join("db.xz"), 8 << 20)?;
        let mut input = decode(db).take(MAX_ARCHIVE);
        let index = parse_index(BufReader::new(&mut input))?;
        ensure!(input.limit() > 0, "CTAN index too large");
        let temp = stage.join("index.gz");
        let mut gzip = GzEncoder::new(File::create_new(&temp)?, Compression::default());
        gzip.write_all(&serde_json::to_vec(&index)?)?;
        gzip.finish()?;
        fs::rename(temp, cache)?;
        Ok(index)
    }

    pub(super) fn install(&self, root: &Path, name: &str) -> Result<()> {
        let parent = root.parent().context("invalid package directory")?;
        fs::create_dir_all(parent)?;
        // Staging and metadata stay outside the recursive search tree.
        let stage = Staging::new(parent)?;
        let cache = parent.join("ctan-index-v1.json.gz");
        let index = self.index(&cache, &stage.0)?;
        let package = owner(&index, name)?;
        let destination = root.join(format!("ctan-{}", package.name));
        ensure!(
            !destination.try_exists()?,
            "{} already exists but {name} was not found; inspect it with tekai locate",
            destination.display()
        );
        let archive = format!("archive/{}.r{}.tar.xz", package.name, package.revision);
        eprintln!("Downloading {} for {name}…", package.name);
        let mut file = self.download(&archive, &stage.0.join("runtime.tar.xz"), MAX_ARCHIVE)?;
        verify(&mut file, &package.checksum)?;
        let tree = stage.0.join("tree");
        fs::create_dir(&tree)?;
        unpack(decode(file), &tree, name)?;
        fs::create_dir_all(root)?;
        fs::rename(&tree, &destination)
            .with_context(|| format!("cannot publish {}", destination.display()))?;
        eprintln!("Installed {} in {}", package.name, destination.display());
        Ok(())
    }
}

struct Staging(PathBuf);

impl Staging {
    fn new(parent: &Path) -> Result<Self> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = parent.join(format!(".install-{}-{nonce}", std::process::id()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn decode(file: File) -> impl Read {
    XzReader::new_mem_limit(BufReader::new(file), false, 80 * 1024)
}

#[derive(Default, Serialize, Deserialize)]
struct Package {
    name: String,
    revision: u64,
    checksum: String,
    files: Vec<String>,
}

fn parse_index(db: impl BufRead) -> Result<Vec<Package>> {
    let mut index = Vec::new();
    let mut package = Package::default();
    let mut runtime = false;
    for line in db.lines().chain(std::iter::once(Ok(String::new()))) {
        let line = line?;
        if line.is_empty() {
            if !package.files.is_empty() && !package.checksum.is_empty() {
                index.push(package);
            }
            package = Package::default();
            runtime = false;
        } else if let Some(path) = line.strip_prefix(' ') {
            if runtime
                && (path.starts_with("RELOC/tex/") || path.starts_with("texmf-dist/tex/"))
                && let Some(name) = path.rsplit('/').next()
                && package_extension(name).is_some()
            {
                package.files.push(name.to_owned());
            }
        } else {
            runtime = line.starts_with("runfiles ");
            if let Some(name) = line.strip_prefix("name ") {
                package.name = name.to_owned();
            } else if let Some(revision) = line.strip_prefix("revision ") {
                package.revision = revision.parse()?;
            } else if let Some(checksum) = line.strip_prefix("containerchecksum ") {
                package.checksum = checksum.to_owned();
            }
        }
    }
    ensure!(!index.is_empty(), "CTAN returned no usable packages");
    Ok(index)
}

fn owner<'a>(index: &'a [Package], name: &str) -> Result<&'a Package> {
    let mut matches = index
        .iter()
        .filter(|p| p.files.iter().any(|file| file == name));
    let package = matches.next().with_context(|| {
        format!("no TeX Live runtime package provides {name}; try tekai install --local PATH")
    })?;
    if matches.next().is_some() {
        bail!("multiple TeX Live packages provide {name}; supply a local file instead");
    }
    ensure!(
        safe_name(&package.name) && package.revision > 0,
        "invalid CTAN package record"
    );
    Ok(package)
}

fn verify(file: &mut File, checksum: &str) -> Result<()> {
    let mut hash = Sha512::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let mut actual = String::with_capacity(128);
    for byte in hash.finalize() {
        write!(actual, "{byte:02x}")?;
    }
    ensure!(actual == checksum, "CTAN runtime SHA-512 checksum mismatch");
    file.rewind()?;
    Ok(())
}

fn unpack(reader: impl Read, tree: &Path, name: &str) -> Result<()> {
    let mut input = BufReader::with_capacity(64 * 1024, reader).take(MAX_UNPACKED);
    let mut archive = tar::Archive::new(&mut input);
    let mut found = false;
    for (count, entry) in archive.entries()?.enumerate() {
        ensure!(count < 20_000, "too many files in CTAN archive");
        let mut entry = entry?;
        let path = entry.path()?;
        ensure!(
            path.components().all(|c| matches!(c, Component::Normal(_))),
            "unsafe CTAN archive path"
        );
        if entry.header().entry_type().is_dir() {
            continue;
        }
        ensure!(
            entry.header().entry_type().is_file(),
            "unsupported CTAN archive entry"
        );
        let path = path
            .strip_prefix("texmf-dist")
            .or_else(|_| path.strip_prefix("RELOC"))
            .unwrap_or(&path);
        if !["tex", "fonts", "bibtex", "makeindex"]
            .iter()
            .any(|dir| path.starts_with(dir))
        {
            continue;
        }
        let target = tree.join(path);
        found |= path.starts_with("tex") && path.file_name().is_some_and(|file| file == name);
        fs::create_dir_all(target.parent().unwrap())?;
        let mut output = File::create_new(target)?;
        let size = io::copy(&mut entry, &mut output)?;
        ensure!(size == entry.size(), "truncated CTAN archive entry");
    }
    // Tar can stop before the decoder has validated the XZ footer.
    io::copy(&mut input, &mut io::sink())?;
    ensure!(input.limit() > 0, "CTAN archive too large");
    ensure!(found, "CTAN archive is missing {name}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_by_runtime_filename_not_archive_name_or_documentation() {
        let db = b"name tools\nrevision 42\ncontainerchecksum abc\ndocfiles size=1\n RELOC/doc/example.sty\nrunfiles size=2\n RELOC/tex/latex/tools/xspace.sty\n texmf-dist/tex/latex/tools/test.cls";
        let mut index = parse_index(&db[..]).unwrap();
        assert_eq!(owner(&index, "xspace.sty").unwrap().name, "tools");
        assert_eq!(owner(&index, "test.cls").unwrap().revision, 42);
        assert!(owner(&index, "example.sty").is_err());
        assert!(owner(&index, "missing.sty").is_err());
        index[0].name = "../invalid".into();
        assert!(owner(&index, "xspace.sty").is_err());
    }

    fn archive(paths: &[&str], kind: tar::EntryType) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for path in paths {
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(kind);
            header.set_size(3);
            header.set_mode(0o644);
            // Write the raw name so the test can include traversal attempts.
            header.as_mut_bytes()[..path.len()].copy_from_slice(path.as_bytes());
            header.set_cksum();
            builder.append(&header, &b"abc"[..]).unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn unpack_only_runtime_files_and_preserve_companions() {
        let stage = Staging::new(&std::env::temp_dir()).unwrap();
        let bytes = archive(
            &[
                "RELOC/tex/latex/pkg/one.sty",
                "texmf-dist/tex/latex/pkg/one.def",
                "tex/generic/pkg/code.tex",
                "fonts/tfm/pkg/font.tfm",
                "doc/manual.pdf",
                "source/pkg.dtx",
                "bin/tool",
                "tlpkg/metadata",
            ],
            tar::EntryType::Regular,
        );
        unpack(&bytes[..], &stage.0, "one.sty").unwrap();
        for file in [
            "tex/latex/pkg/one.sty",
            "tex/latex/pkg/one.def",
            "tex/generic/pkg/code.tex",
            "fonts/tfm/pkg/font.tfm",
        ] {
            assert_eq!(fs::read(stage.0.join(file)).unwrap(), b"abc");
        }
        assert_eq!(fs::read_dir(&stage.0).unwrap().count(), 2);
    }

    #[test]
    fn reject_unsafe_entries_incomplete_packages_and_bad_checksums() {
        let stage = Staging::new(&std::env::temp_dir()).unwrap();
        for (path, kind) in [
            ("tex/../probe.sty", tar::EntryType::Regular),
            ("/tex/probe.sty", tar::EntryType::Regular),
            ("tex/probe.sty", tar::EntryType::Symlink),
            ("tex/probe.sty", tar::EntryType::Link),
            ("tex/wrong.sty", tar::EntryType::Regular),
        ] {
            assert!(unpack(&archive(&[path], kind)[..], &stage.0, "probe.sty").is_err());
        }
        let mut file = File::open(stage.0.join("tex/wrong.sty")).unwrap();
        assert!(verify(&mut file, "bad").is_err());
        file.rewind().unwrap();
        verify(&mut file, "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f").unwrap();
        assert_eq!(file.stream_position().unwrap(), 0);
    }
}
