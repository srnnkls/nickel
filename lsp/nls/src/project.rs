//! Projects: what package drivers resolve for the files under a root directory. That is the
//! package map, the files whose change makes it stale, and whether nls evaluates files there in
//! the background.
//!
//! A driver is a command registered for a marker file name in nls's data directory, under
//! [`DRIVERS`], one JSON file per driver: `{ "marker": "tool.ncl", "command": ["tool",
//! "resolve"] }`. Built with package support, Nickel's own package resolution is the driver for
//! `Nickel-pkg.ncl`. A file's root is the nearest directory above it holding a marker, short of
//! leaving the repository it lies in; every driver whose marker the root holds answers for it.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, anyhow, bail};
use crossbeam::channel::Receiver;
use notify_debouncer_full::{
    DebounceEventResult, Debouncer, RecommendedCache,
    notify::{EventKind, RecommendedWatcher, RecursiveMode},
};
use nickel_lang_core::{identifier::Ident, package::PackageMap};
use serde::Deserialize;

/// The directory, inside nls's data directory, that holds the registered drivers.
pub const DRIVERS: &str = "nls/drivers";

/// How long a driver may take to answer.
const TIMEOUT: Duration = Duration::from_secs(30);

/// A registered driver: the command answering for roots holding `marker`. nls runs it in the
/// root, with the path of the file it asks about as the last argument.
#[derive(Debug, Clone, Deserialize)]
struct Driver {
    marker: String,
    command: Vec<String>,
}

/// What a driver prints: `"NotHandled"`, or the root's resolution.
///
/// ```json
/// {
///   "packages": {
///     "top_level": { "base": "/home/ada/.cache/tool/base" },
///     "packages": [{ "parent": "/home/ada/.cache/tool/base", "name": "lib", "path": "…" }]
///   },
///   "watch": ["/home/ada/demo/tool.lock"],
///   "evaluate": false
/// }
/// ```
#[derive(Debug, Deserialize)]
struct Answer {
    #[serde(default)]
    packages: Packages,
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

/// The files under a root, as its drivers resolve them.
#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub package_map: PackageMap,
    /// Files, and directories with everything below them, whose change makes the project stale.
    pub watch: Vec<PathBuf>,
    /// Whether nls evaluates files under the root in the background.
    pub evaluate: bool,
}

impl Project {
    fn empty(root: PathBuf) -> Self {
        Project {
            root,
            package_map: PackageMap::default(),
            watch: Vec::new(),
            evaluate: true,
        }
    }

    /// Adds `driver`'s answer to the project. A package an earlier answer resolved keeps its
    /// path.
    fn merge(&mut self, driver: &str, answer: Answer) {
        for (name, path) in answer.packages.top_level {
            let name = Ident::new(name);
            match self.package_map.top_level.get(&name) {
                Some(kept) if *kept != path => log::warn!(
                    "{}: {driver} resolves `{name}` to {}, kept {}",
                    self.root.display(),
                    path.display(),
                    kept.display()
                ),
                Some(_) => {}
                None => {
                    self.package_map.top_level.insert(name, path);
                }
            }
        }
        for dependency in answer.packages.packages {
            let key = (dependency.parent, Ident::new(dependency.name));
            match self.package_map.packages.get(&key) {
                Some(kept) if *kept != dependency.path => log::warn!(
                    "{}: {driver} resolves `{}` in {} to {}, kept {}",
                    self.root.display(),
                    key.1,
                    key.0.display(),
                    dependency.path.display(),
                    kept.display()
                ),
                Some(_) => {}
                None => {
                    self.package_map.packages.insert(key, dependency.path);
                }
            }
        }
        self.watch.extend(answer.watch);
        self.evaluate &= answer.evaluate;
    }

    /// Whether a change to `path` makes the project stale.
    pub fn watches(&self, path: &Path) -> bool {
        self.watch.iter().any(|watched| path.starts_with(watched))
    }
}

/// The directory holding the registered drivers, inside nls's data directory.
pub fn drivers_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("org", "nickel-lang", "nickel")
        .map(|dirs| dirs.data_dir().join(DRIVERS))
}

