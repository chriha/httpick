//! Finds a project's request files and notices when they change.

use crate::env::{self, Environments};
use crate::http::{self, Request};
use opentui::prelude::AppProxy;
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Folders with other people's files in them. Those that start with a dot are skipped too.
const SKIPPED: [&str; 6] = ["node_modules", "target", "vendor", "dist", "build", "__pycache__"];

#[derive(Clone, Default, PartialEq)]
pub struct Project {
    pub requests: Vec<Request>,
    /// The `@name = value` lines of each file.
    pub variables: HashMap<String, Vec<(String, String)>>,
    pub files: usize,
    pub environments: Environments,
    /// Something the user should fix, such as a mistake in the environment file.
    pub problem: Option<String>,
    /// The environment file has a mistake, so `environments` says nothing about it.
    pub unreadable: bool,
}

/// What the first load is doing, for the startup screen. Paths are relative to the project.
#[derive(Debug, PartialEq)]
pub enum Progress {
    /// Looking for request files in `folder`, with `found` so far.
    Searching { folder: String, found: usize },
    /// Reading `file`, number `at` of `files`.
    Reading { file: String, at: usize, files: usize },
    /// Looking for JetBrains environment files in `folder`.
    Environments { folder: String },
}

pub fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned()
}

/// Files under `root` whose name passes, in order of their paths. Follows no links and skips folders that start with
/// a dot, but `root` itself may be one. Calls `entering` with each folder and the number of files found before it.
pub fn find(root: &Path, wanted: &dyn Fn(&str) -> bool, entering: &mut dyn FnMut(&Path, usize)) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        entering(&folder, found.len());
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => {
                    if !name.starts_with('.') && !SKIPPED.contains(&name.as_ref()) {
                        folders.push(entry.path());
                    }
                }
                Ok(kind) if kind.is_file() && wanted(&name) => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found.sort();
    found
}

fn request_files(root: &Path, report: &mut dyn FnMut(Progress)) -> Vec<PathBuf> {
    find(root, &|name| name.ends_with(".http") || name.ends_with(".rest"), &mut |folder, found| {
        report(Progress::Searching { folder: relative(root, folder), found });
    })
}

/// Loads the project once, with `file` even if it is somewhere [`find`] does not look.
pub fn load(root: &Path, file: &Path) -> Project {
    let mut files = request_files(root, &mut |_| {});
    if !files.iter().any(|found| found == file) {
        files.push(file.to_path_buf());
    }
    read(root, &files, &mut |_| {})
}

fn read(root: &Path, files: &[PathBuf], report: &mut dyn FnMut(Progress)) -> Project {
    let mut project = Project { files: files.len(), ..Project::default() };
    for (index, path) in files.iter().enumerate() {
        let name = relative(root, path);
        report(Progress::Reading { file: name.clone(), at: index + 1, files: files.len() });
        let Ok(bytes) = fs::read(path) else { continue };
        let file = http::parse(&name, &String::from_utf8_lossy(&bytes));
        project.requests.extend(file.requests);
        project.variables.insert(name, file.variables);
    }
    match fs::read_to_string(root.join(env::FILE)) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let found = find(root, &|name| env::JETBRAINS.contains(&name), &mut |folder, _| {
                report(Progress::Environments { folder: relative(root, folder) });
            });
            if !found.is_empty() {
                project.problem = Some("To use the values in http-client.env.json, run: httpick init".into());
            }
        }
        read => {
            match read.map_err(|error| error.to_string()).and_then(|text| Environments::parse(&text)) {
                Ok(environments) => project.environments = environments,
                Err(error) => {
                    project.problem = Some(format!("{}: {error}", env::FILE));
                    project.unreadable = true;
                }
            }
            if !project.unreadable && env::is_exposed(root) {
                project.problem = Some(format!("Git does not ignore {}. Run: httpick init", env::FILE));
            }
        }
    }
    project
}

/// Each file with its modification time and size. The path is part of it, because renaming a file keeps both.
type Stamp = Vec<(PathBuf, Option<(SystemTime, u64)>)>;

fn stamp(root: &Path, files: &[PathBuf]) -> Stamp {
    let own = [root.join(env::FILE), root.join(".gitignore")];
    let paths = files.iter().chain(&own);
    let state = |path: &PathBuf| fs::metadata(path).ok().and_then(|data| Some((data.modified().ok()?, data.len())));
    paths.map(|path| (path.clone(), state(path))).collect()
}

