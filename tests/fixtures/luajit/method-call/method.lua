local obj = { n = 7 }
function obj:add(x)
  return self.n + x
end
return obj:add(3)
