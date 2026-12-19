-- Jump path. The block frame holds the table that does not escape. goto
-- finishes that frame. The table still in scope at the label must survive
-- the collect after the jump. The skipped mark must not run.

local function anchor()
    return newtable()
end

local function inner()
    return newtable()
end

local kept = anchor()
do
    local dropped = inner()
    goto skip
    mark("skipped")
end
::skip::
collect()
return note(kept)
