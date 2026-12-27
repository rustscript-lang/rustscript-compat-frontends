local t = {7, 42}
t[1], t[2] = t[2], t[1]
return t[1] * 100 + t[2]
