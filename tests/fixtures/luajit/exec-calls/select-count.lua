-- Zero results and one nil must stay distinct.
-- none() returns nothing, one() returns one nil, and select("#", ...)
-- counts the results, so 0 * 10 + 1 is 1.
local function none()
end
local function one()
  return nil
end
local zero = select("#", none())
local single = select("#", one())
return zero * 10 + single
