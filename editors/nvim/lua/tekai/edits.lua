local M = {}

local function trim(before, after)
  local limit = math.min(#before, #after)
  local first = 0
  while first < limit and before:byte(first + 1) == after:byte(first + 1) do
    first = first + 1
  end
  local last = 0
  while last < limit - first and before:byte(#before - last) == after:byte(#after - last) do
    last = last + 1
  end
  -- Byte positions may split a UTF-8 character. Widen to whole characters.
  while first > 0 and (before:byte(first + 1) or 0) >= 0x80 and (before:byte(first + 1) or 0) < 0xC0 do
    first = first - 1
  end
  while last > 0 and (before:byte(#before - last + 1) or 0) >= 0x80 and (before:byte(#before - last + 1) or 0) < 0xC0 do
    last = last - 1
  end
  return first, #before - last, after:sub(first + 1, #after - last)
end

--- Change a buffer into `lines` with the smallest edits.
--- Setting every line would move the cursor, extmarks, and folds on each save.
--- Tekai's safe fixes never add or remove lines, so this edits in place.
---@return integer changed
function M.apply(bufnr, lines)
  local current = vim.api.nvim_buf_get_lines(bufnr, 0, -1, false)
  if #current ~= #lines then
    vim.api.nvim_buf_set_lines(bufnr, 0, -1, false, lines)
    return math.abs(#current - #lines)
  end
  local changed = 0
  for index = #lines, 1, -1 do
    if current[index] ~= lines[index] then
      local first, last, text = trim(current[index], lines[index])
      vim.api.nvim_buf_set_text(bufnr, index - 1, first, index - 1, last, { text })
      changed = changed + 1
    end
  end
  return changed
end

return M
