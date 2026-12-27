local outer = {}
do
    local inner = {}
    inner[1] = 42
    local f = function()
        return inner[1]
    end
    outer.inner = inner
    inner.run = f
end
do
    local orphan = {}
    orphan.self = orphan
end
collectgarbage("collect")
local answer = outer["inner"]["run"]()
outer = nil
collectgarbage("collect")
return answer
