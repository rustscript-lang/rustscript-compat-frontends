local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  orphan.self = orphan
  weak[2] = orphan
end
collectgarbage('collect')
local empty = next(weak) == nil
return empty
