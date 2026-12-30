-- Small per-project answers that outlive a session.
local M = {}

local function path()
  return vim.fs.joinpath(vim.fn.stdpath("state"), "tekai.json")
end

local function read()
  local file = io.open(path(), "rb")
  if not file then
    return {}
  end
  local ok, value = pcall(vim.json.decode, file:read("*a"))
  file:close()
  return ok and type(value) == "table" and value or {}
end

function M.get(project, key)
  local entry = read()[project]
  if type(entry) == "table" then
    return entry[key] -- May be false, which is an answer.
  end
end

function M.set(project, key, value)
  -- Read again before writing. Another Neovim may have answered meanwhile.
  local all = read()
  all[project] = type(all[project]) == "table" and all[project] or {}
  all[project][key] = value
  vim.fn.mkdir(vim.fn.stdpath("state"), "p")
  local temporary = path() .. "." .. vim.uv.os_getpid()
  local file = io.open(temporary, "wb")
  if file then
    file:write(vim.json.encode(all))
    file:close()
    vim.uv.fs_rename(temporary, path())
  end
end

return M
