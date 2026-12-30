local M = {}

M.defaults = {
  executable = "tekai",
  main_file = nil,
  config_file = nil,
  -- Emit SyncTeX data, so the viewer and the source can find each other.
  synctex = true,
  -- Buffer-local mappings under <localleader>. See the README for the keys.
  keymaps = false,
  format = {
    -- Safe fixes only: indentation and math delimiters, from [lint] in tekai.toml.
    on_save = true,
    timeout_ms = 2000,
  },
  lint = {
    on_save = true,
    on_open = true,
  },
  live = {
    -- "exact" rebuilds the complete PDF on each save. "fast" first shows only
    -- the edited paragraphs, then the complete PDF after an idle pause.
    mode = "exact",
    -- Turn Live on when a TeX file opens.
    auto = false,
  },
  build = {
    on_save = false,
    extra_args = {},
  },
  check = {
    open_on_success = true,
    extra_args = {},
  },
  preview = {
    open_on_start = true,
    final_after_idle_ms = 1500,
    extra_args = {},
    -- nil finds Skim, Sioyek, or Zathura, then falls back to vim.ui.open.
    -- "skim", "sioyek", and "zathura" select one. A list is executed with the
    -- PDF appended. A function receives the PDF path and, for :Tekai view,
    -- { file = ..., line = ..., column = ... }.
    viewer = nil,
  },
}

M.options = vim.deepcopy(M.defaults)

function M.setup(options)
  M.options = vim.tbl_deep_extend("force", vim.deepcopy(M.defaults), options or {})
  return M.options
end

return M
