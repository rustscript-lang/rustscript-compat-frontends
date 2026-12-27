local owner = {}
local mode = {}
mode.__mode = ''
setmetatable(owner, mode)

do
  local key = {}
  owner[key] = 'sentinel'
end

collectgarbage('collect')
return next(owner) == nil
