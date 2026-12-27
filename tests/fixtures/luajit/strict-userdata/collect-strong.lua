local weak = {}
local mode = {}
local held = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local proxy = newproxy(false)
  weak[1] = proxy
  held[1] = proxy
end
collectgarbage('collect')
return rawlen(weak)
