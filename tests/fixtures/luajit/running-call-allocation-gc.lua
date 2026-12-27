local weak = {}
local mt = {}
local keep = {}
local first = {}
mt.__mode = 'v'
setmetatable(weak, mt)
keep[1] = 17
first[1] = 41
do
  local orphan = {}
  orphan.self = orphan
  weak[1] = orphan
end
local function build(a, b)
  collectgarbage('restart', 0)
  local r = {}
  r[1] = a[1] + rawlen(b)
  return r
end
collectgarbage('setstepmul', 200)
collectgarbage('restart', 0)
local result = build(first, {})
collectgarbage('restart', 0)
local probe = {}
return result[1] + keep[1] + rawlen(weak) + rawlen(probe)
