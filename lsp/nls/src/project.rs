//! Projects: what a tool resolves for the files under a root directory. That is the package map,
//! the files virtual names stand for, the files whose change makes both stale, and whether nls
//! evaluates files there in the background.
//!
//! nls asks for a file's project when the file lies under no project it knows. The command an
//! [`CONFIG_FILE_NAME`] above the file names answers first; a tool that resolves imports itself,
//! such as a package manager of its own, names its command there. Without one, or when the
//! command leaves the file to nls, a Nickel package manifest above the file answers, when nls is
//! built with package support.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use crossbeam::channel::Receiver;
use notify_debouncer_full::{
    DebounceEventResult, Debouncer, RecommendedCache,
    notify::{EventKind, RecommendedWatcher, RecursiveMode},
};
use nickel_lang_core::{identifier::Ident, package::PackageMap};
use serde::Deserialize;

/// The file naming the command that resolves projects for the files below it.
pub const CONFIG_FILE_NAME: &str = "Nls-project.ncl";

/// What [`CONFIG_FILE_NAME`] holds: `{ command = ["tool", "subcommand"] }`. nls runs the command
/// in the file's directory, with the path of the file it asks about as the last argument.
#[derive(Debug, Deserialize)]
struct Config {
    command: Vec<String>,
}

/// What a project command prints: `"NotHandled"`, or a project.
///
/// ```json
/// {
///   "root": "/home/ada/demo",
///   "packages": {
///     "top_level": { "base": "/home/ada/.cache/tool/base" },
///     "packages": [{ "parent": "/home/ada/.cache/tool/base", "name": "lib", "path": "…" }]
///   },
///   "virtual_files": { "nickelfs://tool/facts.ncl": "/home/ada/.cache/tool/demo/facts.ncl" },
///   "watch": ["/home/ada/demo/tool.lock"],
///   "evaluate": false
/// }
/// ```
#[derive(Debug, Deserialize)]
struct Answer {
    root: PathBuf,
    #[serde(default)]
    packages: Packages,
    #[serde(default)]
    virtual_files: HashMap<String, PathBuf>,
    #[serde(default)]
    watch: Vec<PathBuf>,
    #[serde(default = "evaluates")]
    evaluate: bool,
}

fn evaluates() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
struct Packages {
    #[serde(default)]
    top_level: HashMap<String, PathBuf>,
    #[serde(default)]
    packages: Vec<Dependency>,
}

#[derive(Debug, Deserialize)]
struct Dependency {
    parent: PathBuf,
    name: String,
    path: PathBuf,
}

/// The files under a root, as their tool resolves them.
#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub package_map: PackageMap,
    /// The file each virtual name stands for.
    pub virtual_files: HashMap<OsString, PathBuf>,
    /// Files, and directories with everything below them, whose change makes the project stale.
    pub watch: Vec<PathBuf>,
    /// Whether nls evaluates files under the root in the background.
    pub evaluate: bool,
}

impl From<Answer> for Project {
    fn from(answer: Answer) -> Self {
        let package_map = PackageMap {
            top_level: answer
                .packages
                .top_level
                .into_iter()
                .map(|(name, path)| (Ident::new(name), path))
                .collect(),
            packages: answer
                .packages
                .packages
                .into_iter()
                .map(|dep| ((dep.parent, Ident::new(dep.name)), dep.path))
                .collect(),
        };
        Project {
            root: answer.root,
            package_map,
            virtual_files: answer
                .virtual_files
                .into_iter()
                .map(|(name, path)| (name.into(), path))
                .collect(),
            watch: answer.watch,
            evaluate: answer.evaluate,
        }
    }
}

impl Project {
    /// Whether `path` lies under the project's root.
    pub fn holds(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
    }

    /// Whether a change to `path` makes the project stale.
    pub fn watches(&self, path: &Path) -> bool {
        self.watch.iter().any(|watched| path.starts_with(watched))
    }
}

/// The project `file` belongs to: the answer of the command the nearest [`CONFIG_FILE_NAME`]
/// names, or else, with package support, the nearest Nickel package manifest's resolution.
/// `None` when neither applies.
pub fn ask(file: &Path) -> anyhow::Result<Option<Project>> {
    if let Some(config) = nearest(file, CONFIG_FILE_NAME)
        && let Some(project) = run(&config, file)?
    {
        return Ok(Some(project));
    }
    manifest::resolve(file)
}

