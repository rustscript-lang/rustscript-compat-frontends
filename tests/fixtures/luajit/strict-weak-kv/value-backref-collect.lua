local owner = {}
local mode = {}
mode.__mode = 'kv'
setmetatable(owner, mode)
local anchor = {}
do
  local key = {}
  local value = {}
  value.key = key
  anchor[1] = value
  owner[key] = value
end
collectgarbage('collect')
return next(owner) == nil
