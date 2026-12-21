-- string.* type error checks via pcall and numeric-to-string coercion.

local ok_byte = pcall(string.byte, {})
local ok_sub = pcall(string.sub, {}, 1)
local ok_len = pcall(string.len, {})
local ok_char = pcall(string.char, "nope")

local clen = string.len(12345)
local csub = string.sub(12345, 2, 4)
local cbyte = string.byte(65, 1)

return ok_byte, ok_sub, ok_len, ok_char, clen, csub, cbyte
