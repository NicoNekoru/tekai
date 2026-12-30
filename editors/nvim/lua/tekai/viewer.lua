local config = require("tekai.config")

local M = {}

local SKIM = "/Applications/Skim.app/Contents/SharedSupport/displayline"

--- The command a viewer runs to jump back to the source.
--- `file` and `line` are the viewer's own placeholders.
function M.inverse_command(file, line)
  return ([[%s --server '%s' --remote-expr "v:lua.require'tekai'.inverse('%s', %s)"]]):format(
    vim.v.progpath,
    vim.v.servername,
    file,
    line
  )
end

M.presets = {
  skim = {
    available = function()
      return vim.fn.executable(SKIM) == 1
    end,
    command = function(pdf, position)
      if not position then
        return { "open", "-g", "-a", "Skim", pdf }
      end
      return { SKIM, "-r", "-g", tostring(position.line), pdf, position.file }
    end,
  },
  sioyek = {
    available = function()
      return vim.fn.executable("sioyek") == 1
    end,
    command = function(pdf, position)
      local args = { "sioyek", "--reuse-window", "--inverse-search", M.inverse_command("%1", "%2") }
      if position then
        vim.list_extend(args, {
          "--forward-search-file",
          position.file,
          "--forward-search-line",
          tostring(position.line),
        })
      end
      return vim.list_extend(args, { pdf })
    end,
  },
  zathura = {
    available = function()
      return vim.fn.executable("zathura") == 1
    end,
    command = function(pdf, position)
      local args = { "zathura", "-x", M.inverse_command("%{input}", "%{line}") }
      if position then
        vim.list_extend(args, {
          "--synctex-forward",
          ("%d:%d:%s"):format(position.line, position.column, position.file),
        })
      end
      return vim.list_extend(args, { pdf })
    end,
  },
}

local function selected()
  local viewer = config.options.preview.viewer
  if type(viewer) == "string" then
    return M.presets[viewer], viewer
  elseif viewer == nil then
    for _, name in ipairs({ "skim", "sioyek", "zathura" }) do
      if M.presets[name].available() then
        return M.presets[name], name
      end
    end
  end
end

--- Show the PDF, at a source position when one is given.
---@return string? error
---@return boolean? positioned
function M.open(pdf, position)
  local viewer = config.options.preview.viewer
  if type(viewer) == "function" then
    local ok, err = pcall(viewer, pdf, position)
    return not ok and tostring(err) or nil, true
  elseif type(viewer) == "table" and #viewer > 0 then
    local args = vim.list_extend(vim.deepcopy(viewer), { pdf })
    return vim.fn.jobstart(args, { detach = true }) <= 0 and ("cannot run " .. args[1]) or nil, false
  end
  local preset, name = selected()
  if type(viewer) == "string" and not preset then
    return ("unknown viewer %q"):format(viewer)
  elseif preset then
    local started, job = pcall(vim.fn.jobstart, preset.command(pdf, position), { detach = true })
    return (not started or job <= 0) and ("cannot run " .. name) or nil, true
  end
  local _, err = vim.ui.open(pdf)
  return err and tostring(err) or nil, false
end

--- For :checkhealth.
function M.describe()
  local viewer = config.options.preview.viewer
  if type(viewer) == "function" then
    return "a custom function", true
  elseif type(viewer) == "table" then
    return table.concat(viewer, " "), false
  end
  local preset, name = selected()
  return preset and name or "the system default", preset ~= nil
end

return M
