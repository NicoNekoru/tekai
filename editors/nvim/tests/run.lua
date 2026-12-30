vim.opt.runtimepath:prepend(vim.fn.getcwd())

local protocol = require("tekai.protocol")
assert(type(require("tekai.health").check) == "function", "health module did not load")

local function equal(actual, expected, label)
  if actual ~= expected then
    error(("%s: expected %s, got %s"):format(label, vim.inspect(expected), vim.inspect(actual)))
  end
end

equal(protocol.magic_root("% !TEX root = ../main.tex\nChapter"), "../main.tex", "plain magic root")
equal(protocol.magic_root("% !TeX root = 'paper.tex'"), "paper.tex", "quoted magic root")

local event, event_err = protocol.decode_event('{"event":"build_finished","kind":"exact","ok":true,"pdf_path":"/my paper/main.pdf","elapsed_ms":3.5,"skipped":false}')
assert(event, event_err)
equal(event.pdf_path, "/my paper/main.pdf", "live PDF")
equal(protocol.decode_event('{"event":"build_finished","ok":false,"pdf_path":null}').pdf_path, nil, "null is absent")
equal(protocol.decode_event("built main.pdf in 3ms"), nil, "live output must be JSON")

local tex_errors = protocol.tex_errors(
  "TeX engine failed with status exit status: 1\nchapters/a b.tex:12: Undefined control sequence.\n/abs/x.sty:3: Missing $ inserted.\nmain.tex:9:  ==> Fatal error occurred, no output PDF\nTeX log: /p/build/main.log\n",
  "/p"
)
equal(#tex_errors, 2, "TeX errors")
equal(tex_errors[1].file, "/p/chapters/a b.tex", "relative error source")
equal(tex_errors[1].line, 12, "error line")
equal(tex_errors[2].file, "/abs/x.sty", "absolute error source")

assert(protocol.installation_problem("error: unexpected argument '--stdin-filepath' found"), "an old CLI is explained")
equal(protocol.installation_problem("error: unexpected argument '--typo' found"), nil, "other errors are not")

local status = require("tekai.status")
equal(status.duration(0.4), "<1 ms", "tiny duration")
equal(status.duration(2.7), "3 ms", "short duration")
equal(status.duration(812), "0.8 s", "long duration")

-- Small edits keep the cursor and marks on their text.
local edits = require("tekai.edits")
local scratch = vim.api.nvim_create_buf(true, false)
vim.api.nvim_set_current_buf(scratch)
vim.api.nvim_buf_set_lines(scratch, 0, -1, false, { "\\begin{itemize}", "  \\item Café $x$ here", "é", "" })
vim.api.nvim_win_set_cursor(0, { 2, #"  \\item Café $x$ h" })
local extmarks = vim.api.nvim_create_namespace("tekai-test")
local extmark = vim.api.nvim_buf_set_extmark(scratch, extmarks, 1, #"  \\item Café $x$ ", {})
equal(edits.apply(scratch, { "\\begin{itemize}", "\t\\item Café \\(x\\) here", "è", "" }), 2, "changed lines")
local after_edit = vim.api.nvim_buf_get_lines(scratch, 0, -1, false)
equal(after_edit[2], "\t\\item Café \\(x\\) here", "formatted line")
equal(after_edit[3], "è", "characters are never split")
local cursor = vim.api.nvim_win_get_cursor(0)
equal(after_edit[2]:sub(cursor[2] + 1, cursor[2] + 1), "e", "the cursor stays on its character")
local marked = vim.api.nvim_buf_get_extmark_by_id(scratch, extmarks, extmark, {})
equal(after_edit[2]:sub(marked[2] + 1), "here", "a mark stays on its word")
equal(edits.apply(scratch, after_edit), 0, "formatted text needs no edits")
equal(edits.apply(scratch, { "one", "two" }), 2, "a different line count replaces the text")

local lint, lint_err = protocol.decode_lint(vim.json.encode({
  diagnostics = {
    {
      path = "paper.tex",
      line = 2,
      column = 4,
      severity = "warning",
      rule = "math/inline-dollar",
      message = "prefer paren math",
    },
  },
  error_count = 0,
  warning_count = 1,
}))
assert(lint, lint_err)
equal(lint.diagnostics[1].line, 2, "lint line")

local build, build_err = protocol.decode_build('{"pdf_path":"build/main.pdf","elapsed_ms":8.5,"skipped":false}')
assert(build, build_err)
equal(build.pdf_path, "build/main.pdf", "build PDF")

local check, check_err = protocol.decode_check(vim.json.encode({
  diagnostics = lint.diagnostics,
  error_count = 0,
  warning_count = 1,
  pdf_path = "build/main.pdf",
  elapsed_ms = 9.5,
  skipped = false,
}))
assert(check, check_err)
equal(check.diagnostics[1].rule, "math/inline-dollar", "check diagnostic")
equal(check.pdf_path, "build/main.pdf", "check PDF")

local blocked_check, blocked_check_err = protocol.decode_check(vim.json.encode({
  diagnostics = lint.diagnostics,
  error_count = 1,
  warning_count = 0,
}))
assert(blocked_check, blocked_check_err)
equal(blocked_check.elapsed_ms, nil, "blocked check has no build")

local tekai = require("tekai").setup({ lint = { on_open = false, on_save = false } })
equal(vim.fn.exists(":TekaiBuild"), 2, "build command")
equal(vim.fn.exists(":TekaiCheck"), 2, "check command")
equal(vim.fn.exists(":TekaiPreview"), 2, "preview command")
equal(vim.fn.exists(":Tekai"), 2, "main command")
local completions = vim.fn.getcompletion("Tekai fo", "cmdline")
equal(completions[1], "format", "action completion")

-- Viewer commands carry the source position and a way back.
local viewer = require("tekai.viewer")
local position = { file = "/p/a b.tex", line = 7, column = 3 }
equal(viewer.presets.skim.command("/p/main.pdf", position)[4], "7", "Skim line")
equal(viewer.presets.skim.command("/p/main.pdf", position)[6], "/p/a b.tex", "Skim source")
assert(vim.tbl_contains(viewer.presets.zathura.command("/p/main.pdf", position), "7:3:/p/a b.tex"), "Zathura position")
assert(vim.tbl_contains(viewer.presets.sioyek.command("/p/main.pdf", position), "--forward-search-line"), "Sioyek position")
local viewed
require("tekai.config").options.preview.viewer = function(pdf, at)
  viewed = { pdf, at }
end
tekai.open_pdf("/p/main.pdf", position)
equal(viewed[2].line, 7, "custom viewers receive the position")
require("tekai.config").options.preview.viewer = "unknown"
assert(viewer.open("/p/main.pdf"):find("unknown viewer"), "a misspelled viewer is explained")
require("tekai.config").options.preview.viewer = nil

local original_system = vim.system
local captured_command
vim.system = function(args)
  captured_command = vim.deepcopy(args)
  return { kill = function() end }
end
local local_fixture = vim.fs.normalize(vim.fs.joinpath(vim.fn.getcwd(), "tests", "run.lua"))
tekai.lint(local_fixture)
assert(not vim.tbl_contains(captured_command, "--allow-warnings"), "editor lint must retain Tekai's warning policy")
tekai._state.lint_jobs = {}
tekai.check(local_fixture, { open = false })
assert(not vim.tbl_contains(captured_command, "--allow-warnings"), "editor check must fail when annotations warn")
tekai._state.build_job = nil
vim.system = original_system

local executable = vim.env.TEKAI_TEST_EXECUTABLE
if executable and executable ~= "" then
  local fixture = vim.fs.normalize(vim.fs.joinpath(vim.fn.getcwd(), "..", "..", "examples", "arXiv-2511.08544v3", "content", "abstract.tex"))
  vim.cmd.edit(vim.fn.fnameescape(fixture))
  tekai = require("tekai").setup({
    executable = executable,
    lint = { on_open = false, on_save = false },
  })
  local discovered, root_err = require("tekai.root").resolve(0)
  assert(discovered, root_err)
  equal(vim.fs.basename(discovered), "main.tex", "discovered root")

  tekai.lint(fixture)
  local completed = vim.wait(10000, function()
    return next(tekai._state.lint_jobs) == nil
  end, 10)
  assert(completed, "timed out waiting for Tekai lint")
  local diagnostics = vim.diagnostic.get(0, { namespace = tekai.namespace })
  assert(#diagnostics > 0, "expected real Tekai diagnostics")
  equal(diagnostics[1].source, "tekai", "diagnostic source")

  local minimal = vim.fs.normalize(vim.fs.joinpath(vim.fn.getcwd(), "..", "..", "examples", "minimal.tex"))
  tekai.build(minimal, { fast = true })
  completed = vim.wait(30000, function()
    return tekai._state.build_job == nil
  end, 10)
  assert(completed, "timed out waiting for Tekai build")
  assert(tekai._state.last_pdf and vim.uv.fs_stat(tekai._state.last_pdf), "expected a built PDF")

  tekai.check(minimal, { open = false })
  completed = vim.wait(30000, function()
    return tekai._state.build_job == nil
  end, 10)
  assert(completed, "timed out waiting for Tekai check")
  assert(tekai._state.last_pdf and vim.uv.fs_stat(tekai._state.last_pdf), "expected a checked PDF")

  -- A complete session: format on save, Live, an error, and its correction.
  local function wait_for(label, condition)
    assert(vim.wait(60000, condition, 10), "timed out waiting for " .. label)
  end
  local notes = {}
  vim.notify = function(message)
    table.insert(notes, message)
  end
  local project = vim.fs.normalize(vim.fn.tempname())
  vim.fn.mkdir(project .. "/.git", "p")
  project = vim.uv.fs_realpath(project)
  local paper = project .. "/main.tex"
  vim.fn.writefile({
    "\\documentclass{article}",
    "\\begin{document}",
    "\\begin{itemize}",
    "  \\item Inline $x$.",
    "\\end{itemize}",
    "\\end{document}",
  }, paper)
  local opened = {}
  tekai = require("tekai").setup({
    executable = executable,
    keymaps = true,
    preview = {
      viewer = function(pdf, at)
        table.insert(opened, { pdf = pdf, at = at })
      end,
    },
  })
  vim.cmd.filetype("on")
  vim.cmd.edit(vim.fn.fnameescape(paper))
  assert(vim.fn.maparg((vim.g.maplocalleader or "\\") .. "ll", "n") ~= "", "optional mappings")
  vim.cmd("Tekai live")
  wait_for("the first live PDF", function()
    return #opened == 1
  end)
  equal(opened[1].pdf, project .. "/build/main.pdf", "Live opens the exact PDF once")
  assert(tekai.status():find("● Live"), "statusline shows Live: " .. tekai.status())
  local first_pdf = vim.uv.fs_stat(opened[1].pdf).mtime

  vim.api.nvim_win_set_cursor(0, { 4, 8 })
  vim.cmd("silent write")
  equal(vim.api.nvim_buf_get_lines(0, 3, 4, false)[1], "\t\\item Inline \\(x\\).", "saving applies the safe fixes")
  equal(vim.fn.readfile(paper)[4], "\t\\item Inline \\(x\\).", "the file has them too")
  equal(vim.api.nvim_win_get_cursor(0)[1], 4, "saving keeps the cursor")
  wait_for("the formatting notice", function()
    return vim.iter(notes):any(function(note)
      return note:find("tidied main.tex on save", 1, true)
    end)
  end)
  wait_for("the live update", function()
    local now = vim.uv.fs_stat(opened[1].pdf)
    return now and not vim.deep_equal(now.mtime, first_pdf) and tekai.status():find("● Live %d") ~= nil
      and not tekai.status():find("<1", 1, true)
  end)
  equal(#opened, 1, "updates never reopen the viewer")

  vim.api.nvim_buf_set_lines(0, 4, 4, false, { "\t\\item \\UndefinedTekaiCommand" })
  vim.cmd("silent write")
  wait_for("the compile error", function()
    return tekai.status():find("PDF not updated main.tex:5", 1, true) ~= nil
  end)
  local compile = vim.diagnostic.get(0, { namespace = tekai.build_namespace })
  equal(#compile, 1, "compile errors are diagnostics")
  equal(compile[1].lnum, 4, "compile error line")
  assert(vim.uv.fs_stat(opened[1].pdf), "the last good PDF stays")
  vim.api.nvim_win_set_cursor(0, { 1, 0 })
  vim.cmd("Tekai error")
  equal(vim.api.nvim_win_get_cursor(0)[1], 5, "go to the error")

  vim.api.nvim_buf_set_lines(0, 4, 5, false, {})
  vim.cmd("silent write")
  wait_for("the corrected PDF", function()
    return tekai.status():find("● Live %d") ~= nil
  end)
  equal(#vim.diagnostic.get(0, { namespace = tekai.build_namespace }), 0, "a good build clears the error")
  vim.cmd("Tekai view")
  equal(opened[2].at.line, vim.api.nvim_win_get_cursor(0)[1], "the cursor's position reaches the viewer")
  assert(vim.uv.fs_stat(project .. "/build/main.synctex.gz"), "Live writes SyncTeX data")

  -- The command that a viewer runs reaches this Neovim.
  local server = vim.fn.serverstart(vim.fn.tempname())
  local inverse = viewer.inverse_command("%{input}", "%{line}"):gsub("%%{input}", paper):gsub("%%{line}", "2")
  inverse = inverse:gsub(vim.pesc(vim.v.servername), server)
  local jumped = vim.system({ "sh", "-c", inverse }, { text = true })
  wait_for("the inverse search", function()
    return vim.api.nvim_win_get_cursor(0)[1] == 2
  end)
  jumped:wait(3000)

  vim.cmd("Tekai autoformat")
  vim.api.nvim_buf_set_lines(0, 3, 4, false, { "  \\item Inline $y$." })
  vim.cmd("silent write")
  equal(vim.fn.readfile(paper)[4], "  \\item Inline $y$.", "format on save is off for this project")
  vim.cmd("Tekai format")
  equal(vim.api.nvim_buf_get_lines(0, 3, 4, false)[1], "\t\\item Inline \\(y\\).", "an explicit format still works")
  local watcher = tekai._state.live.job.pid
  vim.cmd("Tekai live")
  equal(tekai.status(), "", "Live is off")
  wait_for("the watcher to exit", function()
    return vim.uv.kill(watcher, 0) ~= 0
  end)
  vim.fn.delete(project, "rf")
end

print("tekai.nvim tests passed")
