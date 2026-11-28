local owner = {}
local mode = {}
mode.__mode = 'k'
setmetatable(owner, mode)

do
  local key = {}
  owner[key] = 'sentinel'
end

return next(owner) == nil
