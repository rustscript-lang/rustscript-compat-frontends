local original = newproxy(false)
local function check(proxy)
    local t = {}
    local other = newproxy(false)
    t[1] = proxy
    assert(rawequal(t[1], proxy))
    return false, "\000\255"
end
return check(original)
