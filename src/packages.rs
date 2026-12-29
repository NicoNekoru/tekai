//! Only the CLI opts into interactive recovery. Never contact CTAN for a
//! lookup, an optional file probe, or a successful build.
mod ctan;

use crate::cli::InstallArgs;
use crate::compiler::{BuildOptions, Engine, Runner};
use anyhow::{Context, Result, ensure};
use std::collections::HashSet;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tekai_engine::{kpathsea, search};

struct Store {
    root: PathBuf,
    repository: ctan::Repository,
}

impl Store {
    fn new() -> Option<Self> {
        Some(Self {
            root: search::package_root()?,
            repository: ctan::Repository::new(),
        })
    }

    fn visible(&self, extension: &str) -> bool {
        search::package_root().as_ref() == Some(&self.root)
            && kpathsea::input_search_paths(extension)
                .iter()
                .any(|path| path.source == search::PACKAGE_SOURCE)
    }

    fn link(&self, path: &Path, name: &str) -> Result<()> {
        ensure!(
            path.file_name().is_some_and(|file| file == name),
            "expected a file named {name}"
        );
        let source = path
            .canonicalize()
            .with_context(|| format!("cannot open {}", path.display()))?;
        ensure!(source.is_file(), "expected a regular file");
        let directory = self.root.join("tex/latex");
        std::fs::create_dir_all(&directory)?;
        let target = directory.join(name);
        if target.canonicalize().ok().as_ref() != Some(&source) {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&source, &target).with_context(|| {
                format!("cannot link {} to {}", target.display(), source.display())
            })?;
            #[cfg(not(unix))]
            anyhow::bail!("linking local files requires Unix");
        }
        eprintln!("Linked {name} to {}", source.display());
        Ok(())
    }
}

// Capture the user's destination and network settings before [build.env]
// is applied. Project configuration must not redirect an approved install.
static CLI: OnceLock<Store> = OnceLock::new();

#[doc(hidden)]
pub fn enable_cli_prompts() {
    if io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && let Some(store) = Store::new()
    {
        let _ = CLI.set(store);
    }
}

fn safe_name(name: &str) -> bool {
    name.len() <= 200
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn package_extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (matches!(ext, "sty" | "cls" | "ldf") && safe_name(stem)).then_some(ext)
}

pub fn install(args: InstallArgs) -> Result<()> {
    let store = Store::new().context("package installation needs an absolute HOME")?;
    for item in args.packages {
        let name = if args.local {
            Path::new(&item)
                .file_name()
                .and_then(|s| s.to_str())
                .context("expected a local file")?
                .to_owned()
        } else if package_extension(&item).is_some() {
            item.clone()
        } else {
            format!("{item}.sty")
        };
        let ext =
            package_extension(&name).context("expected a simple .sty, .cls, or .ldf filename")?;
        ensure!(
            store.visible(ext),
            "package storage is disabled; check TEKAI_TEXMF_MODE and TEXINPUTS"
        );
        if args.local {
            store.link(Path::new(&item), &name)?;
        } else if let Some(found) = kpathsea::locate_input(Path::new("."), &name, ext)? {
            eprintln!("Using {}", found.path.display());
        } else {
            store.repository.install(&store.root, &name)?;
        }
    }
    Ok(())
}

#[derive(Debug)]
struct MissingPackage {
    name: String,
    message: String,
}

impl std::fmt::Display for MissingPackage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MissingPackage {}

pub(crate) fn tex_failure(detail: &str, message: String) -> anyhow::Error {
    // TeX wraps long lines in the middle of filenames and diagnostics.
    let joined = detail.replace('\n', "");
    if let Some((_, quote)) = joined.split_once("LaTeX Error: File ")
        && let Some(rest) = quote.strip_prefix(['`', '\''])
        && let Some((name, _)) = rest.split_once("' not found.")
        && package_extension(name).is_some()
    {
        return MissingPackage {
            name: name.to_owned(),
            message,
        }
        .into();
    }
    anyhow::Error::msg(message)
}

