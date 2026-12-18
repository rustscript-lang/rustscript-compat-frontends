local owner = {}
local mode = {}
mode.__mode = 'kv'
setmetatable(owner, mode)
local anchor = {}
do
  local key = {}
  local value = {}
  key.child = value
  anchor[1] = key
  owner[key] = value
end
collectgarbage('collect')
return next(owner) == nil
