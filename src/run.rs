//! `httpick run`: sends one request without the interface, for scripts and CI.

use crate::env::{FILE, Found, Source, Store};
use crate::http::{self, Request};
use crate::send::{self, Jar, Response};
use crate::watch::{self, Project};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Default, PartialEq)]
pub struct Options {
    file: String,
    name: Option<String>,
    environment: Option<String>,
    variables: Vec<(String, String)>,
    /// Send even where the environment has `confirm: true`.
    yes: bool,
}

impl Options {
    /// Reads what comes after `httpick run`.
    pub fn parse(arguments: &[String]) -> Result<Self, String> {
        let mut options = Self::default();
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let mut value = || arguments.next().cloned().ok_or(format!("{argument} needs a value"));
            match argument.as_str() {
                "--name" => options.name = Some(value()?),
                "--env" => options.environment = Some(value()?),
                "--yes" => options.yes = true,
                "--var" => {
                    let variable = value()?;
                    let (name, value) = variable.split_once('=').ok_or("--var needs name=value")?;
                    options.variables.push((name.into(), value.into()));
                }
                other if other.starts_with('-') => {
                    return Err(format!("unknown option {other}. Try httpick --help"));
                }
                file if options.file.is_empty() => options.file = file.into(),
                _ => return Err("expected one file. Try httpick --help".into()),
            }
        }
        if options.file.is_empty() {
            return Err("run needs a file. Try httpick --help".into());
        }
        Ok(options)
    }
}

struct Runner {
    root: PathBuf,
    project: Project,
    store: Store,
    variables: Vec<(String, String)>,
    yes: bool,
    /// By position in the project's requests.
    responses: HashMap<usize, Response>,
    jar: Jar,
}

/// Sends the request, writes the body of the response to `out`, and says on standard error how it went. Returns
/// whether the server took it, so any status below 400.
pub fn run(options: Options, out: &mut dyn Write) -> Result<bool, String> {
    let path = Path::new(&options.file).canonicalize().map_err(|error| format!("{}: {error}", options.file))?;
    if !path.is_file() {
        return Err(format!("{} is not a file", options.file));
    }
    let root = root(&std::env::current_dir().map_err(|error| error.to_string())?, &path);
    let store = Store::open(&root)?;
    run_in(root, &path, store, options, out)
}

fn run_in(root: PathBuf, path: &Path, mut store: Store, options: Options, out: &mut dyn Write) -> Result<bool, String> {
    let project = watch::load(&root, path);
    if let Some(problem) = &project.problem {
        if project.unreadable {
            // It may hold a `confirm: true` that nobody would know about.
            return Err(problem.clone());
        }
        eprintln!("httpick: {problem}");
    }
    let names = &project.environments.names;
    match options.environment {
        Some(name) if !names.is_empty() && !names.contains(&name) => {
            return Err(format!("{FILE} has no environment {name}, only {}", names.join(", ")));
        }
        Some(name) => store.environment = name,
        None if names.contains(&store.environment) => {}
        None => store.environment = names.first().map_or("default", String::as_str).into(),
    }
    let file = watch::relative(&root, path);
    let index = choose(&project.requests, &file, options.name.as_deref())?;
    let (variables, yes) = (options.variables, options.yes);
    let mut runner = Runner { root, project, store, variables, yes, responses: HashMap::new(), jar: Jar::default() };
    runner.send(index, &mut Vec::new())?;
    let response = &runner.responses[&index];
    out.write_all(&response.body).and_then(|()| out.flush()).map_err(|error| error.to_string())?;
    Ok(response.status < 400)
}

/// The folder httpick was started in, or the file's own folder if it is somewhere else. Never one further up: that
/// could be a home folder with a `.git`, and all of it would be searched.
fn root(current: &Path, file: &Path) -> PathBuf {
    if file.starts_with(current) { current } else { file.parent().unwrap_or(current) }.to_path_buf()
}

fn choose(requests: &[Request], file: &str, name: Option<&str>) -> Result<usize, String> {
    let in_file = || requests.iter().enumerate().filter(|(_, request)| request.file == file);
    let matching: Vec<usize> =
        in_file().filter(|(_, request)| name.is_none_or(|name| request.title() == name)).map(|(at, _)| at).collect();
    match matching[..] {
        [index] => Ok(index),
        [] if in_file().next().is_none() => Err(format!("{file} has no requests")),
        _ => {
            let titles: Vec<String> = in_file().map(|(_, request)| format!("  {}", request.title())).collect();
            let problem = match name {
                Some(name) if matching.is_empty() => format!("{file} has no request named {name}"),
                Some(name) => format!("{file} has several requests named {name}"),
                None => format!("{file} has several requests. Pick one with --name"),
            };
            Err(format!("{problem}:\n{}", titles.join("\n")))
        }
    }
}

