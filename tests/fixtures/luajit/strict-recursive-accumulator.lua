local function total(n, acc)
  if n <= 0 then
    return acc
  end
  return total(n - 1, acc + n)
end
return total(3, 0)
