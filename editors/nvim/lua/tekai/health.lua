local M = {}

function M.check()
  vim.health.start("tekai.nvim")
  local options = require("tekai.config").options
  if vim.fn.executable(options.executable) == 1 then
    vim.health.ok(("found executable: %s"):format(options.executable))
    local result = vim.system({ options.executable, "--version" }, { text = true }):wait(3000)
    if result.code == 0 then
      vim.health.info(vim.trim(result.stdout))
    else
      vim.health.warn("could not read the Tekai version")
    end
    local probe = vim
      .system({ options.executable, "format", "--stdin-filepath", "probe.tex" }, { text = true, stdin = "" })
      :wait(3000)
    if probe.code == 0 then
      vim.health.ok("supports format on save and Live")
    else
      vim.health.error("this version is too old for format on save and Live", { "Run: brew upgrade tekai" })
    end
  else
    vim.health.error(("executable not found: %s"):format(options.executable), {
      "Install Tekai or set require('tekai').setup({ executable = '/path/to/tekai' })",
    })
  end
  local name, positions = require("tekai.viewer").describe()
  if positions then
    vim.health.ok(("PDF viewer: %s, with source and PDF navigation"):format(name))
  else
    vim.health.info(("PDF viewer: %s. Skim, Sioyek, and Zathura can also jump between source and PDF."):format(name))
  end
end

return M
