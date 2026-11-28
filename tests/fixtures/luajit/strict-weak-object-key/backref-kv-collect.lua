local owner = {}
local mode = {}
mode.__mode = 'kv'
setmetatable(owner, mode)

do
  local key = {}
  local value = {}
  value.key = key
  owner[key] = value
end

collectgarbage('collect')
return next(owner) == nil
