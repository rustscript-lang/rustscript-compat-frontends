-- An unsupported cdata literal in a module body is reported as a deferred load
-- failure for the requesting chunk only, never as "module not found".
local ok, err = pcall(require, "lib.cdata")
local is_text = 0
local load = 0
if type(err) == "string" then
  is_text = 1
  if string.sub(err, 1, 21) == "error loading module " then
    load = 1
  end
end
local ok2 = pcall(require, "lib.cdata")
return ok, is_text, load, ok2
