//! Environments and variables.
//!
//! `httpick.env.yaml` in the project holds the environments. Values changed inside httpick go to the user's state
//! folder instead, in the same format, so the project never changes.

use saphyr_parser::{Event, Parser, ScalarStyle};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const FILE: &str = "httpick.env.yaml";
pub const EXAMPLE: &str = "httpick.env.yaml.example";
/// What `init` takes over. In this order, values in the private file win.
pub const JETBRAINS: [&str; 2] = ["http-client.env.json", "http-client.private.env.json"];
/// Values under this name apply to every environment.
const SHARED: &str = "shared";
/// `confirm: true` in an environment has httpick ask before it sends anything that could change something there.
const CONFIRM: &str = "confirm";

/// Environment, then scope, then name. A scope is a folder or a file relative to the project, or `""` for all of it.
type Values = BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>>;

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Environments {
    /// In the order of the file, without `shared`.
    pub names: Vec<String>,
    values: Values,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    /// Changed inside httpick.
    Changed,
    /// An `@name = value` line in the `.http` file.
    Request,
    Environment,
    /// Taken from the response to another request.
    Response,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Found {
    pub value: String,
    pub scope: String,
    pub source: Source,
}

enum Node {
    Scalar(String),
    /// A key without a value: the variable is known but not set.
    Missing,
    Map(Vec<(String, Node, usize)>),
    List,
}

fn node<'a>(events: &mut impl Iterator<Item = Result<(Event<'a>, usize), String>>) -> Result<Node, String> {
    loop {
        let (event, _) = events.next().unwrap_or(Err("the file ends too early".into()))?;
        return Ok(match event {
            Event::Scalar(value, style, ..) => {
                let missing = style == ScalarStyle::Plain && matches!(value.as_ref(), "" | "~" | "null");
                if missing { Node::Missing } else { Node::Scalar(value.into_owned()) }
            }
            Event::MappingStart(..) => {
                let mut entries = Vec::new();
                loop {
                    let (key, line) = events.next().unwrap_or(Err("the file ends too early".into()))?;
                    let name = match key {
                        Event::MappingEnd => break Node::Map(entries),
                        Event::Scalar(name, ..) => name.into_owned(),
                        _ => {
                            return Err(format!(
                                "line {line}: a name cannot be a list or a map. Quote values with {{{{…}}}}"
                            ));
                        }
                    };
                    entries.push((name, node(events)?, line));
                }
            }
            Event::SequenceStart(..) => {
                let mut depth = 1;
                while depth > 0 {
                    match events.next().unwrap_or(Err("the file ends too early".into()))?.0 {
                        Event::SequenceStart(..) => depth += 1,
                        Event::SequenceEnd => depth -= 1,
                        _ => {}
                    }
                }
                Node::List
            }
            Event::StreamEnd | Event::DocumentEnd => Node::Missing,
            Event::Alias(_) => return Err("anchors and aliases are not supported".into()),
            _ => continue,
        });
    }
}

fn parse_node(text: &str) -> Result<Node, String> {
    let mut events = Parser::new_from_str(text).map(|event| match event {
        Ok((event, span)) => Ok((event, span.start.line())),
        Err(error) => Err(error.to_string()),
    });
    node(&mut events)
}

impl Environments {
    pub fn parse(text: &str) -> Result<Self, String> {
        let entries = match parse_node(text)? {
            Node::Map(entries) => entries,
            Node::Missing => return Ok(Self::default()),
            _ => return Err("expected environments, such as `local:`, with variables below".into()),
        };
        let mut result = Self::default();
        for (environment, node, line) in entries {
            if environment != SHARED {
                result.names.push(environment.clone());
            }
            let variables = match node {
                Node::Map(variables) => variables,
                Node::Missing => continue,
                _ => return Err(format!("line {line}: `{environment}` needs variables below it")),
            };
            let scopes = result.values.entry(environment).or_default();
            for (name, node, line) in variables {
                match node {
                    Node::Scalar(value) => drop(scopes.entry(String::new()).or_default().insert(name, value)),
                    Node::Missing => {}
                    Node::Map(scoped) => {
                        let scope = scopes.entry(name.trim_matches('/').to_owned()).or_default();
                        for (name, node, line) in scoped {
                            match node {
                                Node::Scalar(value) => drop(scope.insert(name, value)),
                                Node::Missing => {}
                                _ => return Err(format!("line {line}: `{name}` must be a single value")),
                            }
                        }
                    }
                    Node::List => return Err(format!("line {line}: `{name}` must be a single value")),
                }
            }
        }
        Ok(result)
    }

    fn get(&self, environment: &str, scope: &str, name: &str) -> Option<&String> {
        self.values.get(environment)?.get(scope)?.get(name)
    }

