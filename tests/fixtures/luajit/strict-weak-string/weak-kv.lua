collectgarbage('stop')
local watch = {}
local mode = {}
mode.__mode = 'kv'
setmetatable(watch, mode)
do
    local value = 'a\000b'
    watch[1] = value
    local orphan = {}
    orphan[1] = orphan
end
collectgarbage('collect')
local seen = rawget(watch, 1)
return seen
