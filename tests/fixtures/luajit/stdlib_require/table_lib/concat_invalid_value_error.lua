-- Unprotected table.concat with a boolean element raises a runtime error.

table.concat({ "a", true, "b" })
