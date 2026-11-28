local original = newproxy(false)
local function check(proxy)
    local t = {}
    local other = newproxy(false)
    t[1] = proxy
    return rawequal(t[1], proxy)
end
return check(original)