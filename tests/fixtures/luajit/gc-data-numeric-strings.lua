--- absent accept
do
  collectgarbage('stop')
  collectgarbage('setpause')
end
--- decimal accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "16")
end
--- decimal-fraction accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "16.75")
end
--- negative-fraction accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "-16.75")
end
--- decimal-exp accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "1.6e1")
end
--- ascii-space accept
do
  collectgarbage('stop')
  collectgarbage('setpause', " \t+16\r\n")
end
--- hex accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "0x10")
end
--- signed-hex accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "-0X10")
end
--- hex-exp accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "0x1p4")
end
--- hex-fraction accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "0x1.08p4")
end
--- binary accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "0b10000")
end
--- uint-suffix refuse
do
  collectgarbage('stop')
  collectgarbage('setpause', "16ULL")
end
--- non-ascii-space refuse
do
  collectgarbage('stop')
  collectgarbage('setpause', "\194\16016\194\160")
end
--- nan accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "NaN")
end
--- infinity accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "inf")
end
--- signed-infinity accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "+inf")
end
--- overflow accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "1e309")
end
--- i32-overflow accept
do
  collectgarbage('stop')
  collectgarbage('setpause', "2147483648")
end
--- empty refuse
do
  collectgarbage('stop')
  collectgarbage('setpause', "")
end
--- trailing refuse
do
  collectgarbage('stop')
  collectgarbage('setpause', "16junk")
end
