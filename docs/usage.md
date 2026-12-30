# Usage and configuration

This is the user-facing reference for `tekai`. Run `tekai <command>
--help` for the exact flags supported by the installed binary.
Every subcommand also supports the equivalent `tekai help <command>` form.

## Running the CLI

Install the current release from the public Homebrew tap:

```sh
brew tap NicoNekoru/tap
brew trust --formula NicoNekoru/tap/tekai
brew install tekai
tekai --version
```

Once the tap and formula are trusted, use the short name for installs and
upgrades: `brew install tekai` and `brew upgrade tekai`. On Homebrew versions
without `brew trust`, use `brew install NicoNekoru/tap/tekai` for the first
installation. The existing `NicoNekoru/tap` repository remains the package
source; no dedicated `NicoNekoru/tekai` tap is needed.

Tekai supports macOS. Linux is not currently a supported engine target.

For development from a checkout:

```sh
cargo build --release --locked
target/release/tekai --help
```

Use `cargo run -- <command>` while developing the CLI itself.

The default `tekai-engine` path needs no TeX Live or MacTeX installation.
The executable embeds a pinned set of packages, fonts, maps, the LaTeX format,
and a BibTeX implementation. On first use Tekai installs the search index
and extracts packages and fonts as needed into its engine cache. Existing
complete installations remain usable. No network access or helper program
is needed. File lookup
uses project files, explicit search paths, standard personal/site addition
trees, the bundle, and packages installed with Tekai. It never invokes
`kpsewhich` or imports a system
distribution's kernel or format. See the
[package manifest](../runtime/packages.lock.json) for the bundled set.

Use `tekai install` or supply extra package files through `TEXINPUTS`.
Unsupported auxiliary workflows fail by default. The `--external-tools` flag
explicitly enables installed compatibility tools.

## Commands

| Command | Behavior |
| --- | --- |
| `init [PATH]` | Create a complete default config at `PATH` (default `tekai.toml`); use `--force` to replace one. |
| `install [--local] PACKAGE ...` | Download missing runtime packages or link files that already exist on your device. |
| `locate NAME` | Resolve a native TeX input and print its absolute path. Add `--report-json` for its source and search paths. |
| `build MAIN` | Compile a root TeX document. |
| `check MAIN` | Lint `MAIN` and its referenced TeX source graph, then build if lint passes; add `--fix` to apply safe fixes first. |
| `watch MAIN` | Watch relevant source/dependency files and rebuild. |
| `lint [PATH ...]` | Lint files or directories; defaults to the current directory. |
| `format [PATH ...]` | Apply safe lint fixes without compiling. Add `--check` to report needed changes without writing. Defaults to the current directory. |
| `clean` | Safely remove the configured output directory. |

`build`, `check`, and `watch` share the build flags. `check`, `watch`, `lint`,
and `format` also accept `--allow-warnings` or `--fail-on-warnings`. Warnings
fail by default. `--allow-warnings` is the convenient interactive setting.

## Installing packages

The native direct runner in `build`, `check`, and `watch` prompts when LaTeX
reports a missing `.sty`, `.cls`, or `.ldf` file. Choose `y` to download from
CTAN, `local` to link a matching file, or press Enter to keep the original
error. Tekai retries the build after each installation. If another required
package is missing, it asks separately. Each name is offered once per build.
Optional probes and successful builds never trigger a download.

Both standard input and standard error must be terminals. Quiet builds, JSON
reports, and library calls do not prompt. For CI or offline work, prepare the
required files explicitly before building.

```sh
tekai install lipsum memoir.cls
tekai install babel english.ldf
tekai install --local ~/styles/myjournal.sty
tekai locate myjournal.sty --report-json
```

Use the filename that LaTeX requests. A bare name implies `.sty`. If lookup
already finds the file, Tekai reuses it. With `--local`, Tekai creates a
symbolic link and follows edits to the original. Keep the original in place.
For a directory of related local files, use `TEXINPUTS="/path/to/styles//:"`
to keep the normal defaults. Only install or link packages you trust.

