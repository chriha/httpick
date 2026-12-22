mod curl;
mod env;
mod http;
mod json;
mod pipe;
mod run;
mod send;
mod theme;
mod ui;
mod viewer;
mod watch;

use opentui::prelude::*;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
Browse, send, and edit the requests in a project's .http files.

Usage:
  httpick [folder]        Open the requests in a folder, or in the current repository
  httpick init [folder]   Create httpick.env.yaml and its example, and have Git ignore the former.
                          Takes over existing http-client.env.json files.
  httpick run <file>      Send one request from a file and print the body of the response. Fails if the status is
                          400 or higher.

Options for run:
  --name <name>           Which request, if the file has several
  --env <environment>     Instead of the one chosen in the interface
  --var <name=value>      Set a variable. Can be used more than once.
  --yes                   Send without asking, where the environment has confirm: true

Options:
  -h, --help              Show this help
  -V, --version           Show the version";

fn main() -> ExitCode {
    match start() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("httpick: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Returns whether what was asked for worked out. Errors are what kept httpick from trying.
fn start() -> Result<bool, String> {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.iter().any(|argument| argument == "-h" || argument == "--help") {
        println!("{HELP}");
        return Ok(true);
    }
    if arguments.iter().any(|argument| argument == "-V" || argument == "--version") {
        println!("httpick {}", env!("CARGO_PKG_VERSION"));
        return Ok(true);
    }
    if arguments.first().is_some_and(|argument| argument == "run") {
        return run::run(run::Options::parse(&arguments[1..])?, &mut std::io::stdout());
    }
    if let Some(unknown) = arguments.iter().find(|argument| argument.starts_with('-')) {
        return Err(format!("unknown option {unknown}. Try httpick --help"));
    }
    let init = arguments.first().is_some_and(|argument| argument == "init");
    if init {
        arguments.remove(0);
    }
    let root = match &arguments[..] {
        [] => watch::repository(&std::env::current_dir().map_err(|error| error.to_string())?),
        [folder] => PathBuf::from(folder).canonicalize().map_err(|error| format!("{folder}: {error}"))?,
        _ => return Err("expected one folder. Try httpick --help".into()),
    };
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    if init {
        let files = watch::find(&root, &|name| env::JETBRAINS.contains(&name), &mut |_, _| {});
        for line in env::init(&root, &files)? {
            println!("{line}");
        }
        return Ok(true);
    }
    open(root).map(|()| true).map_err(|error| error.to_string())
}

fn open(root: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    // Later rules win, and the grammar's own query ends up coloring keys as strings.
    let query = format!("{}\n(pair key: (_) @string.special.key)", tree_sitter_json::HIGHLIGHTS_QUERY);
    opentui::syntax::register("json", opentui::syntax::Grammar::new(tree_sitter_json::LANGUAGE, query))?;
    let store = env::Store::open(&root)?;
    let app = App::new(AppOptions::default().with_themes(theme::DARK, theme::LIGHT).with_title("httpick"))?;
    let _ui = ui::Ui::build(&app, root.clone(), store);
    watch::start(root, app.proxy());
    app.run()?;
    Ok(())
}
