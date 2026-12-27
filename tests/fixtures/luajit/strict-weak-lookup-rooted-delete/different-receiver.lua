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
local replacement = {}
watch[1] = replacement
collectgarbage('collect')
do
  (rawget(watch, 1)).back = nil
end
collectgarbage('collect')
return rawlen(child_watch)
