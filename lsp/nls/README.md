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

A tool that resolves imports itself, such as a package manager of its own, registers a package
driver with NLS: a JSON file in the `nls/drivers` directory of Nickel's data directory
(`~/.local/share/nickel` on Linux, `~/Library/Application Support/org.nickel-lang.nickel` on
macOS), naming the marker file of its projects and the command that resolves them:

```json
{ "marker": "tool.ncl", "command": ["/usr/bin/tool", "resolve"] }
```

A file's project root is the nearest directory above it holding a registered marker, without
leaving the git repository the file lies in. NLS runs the driver of every marker the root holds,
in the root, with the file's path as the last argument. A driver prints `"NotHandled"`, or the
root's resolution as JSON:

```json
{
  "packages": {
    "top_level": { "base": "/home/ada/.cache/tool/base" },
    "packages": [
      { "parent": "/home/ada/.cache/tool/base", "name": "lib", "path": "/home/ada/.cache/tool/lib" }
    ]
  },
  "watch": ["/home/ada/demo/tool.lock"],
  "evaluate": false
}
```

- `packages` is the package map: the directory `import base` loads `main.ncl` from, in files
  under the root and in a package's own files.
- `watch` lists files, and directories with everything below them, whose change makes NLS ask
  again. The marker itself is always watched.
- `evaluate = false` turns background evaluation off for files under the root.

When several drivers answer for one root, NLS takes the union of their package maps, in the
order of the drivers' file names; a package an earlier driver resolved keeps its path. NLS keeps
one analysis per project. A file outside every root belongs to the project whose imports reached
it. A driver registered while NLS runs applies to the files already open.

Built with the `package-experimental` feature, NLS resolves a `Nickel-pkg.ncl` the way the
`nickel` CLI does, as a driver whose marker is the manifest, after the registered ones.
