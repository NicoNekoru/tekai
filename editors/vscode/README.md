# Tekai for VS Code

Write, save, and see the exact PDF beside your source. Use it alone or alongside
LaTeX Workshop's editing tools. No latexmk or language server is required.

## The one thing to know

Open a TeX file and press the preview button in its title bar, or
Cmd+Alt+W (Ctrl+Alt+W). That turns **Live** on. From then on, each save:

1. tidies the source with Tekai's safe fixes;
2. refreshes the lint results in Problems;
3. rebuilds the complete PDF and swaps it in place, at the position you were
   reading.

Live stays on until you turn it off, including after you reopen the window. It
also follows figures, bibliographies, and other inputs that change outside the
editor, and restarts by itself when you save `tekai.toml`.

The status bar has one Tekai item. It answers one question: is this PDF the
document I wrote?

| Status | Meaning |
| --- | --- |
| `○ Tekai` | Live is off. |
| `● Live 0.8 s` | The PDF is current. The last update took 0.8 seconds. |
| `⟳ Live` | An update is running. |
| `⊗ PDF not updated intro.tex:12` | The build failed there. The last good PDF stays open. |

Click it for every other action. When a build fails, the PDF shows the error in
a banner. Click the banner to go to the line.

## Features

- Live exact PDF updates on save, plus one-shot builds and checks.
- Format on save, Format Document, and a quick fix, all using the same safe
  fixes as `tekai format`.
- Lint diagnostics on open/save and compiler errors at their source line.
- Bundled PDF.js preview with selectable text, links, search, zoom, and page
  controls. Updates never flash or lose your place. No CDN or local HTTP server.
- Forward SyncTeX from the cursor and inverse SyncTeX by double-clicking the PDF.
- Project-aware citation completion for BibTeX and BibLaTeX. Search by key,
  author, year, or title; accepting a result inserts only the citation key.
- Label completion, citation/reference hover and Go to Definition, section
  outline, paired-environment snippets, and common LaTeX snippets. Syntax
  highlighting comes from VS Code's built-in LaTeX and BibTeX grammars.
- Root discovery from `tekai.mainFile`, `% !TEX root`, the current document,
  the nearest `main.tex`, or an unambiguous workspace root.

The citation index follows `\input`, `\include`, `\subfile`, `\bibliography`,
and BibLaTeX resource declarations. It includes unsaved TeX and bibliography
buffers, handles nested BibTeX fields and string concatenation, and never mixes
in unrelated workspace bibliographies. Inline `\bibitem` entries also work.
This is a static source index, not a TeX macro interpreter; macro-generated paths
and bibliography keys require literal declarations to be indexed.

`tekai.languageFeatures` defaults to `auto`. If LaTeX Workshop is enabled, Tekai
leaves all completions, snippets, hover, definitions, and outlines to Workshop.
Without Workshop, Tekai supplies its own. Set `native` to force Tekai's providers
or `off` to leave editing to another extension. Builds, diagnostics, PDF viewing,
and SyncTeX work in every mode.

## Install from this checkout

```sh
cd editors/vscode
npm ci
npm run package
code --install-extension tekai-0.4.0.vsix --force
```

