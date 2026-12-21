local c = require("lib.counter")
c.bump(10)
return {
  ref = c,
  fn = c.bump,
}
