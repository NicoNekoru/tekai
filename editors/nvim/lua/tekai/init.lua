local config = require("tekai.config")
local edits = require("tekai.edits")
local protocol = require("tekai.protocol")
local root = require("tekai.root")
local status = require("tekai.status")
local store = require("tekai.store")
local viewer = require("tekai.viewer")

local M = {}

M.namespace = vim.api.nvim_create_namespace("tekai")
-- Compiler errors and lint results are cleared by different events.
M.build_namespace = vim.api.nvim_create_namespace("tekai-build")
M._state = {
  lint_jobs = {},
  build_job = nil,
  live = nil, ---@type { job: vim.SystemObj, main: string }?
  last_pdf = nil,
  pdfs = {},
  errors = {},
  log = {},
  reported = {},
}

local LINTED = { "*.tex", "*.ltx", "*.cls" }

local function notify(message, level)
  vim.notify(message, level or vim.log.levels.INFO, { title = "Tekai" })
end

local function append_log(text)
  if not text or text == "" then
    return
  end
  for line in (text .. "\n"):gmatch("(.-)\r?\n") do
    if line ~= "" then
      table.insert(M._state.log, line)
    end
  end
  while #M._state.log > 2000 do
    table.remove(M._state.log, 1)
  end
end

--- For work that runs on every save. The same trouble is news only once.
local function notify_once(message, level)
  append_log(message)
  if not M._state.reported[message] then
    M._state.reported[message] = true
    notify(message, level)
  end
end

local function is_absolute(filename)
  return filename:sub(1, 1) == "/" or filename:match("^%a:[/\\]") ~= nil
end

local function absolute(filename, cwd)
  if is_absolute(filename) then
    return vim.fs.normalize(filename)
  end
  return vim.fs.normalize(vim.fs.joinpath(cwd, filename))
end

--- Pass the governing project file explicitly. `lint` and `format` would
--- otherwise only look in their working directory.
local function config_args(source, cwd)
  local filename = config.options.config_file
  if type(filename) == "string" and filename ~= "" then
    return { "--config", absolute(filename, cwd) }
  end
  local nearest = root.project_config(source)
  return nearest and { "--config", nearest } or {}
end

local function extend(target, values)
  for _, value in ipairs(values or {}) do
    table.insert(target, tostring(value))
  end
  return target
end

local function command(args)
  local result = extend({ config.options.executable }, args)
  local quoted = vim.tbl_map(vim.fn.shellescape, result)
  append_log("$ " .. table.concat(quoted, " "))
  return result
end

--- vim.system raises when the executable does not exist.
local function run(args, options, on_exit)
  local ok, job = pcall(vim.system, args, options, on_exit)
  if ok then
    return job
  end
  append_log(tostring(job))
  return nil,
    config.options.executable == "tekai" and "Tekai is not installed. Run: brew install NicoNekoru/tap/tekai"
      or ("cannot run " .. config.options.executable)
end

--- Find the main document, asking once per project when there are several.
local function with_main(override, action)
  local main, err, candidates = root.resolve(0, override)
  if main then
    return action(main)
  elseif not candidates then
    return notify(err, vim.log.levels.ERROR)
  end
  M.choose_main(candidates, action)
end

function M.choose_main(candidates, action)
  local directory = root.project_dir(vim.api.nvim_buf_get_name(0))
  if not candidates then
    local main, err, found = root.resolve(0)
    candidates = found or (main and { main })
    if not candidates then
      return notify(err, vim.log.levels.ERROR)
    end
  end
  vim.ui.select(candidates, {
    prompt = "Which document should Tekai build?",
    format_item = function(filename)
      return vim.fs.relpath and vim.fs.relpath(directory, filename) or filename
    end,
  }, function(choice)
    if choice then
      store.set(directory, "main", choice)
      if action then
        action(choice)
      end
    end
  end)
end

-- Diagnostics ---------------------------------------------------------------