Tekai uses `/usr/bin/curl` over HTTPS to fetch the TeX Live index from CTAN
and keeps a compressed filename index for 24 hours. It verifies the runtime
archive's SHA-512 checksum against the index before installing the files.
It skips manuals, sources and program binaries, then discards the archive.
The installed files persist under `~/Library/Application Support/tekai/packages`
on macOS. Remove a package directory or local symlink there to uninstall it.
`tekai clean` only removes build output.

The package store is searched after the pinned bundle. It appears as
`tekai-packages` in `locate` reports. Bundled mode and explicit search paths
that exclude the defaults also disable the install prompt. The pinned format
still determines kernel and hyphenation support. Some packages need additional
language files, font configuration, or external programs. For example, use
`\usepackage[auto-lang=false]{lipsum}` to turn off automatic language switching
when working without language packages.

## Shared packages and lookup diagnostics

Install personal LaTeX packages under `TEXMFHOME/tex/latex`, with their package
subdirectories intact. The macOS default is `~/Library/texmf`, so a personal
package can live at `~/Library/texmf/tex/latex/mypackage/mypackage.sty`.
The site-wide default is `/usr/local/texlive/texmf-local`. Site trees use their
`ls-R` database and require `mktexlsr` or `texhash` after manual additions.
Both roots can be overridden with environment variables, including brace
lists of multiple trees. Bibliographies, styles, and fonts use their corresponding
TDS subdirectories, such as `bibtex/bib`, `bibtex/bst`, and `fonts/tfm`.

The native engine shares those addition trees without requiring installed TeX.
Its default distribution remains the bundled snapshot. Choose an installed
system runner with `--runner latexmk` when the document needs the full installed
distribution and its matching LaTeX kernel. Do not graft an entire foreign
distribution onto the embedded format with `TEXINPUTS`.

```sh
tekai locate hyperref.sty
tekai locate mypackage.sty --directory paper --report-json
TEKAI_TEXMF_MODE=bundled tekai build main.tex
```

`locate` reads the nearest project configuration above `--directory`, or an
explicit `--config`. Its JSON output includes `path`, `source`, `mode`, and
`search_paths`. A missing input returns exit code 1 with a null JSON path.
Shared-tree changes and newly added overrides invalidate settled build caches.
The command resolves source/package, bibliography, and font inputs, not `.fmt`
engine dumps.

Explicit path variables support `$NAME`, `${NAME}`, `~`, brace alternatives,
and recursive `//` entries. `!!` searches only an `ls-R` database. An empty
element inserts the native defaults where it occurs, preferring a leading,
then trailing, then doubled separator. A path without an empty element replaces
defaults. `TEXINPUTS_pdflatex` takes precedence over `TEXINPUTS`. Tekai does not
read arbitrary system `texmf.cnf` files or expand named-user tildes.

Set `TEKAI_TEXMF_MODE=bundled` in `[build.env]` to disable shared trees
and the Tekai package store while retaining explicit paths. The default mode
is `shared`.

## Final builds

The default command is the exact, converged build path:

```sh
tekai build paper/main.tex
```

Its effective defaults are:

- engine: `tekai-engine`;
- runner: `direct`;
- bibliography policy: `auto`;
- output directory: `build`;
- draft-prepass policy: `auto`;
- maximum TeX runs: `8`.

The direct runner stops only when TeX and supported auxiliary outputs settle. It
compares the files that TeX reads at the start of a pass with what the pass leaves
behind, because LaTeX warns about changed labels and citations but not about
counter totals, positions or list entries. A document that writes something new on
every pass gets at most three extra passes for this.

If TeX stops inside the job's own aux, contents or outline file, that file no
longer fits the document. The runner removes those files and starts over once.

