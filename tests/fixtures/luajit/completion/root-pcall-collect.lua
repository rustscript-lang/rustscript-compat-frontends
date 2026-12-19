-- Error path. pcall keeps the error object. The table that was not handed
-- out lived only on the callee frame, and that frame must be retired before
-- the caller collects.

local function side()
    return newtable()
end

local function boom()
    local dropped = side()
    error(newtable(), 0)
end

local ok, err = pcall(boom)
collect()
return note(err)
