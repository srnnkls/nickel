# test.type = 'pass'

let template = import "imported/template.pkl" as 'Template in
[
  template { name = "gens", paths = ["src", "tests"], values = "kept", unused = 1 }
  == m%%%"
    name = "gens"
    paths = [
      "src",
      "tests"
    ]
    2 paths
    <src>, <tests>
    2
    kept
    a "% and a } and %% stay text
    %{escaped} and "%{quoted} and %%{doubled}

  "%%%,
  (import "imported/template_static.txt" as 'Template) {} == "no holes\n",
  (import "imported/template_scopes.pkl" as 'Template) { b = "outer", k = "outer", x = "X", Foo = String }
  == "outer outer k,outer X\n",
  (import "imported/template_crlf.pkl" as 'Template) { x = "x" } == "l1\r\nl2 x\r\n",
]
|> std.test.assert_all
