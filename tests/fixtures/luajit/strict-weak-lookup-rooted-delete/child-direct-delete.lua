collectgarbage('stop')
local watch = {}
local mt = {}
mt.__mode = 'v'
setmetatable(watch, mt)
local child_watch = {}
setmetatable(child_watch, mt)
local target = {}
watch[1] = target
do
  local child = {}
  target.back = child
  child_watch[1] = child
end
collectgarbage('collect')
target.back = nil
collectgarbage('collect')
return rawlen(child_watch)
