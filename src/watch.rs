//! Finds a project's request files and notices when they change.

use crate::env::{self, Environments};
use crate::http::{self, Request};
use opentui::prelude::AppProxy;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Folders with other people's files in them.
const SKIPPED: [&str; 8] = [".git", "node_modules", "target", "vendor", "dist", "build", ".venv", "__pycache__"];

#[derive(Clone, Default, PartialEq)]
pub struct Project {
    pub requests: Vec<Request>,
    /// The `@name = value` lines of each file.
    pub variables: HashMap<String, Vec<(String, String)>>,
    pub files: usize,
    pub environments: Environments,
    /// Something the user should fix, such as a mistake in the environment file.
    pub problem: Option<String>,
}

/// The repository around `folder`, or `folder` itself outside of one.
pub fn repository(folder: &Path) -> PathBuf {
    folder.ancestors().find(|path| path.join(".git").exists()).unwrap_or(folder).to_path_buf()
}

/// Files under `root` whose name passes, in order of their paths. Follows no links.
pub fn find(root: &Path, wanted: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && !SKIPPED.contains(&name.as_ref()) => folders.push(entry.path()),
                Ok(kind) if kind.is_file() && wanted(&name) => found.push(entry.path()),
                _ => {}
            }
        }
    }
    found.sort();
    found
}

fn request_files(root: &Path) -> Vec<PathBuf> {
    find(root, &|name| name.ends_with(".http") || name.ends_with(".rest"))
}

pub fn load(root: &Path) -> Project {
    read(root, &request_files(root))
}

fn read(root: &Path, files: &[PathBuf]) -> Project {
    let mut project = Project { files: files.len(), ..Project::default() };
    for path in files {
        let Ok(bytes) = fs::read(path) else { continue };
        let name = path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned();
        let file = http::parse(&name, &String::from_utf8_lossy(&bytes));
        project.requests.extend(file.requests);
        project.variables.insert(name, file.variables);
    }
    if let Ok(text) = fs::read_to_string(root.join(env::FILE)) {
        match Environments::parse(&text) {
            Ok(environments) => project.environments = environments,
            Err(error) => project.problem = Some(format!("{}: {error}", env::FILE)),
        }
        if env::is_exposed(root) {
            project.problem = Some(format!("Git does not ignore {}. Run: httpick init", env::FILE));
        }
    } else if !find(root, &|name| env::JETBRAINS.contains(&name)).is_empty() {
        project.problem = Some("To use the values in http-client.env.json, run: httpick init".into());
    }
    project
}

type Stamp = Vec<Option<(SystemTime, u64)>>;

fn stamp(root: &Path, files: &[PathBuf]) -> Stamp {
    let own = [root.join(env::FILE), root.join(".gitignore")];
    let paths = files.iter().chain(&own);
    paths.map(|path| fs::metadata(path).ok().and_then(|data| Some((data.modified().ok()?, data.len())))).collect()
}

/// Sends the UI a new [`Project`] whenever a file changes, appears, or goes away.
//
// ponytail: polls. Checking known files costs next to nothing, and Linux would need a watch per folder otherwise.
// Use the `notify` crate if walking a huge repository for new files gets too slow.
pub fn start(root: PathBuf, proxy: AppProxy) {
    std::thread::spawn(move || {
        let mut files = request_files(&root);
        // Empty, so that the first check also reports what changed since the UI loaded.
        let mut last = Stamp::new();
        let mut next_walk = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let mut now = stamp(&root, &files);
            // Editors replace a file by deleting it first, so walk again before believing that it is gone.
            let gone = now.iter().take(files.len()).any(Option::is_none);
            if gone || Instant::now() >= next_walk {
                let started = Instant::now();
                let found = request_files(&root);
                next_walk = Instant::now() + (started.elapsed() * 20).max(Duration::from_secs(2));
                if found != files {
                    if gone {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    files = request_files(&root);
                    now = stamp(&root, &files);
                }
            }
            if now != last {
                last = now;
                if proxy.send(read(&root, &files)).is_err() {
                    return;
                }
            }
        }
    });
}