fn nearest(file: &Path, name: &str) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn run(config_path: &Path, file: &Path) -> anyhow::Result<Option<Project>> {
    let config: Config = nickel_lang_core::deserialize::from_path(config_path)
        // Eagerly format the error, because anyhow requires `Send` errors and ours aren't
        .map_err(|e| anyhow!("{}: {e}", config_path.display()))?;
    let (program, arguments) = config
        .command
        .split_first()
        .ok_or_else(|| anyhow!("{}: `command` is empty", config_path.display()))?;
    let dir = config_path.parent().unwrap_or(Path::new("."));
    let output = Command::new(program)
        .args(arguments)
        .arg(file)
        .current_dir(dir)
        .output()
        .with_context(|| format!("{}: running {program}", config_path.display()))?;
    if !output.status.success() {
        bail!(
            "{program} failed for {}: {}",
            file.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("{program} printed no project for {}", file.display()))?;
    if answer == "NotHandled" {
        return Ok(None);
    }
    let answer: Answer = serde_json::from_value(answer)
        .with_context(|| format!("{program} printed no project for {}", file.display()))?;
    Ok(Some(answer.into()))
}

/// The projects nls knows, with the files that make each one stale watched.
pub struct Projects {
    known: Vec<Known>,
    /// Files whose question every producer declined, so nls does not ask again.
    declined: HashSet<PathBuf>,
    watcher: Option<Debouncer<RecommendedWatcher, RecommendedCache>>,
    changes: Receiver<Vec<PathBuf>>,
}

struct Known {
    project: Project,
    /// The file nls asked about, which it asks about again when the project goes stale.
    asked: PathBuf,
}

impl Projects {
    pub fn new() -> Self {
        let (sender, changes) = crossbeam::channel::unbounded();
        let watcher = notify_debouncer_full::new_debouncer(
            Duration::from_millis(300),
            None,
            move |events: DebounceEventResult| match events {
                Ok(events) => {
                    let paths: Vec<PathBuf> = events
                        .into_iter()
                        .filter(|event| {
                            matches!(
                                event.event.kind,
                                EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                            )
                        })
                        .flat_map(|event| event.event.paths.clone())
                        .collect();
                    if !paths.is_empty() {
                        let _ = sender.send(paths);
                    }
                }
                Err(errors) => {
                    for error in errors {
                        log::warn!("while watching project files: {error}");
                    }
                }
            },
        )
        .inspect_err(|error| log::warn!("failed to watch project files: {error}"))
        .ok();
        Projects {
            known: Vec::new(),
            declined: HashSet::new(),
            watcher,
            changes,
        }
    }

    /// Changed files, as batches the watcher reports.
    pub fn changes(&self) -> &Receiver<Vec<PathBuf>> {
        &self.changes
    }

    /// The root of the known project holding `path`, the innermost one when several do.
    pub fn root_holding(&self, path: &Path) -> Option<PathBuf> {
        self.known
            .iter()
            .filter(|known| known.project.holds(path))
            .max_by_key(|known| known.project.root.components().count())
            .map(|known| known.project.root.clone())
    }

    /// Asks for the project of `path`, once per file a producer declined. A new project is
    /// known, and its files watched, from then on.
    pub fn discover(&mut self, path: &Path) -> Option<Project> {
        if self.declined.contains(path) {
            return None;
        }
        match ask(path) {
            Ok(Some(project)) => {
                self.remember(project.clone(), path.to_owned());
                Some(project)
            }
            Ok(None) => {
                self.declined.insert(path.to_owned());
                None
            }
            Err(error) => {
                log::warn!("no project for {}: {error:#}", path.display());
                self.declined.insert(path.to_owned());
                None
            }
        }
    }

    /// The roots of the projects a change to `paths` makes stale, each with its project asked
    /// again: `None` when nothing answers for it any more.
    pub fn refresh(&mut self, paths: &[PathBuf]) -> Vec<(PathBuf, Option<Project>)> {
        let stale: Vec<Known> = {
            let (stale, fresh) = std::mem::take(&mut self.known)
                .into_iter()
                .partition(|known| paths.iter().any(|path| known.project.watches(path)));
            self.known = fresh;
            stale
        };
        self.declined.clear();
        stale
            .into_iter()
            .map(|known| {
                let root = known.project.root.clone();
                let project = match ask(&known.asked) {
                    Ok(project) => project,
                    Err(error) => {
                        log::warn!("no project for {}: {error:#}", known.asked.display());
                        None
                    }
                };
                if let Some(project) = &project {
                    self.remember(project.clone(), known.asked);
                }
                (root, project)
            })
            .collect()
    }

    fn remember(&mut self, project: Project, asked: PathBuf) {
        if let Some(watcher) = self.watcher.as_mut() {
            for path in &project.watch {
                let mode = if path.is_dir() {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                };
                // Editors save by replacing a file, which a watch on the file alone misses.
                let target = if path.is_dir() {
                    path.as_path()
                } else {
                    path.parent().unwrap_or(path)
                };
                if let Err(error) = watcher.watch(target, mode) {
                    log::warn!("failed to watch {}: {error}", target.display());
                }
            }
        }
        self.known.retain(|known| known.project.root != project.root);
        self.known.push(Known { project, asked });
    }
}

#[cfg(feature = "package-experimental")]
mod manifest {
    use std::path::Path;

    use nickel_lang_package::{ManifestFile, config::Config};

    use super::{Project, nearest};

    const MANIFEST: &str = "Nickel-pkg.ncl";

    /// The project of the nearest Nickel package manifest above `file`, resolved as the CLI
    /// resolves it.
    pub(super) fn resolve(file: &Path) -> anyhow::Result<Option<Project>> {
        let Some(manifest_path) = nearest(file, MANIFEST) else {
            return Ok(None);
        };
        // Package errors hold Nickel values, which are not `Send`, so they are formatted here.
        let text = |error: nickel_lang_package::error::Error| anyhow::anyhow!("{error}");
        let manifest = ManifestFile::from_path(&manifest_path).map_err(text)?;
        let (_lock, resolution) = manifest.lock(Config::new().map_err(text)?).map_err(text)?;
        nickel_lang_package::index::ensure_index_packages_downloaded(&resolution).map_err(text)?;
        let package_map = resolution.package_map(&manifest).map_err(text)?;
        let root = manifest_path
            .parent()
            .map(Path::to_owned)
            .unwrap_or_default();
        Ok(Some(Project {
            watch: vec![manifest_path.clone(), manifest_path.with_extension("lock")],
            root,
            package_map,
            virtual_files: Default::default(),
            evaluate: true,
        }))
    }
}

#[cfg(not(feature = "package-experimental"))]
mod manifest {
    use std::path::Path;

    use super::Project;

    pub(super) fn resolve(_file: &Path) -> anyhow::Result<Option<Project>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_becomes_a_project() {
        let answer: Answer = serde_json::from_str(
            r#"{
                "root": "/demo",
                "packages": {
                    "top_level": { "base": "/store/base" },
                    "packages": [{ "parent": "/store/base", "name": "lib", "path": "/store/lib" }]
                },
                "virtual_files": { "nickelfs://tool/facts.ncl": "/cache/demo/facts.ncl" },
                "watch": ["/demo/tool.lock", "/demo/src"],
                "evaluate": false
            }"#,
        )
        .unwrap();
        let project = Project::from(answer);
        assert_eq!(
            project.package_map.top_level.get(&Ident::new("base")),
            Some(&PathBuf::from("/store/base"))
        );
        assert_eq!(
            project
                .package_map
                .packages
                .get(&(PathBuf::from("/store/base"), Ident::new("lib"))),
            Some(&PathBuf::from("/store/lib"))
        );
        assert_eq!(
            project
                .virtual_files
                .get(&OsString::from("nickelfs://tool/facts.ncl")),
            Some(&PathBuf::from("/cache/demo/facts.ncl"))
        );
        assert!(!project.evaluate);
        assert!(project.holds(Path::new("/demo/main.ncl")));
        assert!(!project.holds(Path::new("/store/base/main.ncl")));
        assert!(project.watches(Path::new("/demo/tool.lock")));
        assert!(project.watches(Path::new("/demo/src/a/b.ncl")));
        assert!(!project.watches(Path::new("/demo/main.ncl")));
    }

    #[test]
    fn a_minimal_answer_evaluates() {
        let answer: Answer = serde_json::from_str(r#"{ "root": "/demo" }"#).unwrap();
        let project = Project::from(answer);
        assert!(project.evaluate);
        assert!(project.package_map.top_level.is_empty());
    }
}