local function diagnostic_for(item)
  local message = item.message
  if type(item.help) == "string" and item.help ~= "" then
    message = message .. "\n" .. item.help
  end
  local line = math.max(0, item.line - 1)
  local column = math.max(0, item.column - 1)
  return {
    lnum = line,
    col = column,
    end_lnum = line,
    end_col = column + 1,
    severity = item.severity == "error" and vim.diagnostic.severity.ERROR or vim.diagnostic.severity.WARN,
    source = "tekai",
    code = item.rule,
    message = message,
  }
end

local function apply_diagnostics(report, cwd, reset_all)
  if reset_all then
    vim.diagnostic.reset(M.namespace)
  end
  local grouped = {}
  for _, item in ipairs(report.diagnostics) do
    local filename = absolute(item.path, cwd)
    grouped[filename] = grouped[filename] or {}
    table.insert(grouped[filename], diagnostic_for(item))
  end
  for filename, diagnostics in pairs(grouped) do
    vim.diagnostic.set(M.namespace, vim.fn.bufadd(filename), diagnostics, {})
  end
end

local function clear_failure()
  M._state.errors = {}
  vim.diagnostic.reset(M.build_namespace)
end

--- Put TeX errors where they happened and return one line about the first.
local function show_failure(main, message)
  clear_failure()
  local directory = vim.fs.dirname(main)
  local errors = protocol.tex_errors(message, directory)
  M._state.errors = errors
  local grouped = {}
  for _, item in ipairs(errors) do
    grouped[item.file] = grouped[item.file] or {}
    table.insert(grouped[item.file], {
      lnum = item.line - 1,
      col = 0,
      severity = vim.diagnostic.severity.ERROR,
      source = "tekai",
      code = "tex/compile",
      message = item.message,
    })
  end
  for filename, diagnostics in pairs(grouped) do
    vim.diagnostic.set(M.build_namespace, vim.fn.bufadd(filename), diagnostics, {})
  end
  local first = errors[1]
  local summary = first and first.message or vim.trim(message):match("^[^\n]*"):gsub("^Error:%s*", "")
  local location
  if first then
    local prefix = directory .. "/"
    local name = vim.startswith(first.file, prefix) and first.file:sub(#prefix + 1) or first.file
    location = name .. ":" .. first.line
  end
  status.update({ busy = vim.NIL, failure = { summary = summary, location = location } })
  return location and (location .. ": " .. summary) or summary
end

local function record_build(main, cwd, report)
  if type(report.pdf_path) == "string" then
    M._state.last_pdf = absolute(report.pdf_path, cwd)
    M._state.pdfs[main] = M._state.last_pdf
  end
  clear_failure()
  -- Finding nothing to do says nothing about how long an update takes.
  status.update({ busy = vim.NIL, failure = vim.NIL, elapsed_ms = not report.skipped and report.elapsed_ms or nil })
end

--- Jump to the first error of the last build.
function M.goto_error()
  local first = M._state.errors[1]
  if not first then
    return notify("the last build has no source error")
  end
  M.inverse(first.file, first.line)
end

-- Formatting ----------------------------------------------------------------

local function format_enabled(filename)
  local saved = store.get(root.project_dir(filename), "format")
  if saved ~= nil then
    return saved
  end
  return config.options.format.on_save
end

--- Apply Tekai's safe fixes to a buffer, saved or not.
---@return integer? fixes
---@return string? error
function M.format(bufnr)
  bufnr = (bufnr == nil or bufnr == 0) and vim.api.nvim_get_current_buf() or bufnr
  local filename = vim.api.nvim_buf_get_name(bufnr)
  if filename == "" then
    return nil, "current buffer has no file"
  end
  local cwd = root.project_dir(filename)
  local lines = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  local args = command(
    extend({ "format", "--stdin-filepath", filename, "--report-json" }, config_args(filename, cwd))
  )
  local job, problem = run(args, { cwd = cwd, stdin = table.concat(lines, "\n") .. "\n" })
  if not job then
    return nil, problem
  end
  local result = job:wait(config.options.format.timeout_ms)
  if result.code ~= 0 then
    return nil,
      protocol.installation_problem(result.stderr)
        or ("could not format: " .. (vim.trim(result.stderr or "") ~= "" and vim.trim(result.stderr) or "timed out"))
  end
  local report, err = protocol.decode_format(result.stdout or "")
  if not report then
    return nil, err
  end
  local formatted = vim.split(report.formatted:gsub("\n$", ""), "\n", { plain = true })
  return edits.apply(bufnr, formatted) > 0 and (report.fixes_applied or 0) or 0
end

local function format_on_save(bufnr)
  local filename = vim.api.nvim_buf_get_name(bufnr)
  if not format_enabled(filename) then
    return
  end
  local fixes, err = M.format(bufnr)
  if err then
    -- A formatter must never stand between the user and a saved file.
    return notify_once(err, vim.log.levels.WARN)
  end
  local project = root.project_dir(filename)
  -- A project file with rules in it is already a decision to use them.
  if fixes > 0 and not root.project_config(filename) and not store.get(project, "format_explained") then
    store.set(project, "format_explained", true)
    vim.schedule(function()
      notify(
        ("tidied %s on save (%d changes to indentation and math delimiters). Undo with u. Turn off for this project with :Tekai autoformat"):format(
          vim.fs.basename(filename),
          fixes
        )
      )
    end)
  end
end

function M.toggle_format_on_save()
  local filename = vim.api.nvim_buf_get_name(0)
  local enabled = not format_enabled(filename)
  store.set(root.project_dir(filename), "format", enabled)
  notify("format on save is " .. (enabled and "on" or "off") .. " for this project")
end

-- Lint ----------------------------------------------------------------------

function M.lint(filename, options)
  options = options or {}
  local target = filename
  if not target or target == "" then
    target = vim.api.nvim_buf_get_name(0)
  end
  if target == "" then
    notify("current buffer has no file", vim.log.levels.ERROR)
    return
  end
  target = absolute(target, vim.uv.cwd())
  local cwd = root.project_dir(target)
  local source = vim.fn.isdirectory(target) == 1 and vim.fs.joinpath(target, "main.tex") or target
  local args = command(extend({ "lint", target, "--report-json" }, config_args(source, cwd)))

  local previous = M._state.lint_jobs[target]
  if previous then
    previous:kill(15)
  end
  local job, problem
  job, problem = run(args, { cwd = cwd, text = true }, function(result)
    vim.schedule(function()
      if M._state.lint_jobs[target] ~= job then
        return
      end
      M._state.lint_jobs[target] = nil
      append_log(result.stderr)
      local report, err = protocol.decode_lint(result.stdout or "")
      if not report then
        if result.code ~= 143 then
          notify_once(err .. (result.stderr ~= "" and (": " .. vim.trim(result.stderr)) or ""), vim.log.levels.ERROR)
        end
        return
      end
      -- Replace the old marks only now. Clearing them first would make every
      -- save flicker.
      local target_buf = vim.fn.bufnr(target)
      if target_buf >= 0 then
        vim.diagnostic.reset(M.namespace, target_buf)
      end
      apply_diagnostics(report, cwd, options.workspace == true)
      if options.notify then
        notify(("lint: %d error(s), %d warning(s)"):format(report.error_count or 0, report.warning_count or 0))
      end
    end)
  end)
  if not job then
    return notify_once(problem, vim.log.levels.ERROR)
  end
  M._state.lint_jobs[target] = job
  return job
end

function M.lint_workspace(directory)
  local cwd = directory and absolute(directory, vim.uv.cwd()) or vim.uv.cwd()
  M.lint(cwd, { workspace = true, notify = true })
end

-- One-shot builds -----------------------------------------------------------

local function start_build(main, args, label, on_result)
  if M._state.build_job then
    M._state.build_job:kill(15)
  end
  local cwd = root.command_cwd(main)
  local job, problem
  job, problem = run(command(args), { cwd = cwd, text = true }, function(result)
    vim.schedule(function()
      if M._state.build_job ~= job then
        return
      end
      M._state.build_job = nil
      append_log(result.stderr)
      on_result(result, cwd)
    end)
  end)
  if not job then
    return notify(problem, vim.log.levels.ERROR)
  end
  M._state.build_job = job
  status.update({ busy = label })
  return job
end

local function shared_args(main, args)
  extend(args, config_args(main, root.command_cwd(main)))
  if config.options.synctex then
    table.insert(args, "--synctex")
  end
  return args
end

function M.build(main_override, options)
  options = options or {}
  return with_main(main_override, function(main)
    local args = shared_args(main, { "build", main, "--report-json" })
    if options.fast then
      extend(args, { "--once", "--fast" })
      extend(args, config.options.preview.extra_args)
    else
      extend(args, config.options.build.extra_args)
    end
    return start_build(main, args, "Building", function(result, cwd)
      if result.code ~= 0 then
        local detail = show_failure(main, result.stderr or "")
        return notify("build failed. " .. detail, vim.log.levels.ERROR)
      end
      local report, err = protocol.decode_build(result.stdout or "")
      if not report then
        status.update({ busy = vim.NIL })
        return notify(err, vim.log.levels.ERROR)
      end
      record_build(main, cwd, report)
      if not options.quiet then
        notify(("%s in %s"):format(report.skipped and "already up to date, checked" or "built", status.duration(report.elapsed_ms)))
      end
      if options.open and M._state.last_pdf then
        M.open_pdf(M._state.last_pdf)
      end
      if options.on_done then
        options.on_done()
      end
    end)
  end)
end

function M.check(main_override, options)
  options = options or {}
  return with_main(main_override, function(main)
    local args = shared_args(main, { "check", main, "--report-json" })
    extend(args, config.options.build.extra_args)
    extend(args, config.options.check.extra_args)
    return start_build(main, args, "Checking", function(result, cwd)
      local report, err = protocol.decode_check(result.stdout or "")
      if not report then
        status.update({ busy = vim.NIL })
        return notify(err .. (result.stderr ~= "" and (": " .. vim.trim(result.stderr)) or ""), vim.log.levels.ERROR)
      end
      apply_diagnostics(report, cwd, true)
      if type(report.elapsed_ms) ~= "number" then
        if result.code == 0 then
          status.update({ busy = vim.NIL })
          return notify("Tekai check succeeded without a build report", vim.log.levels.ERROR)
        end
        local blocked = (report.error_count or 0) > 0
          or (report.warning_count or 0) > 0 and not vim.tbl_contains(args, "--allow-warnings")
        if not blocked then
          return notify("check failed. " .. show_failure(main, result.stderr or ""), vim.log.levels.ERROR)
        end
        clear_failure()
        status.update({
          busy = vim.NIL,
          failure = { summary = "The check stopped at lint problems before compiling." },
        })
        return notify(
          ("check stopped at lint: %d error(s), %d warning(s). Nothing was compiled."):format(
            report.error_count or 0,
            report.warning_count or 0
          ),
          vim.log.levels.ERROR
        )
      end
      record_build(main, cwd, report)
      notify(
        ("checked and %s in %s (%d warning(s))"):format(
          report.skipped and "up to date" or "built",
          status.duration(report.elapsed_ms),
          report.warning_count or 0
        )
      )
      if options.open ~= false and config.options.check.open_on_success and M._state.last_pdf then
        M.open_pdf(M._state.last_pdf)
      end
    end)
  end)
end

-- PDF -----------------------------------------------------------------------

function M.open_pdf(filename, position)
  local pdf = filename or M._state.last_pdf
  if not pdf then
    return M.build(nil, { open = true })
  end
  local err, positioned = viewer.open(pdf, position)
  if err then
    notify(err, vim.log.levels.ERROR)
  elseif position and not positioned then
    notify_once("this viewer cannot jump to a position. Skim, Sioyek, and Zathura can.")
  end
end

--- Show the cursor's place in the PDF, building it first when needed.
function M.view()
  local cursor = vim.api.nvim_win_get_cursor(0)
  local position = { file = vim.fs.normalize(vim.api.nvim_buf_get_name(0)), line = cursor[1], column = cursor[2] + 1 }
  with_main(nil, function(main)
    local pdf = M._state.pdfs[main]
    if pdf and vim.uv.fs_stat(pdf) then
      return M.open_pdf(pdf, position)
    end
    M.build(main, {
      quiet = true,
      on_done = function()
        M.open_pdf(M._state.pdfs[main], position)
      end,
    })
  end)
end

--- Called by a PDF viewer. Also the way every other jump works.
function M.inverse(file, line)
  file = vim.fs.normalize(file)
  line = tonumber(line) or 1
  local bufnr = vim.fn.bufadd(file)
  vim.fn.bufload(bufnr)
  vim.bo[bufnr].buflisted = true
  local window = vim.fn.win_findbuf(bufnr)[1]
  if window then
    vim.api.nvim_set_current_win(window)
  else
    vim.cmd.normal({ "m'", bang = true })
    vim.api.nvim_win_set_buf(0, bufnr)
  end
  vim.api.nvim_win_set_cursor(0, { math.min(math.max(line, 1), vim.api.nvim_buf_line_count(bufnr)), 0 })
  vim.cmd.normal({ "zvzz", bang = true })
  return ""
end

-- Live ----------------------------------------------------------------------

local function on_live_event(session, event)
  -- Prewarming and fragments are the CLI's own shortcuts. Their failures
  -- always lead to a complete build, which has the answer that matters.
  if event.kind == "prewarm" or not event.kind or (event.kind == "fragment" and event.ok == false) then
    return
  end
  if event.event == "build_started" then
    return status.update({ busy = "Live" })
  elseif event.event ~= "build_finished" or event.superseded then
    return
  end
  local first = session.first
  session.first = false
  if event.ok then
    record_build(session.main, session.cwd, event)
    if session.open and M._state.last_pdf then
      session.open = false
      M.open_pdf(M._state.last_pdf)
    end
    return
  end
  local already_failing = status.state.failure ~= nil
  local detail = show_failure(session.main, event.error or "Unknown build error")
  -- Diagnostics and the statusline carry the rest. Say it once, not on each
  -- save while the author is still fixing it.
  if first or not already_failing then
    notify("PDF not updated. " .. detail, vim.log.levels.WARN)
  end
end

--- Turn Live on: each save updates the PDF.
function M.live_start(main_override, options)
  options = options or {}
  return with_main(main_override, function(main)
    M.live_stop({ quiet = true })
    local cwd = root.command_cwd(main)
    local args = shared_args(main, { "watch", main, "--no-lint", "--report-json" })
    if config.options.live.mode == "fast" then
      table.insert(args, "--preview")
      if config.options.preview.final_after_idle_ms ~= nil then
        extend(args, { "--final-after-idle-ms", config.options.preview.final_after_idle_ms })
      end
      extend(args, config.options.preview.extra_args)
    else
      -- The same options as an ordinary build, so either one reuses the other.
      extend(args, config.options.build.extra_args)
    end
    local session = {
      main = main,
      cwd = cwd,
      first = true,
      open = not options.quiet and config.options.preview.open_on_start,
    }
    local rest = ""
    local stderr = ""
    local function active()
      return M._state.live == session
    end
    local problem
    session.job, problem = run(command(args), {
      cwd = cwd,
      stdout = function(_, data)
        rest = rest .. (data or "")
        while true do
          local newline = rest:find("\n", 1, true)
          if not newline then
            return
          end
          local event = protocol.decode_event(rest:sub(1, newline - 1))
          rest = rest:sub(newline + 1)
          if event then
            vim.schedule(function()
              if active() then
                on_live_event(session, event)
              end
            end)
          end
        end
      end,
      stderr = function(_, data)
        if data then
          stderr = (stderr .. data):sub(-4000)
          append_log(data)
        end
      end,
    }, function(result)
      vim.schedule(function()
        if not active() then
          return
        end
        M._state.live = nil
        status.update({ live = false, busy = vim.NIL })
        notify(
          protocol.installation_problem(stderr) or ("Live stopped (exit %s). See :Tekai log"):format(result.code),
          vim.log.levels.ERROR
        )
      end)
    end)
    if not session.job then
      return notify(problem, vim.log.levels.ERROR)
    end
    M._state.live = session
    status.update({ live = true, busy = "Live", failure = vim.NIL })
    return session.job
  end)
end

function M.live_stop(options)
  local session = M._state.live
  if not session then
    return
  end
  M._state.live = nil
  session.job:kill(15)
  status.update({ live = false, busy = vim.NIL })
  if not (options and options.quiet) then
    notify("Live is off")
  end
end

function M.live_toggle(main_override)
  if M._state.live then
    return M.live_stop()
  end
  return M.live_start(main_override)
end

-- Kept for existing configurations.
M.preview = M.live_start
function M.stop(user_initiated)
  M.live_stop({ quiet = user_initiated == false })
end

--- A short text for a statusline, for example "● Live 0.8 s".
function M.status()
  return status.text()
end

function M.show_log()
  vim.cmd("botright 12new")
  local bufnr = vim.api.nvim_get_current_buf()
  vim.bo[bufnr].buftype = "nofile"
  vim.bo[bufnr].bufhidden = "wipe"
  vim.bo[bufnr].swapfile = false
  vim.bo[bufnr].filetype = "tekai-log"
  vim.api.nvim_buf_set_name(bufnr, "Tekai Log")
  vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, M._state.log)
  vim.bo[bufnr].modifiable = false
  vim.api.nvim_win_set_cursor(0, { math.max(1, #M._state.log), 0 })
end

-- Commands ------------------------------------------------------------------

local function format_command()
  local fixes, err = M.format(0)
  if err then
    return notify(err, vim.log.levels.ERROR)
  end
  notify(fixes > 0 and ("%d fixes applied"):format(fixes) or "already formatted")
end

-- Ordered by how often a writer needs them. The menu shows the same list.
local ACTIONS = {
  { "live", "Turn Live on or off: update the PDF on each save", M.live_toggle },
  { "view", "Show the cursor's place in the PDF", M.view },
  { "error", "Go to the build error", M.goto_error },
  { "build", "Build the PDF once", M.build },
  { "check", "Lint, then build", M.check },
  { "format", "Apply safe fixes to this buffer", format_command },
  { "autoformat", "Turn format on save on or off for this project", M.toggle_format_on_save },
  { "lint", "Lint this file", function(file) M.lint(file, { notify = true }) end },
  { "main", "Choose the main document", function() M.choose_main() end },
  { "open", "Open the PDF", function() M.open_pdf() end },
  { "log", "Show the process log", M.show_log },
}

function M.menu()
  local state = status.text()
  vim.ui.select(ACTIONS, {
    prompt = state ~= "" and ("Tekai  " .. state) or "Tekai",
    format_item = function(item)
      return ("%-11s %s"):format(item[1], item[2])
    end,
  }, function(item)
    if item then
      item[3]()
    end
  end)
end

local function create_commands()
  vim.api.nvim_create_user_command("Tekai", function(opts)
    local name = opts.fargs[1]
    if not name then
      return M.menu()
    end
    for _, action in ipairs(ACTIONS) do
      if action[1] == name then
        return action[3](opts.fargs[2])
      end
    end
    notify(("unknown action %q"):format(name), vim.log.levels.ERROR)
  end, {
    nargs = "*",
    force = true,
    desc = "Tekai: menu, or one of its actions",
    complete = function(lead, line)
      if line:match("^%s*%S+%s+%S+%s") then
        return vim.fn.getcompletion(lead, "file")
      end
      return vim.tbl_filter(
        function(name)
          return vim.startswith(name, lead)
        end,
        vim.tbl_map(function(action)
          return action[1]
        end, ACTIONS)
      )
    end,
  })

  -- The original command names stay available.
  local function create(name, options, action)
    options.force = true
    vim.api.nvim_create_user_command(name, function(opts)
      action(opts.args ~= nil and opts.args ~= "" and opts.args or nil)
    end, options)
  end
  local file = { nargs = "?", complete = "file" }
  create("TekaiLint", vim.deepcopy(file), function(target)
    M.lint(target, { notify = true })
  end)
  create("TekaiLintWorkspace", vim.deepcopy(file), M.lint_workspace)
  create("TekaiBuild", vim.deepcopy(file), M.build)
  create("TekaiCheck", vim.deepcopy(file), M.check)
  create("TekaiFastPreview", vim.deepcopy(file), function(target)
    M.build(target, { fast = true, open = true })
  end)
  create("TekaiPreview", vim.deepcopy(file), M.live_start)
  create("TekaiStop", {}, function()
    M.live_stop()
  end)
  create("TekaiOpen", {}, function()
    M.open_pdf()
  end)
  create("TekaiLog", {}, M.show_log)
end

local KEYMAPS = {
  { "ll", "live" },
  { "lv", "view" },
  { "le", "error" },
  { "lb", "build" },
  { "lc", "check" },
  { "lf", "format" },
}

local function create_autocmds()
  local group = vim.api.nvim_create_augroup("tekai.nvim", { clear = true })
  vim.api.nvim_create_autocmd("BufReadPost", {
    group = group,
    pattern = LINTED,
    callback = function(event)
      if config.options.lint.on_open then
        M.lint(vim.api.nvim_buf_get_name(event.buf))
      end
      if config.options.live.auto and not M._state.live then
        vim.schedule(function()
          if not M._state.live and root.resolve(0) then
            M.live_start()
          end
        end)
      end
    end,
  })
  vim.api.nvim_create_autocmd("FileType", {
    group = group,
    pattern = { "tex", "plaintex", "latex" },
    callback = function(event)
      if config.options.keymaps then
        for _, map in ipairs(KEYMAPS) do
          vim.keymap.set("n", "<localleader>" .. map[1], "<cmd>Tekai " .. map[2] .. "<cr>", {
            buffer = event.buf,
            desc = "Tekai: " .. map[2],
          })
        end
      end
    end,
  })
  vim.api.nvim_create_autocmd("BufWritePre", {
    group = group,
    pattern = LINTED,
    callback = function(event)
      format_on_save(event.buf)
    end,
  })
  vim.api.nvim_create_autocmd("BufWritePost", {
    group = group,
    pattern = LINTED,
    callback = function(event)
      if config.options.lint.on_save then
        M.lint(vim.api.nvim_buf_get_name(event.buf))
      end
      -- Live already rebuilds, including for changes made elsewhere.
      if config.options.build.on_save and not M._state.live then
        M.build(nil, { quiet = true })
      end
    end,
  })
  vim.api.nvim_create_autocmd("BufWritePost", {
    group = group,
    pattern = "tekai.toml",
    callback = function()
      -- The watcher reads its settings once. Restart it instead of asking the
      -- user to remember that.
      if M._state.live then
        M.live_start(M._state.live.main, { quiet = true })
      end
    end,
  })
  vim.api.nvim_create_autocmd("VimLeavePre", {
    group = group,
    callback = function()
      M.live_stop({ quiet = true })
    end,
  })
end

function M.setup(options)
  config.setup(options)
  create_commands()
  create_autocmds()
  return M
end

return M
