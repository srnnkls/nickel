//! Projects: a command named in `Nls-project.ncl` resolves package imports and virtual files for
//! the files under its root.

use std::path::{Path, PathBuf};

use lsp_harness::TestHarness;
use lsp_types::{
    GotoDefinitionParams, Position, TextDocumentIdentifier, TextDocumentPositionParams, Url,
    request::GotoDefinition,
};
use serde_json::json;

/// A project directory beside a package store and a cache, with the command answering from
/// `answer.json`.
struct Layout {
    _dir: tempfile::TempDir,
    root: PathBuf,
    base: PathBuf,
    facts: PathBuf,
    answer: PathBuf,
}

impl Layout {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let root = top.join("project");
        let base = top.join("store/base");
        let facts = top.join("cache/facts.ncl");
        let answer = top.join("answer.json");
        for path in [&root, &base, &facts.parent().unwrap().to_owned()] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(
            base.join("main.ncl"),
            "{ greeting = \"hi\", facts = import \"nickelfs://tool/facts.ncl\" }\n",
        )
        .unwrap();
        std::fs::write(&facts, "{ answer = 42 }\n").unwrap();
        std::fs::write(
            root.join("Nls-project.ncl"),
            format!(
                "{{ command = [\"sh\", \"-c\", \"cat \\\"$0\\\"\", \"{}\"] }}\n",
                answer.display()
            ),
        )
        .unwrap();
        Layout {
            _dir: dir,
            root,
            base,
            facts,
            answer,
        }
    }

    fn answer(&self, packages: bool) {
        let top_level = if packages {
            json!({ "base": self.base })
        } else {
            json!({})
        };
        let answer = json!({
            "root": self.root,
            "packages": { "top_level": top_level },
            "virtual_files": { "nickelfs://tool/facts.ncl": self.facts },
            "watch": [self.answer],
            "evaluate": false,
        });
        std::fs::write(&self.answer, answer.to_string()).unwrap();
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
fn a_project_resolves_packages_and_virtual_files() {
    let layout = Layout::new();
    layout.answer(true);
    let (uri, text) = layout.main();
    let mut harness = TestHarness::new();
    harness.send_file(uri.clone(), text);
    let diagnostics = harness.wait_for_diagnostics();
    assert!(diagnostics.diagnostics.is_empty(), "{diagnostics:?}");

    let base = definition(&mut harness, &uri, 0, 19);
    assert!(shows(&base, &layout.base.join("main.ncl")), "{base}");
    let facts = definition(&mut harness, &uri, 0, 38);
    assert!(shows(&facts, &layout.facts), "{facts}");
}

#[test]
fn without_a_project_a_package_import_fails() {
    let layout = Layout::new();
    std::fs::remove_file(layout.root.join("Nls-project.ncl")).unwrap();
    let (uri, text) = layout.main();
    let mut harness = TestHarness::new();
    harness.send_file(uri, text);
    let diagnostics = harness.wait_for_diagnostics();
    assert!(!diagnostics.diagnostics.is_empty());
}

#[test]
fn a_watched_change_asks_again() {
    let layout = Layout::new();
    layout.answer(false);
    let (uri, text) = layout.main();
    let mut harness = TestHarness::new();
    harness.send_file(uri, text);
    let before = harness.wait_for_diagnostics();
    assert!(!before.diagnostics.is_empty());

    layout.answer(true);
    let after = harness.wait_for_diagnostics();
    assert!(after.diagnostics.is_empty(), "{after:?}");
}

#[test]
fn two_projects_keep_their_own_virtual_files() {
    let first = Layout::new();
    let second = Layout::new();
    first.answer(true);
    second.answer(true);
    let (first_uri, text) = first.main();
    let (second_uri, _) = second.main();
    let mut harness = TestHarness::new();
    harness.send_file(first_uri.clone(), text);
    harness.wait_for_diagnostics();
    harness.send_file(second_uri.clone(), text);
    harness.wait_for_diagnostics();

    let from_first = definition(&mut harness, &first_uri, 0, 38);
    assert!(shows(&from_first, &first.facts), "{from_first}");
    let from_second = definition(&mut harness, &second_uri, 0, 38);
    assert!(shows(&from_second, &second.facts), "{from_second}");
}