    pub fn asks_first(&self, environment: &str) -> bool {
        self.get(environment, "", CONFIRM).or_else(|| self.get(SHARED, "", CONFIRM)).is_some_and(|value| is_yes(value))
    }

    fn write(&self, heading: &str, with_values: bool) -> String {
        let mut text = heading.to_owned();
        let shared = self.values.contains_key(SHARED).then_some(SHARED);
        for environment in shared.into_iter().chain(self.names.iter().map(String::as_str)) {
            text += &format!("\n{}:\n", key(environment));
            for (scope, variables) in self.values.get(environment).into_iter().flatten() {
                let indent = if scope.is_empty() { "  " } else { "    " };
                if !scope.is_empty() {
                    text += &format!("  {}:\n", key(scope));
                }
                for (name, value) in variables {
                    // Whoever copies the example must get the question too.
                    let value = match name == CONFIRM && scope.is_empty() && is_yes(value) {
                        true => " true".into(),
                        false if with_values => format!(" {}", quoted(value)),
                        false => String::new(),
                    };
                    text += &format!("{indent}{}:{value}\n", key(name));
                }
            }
        }
        text
    }
}

/// Everything that YAML versions take for true, so that a `Yes` does not quietly turn the question off.
fn is_yes(value: &str) -> bool {
    ["true", "yes", "on", "y", "1"].contains(&value.trim().to_lowercase().as_str())
}

fn key(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c))
        && !["null", "true", "false", "yes", "no", "on", "off", "y", "n"].contains(&name.to_lowercase().as_str());
    if plain { name.into() } else { quoted(name) }
}

fn quoted(value: &str) -> String {
    let mut text = String::from("\"");
    for c in value.chars() {
        match c {
            '"' | '\\' => text.extend(['\\', c]),
            '\n' => text += "\\n",
            '\t' => text += "\\t",
            c if c.is_control() => text += &format!("\\u{:04x}", c as u32),
            c => text.push(c),
        }
    }
    text + "\""
}

/// The values changed inside httpick and the chosen environment, kept outside the project.
#[derive(Default)]
pub struct Store {
    folder: PathBuf,
    changed: Environments,
    pub environment: String,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|path| path.is_absolute());
        // The path itself names the folder, so two projects never share values and it is clear whose they are.
        let project = root.to_string_lossy().trim_matches('/').replace('%', "%25").replace('/', "%2F");
        Self::open_in(state.unwrap_or(home.join(".local/state")).join("httpick").join(project))
    }

    pub fn open_in(folder: PathBuf) -> Result<Self, String> {
        let environment = fs::read_to_string(folder.join("environment")).unwrap_or_default().trim().to_owned();
        let path = folder.join("values.yaml");
        let changed = match fs::read_to_string(&path) {
            Ok(text) => Environments::parse(&text).map_err(|error| format!("{}: {error}", path.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Environments::default(),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        Ok(Self { folder, changed, environment })
    }

    /// Changes a value for the current environment, or with `None` goes back to the project's.
    pub fn set(&mut self, scope: &str, name: &str, value: Option<String>) {
        let environment = self.environment.clone();
        if !self.changed.names.contains(&environment) {
            self.changed.names.push(environment.clone());
        }
        let variables = self.changed.values.entry(environment).or_default().entry(scope.into()).or_default();
        match value {
            Some(value) => drop(variables.insert(name.into(), value)),
            None => drop(variables.remove(name)),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.folder)?;
        write_private(&self.folder.join("environment"), &self.environment)?;
        let heading = "# Values changed inside httpick.\n";
        write_private(&self.folder.join("values.yaml"), &self.changed.write(heading, true))
    }

    /// Looks a variable up for a request's file: from the file itself up through its folders, and in each of those
    /// a changed value first. `in_file` holds the file's own `@name = value` lines.
    pub fn find(&self, project: &Environments, in_file: &[(String, String)], file: &str, name: &str) -> Option<Found> {
        self.search(project, in_file, file, name, true)
    }

    /// The value without changes made inside httpick.
    pub fn original(
        &self,
        project: &Environments,
        in_file: &[(String, String)],
        file: &str,
        name: &str,
    ) -> Option<Found> {
        self.search(project, in_file, file, name, false)
    }

    fn search(
        &self,
        project: &Environments,
        in_file: &[(String, String)],
        file: &str,
        name: &str,
        changed: bool,
    ) -> Option<Found> {
        let environment = self.environment.as_str();
        let mut scope = file;
        loop {
            let found = |value: &String, source| Found { value: value.clone(), scope: scope.into(), source };
            if let Some(value) = self.changed.get(environment, scope, name).filter(|_| changed) {
                return Some(found(value, Source::Changed));
            }
            if scope == file
                && let Some((_, value)) = in_file.iter().rev().find(|(key, _)| key == name)
            {
                return Some(found(value, Source::Request));
            }
            if let Some(value) = project.get(environment, scope, name).or_else(|| project.get(SHARED, scope, name)) {
                return Some(found(value, Source::Environment));
            }
            if scope.is_empty() {
                return None;
            }
            scope = scope.rsplit_once('/').map_or("", |(folder, _)| folder);
        }
    }
}

/// Writes a file only the user can read, replacing it in one step.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let temporary = path.with_extension(format!("tmp{}", std::process::id()));
    let mut file = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temporary)?;
    file.write_all(text.as_bytes())?;
    fs::rename(temporary, path)
}

