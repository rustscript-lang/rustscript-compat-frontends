-- require("./absent.lua")
--[[
require("./absent.lua")
]]
local m = require("./present.rss")
local quoted = "require('./absent.lua')"
local long = [[require("./absent.lua")]]
m.tag()