Published sources often come with a finished bibliography and no database. If a
database is missing and the source has a matching `.bbl` file, Tekai uses that file
and says so. The database takes over as soon as it exists. A `.bbl` file made by
Biber works only with the biblatex version it was made for.

If `--max-runs` is exhausted, it returns an error and does not publish a
successful cache state.

Useful final-build flags:

```sh
# Bypass settled-input caches.
tekai build paper/main.tex --force

# Enable SyncTeX or shell escape when the document requires it.
tekai build paper/main.tex --synctex
tekai build paper/main.tex --shell-escape

# Cache a compatible mylatexformat preamble dump.
# Falls back to normal TeX, and says why, if a format would lose part of it.
tekai build paper/main.tex --precompile-preamble

# Select bibliography handling explicitly.
tekai build paper/main.tex --bib bibtex
tekai build paper/main.tex --bib biber --external-tools
tekai build paper/main.tex --bib none

# Choose a single-file output job name.
tekai build paper/main.tex --job-name camera-ready
```

`--job-name` must be one filename component because PDF, auxiliary, and cache
files share that key.

Scheduled engine and auxiliary-tool jobs are noninteractive and receive null
stdin, including when their output is visible. They cannot prompt for console
input. Direct standalone engine invocation retains terminal input through a
foreground supervisor, including job suspension and continuation. CLI job
cleanup stops ordinary nested shell and PGF descendants before reaping the
worker. Supervisor SIGKILL and commands deliberately escaping the owned group
are outside that cleanup guarantee.

## Preview builds

Preview flags trade completeness or visible fidelity for latency:

```sh
# One TeX pass; no bibliography or reference convergence.
tekai build paper/main.tex --once

# Replace expensive graphics/external content with placeholders.
tekai build paper/main.tex --fast

# Fastest standalone preview.
tekai build paper/main.tex --once --fast
```

`--no-images` is an alias for `--fast`. Preview mode can replace graphics,
included PDFs, SVGs, animation frames, attachments, media, externalized TikZ,
minted/inputminted content, and similar expensive imports. Do not use preview
output as a final artifact.

`--draft-prepass auto` is different: it accelerates intermediate convergence
passes while still producing an exact final PDF. Use `always` or `never` only
when explicitly controlling that scheduler policy.

## Watch and live preview

Ordinary watch rebuilds the configured final mode:

```sh
tekai watch paper/main.tex --allow-warnings
```

The low-latency edit loop is:

```sh
tekai watch paper/main.tex --preview --allow-warnings
```

`--preview` performs an initial whole-document fast build, prewarms a focused
hot-preview document, and then compiles a small source slice for ordinary body
edits. Root-preamble, package/class, bibliography, image, mixed, and other
structural changes fall back to a whole-document preview. The focused preview
PDF is intentionally not the final document.

To get both immediate feedback and an exact settled artifact:

```sh
tekai watch paper/main.tex \
  --preview \
  --final-after-idle-ms 1500 \
  --allow-warnings
```

Ordinary watch is the better loop when an exact build is fast enough. A body edit
usually needs one TeX pass, and the PDF is always the complete document.

While watching, `tekai` replaces the PDF only with a complete new one, and keeps
the last good one when a run fails. A viewer therefore never sees a partial file.
One-shot builds still remove the PDF on failure, so scripts cannot pick up an
outdated document. If a source changes while TeX is reading it, that build is
superseded and the newer sources are built right away.

The final build runs after the relevant file stream has been quiet for the
configured interval. Use `--root DIR` when the watched tree is not the root
document's parent. Use `--no-lint` only when another tool already owns linting.

Watch mode follows source-scanned and recorder-discovered dependencies,
including dependencies outside the project root. It ignores the configured
output directory, `.git`, `target`, and `.tekai` trees.

### Watch events

`--report-json` writes one JSON object per line to stdout. Log text stays on
stderr. The watch ends when the reader closes the pipe.

