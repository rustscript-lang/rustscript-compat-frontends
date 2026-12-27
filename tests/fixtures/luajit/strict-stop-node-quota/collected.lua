local root = {}
local child = {}
root.child = child
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  collectgarbage('stop')
end
do
  local orphan = {}
  weak[1] = orphan
end
collectgarbage('collect')
local t = {7.0}
return 9.0
