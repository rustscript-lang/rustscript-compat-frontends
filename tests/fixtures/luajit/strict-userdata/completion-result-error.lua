local original = newproxy(false)
local function check(proxy)
    local t = {}
    local other = newproxy(false)
    t[1] = proxy
    assert(rawequal(t[1], proxy))
    error("\000\255", 0)
end
return pcall(check, original)
