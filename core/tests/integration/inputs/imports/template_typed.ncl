# test.type = 'pass'

let template = import "imported/template_typed.pkl" as 'Template in
[
  (template { name = "gens", port = 80, paths = ["src"], extra = 1 } : String)
  == m%"
    name = "gens"
    port = 80
    paths = src

  "%,
]
|> std.test.assert_all
