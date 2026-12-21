local c = require("lib.counter")
c.bump(5)
return {
  ref = c,
  fn = c.bump,
}
