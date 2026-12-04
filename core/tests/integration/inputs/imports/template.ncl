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
]
|> std.test.assert_all
