local keep
do
    local u = newproxy(true)
    local function check(proxy)
        local t = {}
        local other = newproxy(false)
        t[1] = proxy
        assert(rawequal(t[1], proxy))
        getmetatable(proxy)[1] = proxy
        error("\000\255", 0)
    end
    local mt = getmetatable(u)
    mt.__gc = check
    keep = mt
end
collectgarbage("collect")
do end
do do end end
do do do end end end
do do do do end end end end
collectgarbage("collect")
do
    local fresh = newproxy(keep[1])
end
keep[1] = nil
collectgarbage("collect")
do end
do do end end
do do do end end end
do do do do end end end end
keep[1] = nil
collectgarbage("collect")
return