impl Runner {
    fn find(&self, request: &Request, name: &str) -> Option<Found> {
        let given = self.variables.iter().rev().find(|(key, _)| key == name);
        if let Some((_, value)) = given {
            let source = Source::Changed;
            return Some(Found { value: value.clone(), scope: String::new(), source });
        }
        if let Some((from, what)) = http::reference(name) {
            let index = http::named(self.project.requests.iter(), &request.file, from)?;
            let value = self.responses.get(&index)?.pick(what)?;
            return Some(Found { value, scope: String::new(), source: Source::Response });
        }
        let in_file = self.project.variables.get(&request.file).map_or(&[][..], Vec::as_slice);
        self.store.find(&self.project.environments, in_file, &request.file, name)
    }

    /// Sends a request, and before it those whose responses it needs. `waiting` holds the ones that led here.
    fn send(&mut self, index: usize, waiting: &mut Vec<usize>) -> Result<(), String> {
        let request = self.project.requests[index].clone();
        let title = request.title().to_owned();
        let environment = &self.store.environment;
        if !self.yes && !request.only_reads() && self.project.environments.asks_first(environment) {
            return Err(format!("{title} is a {} and {environment} wants a confirmation. Add --yes", request.method));
        }
        waiting.push(index);
        // Look again after each response: its values can bring in variables that were out of sight.
        loop {
            let names = send::variables(&request, &|name| self.find(&request, name));
            let missing: Vec<&String> = names.iter().filter(|name| self.find(&request, name).is_none()).collect();
            if let Some(name) = missing.iter().find(|name| http::reference(name).is_none()) {
                return Err(format!(
                    "{title} needs {name}, which is not set in {}. Use --var {name}=…",
                    self.store.environment
                ));
            }
            let Some((name, (from, what))) = missing.first().and_then(|name| Some((name, http::reference(name)?)))
            else {
                break;
            };
            let first = http::named(self.project.requests.iter(), &request.file, from).ok_or(format!(
                "{{{{{name}}}}} needs one request named {from} in {}, or a single one in the project",
                request.file
            ))?;
            if waiting.contains(&first) {
                return Err(format!("{title} needs the response to {from}, and the other way round"));
            }
            if let Some(response) = self.responses.get(&first) {
                return Err(format!("{from} answered {}, but its response has no {what}", response.status));
            }
            self.send(first, waiting)?;
        }
        waiting.pop();
        let path = self.root.join(&request.file);
        let find = |name: &str| self.find(&request, name).map(|found| found.value).or_else(|| send::dynamic(name));
        let prepared = send::prepare(&request, path.parent().unwrap_or(&self.root), &find)?;
        // Before sending: without a time limit it may never come back.
        if let Some(problem) = &request.timeout_problem {
            eprintln!("httpick: {title}: {problem}");
        }
        let response = interruptible(|cancel| send::send(&prepared, &self.jar, cancel))
            .map_err(|message| format!("{title}: {message}"))?;
        eprintln!("{title}: {} {}, {:.0} ms", response.status, response.reason, response.total());
        self.responses.insert(index, response);
        Ok(())
    }
}