| `event` | Fields |
| --- | --- |
| `watching` | `main` and `root`. Changes from now on are not missed. |
| `lint_finished` | `ok`, `diagnostics`, `error_count`, `warning_count`, and `error` if sources were unreadable. Absent with `--no-lint`. |
| `build_started` | `kind` |
| `build_finished` | `kind`, `ok`, `superseded`, and either the [build report](#json-output) fields or `error` |

`kind` says what the PDF contains: `exact` is the complete document, `preview`
has placeholders, `fragment` has only the paragraphs around the last edit, and
`prewarm` is internal preparation. A `superseded` result is always followed by
another build. Ignore events and kinds that you do not recognize.

## Engines and runners

| Selection | Execution and fidelity |
| --- | --- |
| `--engine tekai-engine --runner direct` | Self-contained Tekai engine and scheduler. This is the default exact path. |
| `--engine tekai-engine --runner latexmk` | Installed `latexmk` and system pdfLaTeX. Useful as a baseline. |
| `--engine xe-latex` | Installed XeLaTeX; direct scheduling or `latexmk` as selected. |
| `--engine lua-latex` | Installed LuaLaTeX; direct scheduling or `latexmk` as selected. |
| `--engine tectonic` | Installed Tectonic. |
| `--engine tekai-pdftex` | Exact standalone `tekai-engine` executable, despite the legacy mode name. |
| `--engine tekai-pdftex-certified` | Experimental native diagnostics followed by an installed pdfLaTeX final artifact. |

The experimental native renderer does not yet claim general pixel parity. See
the [historical divergence audit](archive/pdftex-native-divergence-audit.md).

The exact engine also provides unsafe Rust embedding entries with owned
arguments and invocation-local state, environment and directory settings.
Calls may repeat or run on independent threads, with nested same-thread entry
rejected. Fatal diagnostics return typed completion without exiting the host,
and unexpected panics propagate after teardown. `panic=unwind` and trusted
input/formats are required. The former C entrypoint/static archive is unsupported.

Library commands normally use private invocation-owned groups. Observed
SIGTTIN/SIGTTOU stops report normal I/O failures without changing the host's
terminal ownership. Embeddings that manage POSIX job control can explicitly
select `PipeProcessPolicy::CallerManagedProcess`, accepting responsibility for
descendants and cancellation. This differs from the CLI's externally supervised
worker groups. See [invocation ownership](development.md#invocation-ownership).

## Configuration

`build`, `check`, and `watch` find the nearest `tekai.toml` at or above the root
document's directory. This also applies when the document is passed from a
parent directory, so `check --fix` uses the same lint policy as `check`. `lint`,
`format`, and `clean` use `./tekai.toml` by default. Directory formatting uses
that one lint config for every selected file, including files in subdirectories.
Pass `--config paper/tekai.toml` when formatting a paper from its parent directory.
All commands except `init` accept `--config PATH`. An explicit path takes
precedence. Explicit CLI build flags override configuration. Omitted flags
retain configured values.

Initialize a documented config containing every effective default with:

```sh
tekai init
# Or choose a path; existing files are preserved unless --force is explicit.
tekai init config/tekai.toml
```

```toml
[build]
engine = "tekai-engine"
runner = "direct"
bib = "auto"
out_dir = "build"
job_name = "paper"
fast = false
draft_prepass = "auto"
once = false
max_runs = 8
force = false
precompile_preamble = false
synctex = false
shell_escape = false
external_tools = false
quiet = false
print_command = false

[build.env]
TEXINPUTS = "tex//:"
BIBINPUTS = "bib//:"
BSTINPUTS = "bst//:"
INDEXSTYLE = "styles//:"

[lint]
indent_size = 4
indent_style = "tabs" # or "spaces"
indent_environments = true
indent_display_math = true
ignored_indent_environments = ["document"]
prefer_paren_inline_math = true
prefer_bracket_display_math = true
prefer_prime_command = false
check_environment_stack = true
# max_line_length = 120 # unset: no line-length limit
prose_wrap = "unwrapped" # or "hardwrap"

[lint.rules]
"math/inline-dollar" = "error"
"math/prime-command" = "warn"
"line/length" = "off"
```

The exact engine is named `tekai-engine`. Other accepted pairs are
`xelatex`/`xe-latex` and `lualatex`/`lua-latex`. `bibliography` is retained as
an alias for `bib`; do not set both. `no_images` is retained as an alias for
`fast`; if both are present they must agree.

`[build.env]` is applied before engine, watcher, and auxiliary-tool work. It is
the right place for checked-in Kpathsea roots such as `TEXINPUTS`, `BIBINPUTS`,
`BSTINPUTS`, `INDEXSTYLE`, and `TEXINDEXSTYLE`.

## Cache and output behavior

Direct builds write artifacts under `out_dir`, including a
`.tekai-<job>.state.json` dependency state. Older TOML build states are ignored
and cause one rebuild. Auxiliary cache formats remain unchanged.
For cache-eligible builds, unchanged mode, output, environment and validated
inputs allow the next build to skip TeX.

The cache is TeX-aware:

- metadata is the common fast path;
- unchanged content survives harmless mtime-only touches. The next cached build
  verifies the content once and records the new metadata;
- a failed or superseded build keeps the settled references, so the corrected
  document needs one pass instead of a new convergence;
- complete ordinary source bytes are validated, including comments, trailing
  spaces and text after apparent `\end{document}`/`\endinput` markers;
- lookup identities and compilation generations prevent unsafe publication;
- bibliography and auxiliary-tool inputs are tracked separately.

Generated-and-consumed inputs without complete provenance decline whole-document
cache publication. Scheduler-managed PGF externalization rebuilds the parent
while `make` can reuse up-to-date figures. An output-directory location alone
does not make a generated input safe to cache.

Use `--force` to bypass the settled cache. Use `clean --dry-run` before removal
when checking which directory a config selects:

```sh
tekai clean --dry-run
tekai clean
```

`clean` refuses empty paths, files, symlinks, the current directory, and its
ancestors.

Global reusable caches default to the platform cache directory under `tekai`.
Advanced users can override individual roots with `TEKAI_FORMAT_CACHE`,
`TEKAI_AUX_CACHE`, `TEKAI_BIBTEX_CACHE`, and `TEKAI_ENGINE_CACHE`.

## JSON output

```sh
tekai build paper/main.tex --report-json
tekai check paper/main.tex --report-json --allow-warnings
tekai lint paper --report-json --allow-warnings
tekai format paper --report-json --allow-warnings
tekai format paper --check --report-json
tekai format --stdin-filepath main.tex --report-json < main.tex
tekai watch paper/main.tex --no-lint --report-json
tekai clean --dry-run --report-json
```

Build reports include cache status, PDF path, total/draft/final/PDF-producing
TeX runs, per-pass timing and rerun reasons, bibliography/index/external runs,
and preflight/preamble-format usage. `check --report-json` always includes the
lint diagnostics and counts that gated the build. When lint passes, the same
object is augmented with the normal build-report fields; when lint blocks the
build, it exits with status 1 and omits those build fields.

Format reports include `check`, `fixes_applied`, `files_changed`,
`fixes_available`, and `files_would_change`, along with the same `diagnostics`,
`error_count`, and `warning_count` fields as lint reports. Normal formatting
reports applied edits and changed paths, with zero available fixes and an empty
would-change list. Check mode reports available edits and would-change paths,
with zero applied fixes and an empty changed-file list. Diagnostics describe
the updated sources in normal mode and the unchanged sources in check mode.
JSON is the only stdout output in either mode, including when lint policy or
needed formatting changes return exit code 1. File and config errors go to
stderr and may prevent a JSON report.

## Formatting

```sh
# Format all supported sources below the current directory.
tekai format

# Format a directory using its project rules, without building a PDF.
tekai format paper --config paper/tekai.toml

# Format selected files only.
tekai format main.tex chapters/intro.tex

# Read-only CI gate for required edits and lint diagnostics.
tekai format paper --check --config paper/tekai.toml

# Apply safe fixes while accepting any remaining lint warnings.
tekai format paper --allow-warnings
```

`format` uses the existing lint fixer. It repairs dollar-math delimiters,
indentation style, and indentation in environments, display math, and
multiline square brackets. It preserves valid braced continuation indentation,
Unicode text, line endings, and the presence or absence of a final newline.
Disabled rules, suppression comments,
and verbatim content are respected. Prose wrapping, long lines, prime notation,
and structurally ambiguous math are reported without automatic rewrites.
Formatting never invokes TeX or other build tools.

File selection matches `lint`. It scans `.tex`, `.ltx`, and `.cls` extensions
case-insensitively and recursively visits directory arguments. It skips
`.git`, `target`, `build`, `.latexmk`, and `.tekai` directories, and leaves
`.sty` and other file types alone. Overlapping targets are processed once.
An explicitly named supported file is processed even inside an otherwise
ignored directory. A file argument formats that file only, without following
`\input` or `\include`. Use a directory to include its chapters, or use
`check MAIN --fix` to fix only a root document's referenced source graph.

`--stdin-filepath PATH` formats standard input instead of files and writes the
result to stdout. PATH names the source in reports, decides whether its type is
supported, and selects the nearest `tekai.toml` above it. It does not need to
exist. Other file types pass through unchanged. Unlike the file mode, remaining
lint diagnostics do not affect the exit status. `lint` accepts the same option.

| Option | Behavior |
| --- | --- |
| `--config PATH` | Use this lint config instead of `./tekai.toml`. |
| `--stdin-filepath PATH` | Format standard input as if it were PATH. |
| `--check` | Compute safe fixes and list files that would change, without writing. |
| `--report-json` | Emit the format report and lint diagnostics as JSON. |
| `-q`, `--quiet` | Suppress text summaries and diagnostics. JSON reports and file/config errors are still emitted. |
| `--allow-warnings` | Accept remaining lint warnings. Errors still fail. |
| `--fail-on-warnings` | Fail on lint warnings, which is already the default. Conflicts with `--allow-warnings`. |

After applying safe fixes, normal mode lints the updated sources. It exits
with status 0 when those sources pass lint policy, even if files changed.
Remaining errors or disallowed warnings return status 1. Fixes stay applied
when other diagnostics remain. Files are written in place, so an error on a
later file can leave earlier files formatted.

`--check` returns status 1 if any file would change, regardless of
`--allow-warnings`. It also applies lint policy to the unchanged sources.
It returns status 0 only when no fixes are needed and diagnostics pass that
policy. Invalid arguments return status 2. No formatting-specific TOML section
is needed, since both formatting modes use `[lint]` and `[lint.rules]`.

## Linting

```sh
tekai lint paper --allow-warnings
tekai check paper/main.tex --allow-warnings
tekai check paper/main.tex --fix
tekai check paper/main.tex --fix --allow-warnings
```

`lint` is read-only and scans `.tex`, `.ltx`, and `.cls` files. Package `.sty`
files remain build and watch dependencies but are not lint targets.

`check MAIN` does not sweep `MAIN`'s parent directory. It always lints the
explicit root, follows the TeX sources referenced by that document, and ignores
unreferenced sibling files. Project build environment such as `TEXINPUTS` is
applied before resolving this source graph.

`check --fix` rewrites deterministic, safe fixes, lints the updated sources,
and builds only when the remaining diagnostics pass. It currently fixes
dollar-math delimiters, indentation style, and indentation in environments,
display math, and multiline square brackets. It does not rewrite prose, long lines,
prime notation, or structurally ambiguous math. Suppression comments and disabled
rules are respected. If non-fixable warnings remain, pass `--allow-warnings` to
continue to the build. Use `format` for the same repairs without a build.

Rule identifiers currently include:

- `math/inline-dollar`, `math/display-dollar`, `math/mixed-delimiters`,
  `math/nested`, `math/prime-command`, `math/left-right`, `math/unclosed`,
  `math/unmatched-paren`, `math/unmatched-bracket`,
  `math/unclosed-environment`, and `math/unmatched-environment`;
- `env/mismatch`, `env/unclosed`, and `env/unmatched-end`;
- `indent/size`, `indent/spaces`, `indent/tabs`, `line/length`, and
  `prose/wrap`.

The default `indent_style = "tabs"` requires one tab per environment level.
Set `indent_style = "spaces"` to use `indent_size` spaces per level.
In tab mode, `indent_size` is the visual width used when `format` or
`check --fix` converts existing space indentation. The default width is 4.

With `indent_environments` enabled, each matched pair of square brackets
that spans multiple lines adds one indentation level to its contents.
This applies to standalone brackets and to arguments such as
`\twocolumn[...]` and `\usepackage[...]{...}`. A leading `]` aligns with
its opener. Nested environments and bracket pairs add their own levels.
The display math delimiters `\[` and `\]` follow `indent_display_math`.

Multiline braced arguments such as `\hypersetup{...}` may use up to one extra
indentation level per open brace. Continuation indentation is optional, so
unindented macro bodies remain valid. Leading closing braces remove their
continuation levels. Comments, escaped braces, and verbatim content do not affect
brace depth. Environment and display-math indentation still apply.

The default `prose_wrap = "unwrapped"` requires one physical source line per
prose paragraph. There is no line-length limit by default. Set
`max_line_length` to enable a limit for non-prose lines. To also limit prose,
set `prose_wrap = "hardwrap"`. Unwrapped prose is exempt from `line/length`.
Disable `prose/wrap` under `[lint.rules]` to leave prose wrapping unchecked.
The prose scanner is deliberately conservative:
it ignores command-only lines, environment boundaries, display math, comments,
and verbatim content. Neither prose mode is auto-fixable. `format` and
`check --fix` report violations without reflowing TeX source.

Set a rule to `off`, `warn`, or `error` under `[lint.rules]`. Suppress a specific
source line when needed:

```tex
Text using legacy $x$ syntax. % tekai-ignore-line math/inline-dollar

% tekai-ignore-next-line line/length
This intentionally long generated line is accepted here.
```

Omit rule names after the suppression directive to suppress all diagnostics on
the target line.

## External tools

Ordinary BibTeX runs inside Tekai and uses bundled or project bibliography
styles. It does not launch `bibtex`. PythonTeX cache metadata is decoded as
data in Rust, without launching Python or executing pickle reducers.

Biber, BibTeX variants, index/glossary tools, SVG/EPS converters, Asymptote,
MetaPost, Gnuplot, PythonTeX, and PGF externalization remain optional
compatibility workflows. They require `--external-tools` or
`[build].external_tools = true` before Tekai can launch an installed program.
That opt-in also selects system BibTeX instead of the built-in implementation.
Without it, Tekai reports an unsupported workflow rather than relying on a
program in `PATH` or substituting different output. Shell escape remains a
separate opt-in and can also run external commands.

## Exit status and troubleshooting

`tekai` returns zero only when the requested operation completes under the
selected policy. Lint warnings fail by default, unsettled builds fail after
`--max-runs`, and missing external programs fail when the document needs them.

```sh
tekai build paper/main.tex --print-command --force
tekai build paper/main.tex --report-json > build-report.json
tekai build paper/main.tex --runner latexmk
```

These commands expose executed tools, record scheduler and cache details, and
check the compatibility baseline. Use `--shell-escape` only for trusted input
because it permits TeX packages to run external commands.