pub(crate) fn retry_missing<T>(
    options: &BuildOptions,
    mut build: impl FnMut() -> Result<T>,
) -> Result<T> {
    if options.quiet
        || options.runner != Runner::Direct
        || !matches!(options.engine, Engine::PdfLatex | Engine::TekaiPdftex)
    {
        return build();
    }
    let Some(store) = CLI.get() else {
        return build();
    };
    let mut attempted = HashSet::new();
    loop {
        let error = match build() {
            Ok(result) => return Ok(result),
            Err(error) => error,
        };
        let Some(missing) = error.downcast_ref::<MissingPackage>() else {
            return Err(error);
        };
        let name = &missing.name;
        let Some(extension) = package_extension(name) else {
            return Err(error);
        };
        if !attempted.insert(name.clone()) || !store.visible(extension) {
            return Err(error);
        }
        match prompt(name, io::stdin().lock(), io::stderr().lock())? {
            Choice::Decline => return Err(error),
            Choice::Local(path) => store.link(&path, name),
            Choice::Ctan => store.repository.install(&store.root, name),
        }
        .with_context(|| format!("{error:#}\nFailed to install {name}"))?;
    }
}

#[derive(Debug, PartialEq)]
enum Choice {
    Decline,
    Local(PathBuf),
    Ctan,
}

fn prompt(name: &str, mut input: impl BufRead, mut output: impl Write) -> Result<Choice> {
    write!(
        output,
        "Missing {name}. Install from CTAN for all your Tekai projects? [y/N/local] "
    )?;
    output.flush()?;
    let mut reply = String::new();
    input.read_line(&mut reply)?;
    match reply.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(Choice::Ctan),
        "l" | "local" => {
            write!(output, "Path to {name} (leave empty to cancel): ")?;
            output.flush()?;
            reply.clear();
            input.read_line(&mut reply)?;
            if reply.trim().is_empty() {
                return Ok(Choice::Decline);
            }
            let path = match reply.trim().strip_prefix("~/") {
                Some(rest) => {
                    PathBuf::from(std::env::var_os("HOME").context("missing HOME")?).join(rest)
                }
                None => PathBuf::from(reply.trim()),
            };
            Ok(Choice::Local(path))
        }
        _ => Ok(Choice::Decline),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_missing_package_errors_offer_installation() {
        for name in ["foo-bar.sty", "A4.cls", "english.ldf", "file_2+3.sty"] {
            let detail = format!("! LaTeX Error: File `{name}' not foun\nd.");
            let error = tex_failure(&detail, "log path".into());
            assert_eq!(error.downcast_ref::<MissingPackage>().unwrap().name, name);
            assert_eq!(error.to_string(), "log path");
        }
        for detail in [
            "File `optional.sty' not found.",
            "! LaTeX Error: File `diagram.pdf' not found.",
            "! LaTeX Error: File `section.tex' not found.",
            "! LaTeX Error: File `../other.sty' not found.",
            "! LaTeX Error: File `--flag.sty' not found.",
            "! LaTeX Error: File `bad;name.sty' not found.",
        ] {
            assert!(
                tex_failure(detail, "failure".into())
                    .downcast_ref::<MissingPackage>()
                    .is_none()
            );
        }
    }

    #[test]
    fn prompts_require_affirmative_consent() {
        let ask = |input: &str| {
            let mut output = Vec::new();
            let choice = prompt("mine.sty", input.as_bytes(), &mut output).unwrap();
            assert!(String::from_utf8(output).unwrap().contains("mine.sty"));
            choice
        };
        for reply in ["", "\n", "N\n", "no\n", "maybe\n", "local\n\n"] {
            assert_eq!(ask(reply), Choice::Decline);
        }
        assert_eq!(ask(" Yes \n"), Choice::Ctan);
        assert_eq!(
            ask("local\nmy styles/mine.sty\n"),
            Choice::Local("my styles/mine.sty".into())
        );
    }
}
