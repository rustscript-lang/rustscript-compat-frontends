-- A requested invalid module reports a load error, an absent name reports
-- "not found", a second request re-raises the load error (no cached loop), and
-- unrequested bad/unlowerable sibling files never abort entry compilation.
local function probe(name)
  local ok, err = pcall(require, name)
  if ok then
    return 1, 0, 0, 0
  end
  local is_text = 0
  if type(err) == "string" then
    is_text = 1
  end
  local load = 0
  local not_found = 0
  if is_text == 1 then
    if string.sub(err, 1, 21) == "error loading module " then
      load = 1
    end
    if string.sub(err, 1, 7) == "module " then
      not_found = 1
    end
  end
  return 0, load, not_found, is_text
end

local good = require("lib.good")
local a = { probe("lib.bad_syntax") }
local b = { probe("no_such_module") }
local c = { probe("lib.bad_syntax") }

return good.tag,
  a[1], a[2], a[3], a[4],
  b[1], b[2], b[3], b[4],
  c[1], c[2], c[3], c[4]
