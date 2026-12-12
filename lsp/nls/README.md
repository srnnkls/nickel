# Nickel Language Server

The Nickel Language Server (NLS) is a [language
server](https://en.wikipedia.org/wiki/Language_Server_Protocol) for the
[Nickel](https://www.nickel-lang.org/) programming language. NLS offers error
messages, type hints, and auto-completion right in your favorite LSP-enabled
editor.

NLS is a stand-alone binary. Once built, you must then configure you code editor
to use it for Nickel source files. This document covers building NLS and using
it in VSCode, (Neo)Vim and Emacs.

## Formatting Capabilities

Formatting in `nls` is currently based on
[Topiary](https://github.com/tweag/topiary), used as a library. No configuration
or external dependencies are necessary.

## Projects

A tool that resolves imports itself, such as a package manager of its own, tells NLS how through
an `Nls-project.ncl` in a directory above the files it manages:

```nickel
{ command = ["tool", "nls-project"] }
```

For a file under no project it knows yet, NLS runs the command in that directory, with the file's
path as the last argument. The command prints `"NotHandled"`, or the file's project as JSON:

```json
{
  "root": "/home/ada/demo",
  "packages": {
    "top_level": { "base": "/home/ada/.cache/tool/base" },
    "packages": [
      { "parent": "/home/ada/.cache/tool/base", "name": "lib", "path": "/home/ada/.cache/tool/lib" }
    ]
  },
  "virtual_files": { "nickelfs://tool/facts.ncl": "/home/ada/.cache/tool/demo/facts.ncl" },
  "watch": ["/home/ada/demo/tool.lock"],
  "evaluate": false
}
```

- `packages` is the package map: the directory `import base` loads `main.ncl` from, in files
  under the root and in a package's own files.
- `virtual_files` names the file each `import "nickelfs://…"` loads.
- `watch` lists files, and directories with everything below them, whose change makes NLS ask
  again.
- `evaluate = false` turns background evaluation off for files under the root.

NLS keeps one analysis per project. A file outside every root belongs to the project whose
imports reached it.

Built with the `package-experimental` feature, NLS resolves a `Nickel-pkg.ncl` above a file the
way the `nickel` CLI does, whenever no command answers for the file.
