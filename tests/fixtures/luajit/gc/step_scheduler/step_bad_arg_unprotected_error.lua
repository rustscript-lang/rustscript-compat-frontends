-- Unprotected non-numeric step size raises bad argument error.
return collectgarbage("step", "not_a_number")