/// The drivers registered in `dir`, in the order of their files' names.
fn drivers(dir: Option<&Path>) -> Vec<(String, Driver)> {
    let Some(entries) = dir.and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let name = path.file_stem()?.to_string_lossy().into_owned();
            let driver = std::fs::read(&path)
                .map_err(anyhow::Error::from)
                .and_then(|text| Ok(serde_json::from_slice::<Driver>(&text)?))
                .inspect_err(|error| log::warn!("driver {}: {error:#}", path.display()))
                .ok()?;
            Some((name, driver))
        })
        .collect()
}

/// The nearest directory above `file` holding a marker of a driver registered in `drivers_dir`
/// or a Nickel package manifest, short of leaving the repository `file` lies in.
pub fn root_of(file: &Path, drivers_dir: Option<&Path>) -> Option<PathBuf> {
    let drivers = drivers(drivers_dir);
    for dir in file.ancestors().skip(1) {
        let marked = drivers
            .iter()
            .any(|(_, driver)| dir.join(&driver.marker).is_file())
            || manifest::holds(dir);
        if marked {
            return Some(dir.to_owned());
        }
        if dir.join(".git").exists() {
            return None;
        }
    }
    None
}

/// The project of `root`, for the file `file` under it: the union of what every driver whose
/// marker `root` holds answers, registered drivers first, in order. `None` when every driver
/// declines or fails.
pub fn ask(root: &Path, file: &Path, drivers_dir: Option<&Path>) -> Option<Project> {
    let mut project = Project::empty(root.to_owned());
    let mut answered = false;
    for (name, driver) in drivers(drivers_dir) {
        if !root.join(&driver.marker).is_file() {
            continue;
        }
        match run(&driver, root, file) {
            Ok(Some(answer)) => {
                project.merge(&name, answer);
                answered = true;
            }
            Ok(None) => {}
            Err(error) => log::warn!("driver {name} for {}: {error:#}", file.display()),
        }
    }
    match manifest::resolve(root) {
        Ok(Some(answer)) => {
            project.merge("Nickel-pkg.ncl", answer);
            answered = true;
        }
        Ok(None) => {}
        Err(error) => log::warn!("{}: {error:#}", root.display()),
    }
    answered.then_some(project)
}

fn run(driver: &Driver, root: &Path, file: &Path) -> anyhow::Result<Option<Answer>> {
    let (program, arguments) = driver
        .command
        .split_first()
        .ok_or_else(|| anyhow!("`command` is empty"))?;
    let mut child = Command::new(program)
        .args(arguments)
        .arg(file)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {program}"))?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let mut stderr = child.stderr.take().context("no stderr")?;
    let printed = std::thread::spawn(move || {
        let mut text = Vec::new();
        stdout.read_to_end(&mut text).map(|_| text)
    });
    let complained = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} gave no answer within {}s", TIMEOUT.as_secs());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = printed
        .join()
        .map_err(|_| anyhow!("reading {program}"))??;
    let stderr = complained.join().unwrap_or_default();
    if !stderr.trim().is_empty() {
        log::info!("{program}: {}", stderr.trim());
    }
    if !status.success() {
        bail!("{program} failed: {}", stderr.trim());
    }
    let answer: serde_json::Value =
        serde_json::from_slice(&stdout).with_context(|| format!("{program} printed no answer"))?;
    if answer == "NotHandled" {
        return Ok(None);
    }
    let answer =
        serde_json::from_value(answer).with_context(|| format!("{program} printed no answer"))?;
    Ok(Some(answer))
}

/// The projects nls knows, with the files that make each one stale watched.
pub struct Projects {
    known: Vec<Known>,
    /// Roots whose every driver declined, so nls does not ask again until something changes.
    declined: HashSet<PathBuf>,
    drivers_dir: Option<PathBuf>,
    watcher: Option<Debouncer<RecommendedWatcher, RecommendedCache>>,
    changes: Receiver<Vec<PathBuf>>,
}