/// Lets Ctrl+C cancel what runs, so that it can remove its temporary folder, and only then ends the process.
fn interruptible<T>(work: impl FnOnce(&AtomicBool) -> T) -> T {
    // The standard library has no signals, and these two calls of the C library are no reason for a crate.
    unsafe extern "C" {
        fn signal(signal: i32, handler: usize) -> usize;
        safe fn raise(signal: i32) -> i32;
    }
    const SIGINT: i32 = 2;
    const IGNORE: usize = 1;
    static INTERRUPTED: AtomicBool = AtomicBool::new(false);
    extern "C" fn interrupt(_: i32) {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }
    // SAFETY: storing to an atomic is all the handler does, which is safe at any moment.
    let before = unsafe { signal(SIGINT, interrupt as *const () as usize) };
    if before == IGNORE {
        // SAFETY: as below. Whoever started httpick wants it to carry on, as for a background job.
        unsafe { signal(SIGINT, before) };
    }
    let result = work(&INTERRUPTED);
    // SAFETY: puts back what `signal` returned above.
    unsafe { signal(SIGINT, before) };
    if INTERRUPTED.load(Ordering::Relaxed) {
        raise(SIGINT);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn reads_options() {
        let parse = |text: &str| Options::parse(&text.split(' ').map(str::to_owned).collect::<Vec<_>>());
        let options = parse("a.http --name x --env stage --var a=1=2").unwrap();
        assert_eq!((options.file.as_str(), options.name.as_deref()), ("a.http", Some("x")));
        assert_eq!(options.variables, [("a".into(), "1=2".into())]);
        for wrong in ["--name x", "a b", "a --nope", "a --name", "a --var x"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn never_looks_further_up() {
        let root = |current: &str, file: &str| root(Path::new(current), Path::new(file));
        assert_eq!(root("/home/project", "/home/project/api/a.http"), Path::new("/home/project"));
        assert_eq!(root("/home/project/api", "/home/project/api/a.http"), Path::new("/home/project/api"));
        assert_eq!(root("/home/project", "/home/other/api/a.http"), Path::new("/home/other/api"));
    }

    #[test]
    fn sends_what_is_needed() {
        let host = send::tests::echo_server();
        let folder = std::env::temp_dir().join(format!("httpick-run-{}", std::process::id()));
        // A dot folder is skipped when looking for files, but not when it is asked for.
        fs::create_dir_all(folder.join(".api")).unwrap();
        fs::write(
            folder.join(FILE),
            format!("local:\n  domain: {host}\nstage:\nlive:\n  confirm: true\n  domain: {host}\n"),
        )
        .unwrap();
        let path = folder.join(".api/x.http");
        let text = "### login\nGET {{domain}}/json\n\n### show\nGET {{domain}}/me?{{login.response.body.$.name}}\n\n\
            ### gone\nGET {{domain}}/missing\n\n### a\nGET {{b.response.body}}\n\n### b\nGET {{a.response.body}}\n\n\
            ### nope\nGET {{login.response.body.$.nope}}\n\n\
            ### change\nPOST {{domain}}/new\n";
        fs::write(&path, text).unwrap();
        let run = |arguments: &str| {
            let arguments: Vec<String> = format!("x {arguments}").split_whitespace().map(str::to_owned).collect();
            let store = Store::open_in(folder.join("state")).unwrap();
            let mut out = Vec::new();
            let result = run_in(folder.clone(), &path, store, Options::parse(&arguments)?, &mut out);
            result.map(|fine| (fine, String::from_utf8(out).unwrap()))
        };
        let (fine, body) = run("--name show").unwrap();
        assert!(fine && body.starts_with("GET /me?Star "), "{body}");
        assert!(!run("--name gone").unwrap().0);
        let (_, body) = run(&format!("--name show --env stage --var domain={host}")).unwrap();
        assert!(body.starts_with("GET /me?Star "), "{body}");

        assert!(run("--name change --env live --yes").unwrap().0 && run("--name login --env live").unwrap().0);

        for (arguments, message) in [
            ("--name change --env live", "Add --yes"),
            ("", "Pick one with --name:\n  login\n  show"),
            ("--name other", "no request named other"),
            ("--name show --env prod", "no environment prod, only local, stage, live"),
            ("--name login --env stage", "login needs domain, which is not set in stage"),
            ("--name a", "the other way round"),
            ("--name nope", "login answered 200, but its response has no body.$.nope"),
        ] {
            let error = run(arguments).unwrap_err();
            assert!(error.contains(message), "{error}");
        }
        fs::write(folder.join(FILE), "live: [").unwrap();
        assert!(run("--name change --env live").unwrap_err().starts_with(FILE));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn interrupting_leaves_no_folder() {
        // The signal ends a whole process, so the run is this test again, in one of its own.
        if let Some(folder) = std::env::var_os("HTTPICK_INTERRUPT") {
            let folder = PathBuf::from(folder);
            let store = Store::open_in(folder.join("state")).unwrap();
            let options = Options { file: "x".into(), ..Options::default() };
            let _ = run_in(folder.clone(), &folder.join("x.http"), store, options, &mut Vec::new());
            return;
        }
        let folder = std::env::temp_dir().join(format!("httpick-interrupt-{}", std::process::id()));
        let temporary = folder.join("tmp");
        fs::create_dir_all(&temporary).unwrap();
        fs::write(folder.join("x.http"), format!("POST {}/slow\n\nbody\n", send::tests::echo_server())).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "run::tests::interrupting_leaves_no_folder"])
            .env("HTTPICK_INTERRUPT", &folder)
            .env("TMPDIR", &temporary)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let left = || fs::read_dir(&temporary).unwrap().flatten().map(|entry| entry.path()).collect::<Vec<_>>();
        let started = Instant::now();
        while !left().iter().any(|path| path.join("request").exists()) {
            assert!(started.elapsed() < Duration::from_secs(10), "no request on its way");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(Command::new("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
        // It still ends the way an interrupted program does, so that a script around it stops too.
        assert_eq!(child.wait().unwrap().signal(), Some(2));
        assert_eq!(left(), Vec::<PathBuf>::new());
        fs::remove_dir_all(folder).unwrap();
    }
}
