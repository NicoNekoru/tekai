-- One indicator answers one question: is the PDF the document I wrote?
local M = {}

M.state = {
  live = false,
  busy = nil, ---@type string?
  failure = nil, ---@type { summary: string, location: string? }?
  elapsed_ms = nil, ---@type number?
}

function M.duration(ms)
  if ms < 1 then
    return "<1 ms"
  elseif ms < 100 then
    return ("%d ms"):format(math.floor(ms + 0.5))
  end
  return (ms < 9950 and "%.1f s" or "%.0f s"):format(ms / 1000)
end

--- Text for a statusline. Empty when there is nothing to say.
function M.text()
  local state = M.state
  if state.busy then
    return "◌ " .. state.busy
  elseif state.failure then
    return "✗ PDF not updated" .. (state.failure.location and " " .. state.failure.location or "")
  elseif state.live then
    return "● Live" .. (state.elapsed_ms and " " .. M.duration(state.elapsed_ms) or "")
  end
  return ""
end

local pending

--- Merge a change. `vim.NIL` clears a field.
function M.update(change)
  local starting = change.busy and not M.state.busy
  for key, value in pairs(change) do
    if value == vim.NIL then
      M.state[key] = nil
    else
      M.state[key] = value
    end
  end
  local function publish()
    pending = nil
    vim.api.nvim_exec_autocmds("User", { pattern = "TekaiStatus", modeline = false })
    vim.cmd.redrawstatus()
  end
  if pending then
    pending:stop()
    pending:close()
    pending = nil
  end
  if starting then
    -- Cached builds finish in milliseconds. Do not flash a label for them.
    pending = vim.defer_fn(publish, 150)
  else
    publish()
  end
end

return M
