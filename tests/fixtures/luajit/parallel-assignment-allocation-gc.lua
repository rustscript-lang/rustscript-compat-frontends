local weak = {}
local mt = {}
local t = {}
local key = {}
local first = {}
mt.__mode = 'v'
setmetatable(weak, mt)
weak[1] = t
do
  local orphan = {}
  orphan.self = orphan
  weak[2] = orphan
end
local function make()
  local fresh = {}
  fresh[1] = 23
  return fresh
end
collectgarbage('setstepmul', 200)
collectgarbage('restart', 0)
t[key], t = first, make()
collectgarbage('restart', 0)
local probe = {}
return t[1] + rawlen(weak) + rawlen(probe)
