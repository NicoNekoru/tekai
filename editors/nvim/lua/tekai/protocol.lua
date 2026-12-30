local M = {}

function M.magic_root(source)
  local count = 0
  for line in (source .. "\n"):gmatch("(.-)\r?\n") do
    count = count + 1
    if count > 50 then
      break
    end
    local root = line:match("^%s*%%%s*!%s*[Tt][Ee][Xx]%s+[Rr][Oo][Oo][Tt]%s*=%s*(.-)%s*$")
    if root and root ~= "" then
      local quote, value = root:match("^([\"'])(.*)%1$")
      return quote and value or root
    end
  end
  return nil
end

function M.decode_lint(stdout)
  local ok, report = pcall(vim.json.decode, stdout)
  if not ok or type(report) ~= "table" or type(report.diagnostics) ~= "table" then
    return nil, "Tekai returned an invalid lint report"
  end
  for _, diagnostic in ipairs(report.diagnostics) do
    if
      type(diagnostic) ~= "table"
      or type(diagnostic.path) ~= "string"
      or type(diagnostic.line) ~= "number"
      or type(diagnostic.column) ~= "number"
      or (diagnostic.severity ~= "warning" and diagnostic.severity ~= "error")
      or type(diagnostic.rule) ~= "string"
      or type(diagnostic.message) ~= "string"
    then
      return nil, "Tekai returned an invalid diagnostic"
    end
  end
  return report
end

function M.decode_build(stdout)
  local ok, report = pcall(vim.json.decode, stdout)
  if not ok or type(report) ~= "table" or type(report.elapsed_ms) ~= "number" then
    return nil, "Tekai returned an invalid build report"
  end
  return report
end

function M.decode_check(stdout)
  local report, err = M.decode_lint(stdout)
  if not report then
    return nil, err:gsub("lint report", "check report")
  end
  if report.elapsed_ms ~= nil and type(report.elapsed_ms) ~= "number" then
    return nil, "Tekai returned an invalid check build report"
  end
  if report.pdf_path ~= nil and type(report.pdf_path) ~= "string" then
    return nil, "Tekai returned an invalid check PDF path"
  end
  return report
end

function M.decode_format(stdout)
  local ok, report = pcall(vim.json.decode, stdout)
  if not ok or type(report) ~= "table" or type(report.formatted) ~= "string" then
    return nil, "Tekai returned an invalid format report"
  end
  return report
end

--- One line of `tekai watch --report-json`. Newer event types are ignored.
function M.decode_event(line)
  local ok, event = pcall(vim.json.decode, line, { luanil = { object = true } })
  if not ok or type(event) ~= "table" or type(event.event) ~= "string" then
    return nil, "Tekai returned an invalid live event"
  end
  return event
end

--- TeX errors with their source, from a failed build's message.
function M.tex_errors(message, directory)
  local errors = {}
  for line in (message .. "\n"):gmatch("(.-)\r?\n") do
    local file, number, text = line:match("^(.+%.%a+):(%d+):%s*(.+)$")
    local extension = file and file:match("%.(%a+)$"):lower()
    if
      file
      and vim.tbl_contains({ "tex", "ltx", "sty", "cls", "aux", "bbl" }, extension)
      and tonumber(number) > 0
      and not text:find("==> Fatal error", 1, true)
    then
      local absolute = file:sub(1, 1) == "/" and file or vim.fs.joinpath(directory, file)
      table.insert(errors, { file = vim.fs.normalize(absolute), line = tonumber(number), message = text })
    end
  end
  return errors
end

--- What to do about a command that failed before it read the document.
function M.installation_problem(stderr)
  for _, flag in ipairs({ "--stdin-filepath", "--report-json" }) do
    if stderr and stderr:find(("unexpected argument '%s'"):format(flag), 1, true) then
      return "this feature needs a newer Tekai. Run: brew upgrade tekai"
    end
  end
end

return M
