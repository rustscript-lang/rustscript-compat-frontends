local owner = {}
local mode = {}
mode.__mode = 'kv'
setmetatable(owner, mode)
do
  local key = {}
  local value = {}
  owner[key] = value
end
collectgarbage('collect')
return next(owner) == nil
