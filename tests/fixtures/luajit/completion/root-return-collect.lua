-- Normal return. `kept` is handed to the caller root before the callee
-- frame is retired. `dropped` lives only on that callee frame. The caller
-- collect must leave `kept` readable and drop the other node.

local function side()
    return newtable()
end

local function make()
    local dropped = side()
    return newtable()
end

local kept = make()
collect()
return note(kept)
