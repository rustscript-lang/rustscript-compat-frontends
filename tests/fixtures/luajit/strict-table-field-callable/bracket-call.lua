local box = {}
do
    local v = {}
    v[1] = 42
    local f = function()
        return v[1]
    end
    box.run = f
end
do
    local orphan = {}
    orphan.self = orphan
end
collectgarbage("collect")
local answer = box["run"]()
box = nil
collectgarbage("collect")
return answer