Install the CLI first (`brew install NicoNekoru/tap/tekai`) or set
`tekai.executable` to an absolute development build. Live and formatting need the
CLI from this checkout or a release after 0.6.1. With an older one, Tekai says how
to upgrade, and one-shot builds, checks, and lint keep working. SyncTeX navigation also needs
the `synctex` command-line utility, available with TeX Live or as a standalone
build from [the SyncTeX project](https://github.com/jlaurens/synctex).
Set `tekai.synctex.executable` if it is not on VS Code's PATH. On macOS,
`/Library/TeX/texbin/synctex` is detected automatically. PDF viewing and
completion work without this utility.

Set `workbench.editorAssociations["*.pdf"]` to `"tekai.pdfPreview"` if you want
Tekai to open PDFs by default. Texpresso is not needed for this workflow.

## Using LaTeX Workshop alongside Tekai

Workshop supplies more extensive package-aware command completion, editing
tools, and bibliography support. Tekai still owns checks, live compilation,
diagnostics, and source/PDF navigation. This is similar to using VimTeX with the
Neovim integration. Keep the native Tekai PDF viewer: it uses the PDF path
reported by the compiler, including custom output directories, without needing
to keep a second extension's path settings in sync.

Disable Workshop's automatic compiler and linters, and replace its recipes so
even an explicit Workshop build uses Tekai:

```json
{
  "tekai.languageFeatures": "auto",
  "latex-workshop.latex.autoBuild.run": "never",
  "latex-workshop.linting.chktex.enabled": false,
  "latex-workshop.linting.lacheck.enabled": false,
  "latex-workshop.latex.autoClean.run": "never",
  "latex-workshop.latex.autoBuild.cleanAndRetry.enabled": false,
  "latex-workshop.latex.build.enableMagicComments": false,
  "latex-workshop.latex.build.fromFolder": ".",
  "latex-workshop.latex.recipe.default": "first",
  "latex-workshop.latex.recipes": [{ "name": "Tekai", "tools": ["tekai"] }],
  "latex-workshop.latex.tools": [{
    "name": "tekai",
    "command": "tekai",
    "args": ["build", "%DOC_EXT%", "--synctex"]
  }],
  "workbench.editorAssociations": { "*.pdf": "tekai.pdfPreview" }
}
```

Use an absolute executable path if needed. Disabling Workshop magic comments
prevents `% !TEX program` from selecting another compiler, but also disables
Workshop's `% !TEX root` handling. Tekai's commands still honor root comments;
use them for multi-root projects, custom `tekai.mainFile`/`configFile`, and strict
checks. The fallback Workshop recipe discovers its own root and does not read
Tekai extension settings. Both discover the nearest `tekai.toml` above the root
document. Relative output paths are resolved from the process working directory.

For a nested paper that normally builds from its own directory, set these in
the workspace settings and match Workshop's output path to `[build].out_dir`:

```json
{
  "tekai.workingDirectory": "document",
  "latex-workshop.latex.build.fromFolder": "",
  "latex-workshop.latex.outDir": "%DIR%/output/pdf"
}
```

The default `tekai.workingDirectory` is `workspace` for compatibility. This
setting affects builds, checks, and live preview, not root/config-file paths.

Use Tekai's build, preview, and SyncTeX buttons. If both extensions compete for
shortcuts, add these to your user `keybindings.json` on macOS, replacing `cmd`
with `ctrl` on Windows/Linux:

```json
[
  { "key": "cmd+alt+b", "command": "tekai.build", "when": "editorLangId == latex || editorLangId == tex" },
  { "key": "cmd+alt+c", "command": "tekai.check", "when": "editorLangId == latex || editorLangId == tex" },
  { "key": "cmd+alt+j", "command": "tekai.forwardSync", "when": "editorLangId == latex || editorLangId == tex" },
  { "key": "cmd+alt+w", "command": "tekai.toggleWatch", "when": "editorLangId == latex || editorLangId == tex" },
  { "key": "cmd+alt+v", "command": "tekai.openPdf", "when": "editorLangId == latex || editorLangId == tex" }
]
```

## Formatting on save

Saving a `.tex`, `.ltx`, or `.cls` file applies Tekai's safe fixes: indentation
and math delimiters, following `[lint]` in the nearest `tekai.toml`. Only the
characters that differ are edited, so the cursor, selections, and folds stay
put. One undo reverses it. Timed auto save (`files.autoSave: afterDelay`) never
reformats, because it can fire in the middle of a word.

In a project without a `tekai.toml`, Tekai says so the first time a save changes
the source, and offers **Undo and Turn Off Here**. The setting is
`tekai.format.onSave`. You can also switch it from the status bar menu.

Format Document uses the same fixes. With LaTeX Workshop enabled, Format Document
follows `tekai.languageFeatures`, while format on save works either way. If you
already use `editor.formatOnSave` with Tekai as the default formatter, the source
is formatted once, by VS Code. See
[the formatting reference](../../docs/usage.md#formatting) for the exact fixes.

## Live modes

`tekai.live.mode` is `exact` by default: each save rebuilds the complete, final
PDF. It shares its cache with `Build PDF`, so an explicit build afterwards only
confirms that nothing changed.

Set it to `fast` for documents whose exact build is too slow to wait for. Each
save then first shows only the paragraphs around the edit, with placeholder
graphics. The complete PDF returns after `tekai.preview.finalAfterIdleMs`.

## Commands

### Project configuration

Without a `tekai.configFile` override, linting searches upward from each source
file for the nearest `tekai.toml`. Workspace lint groups files by their config;
one paper's rules do not spill into another. Builds, checks, fast preview, and
watch use the nearest config above the root TeX document. Each command passes
the selected path explicitly as `--config`, visible along with its working
directory in Tekai output. Nearest configs replace parent configs, not merge.

`tekai.configFile` takes precedence and accepts an absolute path or a path
relative to the containing workspace. Configs are read afresh on each command.
Saving a TOML file refreshes lint diagnostics for open TeX files unless lint is
manual, and restarts Live with the new settings.
Invalid configs report an error instead of silently falling back to defaults.

Compiler/linter settings come from TOML; VS Code still controls editor behavior
and explicit command flags. In particular, `tekai.synctex.enabled` adds
`--synctex`, fast preview adds `--once --fast`, and `*.extraArgs` take precedence
over TOML. These are deliberate command overrides; other build and lint policy
stays in TOML.

### Available commands

| Command | macOS shortcut | Windows/Linux shortcut |
| --- | --- | --- |
| `Tekai: Toggle Live` | Cmd+Alt+W | Ctrl+Alt+W |
| `Tekai: Show Cursor in PDF` | Cmd+Alt+J | Ctrl+Alt+J |
| `Tekai: Build PDF` | Cmd+Alt+B | Ctrl+Alt+B |
| `Tekai: Check, Build, and Open PDF` | Cmd+Alt+C | Ctrl+Alt+C |

The editor title shows Live, and Show Cursor in PDF once there is a PDF. Build
and check are in its overflow menu. The Command Palette also includes format,
lint-file/workspace, go to build error, choose main document, fast preview, open
PDF, show output, and check installation.

In a workspace with several papers, Tekai asks once which document to build and
remembers the answer. `Tekai: Choose Main Document` changes it.

Explicit builds save dirty TeX/BibTeX sources in the current workspace. Checks
replace Tekai's diagnostics with the exact source graph that gated the build.
Warnings block checks by default. A blocked check opens Problems and reports
the counts, first issue, and the fact that compilation did not run. Tekai output
lists all diagnostics with their source locations and help text.
Choose **Build with Warnings Once** in the warning notification or run
`Tekai: Check and Build with Warnings Once` to allow warnings for that build.
The next ordinary check remains strict, and lint errors always block checks.
For a persistent override, set `tekai.check.extraArgs: ["--allow-warnings"]`.
Lint never stops Live from updating the PDF.
All build modes emit SyncTeX maps unless `tekai.synctex.enabled` is false.
An older PDF may have no map. Open its root TeX file and run `Tekai: Build PDF`,
then navigate in the PDF opened by that build. Forward sync rebuilds a missing
map automatically; inverse sync cannot safely infer the source of an arbitrary
PDF and instead explains how to rebuild. Compressed and plain SyncTeX maps work.

Forward sync opens the embedded preview even when the normal viewer is external.
Double-click a PDF location to focus its source line. Cmd/Ctrl+F searches PDF
text; Enter and Shift+Enter move between matches. PDFs refresh after rebuilds
without resetting zoom and scroll. Remembered root/PDF pairs survive window
reloads and respect custom output paths returned by Tekai.

A new PDF is laid out and drawn behind the current one, then takes its place.
Failed builds keep the previous PDF visible, with a notice that it is stale.
While Live is on, the PDF file itself is also only ever replaced by a complete
one, so other viewers and a reopened window never see a partial document.

Compiler errors appear in Problems with their source file and line when using
the CLI built from this checkout. Its quiet/JSON failure output includes the
first TeX error and log path. Older CLI builds only provide a generic exit code.
Successful builds clear compiler errors without clearing unrelated lint results.

For multi-file documents, either set:

```json
{
  "tekai.mainFile": "paper/main.tex"
}
```

or put this near the top of an included TeX file:

```tex
% !TEX root = ../main.tex
```

Use `tekai.preview.viewer = "external"` to open normal builds in the system
viewer. Embedded SyncTeX navigation still uses the Tekai tab. Restricted Mode
permits completion and PDF viewing but never launches compiler or SyncTeX
processes.

## Development

```sh
npm run check
npm test
npm run test:integration
```

The integration runner uses an isolated temporary workspace and VS Code profile.
Set `VSCODE_EXECUTABLE` to an existing VS Code executable to avoid downloading
a test editor. Set both `TEKAI_EXECUTABLE` and `SYNCTEX_EXECUTABLE` to absolute
paths to also test strict check diagnostics, a real build, a rendered PDF,
source/PDF round trips, and watch startup/shutdown.
Set `WORKSHOP_EXTENSION_PATH` to an installed Workshop extension directory for a
second run with both extensions enabled. It checks that providers do not
duplicate each other and that Workshop's Tekai recipe builds with SyncTeX.
