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
local run = outer["inner"]["run"]
outer.inner = nil
outer = nil
collectgarbage("collect")
local answer = run()
run = nil
collectgarbage("collect")
return answer
