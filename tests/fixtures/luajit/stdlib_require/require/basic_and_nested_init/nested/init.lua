local leaf = require("nested.leaf")
return {
  kind = "nested_init",
  leaf_tag = leaf.tag,
  leaf_val = leaf.value * 2,
}
