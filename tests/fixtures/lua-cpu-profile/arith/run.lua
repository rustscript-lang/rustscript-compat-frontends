local function work(n)
  local a = 1.0
  local b = 2.0
  local c = 3.0
  local s = 0.0
  for i = 1, n do
    a = a + 1.5
    b = b * 0.5 + 0.25
    c = a - b
    s = s + c
    if s > 1000.0 then
      s = s - 1000.0
    end
  end
  return a + b + c + s
end
return work(10000)
