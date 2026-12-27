-- Unprotected invalid collectgarbage option raises bad argument error.
return collectgarbage("no_such_gc_option")
