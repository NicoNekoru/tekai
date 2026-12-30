# tekai.nvim

Write, save, and see the exact PDF. Formatting, diagnostics, and live builds for
the `tekai` LaTeX build system. Neovim 0.10 or newer is required.

## The one thing to know

Open a TeX file and run `:Tekai live`. From then on, each `:w`:

1. tidies the source with Tekai's safe fixes;
2. refreshes the diagnostics;
3. rebuilds the complete PDF, which your viewer reloads.

If a build fails, the error is a diagnostic at its line, `:Tekai error` goes
there, and the viewer keeps the last good PDF. Run `:Tekai live` again to stop.

## Install

With `lazy.nvim`:

```lua
{
  "NicoNekoru/tekai",
  dir = "/path/to/tekai/editors/nvim", -- while developing from this checkout
  config = function()
    require("tekai").setup({ keymaps = true })
  end,
}
```

For a direct local install, add `editors/nvim` to `runtimepath`. The plugin
loads with useful defaults even when `setup()` is omitted. Install the CLI first
or set `executable` to an absolute development build. Live and formatting need
the CLI from this checkout or a release after 0.6.1. `:checkhealth tekai` says
whether yours is new enough and which PDF viewer will be used.

## Commands

`:Tekai` opens a menu. Each action also completes as an argument:

| Command | With `keymaps = true` | Action |
| --- | --- | --- |
| `:Tekai live [main]` | `<localleader>ll` | Turn Live on or off. |
| `:Tekai view` | `<localleader>lv` | Show the cursor's place in the PDF. |
| `:Tekai error` | `<localleader>le` | Go to the build error. |
| `:Tekai build [main]` | `<localleader>lb` | Build the PDF once. |
| `:Tekai check [main]` | `<localleader>lc` | Lint the source graph, then build. Warnings block the build by default. |
| `:Tekai format` | `<localleader>lf` | Apply the safe fixes to this buffer. |
| `:Tekai autoformat` | | Turn format on save on or off for this project. |
| `:Tekai lint [file]` | | Refresh the diagnostics. |
| `:Tekai main` | | Choose the main document, when a project has several. |
| `:Tekai open` | | Open the PDF. |
| `:Tekai log` | | Show the process log. |

The earlier `:TekaiBuild`, `:TekaiCheck`, `:TekaiPreview`, `:TekaiStop`,
`:TekaiFastPreview`, `:TekaiLint`, `:TekaiLintWorkspace`, `:TekaiOpen`, and
`:TekaiLog` commands still work. `:TekaiPreview` now starts Live.

## Statusline

`require("tekai").status()` is empty until there is something to say:

| Text | Meaning |
| --- | --- |
| `● Live 0.8 s` | The PDF is current. The last update took 0.8 seconds. |
| `◌ Live` | An update is running. |
| `✗ PDF not updated intro.tex:12` | The build failed there. |

```lua
-- lualine
sections = { lualine_x = { function() return require("tekai").status() end } }

-- or the built-in statusline
vim.o.statusline = "%f %m%=%{v:lua.require'tekai'.status()} %l:%c"
```

The statusline redraws by itself. Other components can listen for the
`User TekaiStatus` autocommand.

## PDF viewers

Tekai uses Skim, Sioyek, or Zathura when it finds one. These jump to the source
position for `:Tekai view`. Sioyek and Zathura are also told how to jump back to
this Neovim. For Skim, start Neovim with `nvim --listen /tmp/tekai-nvim` and set
Skim's *Preferences > Sync* to Custom, with command `nvim` and arguments:

```text
--server /tmp/tekai-nvim --remote-expr "v:lua.require'tekai'.inverse('%file', %line)"
```

Without one of them, Tekai opens the PDF with the system default.

## Options

These are the defaults:

```lua
require("tekai").setup({
  executable = "tekai",
  main_file = nil,   -- or "paper/main.tex"
  config_file = nil, -- nil uses the nearest tekai.toml above each source
  synctex = true,
  keymaps = false,
  format = { on_save = true, timeout_ms = 2000 },
  lint = { on_open = true, on_save = true },
  live = {
    mode = "exact", -- "fast" shows the edited paragraphs first
    auto = false,   -- turn Live on when a TeX file opens
  },
  build = { on_save = false, extra_args = {} },
  -- Add "--allow-warnings" to extra_args only when warnings should not block.
  check = { open_on_success = true, extra_args = {} },
  preview = {
    open_on_start = true,
    final_after_idle_ms = 1500, -- fast mode only; nil disables exact idle builds
    extra_args = {},            -- fast mode only
    viewer = nil, -- "skim", "sioyek", "zathura", { "mupdf" }, or function(pdf, position) ... end
  },
})
```

Root discovery checks `main_file`, `% !TEX root = ...`, the current document, and
the nearest `main.tex`. When several documents remain, Tekai asks once and
remembers the answer.

## Formatting

Saving applies the fixes that `tekai format` calls safe: indentation and math
delimiters, following `[lint]` in `tekai.toml`. Only the characters that differ
are edited, so the cursor and extmarks stay put, and `u` reverses it. In a project
without a `tekai.toml`, Tekai says so the first time. A formatter that fails or
takes longer than `timeout_ms` never blocks the save. See
[the formatting reference](../../docs/usage.md#formatting) for the exact fixes.

If you already use `conform.nvim`, set `format.on_save = false` and add:

```lua
formatters = { tekai = { command = "tekai", args = { "format", "--stdin-filepath", "$FILENAME" } } },
formatters_by_ft = { tex = { "tekai" } },
```

## Development

```sh
cd editors/nvim
nvim --headless -u NONE -l tests/run.lua
# Also run a complete live session with a real CLI:
TEKAI_TEST_EXECUTABLE=/path/to/tekai nvim --headless -u NONE -l tests/run.lua
```