struct Known {
    project: Project,
    /// The file nls asked about, which it asks about again when the project goes stale.
    asked: PathBuf,
}

/// What a change made stale.
pub struct Refresh {
    /// The roots of the projects asked again, each with its new project: `None` when nothing
    /// answers for it any more.
    pub projects: Vec<(PathBuf, Option<Project>)>,
    /// Whether the registered drivers changed, so files without a project may have one now.
    pub drivers: bool,
}

impl Projects {
    pub fn new() -> Self {
        Projects::with_drivers(drivers_dir())
    }

    /// Projects resolved by the drivers registered in `drivers_dir`, which is created and
    /// watched.
    pub fn with_drivers(drivers_dir: Option<PathBuf>) -> Self {
        let (sender, changes) = crossbeam::channel::unbounded();
        let mut watcher = notify_debouncer_full::new_debouncer(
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
        if let Some(dir) = &drivers_dir {
            let watched = std::fs::create_dir_all(dir)
                .map_err(anyhow::Error::from)
                .and_then(|()| match watcher.as_mut() {
                    Some(watcher) => Ok(watcher.watch(dir, RecursiveMode::NonRecursive)?),
                    None => Ok(()),
                });
            if let Err(error) = watched {
                log::warn!("failed to watch {}: {error:#}", dir.display());
            }
        }
        Projects {
            known: Vec::new(),
            declined: HashSet::new(),
            drivers_dir,
            watcher,
            changes,
        }
    }

    /// Changed files, as batches the watcher reports.
    pub fn changes(&self) -> &Receiver<Vec<PathBuf>> {
        &self.changes
    }

    /// The root `path` belongs to, its project known from then on; `None` when no marker lies
    /// above it or every driver of its root declines.
    pub fn project_root(&mut self, path: &Path) -> Option<PathBuf> {
        let root = root_of(path, self.drivers_dir.as_deref())?;
        if self.known.iter().any(|known| known.project.root == root) {
            return Some(root);
        }
        if self.declined.contains(&root) {
            return None;
        }
        match ask(&root, path, self.drivers_dir.as_deref()) {
            Some(project) => {
                self.remember(project, path.to_owned());
                Some(root)
            }
            None => {
                self.declined.insert(root);
                None
            }
        }
    }

    /// The project known at `root`.
    pub fn project(&self, root: &Path) -> Option<&Project> {
        self.known
            .iter()
            .map(|known| &known.project)
            .find(|project| project.root == root)
    }

    /// Asks again for the projects a change to `paths` makes stale: every project when the
    /// registered drivers changed.
    pub fn refresh(&mut self, paths: &[PathBuf]) -> Refresh {
        let drivers = self
            .drivers_dir
            .as_ref()
            .is_some_and(|dir| paths.iter().any(|path| path.starts_with(dir)));
        let stale: Vec<Known> = {
            let (stale, fresh) = std::mem::take(&mut self.known)
                .into_iter()
                .partition(|known| {
                    drivers || paths.iter().any(|path| known.project.watches(path))
                });
            self.known = fresh;
            stale
        };
        self.declined.clear();
        let projects = stale
            .into_iter()
            .map(|known| {
                let root = known.project.root.clone();
                let project = ask(&root, &known.asked, self.drivers_dir.as_deref());
                if let Some(project) = &project {
                    self.remember(project.clone(), known.asked);
                }
                (root, project)
            })
            .collect();
        Refresh { projects, drivers }
    }

    fn remember(&mut self, mut project: Project, asked: PathBuf) {
        for (_, driver) in drivers(self.drivers_dir.as_deref()) {
            let marker = project.root.join(&driver.marker);
            if marker.is_file() {
                project.watch.push(marker);
            }
        }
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

    use super::{Answer, Dependency, Packages};

    const MANIFEST: &str = "Nickel-pkg.ncl";

    pub(super) fn holds(dir: &Path) -> bool {
        dir.join(MANIFEST).is_file()
    }

    /// The resolution of the Nickel package manifest in `root`, as the CLI resolves it.
    pub(super) fn resolve(root: &Path) -> anyhow::Result<Option<Answer>> {
        let manifest_path = root.join(MANIFEST);
        if !manifest_path.is_file() {
            return Ok(None);
        }
        // Package errors hold Nickel values, which are not `Send`, so they are formatted here.
        let text = |error: nickel_lang_package::error::Error| anyhow::anyhow!("{error}");
        let manifest = ManifestFile::from_path(&manifest_path).map_err(text)?;
        let (_lock, resolution) = manifest.lock(Config::new().map_err(text)?).map_err(text)?;
        nickel_lang_package::index::ensure_index_packages_downloaded(&resolution).map_err(text)?;
        let package_map = resolution.package_map(&manifest).map_err(text)?;
        Ok(Some(Answer {
            packages: Packages {
                top_level: package_map
                    .top_level
                    .into_iter()
                    .map(|(name, path)| (name.to_string(), path))
                    .collect(),
                packages: package_map
                    .packages
                    .into_iter()
                    .map(|((parent, name), path)| Dependency {
                        parent,
                        name: name.to_string(),
                        path,
                    })
                    .collect(),
            },
            watch: vec![manifest_path.clone(), manifest_path.with_extension("lock")],
            evaluate: true,
        }))
    }
}

#[cfg(not(feature = "package-experimental"))]
mod manifest {
    use std::path::Path;

    use super::Answer;

    pub(super) fn holds(_dir: &Path) -> bool {
        false
    }

    pub(super) fn resolve(_root: &Path) -> anyhow::Result<Option<Answer>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str) -> Answer {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn an_answer_becomes_a_project() {
        let mut project = Project::empty(PathBuf::from("/demo"));
        project.merge(
            "tool",
            answer(
                r#"{
                    "packages": {
                        "top_level": { "base": "/store/base" },
                        "packages": [{ "parent": "/store/base", "name": "lib", "path": "/store/lib" }]
                    },
                    "watch": ["/demo/tool.lock", "/demo/src"],
                    "evaluate": false
                }"#,
            ),
        );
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
        assert!(!project.evaluate);
        assert!(project.watches(Path::new("/demo/tool.lock")));
        assert!(project.watches(Path::new("/demo/src/a/b.ncl")));
        assert!(!project.watches(Path::new("/demo/main.ncl")));
    }

    #[test]
    fn an_earlier_answer_keeps_its_packages() {
        let mut project = Project::empty(PathBuf::from("/demo"));
        project.merge(
            "first",
            answer(r#"{ "packages": { "top_level": { "base": "/first/base" } } }"#),
        );
        project.merge(
            "second",
            answer(
                r#"{ "packages": { "top_level": { "base": "/second/base", "other": "/second/other" } } }"#,
            ),
        );
        assert_eq!(
            project.package_map.top_level.get(&Ident::new("base")),
            Some(&PathBuf::from("/first/base"))
        );
        assert_eq!(
            project.package_map.top_level.get(&Ident::new("other")),
            Some(&PathBuf::from("/second/other"))
        );
        assert!(project.evaluate);
    }

    #[test]
    fn a_root_is_the_nearest_marked_directory_inside_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        let drivers = top.join("drivers");
        std::fs::create_dir_all(&drivers).unwrap();
        std::fs::write(
            drivers.join("tool.json"),
            r#"{ "marker": "tool.ncl", "command": ["tool"] }"#,
        )
        .unwrap();
        let outer = top.join("outer");
        let inner = outer.join("sub/inner");
        let checkout = outer.join("checkout");
        for dir in [&inner, &checkout.join(".git"), &checkout.join("src")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(outer.join("tool.ncl"), "{}").unwrap();
        std::fs::write(inner.join("tool.ncl"), "{}").unwrap();

        let root = |file: &Path| root_of(file, Some(&drivers));
        assert_eq!(root(&inner.join("a.ncl")), Some(inner.clone()));
        assert_eq!(root(&outer.join("sub/b.ncl")), Some(outer.clone()));
        assert_eq!(root(&checkout.join("src/c.ncl")), None);
        assert_eq!(root_of(&inner.join("a.ncl"), None), None);
    }
}
