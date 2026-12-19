-- Two issued tables in one normal completion. The handoff has one temp
-- slot, so this still refuses before the callee frame is retired. A single
-- returned table is published by that same handoff; this pin stays on the
-- shape that does not fit.

local function make()
    mark("make")
    local first = newtable()
    local second = newtable()
    return first, second
end

mark("outer")
return make()
