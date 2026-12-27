collectgarbage('stop')
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  orphan.self = orphan
  weak[2] = orphan
end
local empty = next(weak) == nil
collectgarbage(nil)
return empty