/// Reads the project after a change that led to the stamp `now`. Saving empties a file before it fills it, so this
/// reads again until nothing changed meanwhile. Otherwise requests would seem to be gone, and lose their responses.
fn read_settled(root: &Path, files: &[PathBuf], mut now: Stamp) -> (Project, Stamp) {
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let project = read(root, files, &mut |_| {});
        let after = stamp(root, files);
        if after == now {
            return (project, now);
        }
        now = after;
    }
}

/// Loads the project, telling the UI about its [`Progress`], then sends a new [`Project`] whenever a file changes, appears, or goes away.
//
// ponytail: polls. Checking known files costs next to nothing, and Linux would need a watch per folder otherwise.
// Use the `notify` crate if walking a huge repository for new files gets too slow.
pub fn start(root: PathBuf, proxy: AppProxy) {
    std::thread::spawn(move || {
        let mut reported: Option<Instant> = None;
        let mut report = |progress| {
            // Nobody can read faster than this, and the UI's queue has a limit.
            if reported.is_none_or(|at| at.elapsed() >= Duration::from_millis(50)) {
                reported = Some(Instant::now());
                let _ = proxy.send(progress);
            }
        };
        let mut files = request_files(&root, &mut report);
        // Taken before reading, so that the first check notices what changes meanwhile.
        let mut last = stamp(&root, &files);
        let project = read(&root, &files, &mut report);
        if proxy.send(project).is_err() {
            return;
        }
        let mut next_walk = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let mut now = stamp(&root, &files);
            // Editors replace a file by deleting it first, so walk again before believing that it is gone.
            let gone = now.iter().take(files.len()).any(|(_, state)| state.is_none());
            if gone || Instant::now() >= next_walk {
                let started = Instant::now();
                let found = request_files(&root, &mut |_| {});
                next_walk = Instant::now() + (started.elapsed() * 20).max(Duration::from_secs(2));
                if found != files {
                    if gone {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    files = request_files(&root, &mut |_| {});
                    now = stamp(&root, &files);
                }
            }
            if now != last {
                let project;
                (project, last) = read_settled(&root, &files, now);
                if proxy.send(project).is_err() {
                    return;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_dot_folders_and_reports_progress() {
        let folder = std::env::temp_dir().join(format!("httpick-watch-{}", std::process::id()));
        // The project itself may be in a dot folder.
        let root = folder.join(".project");
        for path in ["api/a.http", ".hidden/b.http", "api/.hidden/deep/c.rest", "vendor/d.http"] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "GET http://x/\n").unwrap();
        }
        let mut reports = Vec::new();
        let files = request_files(&root, &mut |progress| reports.push(progress));
        let project = read(&root, &files, &mut |progress| reports.push(progress));
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(files, [root.join("api/a.http")]);
        assert_eq!(project.requests.len(), 1);
        let searching = |folder: &str| Progress::Searching { folder: folder.into(), found: 0 };
        let environments = |folder: &str| Progress::Environments { folder: folder.into() };
        let reading = Progress::Reading { file: "api/a.http".into(), at: 1, files: 1 };
        assert_eq!(reports, [searching(""), searching("api"), reading, environments(""), environments("api")]);
    }

    #[test]
    fn reports_an_environment_file_that_cannot_be_read() {
        let root = std::env::temp_dir().join(format!("httpick-encoding-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        // Latin-1, not UTF-8.
        fs::write(root.join(env::FILE), b"# \xfcber\nprod:\n  confirm: true\n").unwrap();
        let project = read(&root, &[], &mut |_| {});
        fs::remove_dir_all(&root).unwrap();
        assert!(project.unreadable);
        assert!(project.problem.is_some_and(|problem| problem.starts_with("httpick.env.yaml: ")));
    }

    #[test]
    fn never_reads_a_half_written_file() {
        let root = std::env::temp_dir().join(format!("httpick-settle-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let files = [root.join("a.http")];
        // Saving empties a file before it fills it.
        fs::write(&files[0], "").unwrap();
        let now = stamp(&root, &files);
        let project = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(10));
                fs::write(&files[0], "GET http://x/\n").unwrap();
            });
            read_settled(&root, &files, now).0
        });
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(project.requests.len(), 1);
    }

    #[test]
    fn notices_a_renamed_file() {
        let root = std::env::temp_dir().join(format!("httpick-rename-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let (old, new) = (root.join("a.http"), root.join("b.http"));
        fs::write(&old, "GET http://example.com/\n").unwrap();
        let before = stamp(&root, std::slice::from_ref(&old));
        // Renaming keeps the size and modification time.
        fs::rename(&old, &new).unwrap();
        let after = stamp(&root, &[new]);
        fs::remove_dir_all(&root).unwrap();
        assert!(before != after);
    }
}