/// Whether Git would commit the environment file. `false` outside a repository.
pub fn is_exposed(root: &Path) -> bool {
    root.join(FILE).exists() && ignored(root) == Some(false)
}

fn ignored(root: &Path) -> Option<bool> {
    let status = Command::new("git")
        .args(["check-ignore", "-q", FILE])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    match status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

const HEADING: &str = "\
# Environments for httpick. Git must ignore this file: it holds real credentials.
#
#   shared:            values for every environment
#   local:             an environment
#     confirm: true    ask before sending anything but GET, HEAD, and OPTIONS
#     domain: \"…\"      a variable, used as {{domain}}
#     folder/name:     values for requests in one folder
#       token: \"…\"
";

const EXAMPLE_HEADING: &str = "\
# Copy this file to httpick.env.yaml and fill in the values. Keep real values out of this one: it is committed.
#
#   shared:            values for every environment
#   local:             an environment
#     confirm: true    ask before sending anything but GET, HEAD, and OPTIONS
#     domain:          a variable, used as {{domain}}
#     folder/name:     values for requests in one folder
#       token:
";

/// `httpick init`: creates the environment file and its example, taking over JetBrains environment files, and has
/// Git ignore the former. Existing files stay as they are. Returns what it did.
pub fn init(root: &Path, files: &[PathBuf]) -> Result<Vec<String>, String> {
    let mut done = Vec::new();
    let path = root.join(FILE);
    let failed = |path: &Path, error: io::Error| format!("{}: {error}", path.display());

    // Before the file exists, so there is no moment in which Git could pick it up.
    if ignored(root) == Some(false) {
        let gitignore = root.join(".gitignore");
        let mut text = match fs::read_to_string(&gitignore) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(failed(&gitignore, error)),
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text += &format!("{FILE}\n");
        fs::write(&gitignore, text).map_err(|error| failed(&gitignore, error))?;
        done.push(format!("Added {FILE} to .gitignore"));
        if ignored(root) == Some(false) {
            done.push(format!("Warning: Git still tracks {FILE}. Run: git rm --cached {FILE}"));
        }
    }

    let environments = if path.exists() {
        done.push(format!("Kept the existing {FILE}"));
        let text = fs::read_to_string(&path).map_err(|error| failed(&path, error))?;
        Environments::parse(&text).map_err(|error| format!("{FILE}: {error}"))?
    } else {
        let mut environments = Environments::default();
        for file in files {
            let folder = file.parent().and_then(|folder| folder.strip_prefix(root).ok()).unwrap_or(Path::new(""));
            let shown = file.strip_prefix(root).unwrap_or(file).display();
            let text = fs::read_to_string(file).map_err(|error| failed(file, error))?;
            match import(&mut environments, &folder.to_string_lossy(), &text) {
                Ok(count) => done.push(format!("Took over {count} values from {shown}")),
                Err(error) => done.push(format!("Skipped {shown}: {error}")),
            }
        }
        if environments.names.is_empty() {
            environments.names.push("local".into());
            let example = [(String::new(), [("domain".to_owned(), "http://localhost:8000".to_owned())].into())];
            environments.values.insert("local".into(), example.into());
        }
        write_private(&path, &environments.write(HEADING, true)).map_err(|error| failed(&path, error))?;
        done.push(format!("Created {FILE}"));
        environments
    };

    let example = root.join(EXAMPLE);
    if example.exists() {
        done.push(format!("Kept the existing {EXAMPLE}"));
    } else {
        fs::write(&example, environments.write(EXAMPLE_HEADING, false)).map_err(|error| failed(&example, error))?;
        done.push(format!("Created {EXAMPLE} without any values"));
    }
    Ok(done)
}

/// Adds a JetBrains `http-client.env.json`. YAML reads JSON, and unlike a JSON parser it takes the trailing commas
/// these files tend to have.
fn import(environments: &mut Environments, folder: &str, text: &str) -> Result<usize, String> {
    let Node::Map(entries) = parse_node(text)? else { return Err("it has no environments".into()) };
    let mut count = 0;
    for (environment, node, _) in entries {
        let environment = if environment == "$shared" { SHARED.to_owned() } else { environment };
        if environment != SHARED && !environments.names.contains(&environment) {
            environments.names.push(environment.clone());
        }
        let Node::Map(variables) = node else { continue };
        let scope = environments.values.entry(environment).or_default().entry(folder.into()).or_default();
        for (name, node, _) in variables {
            // Settings such as `SSLConfiguration` are maps, not variables.
            if let Node::Scalar(value) = node {
                scope.insert(name, value);
                count += 1;
            }
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "
shared:
  zip: 007
local:
  domain: http://localhost
  empty: \"\"
  unset:
  providers/a:
    user: nested
stage:
  domain: https://stage
";

    #[test]
    fn finds_the_nearest_value() {
        let project = Environments::parse(TEXT).unwrap();
        assert_eq!(project.names, ["local", "stage"]);
        let mut store = Store { environment: "local".into(), ..Store::default() };
        let get = |store: &Store, file: &str, name: &str| {
            store.find(&project, &[("own".into(), "1".into())], file, name).map(|found| (found.value, found.source))
        };
        use Source::*;
        assert_eq!(get(&store, "x.http", "zip"), Some(("007".into(), Environment)));
        assert_eq!(get(&store, "x.http", "empty"), Some((String::new(), Environment)));
        assert_eq!(get(&store, "x.http", "unset"), None);
        assert_eq!(get(&store, "x.http", "own"), Some(("1".into(), Request)));
        assert_eq!(get(&store, "x.http", "user"), None);
        assert_eq!(get(&store, "providers/a/b/x.http", "user"), Some(("nested".into(), Environment)));

        store.set("providers/a", "user", Some("mine".into()));
        assert_eq!(get(&store, "providers/a/x.http", "user"), Some(("mine".into(), Changed)));
        assert_eq!(store.original(&project, &[], "providers/a/x.http", "user").unwrap().value, "nested");
        store.set("providers/a", "user", None);
        assert_eq!(get(&store, "providers/a/x.http", "user"), Some(("nested".into(), Environment)));
        store.environment = "stage".into();
        assert_eq!(get(&store, "providers/a/x.http", "user"), None);
    }

    #[test]
    fn asks_first_where_told_to() {
        let project =
            Environments::parse("shared:\n  confirm: Yes\nlocal:\n  confirm: false\nprod:\n  a: 1\n").unwrap();
        assert!(!project.asks_first("local") && project.asks_first("prod"));
        assert!(!Environments::parse(TEXT).unwrap().asks_first("stage"));
        let example = project.write("", false);
        assert!(example.contains("shared:\n  confirm: true\n") && example.contains("a:\n"), "{example}");
    }

    #[test]
    fn reports_bad_files() {
        for text in ["- a", "local: 1", "local:\n  a: [1]", "local:\n  a:\n    b:\n      c: 1", "a: [1\nb: 2"] {
            assert!(Environments::parse(text).is_err(), "{text}");
        }
        assert_eq!(Environments::parse("# nothing\n"), Ok(Environments::default()));
    }

    #[test]
    fn saves_and_reads_back() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("httpick-store-{}", std::process::id()));
        let mut store = Store::open_in(folder.clone()).unwrap();
        store.environment = "my env".into();
        let awkward = "a \"q\" \\ : # {{x}}\n\tü\u{1}";
        store.set("a/b.http", "true", Some(awkward.into()));
        store.save().unwrap();
        let again = Store::open_in(folder.clone()).unwrap();
        assert_eq!(again.environment, "my env");
        assert_eq!(again.find(&Environments::default(), &[], "a/b.http", "true").unwrap().value, awkward);
        assert_eq!(fs::metadata(folder.join("values.yaml")).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn init_imports_ignores_and_leaves_values_out_of_the_example() {
        let root = std::env::temp_dir().join(format!("httpick-init-{}", std::process::id()));
        fs::create_dir_all(root.join("api")).unwrap();
        Command::new("git").args(["init", "-q"]).current_dir(&root).status().unwrap();
        fs::write(root.join(".gitignore"), "/target").unwrap();
        let json = root.join("api/http-client.env.json");
        fs::write(&json, "{\n\t\"local\": {\n\t\t\"token\": \"top-secret\",\n    \"port\": 80,\n  },\n}").unwrap();
        init(&root, &[json]).unwrap();
        let project = Environments::parse(&fs::read_to_string(root.join(FILE)).unwrap()).unwrap();
        assert_eq!(project.get("local", "api", "token").unwrap(), "top-secret");
        let example = fs::read_to_string(root.join(EXAMPLE)).unwrap();
        assert!(example.contains("token:\n") && !example.contains("top-secret"), "{example}");
        assert_eq!(fs::read_to_string(root.join(".gitignore")).unwrap(), "/target\nhttpick.env.yaml\n");
        assert!(!is_exposed(&root));
        fs::write(root.join(".gitignore"), "").unwrap();
        assert!(is_exposed(&root));
        fs::remove_dir_all(root).unwrap();
    }
}
