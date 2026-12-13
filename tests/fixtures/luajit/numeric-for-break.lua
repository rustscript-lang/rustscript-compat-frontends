local n = 0
for i = 1, 10 do
  if i < 4 then
    n = n + i
  else
    break
  end
end
n = n + 10
return n
