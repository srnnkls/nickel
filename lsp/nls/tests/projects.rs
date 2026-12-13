//! Projects: a driver registered for a marker file resolves package imports for the files under
//! the directory holding the marker.

use std::path::{Path, PathBuf};

use lsp_harness::TestHarness;
use lsp_types::{
    GotoDefinitionParams, Position, TextDocumentIdentifier, TextDocumentPositionParams, Url,
    request::GotoDefinition,
};
use serde_json::json;

/// A home directory for nls, whose registered driver answers with the `answer.json` beside the
/// marker `tool.ncl`.
struct Machine {
    dir: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        Machine {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn top(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// Where nls looks for registered drivers, with this machine's home.
    fn drivers(&self) -> PathBuf {
        let data = if cfg!(target_os = "macos") {
            self.top()
                .join("home/Library/Application Support/org.nickel-lang.nickel")
        } else {
            self.top().join("data/nickel")
        };
        data.join("nls/drivers")
    }

    fn register(&self) {
        std::fs::create_dir_all(self.drivers()).unwrap();
        let driver = json!({
            "marker": "tool.ncl",
            "command": ["sh", "-c", "cat \"$PWD/answer.json\""],
        });
        std::fs::write(self.drivers().join("tool.json"), driver.to_string()).unwrap();
    }

    fn nls(&self) -> TestHarness {
        TestHarness::new_with_env([
            ("HOME", self.top().join("home")),
            ("XDG_DATA_HOME", self.top().join("data")),
        ])
    }

    /// A project named `name`, beside its package store.
    fn project(&self, name: &str) -> Layout {
        let top = self.top().join(name);
        let root = top.join("project");
        let base = top.join("store/base");
        let facts = top.join("store/facts");
        for path in [&root, &base, &facts] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(
            base.join("main.ncl"),
            "{ greeting = \"hi\", facts = import facts }\n",
        )
        .unwrap();
        std::fs::write(facts.join("main.ncl"), "{ answer = 42 }\n").unwrap();
        std::fs::write(root.join("tool.ncl"), "{}\n").unwrap();
        Layout { root, base, facts }
    }
}

struct Layout {
    root: PathBuf,
    base: PathBuf,
    facts: PathBuf,
}

impl Layout {
    fn answer(&self, packages: bool) {
        let top_level = if packages {
            json!({ "base": self.base })
        } else {
            json!({})
        };
        let answer = json!({
            "packages": {
                "top_level": top_level,
                "packages": [{ "parent": self.base, "name": "facts", "path": self.facts }],
            },
            "watch": [self.root.join("answer.json")],
            "evaluate": false,
        });
        std::fs::write(self.root.join("answer.json"), answer.to_string()).unwrap();
    }

    fn main(&self) -> (Url, &'static str) {
        let text = "let base = import base in base.facts.answer\n";
        let path = self.root.join("main.ncl");
        std::fs::write(&path, text).unwrap();
        (Url::from_file_path(path).unwrap(), text)
    }
}

fn definition(harness: &mut TestHarness, uri: &Url, line: u32, character: u32) -> String {
    harness.out.clear();
    harness.request::<GotoDefinition>(GotoDefinitionParams {
        text_document_position_params: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            position: Position { line, character },
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    String::from_utf8(harness.out.clone()).unwrap()
}

fn shows(output: &str, path: &Path) -> bool {
    output.contains(&path.display().to_string())
}

#[test]
fn a_driver_resolves_packages() {
    let machine = Machine::new();
    machine.register();
    let layout = machine.project("demo");
    layout.answer(true);
    let (uri, text) = layout.main();
    let mut harness = machine.nls();
    harness.send_file(uri.clone(), text);
    let diagnostics = harness.wait_for_diagnostics();
    assert!(diagnostics.diagnostics.is_empty(), "{diagnostics:?}");

    let base = definition(&mut harness, &uri, 0, 19);
    assert!(shows(&base, &layout.base.join("main.ncl")), "{base}");
    let facts = definition(&mut harness, &uri, 0, 38);
    assert!(shows(&facts, &layout.facts.join("main.ncl")), "{facts}");
}

#[test]
fn without_a_driver_a_package_import_fails() {
    let machine = Machine::new();
    let layout = machine.project("demo");
    layout.answer(true);
    let (uri, text) = layout.main();
    let mut harness = machine.nls();
    harness.send_file(uri, text);
    let diagnostics = harness.wait_for_diagnostics();
    assert!(!diagnostics.diagnostics.is_empty());
}

#[test]
fn a_watched_change_asks_again() {
    let machine = Machine::new();
    machine.register();
    let layout = machine.project("demo");
    layout.answer(false);
    let (uri, text) = layout.main();
    let mut harness = machine.nls();
    harness.send_file(uri, text);
    let before = harness.wait_for_diagnostics();
    assert!(!before.diagnostics.is_empty());

    layout.answer(true);
    let after = harness.wait_for_diagnostics();
    assert!(after.diagnostics.is_empty(), "{after:?}");
}

#[test]
fn a_registered_driver_resolves_files_already_open() {
    let machine = Machine::new();
    let layout = machine.project("demo");
    layout.answer(true);
    let (uri, text) = layout.main();
    let mut harness = machine.nls();
    harness.send_file(uri, text);
    let before = harness.wait_for_diagnostics();
    assert!(!before.diagnostics.is_empty());

    machine.register();
    let after = harness.wait_for_diagnostics();
    assert!(after.diagnostics.is_empty(), "{after:?}");
}

#[test]
fn two_projects_keep_their_own_packages() {
    let machine = Machine::new();
    machine.register();
    let first = machine.project("first");
    let second = machine.project("second");
    first.answer(true);
    second.answer(true);
    let (first_uri, text) = first.main();
    let (second_uri, _) = second.main();
    let mut harness = machine.nls();
    harness.send_file(first_uri.clone(), text);
    harness.wait_for_diagnostics();
    harness.send_file(second_uri.clone(), text);
    harness.wait_for_diagnostics();

    let from_first = definition(&mut harness, &first_uri, 0, 38);
    assert!(shows(&from_first, &first.facts), "{from_first}");
    let from_second = definition(&mut harness, &second_uri, 0, 38);
    assert!(shows(&from_second, &second.facts), "{from_second}");
}

#[test]
fn a_nested_project_has_its_own_packages() {
    let machine = Machine::new();
    machine.register();
    let outer = machine.project("outer");
    outer.answer(true);
    let inner = Layout {
        root: outer.root.join("nested"),
        base: outer.base.clone(),
        facts: machine.project("other").facts,
    };
    std::fs::create_dir_all(&inner.root).unwrap();
    std::fs::write(inner.root.join("tool.ncl"), "{}\n").unwrap();
    inner.answer(true);
    let (uri, text) = inner.main();
    let mut harness = machine.nls();
    harness.send_file(uri.clone(), text);
    harness.wait_for_diagnostics();

    let facts = definition(&mut harness, &uri, 0, 38);
    assert!(shows(&facts, &inner.facts), "{facts}");
}
