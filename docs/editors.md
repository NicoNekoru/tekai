# Editor integrations

Tekai includes independently packageable integrations for VS Code and Neovim.
They invoke the installed `tekai` executable rather than embedding a second
compiler or linter, so editor, terminal, and CI behavior all use the same
`tekai.toml` policy.

| Editor | Package | Diagnostics | Preview |
| --- | --- | --- | --- |
| VS Code | [`editors/vscode`](../editors/vscode/README.md) | Problems panel on open/save, lint, strict check, or live build | PDF.js tab with forward/inverse SyncTeX, or system viewer |
| Neovim | [`editors/nvim`](../editors/nvim/README.md) | `vim.diagnostic` on open/save, command, or live build | Skim, Sioyek, or Zathura with forward/inverse SyncTeX, or any viewer |

## Shared behavior

Both integrations follow the same rules, so moving between them needs no
relearning:

- Saving is the only trigger. It formats, lints, and, while Live is on, updates
  the PDF.
- Live is one switch. The PDF it shows is the complete, exact document.
- One indicator says whether the PDF matches the source. A failed update keeps
  the last good PDF and names the file and line.
- Automatic work never interrupts. Messages appear only for something the user
  asked for, or once when a new kind of problem starts.
- Formatting edits only what differs, never blocks a save, and can be turned
  off per project.

## Root documents

The VS Code package also supplies project-aware bibliography and label
completion, citation/reference hover and definitions, section outlines, and
snippets. Syntax highlighting uses VS Code's built-in grammars. LaTeX Workshop
is optional; when enabled, Tekai defers editing providers to it without giving
up Tekai builds, diagnostics, the PDF viewer, or SyncTeX. See the VS Code README
for the companion setup. SyncTeX navigation requires the standalone `synctex`
utility in addition to Tekai.

VS Code passes the nearest `tekai.toml` explicitly for each linted source file,
and groups workspace lint by config. Root-document commands use the nearest
config above the root TeX file. An explicit `tekai.configFile` overrides discovery.

Both integrations resolve a multi-file document in this order:

1. the editor-specific `mainFile`/`main_file` setting;
2. a magic comment in the current file;
3. the current file when it contains a document preamble;
4. a discoverable `main.tex` or unambiguous document root.

The shared magic-comment form is:

```tex
% !TEX root = ../main.tex
```

Set the root explicitly when a workspace contains several independent papers.

## CLI contract

Lint clients run:

```sh
tekai lint FILE --report-json
```

Editors decode the JSON report even when warnings give the lint process a
nonzero status. Interactive checks keep Tekai's normal policy—warnings block
the build—unless the user explicitly configures `--allow-warnings`.

Check commands use `tekai check MAIN --report-json`; its diagnostic array is the
exact source graph and policy that gated the accompanying build. Editors should
replace their Tekai diagnostic namespace from that array so annotations cannot
drift from the explicit check result.

Formatting clients send the buffer, saved or not, and apply the result:

```sh
tekai format --stdin-filepath FILE --report-json --config CONFIG < buffer
```

The JSON has the complete text in `formatted`, `fixes_applied`, and the lint
diagnostics that remain. Without `--report-json`, stdout is the formatted text.
Remaining diagnostics never fail this command, so generic formatter plugins can
use it as a filter. Safe fixes keep the number of lines, which lets a client turn
the result into small per-line edits. See [Formatting](usage.md#formatting).

Build clients consume `pdf_path` from `tekai build MAIN --report-json`. Live
uses the CLI's own watcher and dependency graph:

```sh
tekai watch MAIN --no-lint --synctex --report-json
```

Each line on stdout is one [watch event](usage.md#watch-events). `--no-lint`
leaves diagnostics to the editor, which already lints on save.

The editor only owns process lifecycle, diagnostics presentation, root
selection, and PDF opening. Tekai continues to own build modes, caching,
dependencies, auxiliary tools, and lint policy.
