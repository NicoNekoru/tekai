# tekai

[![CI](https://github.com/NicoNekoru/tekai/actions/workflows/ci.yml/badge.svg)](https://github.com/NicoNekoru/tekai/actions/workflows/ci.yml)
[![License: GPL-2.0-or-later](https://img.shields.io/badge/license-GPL--2.0--or--later-blue.svg)](LICENSE)

`tekai` is a self-contained typesetting engine and Rust CLI for fast,
fidelity-preserving LaTeX builds, live previews, dependency-aware caching,
TeX linting, and safe source formatting.

The default `tekai-engine` + `direct` path runs Tekai's exact engine inside the
`tekai` executable. It owns typesetting and explicit convergence, bibliography,
index, external-tool, and cache handling without shelling out to a system
`pdflatex` engine. The two bundled large papers render pixel-identically to the
reference system at the repository's dated 144 DPI parity gate.

## Install

Homebrew on macOS:

```sh
brew tap NicoNekoru/tap
brew trust --formula NicoNekoru/tap/tekai
brew install tekai
tekai --version
```

Tap setup and formula trust are only needed once. For later upgrades, run
`brew upgrade tekai`. Homebrew versions without `brew trust` can use
`brew install NicoNekoru/tap/tekai` for the first installation.

The formula builds `tekai` from source. The executable includes its engine,
LaTeX format, a pinned package/font bundle, and BibTeX. Default builds and
checks do not need TeX Live, MacTeX, `kpsewhich`, or a runtime download.

Tekai supports macOS. Linux is not currently a supported engine target.

To install from a checkout instead:

```sh
cargo install --path . --locked
```

## Quick start

No TeX installation is needed for documents supported by the bundled runtime.
See [the package manifest](runtime/packages.lock.json) for its contents.
Tekai uses project files, `TEXINPUTS`, and personal and site-wide packages in
`TEXMFHOME` and `TEXMFLOCAL`. When the native engine reports a missing package
in a terminal, choose `y` to install its runtime files from CTAN, `local` to
link an existing file, or press Enter to decline. Tekai retries the build
after installation. To prepare packages in advance, run

```sh
tekai install lipsum
tekai install --local ~/styles/myjournal.sty
tekai locate myjournal.sty --report-json
```

[Installed packages](docs/usage.md#installing-packages) work offline across
projects. `TEKAI_TEXMF_MODE=bundled` disables shared and installed packages
while keeping explicit paths. Workflows that need Biber, MakeIndex, or
converters require opting into installed programs with `--external-tools`.

Compile a paper:

```sh
tekai build path/to/main.tex
```

During development, `cargo run --` can replace `tekai`:

```sh
cargo run -- build examples/minimal.tex
```

Common workflows:

```sh
# Create a documented tekai.toml containing every default setting.
tekai init

# Lint, then build only if lint passes.
tekai check path/to/main.tex --allow-warnings

# Apply safe lint fixes, then lint and build.
tekai check path/to/main.tex --fix

# Apply safe lint fixes without compiling.
tekai format path/to/paper --config path/to/paper/tekai.toml

# Check formatting and lint policy without changing files.
tekai format path/to/paper --check --config path/to/paper/tekai.toml

# Fast live preview; produce an exact final build after 1.5 seconds of idle time.
tekai watch path/to/main.tex \
  --preview --final-after-idle-ms 1500 --allow-warnings

# Rebuild the exact PDF on every save.
tekai watch path/to/main.tex --allow-warnings

# Emit a machine-readable build report.
tekai build path/to/main.tex --report-json

# Inspect and remove the configured output directory safely.
tekai clean --dry-run
tekai clean
```

See [Usage and configuration](docs/usage.md) for the full command, engine,
preview, cache, configuration, and lint reference.

## Editor integrations

First-party subprojects provide the same loop inside VS Code and Neovim. Turn
Live on once. Each save then formats the source, refreshes diagnostics, and
updates the complete PDF in place:

- [`editors/vscode`](editors/vscode/README.md) shows the PDF in a tab beside the
  source and reports problems in the Problems panel;
- [`editors/nvim`](editors/nvim/README.md) uses `vim.diagnostic`, a statusline
  component, and Skim, Sioyek, Zathura, or any other viewer.

Both support source/PDF navigation, one-shot builds and checks, configurable
root files, and `% !TEX root = ...` comments.
See [Editor integrations](docs/editors.md) for their shared CLI contract.

## Build modes

| Mode | Purpose |
| --- | --- |
| `--engine tekai-engine --runner direct` | Default exact build through the self-contained Tekai engine and scheduler. |
| `--runner latexmk` | System `latexmk` baseline or compatibility escape hatch. |
| `--engine xe-latex` / `lua-latex` / `tectonic` | Installed external engine with the selected runner's supported orchestration. |
| `--engine tekai-pdftex` | Exact standalone `tekai-engine` executable. This legacy mode name does not select the approximate renderer. |
| `--engine tekai-pdftex-certified` | Run experimental native diagnostics, then deliver the installed pdfLaTeX artifact. |

`--fast` changes visible output by replacing expensive graphics and externalized
content with preview placeholders. `--once` intentionally skips convergence.
Use neither for a final artifact. `watch --preview` combines both for the live
path and conservatively falls back to a full preview for structural edits.

## What the direct runner handles

The direct runner owns the work normally delegated to `latexmk`:

- TeX rerun detection and bounded convergence;
- built-in BibTeX, bibliography freshness checks, and reusable outputs;
- MakeIndex, Xindy, glossaries, nomenclature, and split-index workflows;
- common source-driven external tools, including SVG/EPS conversion,
  Asymptote, MetaPost, Gnuplot, PythonTeX, minted, and PGF externalization;
- recorder- and source-derived dependency tracking;
- settled build-state and preamble-format caches;
- JSON reports for editors, benchmarks, and CI.

Installed auxiliary programs run only with `--external-tools`. Without that
opt-in, unsupported auxiliary workflows fail without launching a program.
`--shell-escape` and external engines/runners are separate explicit opt-ins.

Scheduled engine and auxiliary-tool jobs are noninteractive and receive null
stdin. When the CLI already owns the foreground terminal, direct engine
invocation leases it to the supervised worker, propagates job suspension and
continuation, and restores terminal ownership when the worker finishes. CLI
cancellation cleans the owned worker group, including ordinary nested shell
and PGF commands.

The engine's Rust embedding API owns state and resources per invocation.
Repeated calls and independent threads do not share mutable engine state.
Nested calls on one thread are rejected. `run_from_args` and `run_with_options`
remain unsafe APIs for trusted input and formats, not a TeX sandbox. Recovery
and teardown require `panic=unwind`. See
[invocation ownership](docs/development.md#invocation-ownership) for the host
and subprocess contracts. Embeddings that own POSIX terminal job control can
explicitly choose `PipeProcessPolicy::CallerManagedProcess`. The default private
command policy reports terminal stops as I/O errors instead of waiting forever.
The engine and its replaceable utilities use Rust implementations and internal
Rust calls. Necessary OS interfaces remain. The crate provides a Rust library,
not a TeX Live-compatible C entrypoint or static archive.

## Configuration

Projects may check in `tekai.toml`. Root-document commands find the nearest
config at or above the document, even when invoked from a parent directory.
CLI arguments explicitly supplied by the user override config values.
`lint` and `format` use the current directory's `tekai.toml` by default.
Pass `--config path/to/paper/tekai.toml` when targeting a paper from elsewhere.

```toml
[build]
engine = "tekai-engine"
runner = "direct"
bib = "auto"
out_dir = "build"
draft_prepass = "auto"
max_runs = 8

[build.env]
TEXINPUTS = "tex//:"
BIBINPUTS = "bib//:"

[lint]
indent_size = 4
indent_style = "tabs"
prefer_paren_inline_math = true
# max_line_length = 120 # unset: no line-length limit
prose_wrap = "unwrapped" # or "hardwrap"

[lint.rules]
"math/inline-dollar" = "error"
"line/length" = "warn"
```

The linter scans `.tex`, `.ltx`, and `.cls` sources, while package `.sty` files
remain build/watch dependencies without becoming lint targets. `format` applies
conservative math-delimiter and indentation fixes without compiling.
`format --check` reports needed changes without writing files. `check --fix`
applies the same fixes to the root document's source graph before linting and
building. Prose wrapping is reported but never rewritten automatically.
Both commands respect disabled rules and suppression comments. Remaining lint
errors fail the command, as do warnings unless `--allow-warnings` is passed.
Needed formatting changes always fail `format --check`, even when warnings are
allowed. See [the formatting reference](docs/usage.md#formatting) for options,
file selection, and JSON reports.

The checked-in [tekai.toml](tekai.toml) is a complete starting point.

## Fidelity contract

For the default embedded engine, visible PDF output is the correctness gate.
PDF bytes may differ because object ordering, timestamps, identifiers, or
compression differ; fixed-DPI page pixels and extracted document text must not.

The exact engine and the experimental renderer are intentionally separate:

- [`crates/tekai-engine`](crates/tekai-engine/README.md) is the self-contained
  exact engine used by default.
- [`crates/tekai-pdftex`](crates/tekai-pdftex/README.md) is the native
  replacement-engine research track.

Historical evidence and known limits are recorded in these reports.

- [Tekai engine parity report](docs/archive/tekai-engine-parity-report.md)
- [experimental native-renderer divergence audit](docs/archive/pdftex-native-divergence-audit.md)

## Repository guide

| Path | Responsibility |
| --- | --- |
| `src/compiler.rs` | Direct build scheduler, caches, dependencies, auxiliary tools, and engine dispatch. |
| `src/watch.rs` | Watch filtering, live preview, debounce, and structural fallbacks. |
| `src/lint.rs` | Indexed TeX-aware scans, conservative fixes, prose policy, and suppression handling. |
| `crates/tekai-engine` | Self-contained exact typesetting engine. |
| `crates/tekai-pdftex` | Active experimental expansion core and approximate renderer. |
| `editors/vscode` | VS Code diagnostics, builds, and embedded/system PDF preview. |
| `editors/nvim` | Neovim formatting, diagnostics, and live external PDF preview. |
| `tests` | CLI and document-workflow integration tests. |
| `examples` | Minimal, BibLaTeX, and two large real-paper fixtures. |

For contributor workflows, test gates, performance measurement, and PDF parity
procedure, see [Development](docs/development.md).

## Verification

The normal local gate is:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

Some integration tests require the corresponding TeX auxiliary program and
skip when it is unavailable. CI also checks the standalone `tekai-engine` binary
feature set; the exact commands are documented in
[docs/development.md](docs/development.md).

Release preparation also requires rendered paper/image parity and the strict
paired gate on both macOS architectures. Its 10% regression boundary, complete
sample/integrity checks and duration/order/uncertainty guards remain blocking.
Raw duration volatility is diagnostic, not proof of independent timing samples.
See [verification policy and evidence](docs/performance-audit.md) for revision-scoped
evidence rather than treating older checkpoint results as a new release pass.

## Support and security

Use [GitHub issues](https://github.com/NicoNekoru/tekai/issues) for reproducible
bugs and feature requests. Include `tekai --version`, the selected engine and
runner, the failing command, and a minimal TeX fixture when possible.

TeX documents can invoke external programs when shell escape is enabled. Only
use `--shell-escape` with documents you trust. Report security issues through
the process in [SECURITY.md](SECURITY.md), not a public issue.

## License

Tekai's CLI and Rust engine crates are available under the GNU General Public
License, version 2 or any later version. See [LICENSE](LICENSE) and
[NOTICE](NOTICE.md). The exact engine includes translated and adapted pdfTeX
code. Its [upstream provenance and notices](crates/tekai-engine/NOTICE.md) remain
applicable after the Rust migration.

The editor clients, vendored dependencies and bundled TeX packages and fonts
retain their own licenses. Existing MIT grants for independently authored
Tekai material remain in [LICENSE-MIT](LICENSE-MIT). They do not grant MIT
permissions for the GPL-derived engine. Documents retain their own licensing.
