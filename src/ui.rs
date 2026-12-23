//! The whole interface: requests on the left; the selected request, its response, or the editor on the right.

use crate::curl;
use crate::env::{Environments, Found, Source, Store};
use crate::http::{self, Request};
use crate::pipe;
use crate::secret::{self, Secret};
use crate::send::{self, Filled, Jar, PHASES, Response};
use crate::theme::{method_color, status_color};
use crate::viewer::{Outcome, Viewer};
use crate::watch::{Progress, Project};
use opentui::input::KeyEventKind;
use opentui::prelude::*;
use opentui::syntax::{SyntaxTheme, highlight};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SIDEBAR_WIDTH: u32 = 44;
/// Below this many columns only one pane shows at a time.
const NARROW: u16 = 90;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Responses kept for each request. Only in memory: they can hold secrets.
const KEPT: usize = 10;
/// Request bodies past this size show without syntax colors.
const HIGHLIGHT_BYTES: usize = 50_000;

const KEYS: &[(&str, &str)] = &[
    ("enter", "Send the selected request"),
    ("s", "Set variables for this request"),
    ("C", "Forget the cookies of this environment"),
    ("E", "Switch environment"),
    ("i", "Edit in Vim, at the cursor"),
    ("tab", "Next view, 1 to 4 pick one"),
    ("esc", "Cancel, clear, or go back to the requests"),
    ("a", "Send again whenever the file changes it"),
    ("< >", "Older or newer response"),
    ("paste", "Add a curl command as a request"),
    ("|", "Run the response through a command"),
    ("o", "Open the response in the editor"),
    ("S", "Save the response to a file"),
    ("d", "Compare the response with the one before it"),
    ("c", "Copy the request as cURL"),
    ("*", "Show or hide secrets"),
    ("z", "Hide or show the requests"),
    ("q", "Quit"),
    ("", ""),
    ("In the requests", ""),
    ("j k g G", "Move"),
    ("J K", "Next or previous file"),
    ("/", "Filter by name, method, URL, or file"),
    ("y", "Copy the response body"),
    ("", ""),
    ("In a view", ""),
    ("h j k l w b e", "Move. Also 0 ^ $ g G ctrl+d ctrl+u"),
    ("/ n N", "Search, next, previous"),
    ("v V", "Select characters or lines"),
    ("y Y", "Copy the selection or line, or everything"),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tab {
    Body,
    Headers,
    Request,
    Timing,
}

const TABS: [(Tab, &str); 4] =
    [(Tab::Body, "Body"), (Tab::Headers, "Headers"), (Tab::Request, "Request"), (Tab::Timing, "Timing")];

#[derive(Clone, Copy, PartialEq)]
enum Pane {
    List,
    Content,
}

type Shown = Arc<Answer>;

struct Answer {
    response: Response,
    /// The body as text, laid out off the UI thread.
    text: Option<String>,
    /// Where it came from. Its values are of no use anywhere else.
    environment: String,
    at: Instant,
}

#[derive(Clone, Default)]
enum Run {
    #[default]
    Unsent,
    Sending {
        since: Instant,
        cancel: Arc<AtomicBool>,
    },
    Done(Shown),
    Failed(String),
}

/// What a sending thread reports.
struct Finished {
    id: u64,
    /// Tells this run from an earlier, canceled one.
    cancel: Arc<AtomicBool>,
    result: Result<Shown, String>,
}

/// The request to send again whenever it changes. Ends when the environment or the method is another one, as that
/// would do something nobody has seen yet.
struct Resending {
    id: u64,
    environment: String,
    method: String,
}

/// What the line below the response asks for.
#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    Command,
    File,
}

/// The shown response, run through a command.
struct Piped {
    command: String,
    cancel: Arc<AtomicBool>,
    /// `None` while it runs.
    result: Option<Result<String, String>>,
}

/// What the command's thread reports.
struct PipeEnded {
    cancel: Arc<AtomicBool>,
    result: Result<String, String>,
}

/// A request in the list. It keeps its id, and so its response, when its file changes.
struct Entry {
    id: u64,
    request: Request,
    run: RefCell<Run>,
    /// The last responses, the newest at the end.
    answers: RefCell<Vec<Shown>>,
}

impl Entry {
    fn is_answered(&self) -> bool {
        matches!(*self.run.borrow(), Run::Done(_))
    }
}

struct Row {
    id: u64,
    /// The file heading above, for the first request of a file.
    heading: Option<Text>,
    view: View,
    marker: Text,
    status: Text,
}

enum Overlay {
    /// Shows something, or handles its own keys.
    Plain(View),
    Variables(View, Vec<Field>, AfterSaving),
    /// Asks before doing something.
    Confirm(View, Confirmed),
}

/// What to do after a yes.
enum Confirmed {
    /// Send the request `first`, then the one `then` that needs its response.
    SendFirst { first: u64, then: u64 },
    /// Send exactly what was asked about, even if the file has changed since.
    Send { id: u64, prepared: send::Prepared, environment: String },
    /// Append a request to a file of the project.
    Add { file: String, text: String },
}

/// What keeps a request from being sent.
enum Obstacle {
    /// A variable without a value.
    Variable(String),
    /// It needs the response of the request with this id. The text says why.
    Response(u64, String),
    /// Nothing the user can answer in a dialog.
    Other(String),
}

#[derive(Clone, Copy, PartialEq)]
enum AfterSaving {
    Stay,
    Send,
}

struct Field {
    name: String,
    input: Input,
    /// Shows in place of a secret while the field does not have the focus.
    dots: Option<Text>,
}

impl Field {
    fn show(&self, focused: bool) {
        if let Some(dots) = &self.dots {
            let hide = !focused && !self.input.value().is_empty();
            dots.visible(hide);
            self.input.visible(!hide);
        }
    }

    fn focus(&self) {
        self.show(true);
        self.input.focus();
    }
}

struct Strip {
    phases: Option<[f64; 6]>,
    theme: Theme,
}

impl Component for Strip {
    fn paint(&self, painter: &mut Painter<'_>) {
        let width = painter.width();
        painter.text(0, 0, &"━".repeat(width as usize), Style::new().fg(self.theme.border));
        let Some(phases) = self.phases else { return };
        let mut x = 0;
        for (cells, color) in phase_cells(phases, width).into_iter().zip(phase_colors(&self.theme)) {
            painter.text(x, 0, &"━".repeat(cells as usize), Style::new().fg(color));
            x += cells as i32;
        }
    }
}

/// Gray steps for the overhead, the accent for the time the server took.
fn phase_colors(theme: &Theme) -> [Color; 6] {
    [theme.muted, theme.thumb, theme.muted, theme.thumb, theme.accent, theme.foreground]
}

/// Splits `width` cells between the phases. Every phase that took time gets at least one cell.
fn phase_cells(phases: [f64; 6], width: u32) -> [u32; 6] {
    let total = phases.iter().sum::<f64>().max(0.001);
    let mut cells = phases.map(|ms| if ms <= 0.0 { 0 } else { ((ms / total * f64::from(width)) as u32).max(1) });
    let largest = (0..6).max_by_key(|&i| cells[i]).unwrap_or(0);
    let others = cells.iter().sum::<u32>() - cells[largest];
    cells[largest] = width.saturating_sub(others);
    cells
}

pub struct Ui {
    app: App,
    theme: Theme,
    syntax: SyntaxTheme,
    root: PathBuf,

    project: RefCell<Project>,
    store: RefCell<Store>,
    entries: RefCell<Vec<Rc<Entry>>>,
    next_id: Cell<u64>,
    rows: RefCell<Vec<Row>>,
    selected: Cell<Option<u64>>,
    /// The request as the Request tab shows it, line by line, to find the cursor's place in the file.
    filled: RefCell<Vec<Filled>>,
    /// Dots show in place of secrets.
    hiding: Cell<bool>,
    tab: Cell<Tab>,
    /// How far the shown response is from the latest state of the request.
    back: Cell<usize>,
    /// Body shows what changed since the response before.
    comparing: Cell<bool>,
    piped: RefCell<Option<Piped>>,
    pane: Cell<Pane>,
    zoomed: Cell<bool>,
    editing: Cell<bool>,
    /// The selected row must scroll into view once it has a position.
    reveal: Cell<bool>,
    overlay: RefCell<Option<Overlay>>,
    toast: Cell<Option<TimerId>>,
    resending: RefCell<Option<Resending>>,
    /// By environment, so that a session never gets to the wrong place.
    jars: RefCell<HashMap<String, Arc<Jar>>>,
    /// A file whose last request was just added, to select it once it is read.
    added: RefCell<Option<String>>,
    /// Requests sent for others: each id with the one that waits for its response.
    waiting: RefCell<Vec<(u64, u64)>>,
    /// The threads that send or run a command, to end them when quitting. What shows them forgets canceled ones.
    threads: RefCell<Vec<(Arc<AtomicBool>, JoinHandle<()>)>>,
    spinner: RefCell<Option<AnimationTick>>,
    frame: Cell<usize>,
    /// The project is not there yet, and the startup screen shows.
    loading: Cell<bool>,

    startup: View,
    startup_step: Text,
    startup_path: Text,
    /// Everything but the startup screen.
    screen: View,
    sidebar: View,
    filter: Input,
    list: ScrollBox,
    main: View,
    title: Text,
    location: Text,
    url: Text,
    url_secrets: RefCell<Vec<Secret>>,
    status: Text,
    strip: Custom<Strip>,
    tabs: Vec<Text>,
    viewer: Viewer,
    search_row: View,
    search: Input,
    search_count: Text,
    prompt_row: View,
    prompt_label: Text,
    prompt: Input,
    asking: Cell<Prompt>,
    /// The last command, to change it or use it again.
    command: RefCell<String>,
    /// Holds the response while it is open in the editor.
    opened: RefCell<Option<send::Folder>>,
    editor: View,
    environment_name: Text,
    hints: Text,
    notice: Text,
    notice_width: Cell<usize>,
    /// Tests have no clipboard.
    #[cfg(test)]
    copied: RefCell<String>,
}

impl Drop for Ui {
    /// Ends what is still being sent or run, and waits for it: only its thread removes the temporary folder of a request
    /// and ends the processes of a command.
    fn drop(&mut self) {
        let threads = self.threads.take();
        for (cancel, _) in &threads {
            cancel.store(true, Ordering::Relaxed);
        }
        for (_, thread) in threads {
            // One that panicked has cleaned up as well.
            let _ = thread.join();
        }
    }
}

impl Ui {
    /// Shows the startup screen until the first [`Project`] arrives.
    pub fn build(app: &App, root: PathBuf, store: Store) -> Rc<Self> {
        let theme = app.theme();
        let text = |content: &str| Text::new(app, content).wrap(WrapMode::None).truncate(true);
        let tabs: Vec<Text> = TABS.iter().map(|(_, name)| text(name)).collect();
        let input = |hint| {
            Input::new(app)
                .placeholder(hint)
                .placeholder_color(theme.muted)
                .bind("ctrl+v", EditorAction::Paste)
                .grow(1.0)
        };
        let syntax = SyntaxTheme::from_theme(&theme).style("string.special.key", Style::new().fg(theme.focus));
        let ui = Rc::new(Self {
            app: app.clone(),
            theme,
            root,
            project: RefCell::default(),
            store: RefCell::new(store),
            entries: RefCell::default(),
            next_id: Cell::new(0),
            rows: RefCell::default(),
            selected: Cell::new(None),
            filled: RefCell::default(),
            hiding: Cell::new(true),
            tab: Cell::new(Tab::Body),
            back: Cell::new(0),
            comparing: Cell::new(false),
            piped: RefCell::default(),
            pane: Cell::new(Pane::List),
            zoomed: Cell::new(false),
            editing: Cell::new(false),
            reveal: Cell::new(false),
            overlay: RefCell::default(),
            toast: Cell::new(None),
            resending: RefCell::default(),
            jars: RefCell::default(),
            added: RefCell::default(),
            waiting: RefCell::default(),
            threads: RefCell::default(),
            spinner: RefCell::default(),
            frame: Cell::new(0),
            loading: Cell::new(true),
            startup: View::new(app).grow(1.0).justify(Justify::Center).align_items(Align::Center),
            startup_step: text("Searching for .http and .rest files"),
            startup_path: text("").fg(theme.muted),
            screen: View::new(app).grow(1.0).visible(false),
            sidebar: View::new(app).bg(theme.surface),
            filter: input("Filter requests"),
            list: ScrollBox::new(app).grow(1.0),
            main: View::new(app).padding_x(2).grow(1.0),
            title: text("").grow(1.0),
            location: text("").fg(theme.muted),
            url: Text::new(app, "").wrap(WrapMode::Char).selectable(true),
            url_secrets: RefCell::default(),
            status: text("").grow(1.0),
            strip: Custom::new(app, Strip { phases: None, theme }).height(1),
            tabs,
            viewer: Viewer::new(app, syntax.clone()),
            search_row: View::new(app).row().shrink(0.0).visible(false),
            search: input("Search"),
            search_count: text("").fg(theme.muted),
            prompt_row: View::new(app).row().shrink(0.0).visible(false),
            prompt_label: text("").fg(theme.accent),
            prompt: input(""),
            asking: Cell::new(Prompt::Command),
            command: RefCell::default(),
            opened: RefCell::default(),
            syntax,
            editor: View::new(app).grow(1.0).visible(false),
            environment_name: text(""),
            hints: text("").fg(theme.muted).grow(1.0),
            notice: text("").fg(theme.muted).shrink(0.0),
            notice_width: Cell::new(0),
            #[cfg(test)]
            copied: RefCell::default(),
        });
        ui.lay_out();
        ui.connect();
        ui
    }

    fn lay_out(&self) {
        let (app, theme) = (&self.app, self.theme);
        let line = || View::new(app).row().shrink(0.0);
        let folder = self.root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let top = line()
            .padding_x(2)
            .gap(2)
            .child(&Text::new(app, "httpick").fg(theme.accent).bold())
            .child(&Text::new(app, folder).fg(theme.muted).grow(1.0))
            .child(&Text::new(app, "Environment").fg(theme.muted))
            .child(&self.environment_name);
        self.sidebar.add(&line().padding_x(2).padding_y(1).child(&self.filter)).add(&self.list);
        let tabs = line().gap(3).margin_edge(Edge::Bottom, 1);
        for tab in &self.tabs {
            tabs.add(tab);
        }
        self.search_row.add(&Text::new(app, "/").fg(theme.accent).width(2)).add(&self.search).add(&self.search_count);
        self.prompt_row.gap(1).add(&self.prompt_label.clone().shrink(0.0)).add(&self.prompt);
        self.main
            .add(&line().gap(2).margin_edge(Edge::Top, 1).child(&self.title).child(&self.location.clone().shrink(0.0)))
            .add(&self.url.clone().shrink(0.0).max_height(3).margin_edge(Edge::Bottom, 1))
            .add(&line().child(&self.status))
            .add(&self.strip.clone().shrink(0.0).margin_edge(Edge::Bottom, 1))
            .add(&tabs)
            .add(&self.viewer.view)
            .add(&self.search_row)
            .add(&self.prompt_row);
        let startup = View::new(app)
            .width(Length::percent(100.0))
            .max_width(72)
            .padding_x(2)
            .child(&Text::new(app, "httpick").fg(theme.accent).bold())
            .child(
                &Text::new(app, self.root.display().to_string())
                    .wrap(WrapMode::None)
                    .truncate(true)
                    .fg(theme.muted)
                    .margin_edge(Edge::Bottom, 1),
            )
            .child(&self.startup_step)
            .child(&self.startup_path);
        self.startup.add(&startup);
        app.root().add(&self.startup).add(&self.screen);
        self.screen
            .add(&top)
            .add(&View::new(app).row().grow(1.0).child(&self.sidebar).child(&self.main).child(&self.editor))
            .add(&line().padding_x(2).gap(2).child(&self.hints).child(&self.notice));
    }

    fn connect(self: &Rc<Self>) {
        let ui = self.clone();
        self.app.on_key_capture(move |cx, key| {
            if ui.key(key) {
                cx.stop_propagation();
                cx.prevent_default();
            }
        });
        let ui = self.clone();
        self.app.on_message(move |_, progress: &Progress| ui.show_progress(progress));
        let ui = self.clone();
        self.app.on_message(move |_, project: &Project| {
            if ui.loading.get() {
                ui.load(project.clone());
                ui.loading.set(false);
                ui.startup.visible(false);
                ui.screen.visible(true);
                ui.set_pane(Pane::List);
                return;
            }
            if *ui.project.borrow() != *project {
                let before = ui.resent();
                ui.load(project.clone());
                if project.problem.is_none() {
                    ui.toast("Reloaded");
                } else {
                    // A problem must not wait behind a passing message.
                    if let Some(timer) = ui.toast.take() {
                        ui.app.cancel_timer(timer);
                    }
                    ui.show_notice();
                }
                if ui.resent() != before {
                    ui.resend();
                }
            }
        });
        let ui = self.clone();
        self.app.on_message(move |_, finished: &Finished| ui.finish(finished));
        let ui = self.clone();
        self.app.on_message(move |_, ended: &PipeEnded| {
            if let Some(piped) = &mut *ui.piped.borrow_mut() {
                if !Arc::ptr_eq(&piped.cancel, &ended.cancel) {
                    return;
                }
                piped.result = Some(ended.result.clone());
            }
            ui.show_content();
        });
        let ui = self.clone();
        self.app.on_paste(move |_, text| ui.paste(text));
        let ui = self.clone();
        self.app.on_selection(move |cx, text| {
            // It gets copied on its own, but with the dots, and without a word about secrets.
            if let Some(real) = ui.reveal_selected(text) {
                cx.prevent_default();
                ui.copy(&real, "Copied", true);
            }
        });
        let ui = self.clone();
        self.app.on_resize(move |_, _, _| ui.arrange());
        let ui = self.clone();
        self.app.on_layout_changed(move |_, _, _| {
            if ui.reveal.take() {
                ui.scroll_to_selected();
            }
        });
        let ui = self.clone();
        self.filter.on_change(move |_, _| ui.fill_list());
        let ui = self.clone();
        self.search.on_change(move |_, query| {
            ui.viewer.search(query);
            ui.show_search();
        });
        for (index, tab) in self.tabs.iter().enumerate() {
            let ui = self.clone();
            tab.mouse_pointer(MousePointer::POINTER).on_click(move |_, _| ui.set_tab(TABS[index].0));
        }
        // A click moves focus on its own; follow it.
        let ui = self.clone();
        self.viewer.on_focus(move || {
            // The news may come late, when the prompt has the focus already.
            if !ui.prompt.is_focused() {
                ui.prompt_row.visible(false);
            }
            ui.follow_focus(Pane::Content);
        });
        let ui = self.clone();
        self.list.on_focus(move |_, focused| {
            if focused {
                ui.follow_focus(Pane::List);
            }
        });
        let ui = self.clone();
        self.filter.on_focus(move |_, _| {
            ui.pane.set(Pane::List);
            ui.show_focus();
        });
    }

    fn follow_focus(&self, pane: Pane) {
        if self.pane.replace(pane) != pane {
            self.show_focus();
        }
    }

    // The project.

    fn show_progress(&self, progress: &Progress) {
        let files = |count: usize| if count == 1 { "1 file".into() } else { format!("{count} files") };
        let (step, path) = match progress {
            Progress::Searching { folder, found: 0 } => ("Searching for .http and .rest files".into(), folder),
            Progress::Searching { folder, found } => {
                (format!("Searching for .http and .rest files, {} found", files(*found)), folder)
            }
            Progress::Reading { file, at, files } => (format!("Loading file {at} of {files}"), file),
            Progress::Environments { folder } => ("Searching for environment files".into(), folder),
        };
        self.startup_step.set_text(step);
        self.startup_path.set_text(if path.is_empty() { "." } else { path.as_str() });
    }

    /// Takes in the project as it is on disk now.
    fn load(self: &Rc<Self>, mut project: Project) {
        let requests = std::mem::take(&mut project.requests);
        let old = self.entries.take();
        let known: Vec<&Request> = old.iter().map(|entry| &entry.request).collect();
        let entries = carry_over(&known, &requests).into_iter().zip(&requests).map(|(from, request)| {
            let (id, run, answers) = from.map_or_else(
                || {
                    self.next_id.set(self.next_id.get() + 1);
                    (self.next_id.get(), Run::Unsent, Vec::new())
                },
                |index| (old[index].id, old[index].run.take(), old[index].answers.take()),
            );
            Rc::new(Entry { id, request: request.clone(), run: RefCell::new(run), answers: RefCell::new(answers) })
        });
        *self.entries.borrow_mut() = entries.collect();
        project.requests = requests;
        if project.unreadable {
            // Half-typed YAML. Work with the last good values until it can be read again.
            project.environments = self.project.take().environments;
        }
        {
            let mut store = self.store.borrow_mut();
            if !project.environments.names.contains(&store.environment) {
                store.environment = project.environments.names.first().map_or("default", String::as_str).to_owned();
            }
        }
        *self.project.borrow_mut() = project;
        self.fill_list();
        self.select_added();
        self.show_environment();
        self.show_request();
        if self.toast.get().is_none() {
            self.show_notice();
        }
    }

    fn entry(&self) -> Option<Rc<Entry>> {
        let id = self.selected.get()?;
        self.entries.borrow().iter().find(|entry| entry.id == id).cloned()
    }

    /// What the right side shows: the latest state of the request, or an older response.
    fn run(&self) -> Run {
        let Some(entry) = self.entry() else { return Run::Unsent };
        if self.back.get() == 0 {
            return entry.run.borrow().clone();
        }
        let answers = entry.answers.borrow();
        self.answer_position().map_or(Run::Unsent, |(at, _)| Run::Done(answers[at].clone()))
    }

    /// The position of the shown response among those of its request, and how many there are.
    fn answer_position(&self) -> Option<(usize, usize)> {
        let entry = self.entry()?;
        let count = entry.answers.borrow().len();
        // Unless the request failed since, its newest response is what it shows without going back.
        let at = count.checked_sub(usize::from(entry.is_answered()) + self.back.get())?;
        (at < count).then_some((at, count))
    }

    fn step_answer(self: &Rc<Self>, older: bool) {
        let Some(entry) = self.entry() else { return };
        let oldest = entry.answers.borrow().len().saturating_sub(usize::from(entry.is_answered()));
        let back = self.back.get();
        let to = if older { (back + 1).min(oldest) } else { back.saturating_sub(1) };
        if to == back {
            return self.toast(if older { "There is no older response" } else { "This is the latest" });
        }
        self.unpipe();
        self.back.set(to);
        self.show_status();
        self.show_content();
    }

    fn compare(&self) {
        self.unpipe();
        self.comparing.set(!self.comparing.get());
        self.tab.set(Tab::Body);
        self.show_status();
        self.show_content();
    }

    /// Asks for a command to run the response through, or for a file to save it to.
    fn ask(self: &Rc<Self>, prompt: Prompt) {
        let Run::Done(shown) = self.run() else { return self.toast("There is no response yet") };
        self.set_pane(Pane::Content);
        self.asking.set(prompt);
        let (label, value) = match prompt {
            Prompt::Command => ("|", self.command.borrow().clone()),
            Prompt::File => ("Save to", shown.response.file_name()),
        };
        self.prompt_label.set_text(label);
        self.prompt.set_value(value);
        self.prompt_row.visible(true);
        self.prompt.focus();
        self.show_focus();
    }

    fn pipe(self: &Rc<Self>) {
        let command = self.prompt.value();
        self.command.borrow_mut().clone_from(&command);
        self.unpipe();
        self.tab.set(Tab::Body);
        self.set_pane(Pane::Content);
        if let Run::Done(shown) = self.run()
            && !command.trim().is_empty()
        {
            let cancel = Arc::new(AtomicBool::new(false));
            *self.piped.borrow_mut() = Some(Piped { command: command.clone(), cancel: cancel.clone(), result: None });
            let (proxy, folder) = (self.app.proxy(), self.root.clone());
            let canceled = cancel.clone();
            let thread = std::thread::spawn(move || {
                let result = pipe::run(&command, &folder, &shown.response.body, &cancel);
                let _ = proxy.send(PipeEnded { cancel, result });
            });
            self.keep(canceled, thread);
        }
        self.show_status();
        self.show_content();
    }

    /// Saves the body as it was sent. Paths start at the project's folder.
    fn save_response(self: &Rc<Self>) {
        let name = self.prompt.value();
        self.set_pane(Pane::Content);
        let (name, Run::Done(shown)) = (name.trim(), self.run()) else { return };
        if name.is_empty() {
            return;
        }
        let path = match (name.strip_prefix("~/"), std::env::var_os("HOME")) {
            (Some(rest), Some(home)) => Path::new(&home).join(rest),
            _ => self.root.join(name),
        };
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path);
        match file.and_then(|mut file| file.write_all(&shown.response.body)) {
            Ok(()) => self.toast(&format!("Saved to {}", path.display())),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                self.toast(&format!("Not saved: {name} already exists"));
            }
            Err(error) => self.toast(&format!("Could not save to {name}: {error}")),
        }
    }

    /// Opens what Body shows in the user's editor, as a copy that goes away when the editor closes.
    fn open_response(self: &Rc<Self>) {
        let Run::Done(shown) = self.run() else { return self.toast("There is no response yet") };
        let piped = match self.piped.borrow().as_ref() {
            Some(Piped { result: Some(Ok(text)), .. }) => Some(text.clone()),
            _ => None,
        };
        let Some(text) = piped.or_else(|| shown.text.clone()) else {
            return self.toast("The body is not text. Press S to save it.");
        };
        match self.write_copy(&shown.response.file_name(), &text) {
            Ok(path) => self.open_editor(&path, 1, 1),
            Err(error) => self.toast(&format!("Could not open the response: {error}")),
        }
    }

    fn write_copy(&self, name: &str, text: &str) -> std::io::Result<PathBuf> {
        let folder = send::Folder::new()?;
        let path = folder.0.join(name);
        std::fs::write(&path, text)?;
        *self.opened.borrow_mut() = Some(folder);
        Ok(path)
    }

    /// Goes back to the response itself. Returns whether it was run through a command.
    fn unpipe(&self) -> bool {
        let piped = self.piped.take();
        if let Some(piped) = &piped {
            piped.cancel.store(true, Ordering::Relaxed);
        }
        piped.is_some()
    }

    /// The latest response to a request in this environment.
    fn latest(&self, entry: &Entry) -> Option<Shown> {
        let environment = &self.store.borrow().environment;
        entry.answers.borrow().iter().rev().find(|answer| answer.environment == *environment).cloned()
    }

    fn find(&self, request: &Request, name: &str) -> Option<Found> {
        if let Some((from, what)) = http::reference(name) {
            let from = self.named(request, from)?;
            if matches!(*from.run.borrow(), Run::Sending { .. }) {
                return None;
            }
            let value = self.latest(&from)?.response.pick(what)?;
            return Some(Found { value, scope: String::new(), source: Source::Response });
        }
        let project = self.project.borrow();
        let in_file = project.variables.get(&request.file).map_or(&[][..], Vec::as_slice);
        self.store.borrow().find(&project.environments, in_file, &request.file, name)
    }

    /// The request that a `{{name.response.…}}` in `request` means.
    fn named(&self, request: &Request, name: &str) -> Option<Rc<Entry>> {
        let entries = self.entries.borrow();
        let index = http::named(entries.iter().map(|entry| &entry.request), &request.file, name)?;
        Some(entries[index].clone())
    }

    fn original(&self, request: &Request, name: &str) -> Option<Found> {
        let project = self.project.borrow();
        let in_file = project.variables.get(&request.file).map_or(&[][..], Vec::as_slice);
        self.store.borrow().original(&project.environments, in_file, &request.file, name)
    }

    /// Fills in variables to look at. Those that are new for each request, such as `{{$uuid}}`, stay.
    fn fill(&self, request: &Request, text: &str) -> Filled {
        send::fill(text, &|name| self.find(request, name).map(|found| found.value))
    }

    // Keys.

    /// Handles a key before any widget. Returns whether it was used.
    fn key(self: &Rc<Self>, key: &KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release || self.editing.get() {
            return false;
        }
        if key.matches("ctrl+c") || key.matches("ctrl+z") {
            return false;
        }
        if self.loading.get() {
            if key.matches("q") {
                self.app.quit();
            }
            return true;
        }
        if self.overlay.borrow().is_some() {
            return self.overlay_key(key);
        }
        if self.filter.is_focused() {
            match key.code {
                KeyCode::Escape => {
                    self.clear_filter();
                    self.set_pane(Pane::List);
                }
                KeyCode::Enter | KeyCode::Tab => self.set_pane(Pane::List),
                KeyCode::Down => self.step(1),
                KeyCode::Up => self.step(-1),
                _ => return false,
            }
            return true;
        }
        if self.search.is_focused() {
            match key.code {
                KeyCode::Escape => {
                    self.viewer.clear();
                    self.set_pane(Pane::Content);
                }
                KeyCode::Enter | KeyCode::Tab => self.set_pane(Pane::Content),
                _ => return false,
            }
            return true;
        }
        if self.prompt.is_focused() {
            match key.code {
                KeyCode::Escape => self.set_pane(Pane::Content),
                KeyCode::Enter if self.asking.get() == Prompt::File => self.save_response(),
                KeyCode::Enter => self.pipe(),
                KeyCode::Tab | KeyCode::BackTab => {}
                _ => return false,
            }
            return true;
        }
        let content = self.pane.get() == Pane::Content;
        if key.matches("ctrl+d") || key.matches("ctrl+u") {
            self.viewer.page(key.matches("ctrl+d"));
            return true;
        }
        if key.modifiers.contains(Modifiers::CTRL) || key.modifiers.contains(Modifiers::ALT) {
            // The viewer must not see it: it would type it.
            return content;
        }
        match key.code {
            KeyCode::Enter => self.send(),
            KeyCode::Escape => self.escape(),
            KeyCode::Tab if content => self.step_tab(1),
            KeyCode::BackTab if content => self.step_tab(-1),
            KeyCode::Tab | KeyCode::BackTab => self.set_pane(Pane::Content),
            KeyCode::Char(digit @ '1'..='4') => {
                self.set_tab(TABS[digit as usize - '1' as usize].0);
                self.set_pane(Pane::Content);
            }
            KeyCode::Char('z') => {
                self.zoomed.set(!self.zoomed.get());
                self.set_pane(if self.zoomed.get() { Pane::Content } else { Pane::List });
            }
            KeyCode::Char('i') => self.edit(),
            KeyCode::Char('s') => self.set_variables(None, AfterSaving::Stay),
            KeyCode::Char('E') => self.pick_environment(),
            KeyCode::Char('c') => self.copy_curl(),
            KeyCode::Char('*') => self.toggle_secrets(),
            KeyCode::Char('C') => self.forget_cookies(),
            KeyCode::Char('a') => self.toggle_resending(),
            KeyCode::Char('<') => self.step_answer(true),
            KeyCode::Char('>') => self.step_answer(false),
            KeyCode::Char('d') => self.compare(),
            KeyCode::Char('|') => self.ask(Prompt::Command),
            KeyCode::Char('S') => self.ask(Prompt::File),
            KeyCode::Char('o') => self.open_response(),
            KeyCode::Char('?') => self.show_keys(),
            KeyCode::Char('q') => self.app.quit(),
            KeyCode::PageDown | KeyCode::PageUp => self.viewer.page(key.code == KeyCode::PageDown),
            KeyCode::Char('/') if content => {
                self.search.set_value("");
                self.viewer.start_search();
                self.search_row.visible(true);
                self.search.focus();
                self.show_search();
                self.show_focus();
            }
            _ if content => {
                match self.viewer.key(key) {
                    Outcome::Copy(text, has_secrets) => self.copy(&text, "Copied", has_secrets),
                    Outcome::Used => self.show_search(),
                    Outcome::Unused => {}
                }
                // Even if it means nothing here: the viewer is an editor underneath and would type it.
                return true;
            }
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Char('g') | KeyCode::Home => self.step(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => self.step(isize::MAX),
            KeyCode::Char('J' | '}') => self.step_file(true),
            KeyCode::Char('K' | '{') => self.step_file(false),
            KeyCode::Char('l') | KeyCode::Right => self.set_pane(Pane::Content),
            KeyCode::Char('e') => self.edit(),
            KeyCode::Char('y') => self.copy_body(),
            KeyCode::Char('/') => {
                self.zoomed.set(false);
                self.arrange();
                self.filter.focus();
            }
            _ => return false,
        }
        true
    }

    fn escape(self: &Rc<Self>) {
        if let Run::Sending { cancel, .. } = self.run() {
            cancel.store(true, Ordering::Relaxed);
            if let Some(entry) = self.entry() {
                self.set_run(&entry, Run::Unsent);
                self.waiting.borrow_mut().clear();
            }
            self.toast("Canceled");
        } else if self.pane.get() == Pane::List {
            self.clear_filter();
        } else if self.viewer.clear() {
            self.show_search();
        } else if self.unpipe() {
            self.show_status();
            self.show_content();
        } else {
            self.set_pane(Pane::List);
        }
    }

    fn clear_filter(self: &Rc<Self>) {
        if !self.filter.value().is_empty() {
            self.filter.set_value("");
            self.fill_list();
        }
    }

    // The request list.

    fn fill_list(self: &Rc<Self>) {
        let (app, theme) = (&self.app, self.theme);
        let filter = self.filter.value().to_lowercase();
        let matches = |request: &Request| {
            let text =
                format!("{} {} {} {}", request.method, request.title(), request.url, request.file).to_lowercase();
            filter.split_whitespace().all(|word| text.contains(word))
        };
        self.list.clear();
        let mut rows = Vec::new();
        let mut file = String::new();
        // ponytail: one set of widgets per request. Fine for hundreds; paint visible rows only if repos bring thousands.
        for entry in self.entries.borrow().iter().filter(|entry| matches(&entry.request)) {
            let request = &entry.request;
            let heading = (request.file != file).then(|| {
                let (folder, name) = request.file.rsplit_once('/').unwrap_or(("", &request.file));
                let mut spans = vec![name.to_owned().fg(theme.foreground).bold()];
                if !folder.is_empty() {
                    spans.push(format!("  {folder}").fg(theme.muted));
                }
                let heading = Text::new(app, spans).wrap(WrapMode::None).truncate(true).margin_x(2).shrink(0.0);
                self.list.add(&if file.is_empty() { heading.clone() } else { heading.margin_edge(Edge::Top, 1) });
                heading
            });
            file.clone_from(&request.file);
            let marker = Text::new(app, " ").fg(theme.accent).width(2);
            let status = Text::new(app, "").width(4).align(Alignment::Right);
            let method = Text::new(app, &request.method).fg(method_color(&theme, &request.method)).width(8);
            let name = Text::new(app, request.title()).wrap(WrapMode::None).truncate(true).grow(1.0);
            let view = View::new(app)
                .row()
                .height(1)
                .shrink(0.0)
                .padding_edge(Edge::Right, 2)
                .mouse_pointer(MousePointer::POINTER)
                .child(&marker)
                .child(&method.shrink(0.0))
                .child(&name)
                .child(&status.clone().shrink(0.0));
            let (ui, id) = (self.clone(), entry.id);
            view.on_click(move |_, _| {
                if !ui.editing.get() {
                    ui.select(Some(id));
                }
            });
            self.list.add(&view);
            rows.push(Row { id, heading, view, marker, status });
        }
        if rows.is_empty() {
            let hint = if self.entries.borrow().is_empty() {
                format!("There are no .http or .rest files in {}. Add one and it shows up here.", self.root.display())
            } else {
                format!("No request matches “{}”. Press esc to clear the filter.", self.filter.value())
            };
            self.list.add(&Text::new(app, hint).fg(theme.muted).margin_x(2));
        }
        let keep = self.selected.get().filter(|id| rows.iter().any(|row| row.id == *id));
        let selected = keep.or(rows.first().map(|row| row.id));
        *self.rows.borrow_mut() = rows;
        self.reveal.set(true);
        if selected == self.selected.get() {
            self.show_rows();
        } else {
            self.select(selected);
        }
    }

    fn select(&self, id: Option<u64>) {
        self.unpipe();
        self.selected.set(id);
        self.back.set(0);
        self.show_rows();
        self.show_request();
        self.scroll_to_selected();
    }

    fn position(&self) -> Option<usize> {
        self.rows.borrow().iter().position(|row| Some(row.id) == self.selected.get())
    }

    /// Moves the selection by rows, stopping at either end.
    fn step(&self, by: isize) {
        let Some(at) = self.position() else { return };
        let last = self.rows.borrow().len() - 1;
        let to = at.saturating_add_signed(by).min(last);
        let id = self.rows.borrow()[to].id;
        self.select(Some(id));
    }

    /// Moves to the first request of the next file, or of this or the previous one.
    fn step_file(&self, forward: bool) {
        let Some(at) = self.position() else { return };
        let target = {
            let rows = self.rows.borrow();
            let mut starts = (0..rows.len()).filter(|&index| rows[index].heading.is_some());
            let start =
                if forward { starts.find(|&start| start > at) } else { starts.take_while(|&start| start < at).last() };
            start.map(|index| rows[index].id)
        };
        if target.is_some() {
            self.select(target);
        }
    }

    fn scroll_to_selected(&self) {
        let Some(at) = self.position() else { return };
        let row = &self.rows.borrow()[at];
        if let Some(heading) = &row.heading {
            self.list.scroll_into_view(heading);
        }
        self.list.scroll_into_view(&row.view);
    }

    fn show_rows(&self) {
        let theme = self.theme;
        let focused = self.pane.get() == Pane::List;
        let entries = self.entries.borrow();
        for row in self.rows.borrow().iter() {
            let selected = Some(row.id) == self.selected.get();
            row.view.bg(if selected { theme.highlight_bg } else { Color::TRANSPARENT });
            row.marker.set_text(if selected { "▌" } else { " " }).fg(if focused { theme.accent } else { theme.thumb });
            let Some(entry) = entries.iter().find(|entry| entry.id == row.id) else { continue };
            match &*entry.run.borrow() {
                Run::Unsent => row.status.set_text(""),
                Run::Sending { .. } => row.status.set_text(SPINNER[self.frame.get()]).fg(theme.accent),
                Run::Done(shown) => row
                    .status
                    .set_text(shown.response.status.to_string())
                    .fg(status_color(&theme, shown.response.status)),
                Run::Failed(_) => row.status.set_text("ERR").fg(theme.error),
            };
        }
    }

    // The right side.

    fn show_request(&self) {
        let theme = self.theme;
        if let Some(entry) = self.entry() {
            let request = &entry.request;
            self.title.set_text([
                format!("{} ", request.method).fg(method_color(&theme, &request.method)).bold(),
                request.title().bold(),
            ]);
            let resends = self.resending.borrow().as_ref().is_some_and(|resending| resending.id == entry.id);
            self.location.set_text([
                if resends { "sends on change   " } else { "" }.fg(theme.accent),
                format!("{}:{}", request.file, request.first_line).fg(theme.muted),
            ]);
            let url = self.fill(request, &request.url);
            let (text, secrets) = secret::mask(&url.text, url.secrets, self.hiding.get());
            let mut spans = Vec::new();
            let mut at = 0;
            for part in url.parts.iter().filter(|part| !is_known(part)) {
                let range = secret::shown_range(&secrets, &part.range);
                spans.push(text[at..range.start].fg(theme.muted));
                spans.push(text[range.clone()].fg(theme.error).bold());
                at = range.end;
            }
            spans.push(text[at..].fg(theme.muted));
            self.url.set_text(spans);
            *self.url_secrets.borrow_mut() = secrets;
        } else {
            self.url_secrets.take();
            for text in [&self.title, &self.location, &self.url] {
                text.set_text("");
            }
        }
        self.show_status();
        self.show_content();
    }

    fn toggle_secrets(self: &Rc<Self>) {
        self.hiding.set(!self.hiding.get());
        let before = self.viewer.cursor();
        self.show_request();
        if self.viewer.cursor() != before {
            self.viewer.go_to_line(before.0);
        }
        self.toast(if self.hiding.get() { "Secrets are hidden" } else { "Secrets show until you press * again" });
    }

    fn show_status(&self) {
        let theme = self.theme;
        let mut phases = None;
        let problem = self.entry().and_then(|entry| entry.request.timeout_problem.clone());
        let problem = problem.map_or(String::new(), |problem| format!("   {problem}")).fg(theme.warning);
        match self.run() {
            Run::Unsent => self.status.set_text(match self.entry() {
                Some(_) => {
                    vec!["Not sent yet. Press ".fg(theme.muted), "enter".bold(), " to send.".fg(theme.muted), problem]
                }
                None => vec![],
            }),
            Run::Sending { since, .. } => self.status.set_text([
                format!("{} Sending", SPINNER[self.frame.get()]).fg(theme.accent).bold(),
                format!("   {:.1} s", since.elapsed().as_secs_f32()).into(),
                "   esc cancels".fg(theme.muted),
                problem,
            ]),
            Run::Done(shown) => {
                let response = &shown.response;
                phases = Some(response.phases);
                let skipped = self.entry().is_some_and(|entry| entry.request.has_script);
                let which = match self.answer_position() {
                    Some((at, count)) if self.back.get() > 0 => {
                        format!("   {} of {count}, {} in {}", at + 1, ago(shown.at.elapsed()), shown.environment)
                    }
                    _ => String::new(),
                };
                let instead = match &*self.piped.borrow() {
                    Some(piped) => format!("   | {}", piped.command),
                    None if self.comparing.get() => "   changes".into(),
                    None => String::new(),
                };
                self.status.set_text([
                    format!("{} {}", response.status, response.reason).fg(status_color(&theme, response.status)).bold(),
                    format!("   {}", milliseconds(response.total())).into(),
                    format!("   {}", size(response.body.len() as u64)).into(),
                    which.fg(theme.accent),
                    instead.fg(theme.accent),
                    problem,
                    format!("   {}", response.header("content-type").unwrap_or_default()).fg(theme.muted),
                    if skipped { "   script not run" } else { "" }.fg(theme.warning),
                ])
            }
            Run::Failed(_) => self.status.set_text(["Not delivered".fg(theme.error).bold(), problem]),
        };
        self.strip.update(|strip| strip.phases = phases);
    }

    /// The chosen tab, or the request itself while there is nothing else to show.
    fn shown_tab(&self) -> Tab {
        let sent = matches!(self.run(), Run::Done(_) | Run::Failed(_));
        if self.tab.get() == Tab::Body && !sent { Tab::Request } else { self.tab.get() }
    }

    fn set_tab(&self, tab: Tab) {
        if self.editing.get() {
            return;
        }
        self.tab.set(tab);
        self.show_content();
    }

    fn step_tab(&self, by: isize) {
        let at = TABS.iter().position(|(tab, _)| *tab == self.shown_tab()).unwrap_or(0) as isize;
        let mut to = (at + by).rem_euclid(TABS.len() as isize) as usize;
        // Without a response, Body shows the request too. Do not stop there twice.
        if TABS[to].0 == Tab::Body && !matches!(self.run(), Run::Done(_) | Run::Failed(_)) {
            to = (to as isize + by).rem_euclid(TABS.len() as isize) as usize;
        }
        self.set_tab(TABS[to].0);
    }

    fn show_tabs(&self) {
        let theme = self.theme;
        let shown = self.shown_tab();
        for (index, ((tab, name), text)) in TABS.iter().zip(&self.tabs).enumerate() {
            let style = match *tab == shown {
                true if self.pane.get() == Pane::Content => Style::new().fg(theme.accent).bold().underline(),
                true => Style::new().fg(theme.foreground).bold().underline(),
                false => Style::new().fg(theme.muted),
            };
            text.set_text([format!("{} ", index + 1).fg(theme.thumb), Span::styled(*name, style)]);
        }
    }

    fn show_content(&self) {
        let theme = self.theme;
        self.show_tabs();
        self.filled.take();
        let note = |text: String| {
            let marks = vec![(0..text.len(), Style::new().fg(theme.muted))];
            self.viewer.show(text, None, marks, None);
        };
        match (self.shown_tab(), self.run()) {
            (Tab::Request, _) => self.show_request_text(),
            (_, Run::Unsent) => note("Nothing yet. Press enter to send the request.".into()),
            (_, Run::Sending { .. }) => note("Waiting for the response.".into()),
            (_, Run::Failed(message)) => self.viewer.show(message, None, Vec::new(), None),
            (Tab::Body, Run::Done(_)) if self.piped.borrow().is_some() => {
                match self.piped.borrow().as_ref().and_then(|piped| piped.result.as_ref()) {
                    None => note("The command is running. Press esc to stop it.".into()),
                    Some(Ok(text)) if text.is_empty() => note("The command wrote nothing.".into()),
                    Some(Ok(text)) => {
                        let json = text.starts_with(['{', '[']).then_some("json");
                        self.viewer.show(text.clone(), json, Vec::new(), Some(1));
                    }
                    Some(Err(message)) => self.viewer.show(message.clone(), None, Vec::new(), None),
                }
            }
            (Tab::Body, Run::Done(shown)) if self.comparing.get() => {
                let before = self.entry().and_then(|entry| {
                    let (at, _) = self.answer_position()?;
                    entry.answers.borrow().get(at.checked_sub(1)?).cloned()
                });
                match before.as_ref().map(|before| (&before.text, &shown.text)) {
                    None => note("There is no older response to compare with.".into()),
                    Some((Some(before), Some(after))) => match send::diff(before, after) {
                        Ok(changes) if changes.is_empty() => note("The body is the same as before.".into()),
                        Ok(changes) => self.show_changes(&changes),
                        Err(message) => note(message),
                    },
                    Some(_) => note("Only text can be compared.".into()),
                }
            }
            (Tab::Body, Run::Done(shown)) => match &shown.text {
                _ if shown.response.body.is_empty() => note("The response has no body.".into()),
                None => note(format!(
                    "The body is not text, so it is not shown. It has {}.",
                    size(shown.response.body.len() as u64)
                )),
                Some(text) => {
                    self.viewer.show(text.clone(), shown.response.is_json().then_some("json"), Vec::new(), Some(1))
                }
            },
            (Tab::Headers, Run::Done(shown)) => {
                let mut content = Marked::default();
                for (name, value) in &shown.response.headers {
                    content.push(&format!("{name}: "), Some(Style::new().fg(theme.focus)));
                    if let Some(start) = secret::in_header(name, value) {
                        let at = content.text.len();
                        content.secrets.push(at + start..at + value.len());
                    }
                    content.push(&format!("{value}\n"), None);
                }
                self.show_marked(content, Some(1));
            }
            (Tab::Timing, Run::Done(shown)) => self.show_timing(&shown.response),
        }
        self.show_search();
    }

    /// Shows the request's own lines, as they are in the file, with variables filled in.
    fn show_request_text(&self) {
        let Some(entry) = self.entry() else { return self.viewer.show(String::new(), None, Vec::new(), None) };
        let (request, theme) = (&entry.request, self.theme);
        let muted = Style::new().fg(theme.muted);
        let mut content = Marked::default();
        let mut variables = Vec::new();
        let mut filled = Vec::new();
        let mut body = 0..0;
        for (index, line) in request.lines.iter().enumerate() {
            let in_body = request.body.contains(&index);
            // Scripts and comments are not sent, so nothing is filled in there.
            let sent = in_body || index < request.body.start && !line.trim_start().starts_with(['#', '/', '<', '@']);
            let line = if sent { self.fill(request, line) } else { Filled { text: line.clone(), ..Filled::default() } };
            let start = content.text.len();
            content.secrets.extend(line.secrets.iter().map(|range| start + range.start..start + range.end));
            // Not the URL, where what is written out stays.
            let is_header = || {
                let header = request.lines[index].split_once(':').map(|(name, value)| (name.trim(), value.trim()));
                request.headers.iter().any(|(name, value)| Some((name.as_str(), value.as_str())) == header)
            };
            if !in_body && (!sent || is_header()) {
                let secret = secret::in_line(&line.text).map(|at| start + at..start + line.text.len());
                content.secrets.extend(secret);
            }
            if index == request.body.start {
                body.start = start;
            }
            let name = line.text.find(':').filter(|_| sent && !in_body && !line.text.contains("://"));
            if let Some(end) = name {
                content.push(&line.text[..end], Some(Style::new().fg(theme.focus)));
                content.push(&line.text[end..], None);
            } else {
                content.push(&line.text, (!sent).then_some(muted));
            }
            if in_body {
                body.end = content.text.len();
            }
            content.push("\n", None);
            for part in &line.parts {
                let color = if is_known(part) { theme.accent } else { theme.error };
                variables.push((start + part.range.start..start + part.range.end, Style::new().fg(color)));
            }
            filled.push(line);
        }
        content.text.pop();
        let source = &content.text[body.start..body.end.max(body.start)];
        if source.trim_start().starts_with(['{', '[']) && source.len() < HIGHLIGHT_BYTES {
            let mut at = body.start;
            for span in highlight(source, "json", &self.syntax).into_iter().flatten() {
                let end = at + span.content.len();
                if span.style != Style::new() {
                    content.marks.push((at..end, span.style));
                }
                at = end;
            }
        }
        content.marks.extend(variables);
        *self.filled.borrow_mut() = filled;
        self.show_marked(content, Some(request.first_line));
    }

    fn show_marked(&self, mut content: Marked, first_line: Option<usize>) {
        let (text, secrets) = secret::mask(&content.text, content.secrets, self.hiding.get());
        for (range, _) in &mut content.marks {
            *range = secret::shown_range(&secrets, range);
        }
        self.viewer.show_masked(text, secrets, None, content.marks, first_line);
    }

    fn show_changes(&self, changes: &str) {
        let mut content = Marked::default();
        for line in changes.split_inclusive('\n') {
            let color = match line.as_bytes()[0] {
                b'+' => Some(self.theme.success),
                b'-' => Some(self.theme.error),
                b'@' => Some(self.theme.muted),
                _ => None,
            };
            content.push(line, color.map(|color| Style::new().fg(color)));
        }
        self.viewer.show(content.text, None, content.marks, None);
    }

    fn show_timing(&self, response: &Response) {
        let mut content = Marked::default();
        let muted = Some(Style::new().fg(self.theme.muted));
        let total = response.total().max(0.001);
        let mut start = 0.0;
        for ((name, ms), color) in PHASES.iter().zip(response.phases).zip(phase_colors(&self.theme)) {
            if ms > 0.0 {
                content.push(&format!("{name:<16}"), muted);
                // Each bar starts where the one before it ended, on a 40-cell scale.
                let indent = " ".repeat((start / total * 40.0) as usize);
                content.push(&format!("{:>10}  {indent}", milliseconds(ms)), None);
                content.push(&"━".repeat(((ms / total * 40.0) as usize).max(1)), Some(Style::new().fg(color)));
                content.push("\n", None);
                start += ms;
            }
        }
        content.push(&format!("{:<16}", "Total"), muted);
        content.push(&format!("{:>10}\n\n", milliseconds(total)), None);
        let redirects = response.redirects.to_string();
        for (name, value) in [
            ("URL", response.url.as_str()),
            ("Redirects", if response.redirects > 0 { &redirects } else { "" }),
            ("Protocol", &response.protocol),
            ("Address", &response.address),
            ("Received", &size(response.received)),
        ] {
            if !value.is_empty() {
                content.push(&format!("{name:<18}"), muted);
                if name == "URL" {
                    let at = content.text.len();
                    content.secrets.extend(response.url_secrets.iter().map(|range| at + range.start..at + range.end));
                }
                content.push(&format!("{value}\n"), None);
            }
        }
        self.show_marked(content, None);
    }

    fn show_search(&self) {
        let shown = self.search.is_focused() || self.viewer.has_search();
        self.search_row.visible(shown);
        if shown {
            let text = match self.viewer.match_position() {
                (_, 0) if self.viewer.has_search() => "No matches".into(),
                (_, 0) => String::new(),
                (at, count) => format!("{at} of {count}"),
            };
            self.search_count.set_text(text);
        }
    }

    // Panes.

    fn set_pane(&self, pane: Pane) {
        self.pane.set(pane);
        if pane == Pane::List {
            self.zoomed.set(false);
        }
        self.arrange();
        match pane {
            Pane::List => self.list.focus(),
            Pane::Content => self.viewer.focus(),
        }
        self.prompt_row.visible(false);
        self.show_search();
        self.show_focus();
    }

    /// Shows the panes that fit.
    fn arrange(&self) {
        let narrow = self.app.size().0 < NARROW;
        let editing = self.editing.get();
        let list = if narrow { !editing && self.pane.get() == Pane::List } else { !self.zoomed.get() };
        self.sidebar.visible(list);
        self.sidebar.width(if narrow { Length::percent(100.0) } else { Length::from(SIDEBAR_WIDTH) });
        self.main.visible(!editing && !(narrow && list));
        self.editor.visible(editing);
        self.show_focus();
    }

    fn show_focus(&self) {
        self.show_rows();
        self.show_tabs();
        let hints: &[(&str, &str)] = if self.editing.get() {
            &[(":wq", "Save and return"), (":q!", "Discard and return")]
        } else if self.filter.is_focused() {
            &[("enter", "Keep filter"), ("esc", "Clear"), ("↑↓", "Move")]
        } else if self.search.is_focused() {
            &[("enter", "Keep"), ("esc", "Clear")]
        } else if self.prompt.is_focused() {
            &[("enter", if self.asking.get() == Prompt::File { "Save" } else { "Run" }), ("esc", "Cancel")]
        } else if self.pane.get() == Pane::Content {
            &[
                ("esc", "Requests"),
                ("tab", "Next view"),
                ("i", "Edit"),
                ("s", "Variables"),
                ("v y", "Copy"),
                ("/", "Search"),
                ("?", "Keys"),
            ]
        } else {
            &[
                ("enter", "Send"),
                ("tab", "Response"),
                ("i", "Edit"),
                ("s", "Variables"),
                ("E", "Environment"),
                ("/", "Filter"),
                ("?", "Keys"),
            ]
        };
        // "? Keys" comes last and lists the rest, so it stays when there is little room.
        let width = |(key, label): &(&str, &str)| key.chars().count() + label.chars().count() + 4;
        let last = hints.last().map_or(0, width);
        let mut room = usize::from(self.app.size().0).saturating_sub(self.notice_width.get() + 6 + last);
        let fitting = hints[..hints.len() - 1].iter().take_while(|hint| {
            let fits = width(hint) <= room;
            room = room.saturating_sub(width(hint));
            fits
        });
        let spans = fitting
            .chain(hints.last())
            .flat_map(|(key, label)| [key.fg(self.theme.foreground), format!(" {label}   ").into()]);
        self.hints.set_text(spans.collect::<Vec<_>>());
    }

    // Sending.

    fn send(self: &Rc<Self>) {
        let Some(entry) = self.entry() else { return };
        if matches!(*entry.run.borrow(), Run::Sending { .. }) {
            return;
        }
        let request = &entry.request;
        match self.obstacle(&entry) {
            None => {}
            Some(Obstacle::Variable(missing)) => return self.set_variables(Some(&missing), AfterSaving::Send),
            Some(Obstacle::Response(first, why)) => {
                return self.confirm(
                    "Send another request first",
                    &why,
                    Confirmed::SendFirst { first, then: entry.id },
                );
            }
            Some(Obstacle::Other(message)) => return self.fail(&entry, message),
        }
        let prepared = match self.prepare(request) {
            Ok(prepared) => prepared,
            Err(message) => return self.fail(&entry, message),
        };
        let environment = self.store.borrow().environment.clone();
        if !request.only_reads() && self.asks_first(&environment) {
            let masked = prepared.masked_url.as_ref().filter(|_| self.hiding.get());
            let question = format!("{} {}", prepared.method, masked.unwrap_or(&prepared.url));
            let confirmed = Confirmed::Send { id: entry.id, prepared, environment: environment.clone() };
            return self.confirm(&format!("Send this in {environment}?"), &question, confirmed);
        }
        self.deliver(&entry, prepared, environment);
    }

    /// Whether to ask before changing something. An environment file that was never readable may hold a
    /// `confirm: true`. After a good load, `load` keeps those values, so they are not the empty default.
    fn asks_first(&self, environment: &str) -> bool {
        let project = self.project.borrow();
        project.unreadable && project.environments == Environments::default()
            || project.environments.asks_first(environment)
    }

    fn deliver(self: &Rc<Self>, entry: &Rc<Entry>, prepared: send::Prepared, environment: String) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.set_run(entry, Run::Sending { since: Instant::now(), cancel: cancel.clone() });
        let (proxy, id) = (self.app.proxy(), entry.id);
        let jar = self.jars.borrow_mut().entry(environment.clone()).or_default().clone();
        let canceled = cancel.clone();
        let sender = std::thread::spawn(move || {
            let result = send::send(&prepared, &jar, &cancel).map(|response| {
                let text = response.text();
                Arc::new(Answer { response, text, environment, at: Instant::now() })
            });
            // The app may be gone by now, and nobody waits for the answer then.
            let _ = proxy.send(Finished { id, cancel, result });
        });
        self.keep(canceled, sender);
        let busy = self.editing.get() || self.overlay.borrow().is_some();
        if self.app.size().0 < NARROW && !busy {
            self.set_pane(Pane::Content);
        }
    }

    fn keep(&self, cancel: Arc<AtomicBool>, thread: JoinHandle<()>) {
        let mut threads = self.threads.borrow_mut();
        threads.retain(|(_, thread)| !thread.is_finished());
        threads.push((cancel, thread));
    }

    fn forget_cookies(self: &Rc<Self>) {
        // A request on its way keeps the old jar, and cannot bring anything back.
        let environment = self.store.borrow().environment.clone();
        let jar = self.jars.borrow_mut().remove(&environment);
        // curl starts each line that holds a cookie with its host, and the heading with `# `.
        let had = jar.is_some_and(|jar| {
            jar.lock().is_ok_and(|text| text.lines().any(|line| !line.is_empty() && !line.starts_with("# ")))
        });
        let what = if had { "Forgot the cookies of" } else { "There are no cookies in" };
        self.toast(&format!("{what} {environment}"));
    }

    fn toggle_resending(self: &Rc<Self>) {
        let Some(entry) = self.entry() else { return };
        let on = self.resending.borrow().as_ref().is_none_or(|resending| resending.id != entry.id);
        *self.resending.borrow_mut() = on.then(|| Resending {
            id: entry.id,
            environment: self.store.borrow().environment.clone(),
            method: entry.request.method.clone(),
        });
        self.show_request();
        self.toast(if on { "Sends again whenever this request changes" } else { "No longer sends on its own" });
    }

    fn resending_entry(&self) -> Option<Rc<Entry>> {
        let id = self.resending.borrow().as_ref()?.id;
        self.entries.borrow().iter().find(|entry| entry.id == id).cloned()
    }

    /// Everything that makes a difference to the server about the request that is sent on changes.
    fn resent(&self) -> Option<String> {
        let entry = self.resending_entry()?;
        let request = &entry.request;
        let settings = (&request.method, request.follow_redirects, request.insecure, request.cookies, request.timeout);
        Some(format!("{settings:?} {}", self.fill(request, &request.sent_text()).text))
    }

    /// Sends the request again after a change. Opens no dialogs: the user is likely typing somewhere.
    fn resend(self: &Rc<Self>) {
        let entry = self.resending_entry();
        let environment = self.store.borrow().environment.clone();
        let same = |entry: &Rc<Entry>| {
            let resending = self.resending.borrow();
            resending.as_ref().is_some_and(|resending| {
                resending.environment == environment && resending.method == entry.request.method
            })
        };
        let Some(entry) = entry.filter(same) else {
            self.resending.take();
            self.show_request();
            return self.toast("Not sent, and no longer sends on its own: it is another request now");
        };
        if !entry.request.only_reads() && self.asks_first(&environment) {
            return self.toast(&format!("Not sent on its own: {environment} wants a confirmation"));
        }
        if self.obstacle(&entry).is_some() {
            return self.toast("Not sent on its own: a value is missing");
        }
        match self.prepare(&entry.request) {
            Ok(prepared) => {
                if let Run::Sending { cancel, .. } = &*entry.run.borrow() {
                    cancel.store(true, Ordering::Relaxed);
                }
                self.deliver(&entry, prepared, environment);
            }
            Err(message) => self.fail(&entry, message),
        }
    }

    fn obstacle(&self, entry: &Entry) -> Option<Obstacle> {
        let request = &entry.request;
        let names = send::variables(request, &|name| self.find(request, name));
        let missing = names.into_iter().filter(|name| self.find(request, name).is_none());
        let (responses, variables): (Vec<_>, Vec<_>) = missing.partition(|name| http::reference(name).is_some());
        if let Some(name) = variables.into_iter().next() {
            return Some(Obstacle::Variable(name));
        }
        let name = responses.first()?;
        let (from, what) = http::reference(name)?;
        let Some(first) = self.named(request, from) else {
            return Some(Obstacle::Other(format!(
                "{{{{{name}}}}} needs one request named “{from}” in this file, or a single one in the project."
            )));
        };
        // `waiting` holds who waits for whom, so a request found there would wait for itself.
        let circular = first.id == entry.id || self.waiting.borrow().iter().any(|(_, then)| *then == first.id);
        if circular {
            return Some(Obstacle::Other(format!(
                "“{from}” needs the response to this request, and the other way round."
            )));
        }
        if matches!(*first.run.borrow(), Run::Sending { .. }) {
            return Some(Obstacle::Other(format!("Still waiting for the response to “{from}”.")));
        }
        let why = match self.latest(&first) {
            Some(answer) => {
                format!("“{from}” answered {}, but its response has no {what}. Send it again?", answer.response.status)
            }
            None => format!("This request needs the response to “{from}”. Send that first?"),
        };
        Some(Obstacle::Response(first.id, why))
    }

    fn prepare(&self, request: &Request) -> Result<send::Prepared, String> {
        let path = self.root.join(&request.file);
        let find = |name: &str| match self.find(request, name) {
            Some(found) => Some(found.value),
            None => send::dynamic(name),
        };
        send::prepare(request, path.parent().unwrap_or(&self.root), &find)
    }

    fn finish(self: &Rc<Self>, finished: &Finished) {
        let entry = self.entries.borrow().iter().find(|entry| entry.id == finished.id).cloned();
        let Some(entry) = entry else { return };
        let current =
            matches!(&*entry.run.borrow(), Run::Sending { cancel, .. } if Arc::ptr_eq(cancel, &finished.cancel));
        if current {
            let run = finished.result.clone().map_or_else(Run::Failed, Run::Done);
            let answered = matches!(run, Run::Done(_));
            self.set_run(&entry, run);
            self.send_waiting(entry.id, answered);
        }
    }

    /// Shows why a request could not be sent. Whatever waited for it is not sent either.
    fn fail(self: &Rc<Self>, entry: &Rc<Entry>, message: String) {
        self.waiting.borrow_mut().clear();
        self.set_run(entry, Run::Failed(message));
    }

    /// Goes on with the request that waited for the response to `id`.
    fn send_waiting(self: &Rc<Self>, id: u64, answered: bool) {
        let at = self.waiting.borrow().iter().position(|(first, _)| *first == id);
        let Some((_, then)) = at.map(|at| self.waiting.borrow_mut().remove(at)) else { return };
        let busy = self.selected.get() != Some(id) || self.editing.get() || self.overlay.borrow().is_some();
        if answered && !busy {
            self.select(Some(then));
            self.send();
        } else {
            // Whoever moved on does not want to be pulled back, and without the response there is nothing to send.
            self.waiting.borrow_mut().clear();
            if answered {
                self.toast("The request that waited was not sent");
            }
        }
    }

    fn set_run(self: &Rc<Self>, entry: &Rc<Entry>, run: Run) {
        let answered = matches!(run, Run::Done(_) | Run::Failed(_));
        if let Run::Done(answer) = &run {
            let mut answers = entry.answers.borrow_mut();
            if answers.len() == KEPT {
                answers.remove(0);
            }
            answers.push(answer.clone());
        }
        *entry.run.borrow_mut() = run;
        let sending = self.entries.borrow().iter().any(|entry| matches!(*entry.run.borrow(), Run::Sending { .. }));
        if !sending {
            self.spinner.take();
        } else if self.spinner.borrow().is_none() {
            let ui = self.clone();
            let ticking = self.app.on_animation_tick(12.5, move |_, tick| {
                ui.frame.set((ui.frame.get() + tick.ticks as usize) % SPINNER.len());
                ui.show_rows();
                if matches!(ui.run(), Run::Sending { .. }) {
                    ui.show_status();
                }
            });
            *self.spinner.borrow_mut() = Some(ticking);
        }
        self.show_rows();
        if self.selected.get() == Some(entry.id) {
            self.unpipe();
            self.back.set(0);
            // Whoever sends from the request wants to see the answer.
            if answered && self.tab.get() == Tab::Request {
                self.tab.set(Tab::Body);
            }
            self.show_status();
            self.show_content();
        }
    }

    // Copying.

    fn copy(self: &Rc<Self>, text: &str, message: &str, has_secrets: bool) {
        if !self.to_clipboard(text) {
            return self.toast("Could not copy");
        }
        self.toast(&format!("{message}{}", if has_secrets { ", with credentials" } else { "" }));
    }

    #[cfg(not(test))]
    fn to_clipboard(&self, text: &str) -> bool {
        self.app.copy_to_clipboard(text)
    }

    #[cfg(test)]
    fn to_clipboard(&self, text: &str) -> bool {
        self.copied.replace(text.into());
        true
    }

    /// What the mouse selected, with the secrets instead of their dots. `None` if there are no secrets in it.
    fn reveal_selected(&self, selected: &str) -> Option<String> {
        let mut real = None;
        let part = self.url.selected_text();
        if !part.is_empty() {
            let (shown, secrets) = (self.url.text(), self.url_secrets.borrow());
            // The URL does not tell where the selection is. If it could be several places, all of it is copied.
            let places = shown.char_indices().filter(|(at, _)| shown[*at..].starts_with(&part));
            let mut found: Vec<_> =
                places.map(|(at, _)| secret::reveal(&shown, &secrets, at..at + part.len())).collect();
            if found.iter().any(|(_, has_secrets)| *has_secrets) {
                found.dedup_by(|a, b| a.0 == b.0);
                let (all, _) = secret::reveal(&shown, &secrets, 0..shown.len());
                real = Some(selected.replacen(&part, if let [(one, _)] = &found[..] { one } else { &all }, 1));
            }
        }
        // The last, as the viewer may also have an older selection of its own, which is not in the text.
        if let Some((shown, secret)) = self.viewer.selected_secret() {
            let text = real.as_deref().unwrap_or(selected);
            if text.contains(&shown) {
                real = Some(text.replacen(&shown, &secret, 1));
            }
        }
        real
    }

    fn copy_body(self: &Rc<Self>) {
        match self.run() {
            Run::Done(shown) if shown.text.as_ref().is_some_and(|text| !text.is_empty()) => {
                self.copy(shown.text.as_deref().unwrap_or_default(), "Copied the response body", false);
            }
            _ => self.toast("There is no response body to copy"),
        }
    }

    fn copy_curl(self: &Rc<Self>) {
        let Some(entry) = self.entry() else { return };
        match self.prepare(&entry.request) {
            Ok(prepared) => self.copy(&prepared.curl(), "Copied as cURL", prepared.has_secrets),
            Err(message) => self.toast(&message),
        }
    }

    // Adding requests.

    /// Takes a pasted curl command, wherever no text field is waiting for the text.
    fn paste(self: &Rc<Self>, text: &str) {
        let is_command = text.trim_start().strip_prefix("curl").is_some_and(|rest| rest.starts_with([' ', '\\', '\t']));
        if !is_command || self.loading.get() || self.editing.get() || self.overlay.borrow().is_some() {
            return;
        }
        let text = match curl::import(text) {
            Ok(text) => text,
            Err(problem) => return self.toast(&format!("Could not add the curl command: {problem}")),
        };
        let file = self.entry().map_or("requests.http".into(), |entry| entry.request.file.clone());
        let secret = ["authorization:", "cookie:", "token", "api-key"].iter().any(|word| {
            text.to_lowercase().lines().take_while(|line| !line.is_empty()).any(|line| line.contains(word))
        });
        let warning = if secret { "\n\nIt seems to hold credentials. Do not commit them." } else { "" };
        let request = text.lines().find(|line| !line.starts_with('#')).unwrap_or_default();
        self.confirm(&format!("Add this to {file}?"), &format!("{request}{warning}"), Confirmed::Add { file, text });
    }

    fn add(self: &Rc<Self>, file: String, text: &str) {
        let path = self.root.join(&file);
        let added =
            std::fs::OpenOptions::new().read(true).append(true).create(true).open(&path).and_then(|mut opened| {
                let mut before = Vec::new();
                opened.read_to_end(&mut before)?;
                let gap = match before.last() {
                    None => "",
                    Some(b'\n') => "\n",
                    Some(_) => "\n\n",
                };
                opened.write_all(format!("{gap}###\n{text}").as_bytes())
            });
        match added {
            Ok(()) => {
                self.toast(&format!("Added to {file}"));
                *self.added.borrow_mut() = Some(file);
            }
            Err(error) => self.toast(&format!("Could not write to {file}: {error}")),
        }
    }

    fn select_added(self: &Rc<Self>) {
        let Some(file) = self.added.take() else { return };
        let last = self.entries.borrow().iter().rev().find(|entry| entry.request.file == file).map(|entry| entry.id);
        match last {
            Some(id) => {
                self.clear_filter();
                self.select(Some(id));
            }
            // Something else changed first.
            None => *self.added.borrow_mut() = Some(file),
        }
    }

    // The editor.

    /// Opens the request's file in the user's editor, on the character under the cursor if the request shows.
    fn edit(self: &Rc<Self>) {
        let Some(entry) = self.entry() else { return };
        let request = &entry.request;
        let (line, column) = self.place_in_request();
        self.open_editor(&Path::new(".").join(&request.file), request.first_line + line, column + 1);
    }

    /// The line and the byte in it that the cursor is on, as the request is in the file.
    fn place_in_request(&self) -> (usize, usize) {
        if self.pane.get() != Pane::Content || self.shown_tab() != Tab::Request {
            return (0, 0);
        }
        let (line, column) = self.viewer.cursor();
        (line, self.filled.borrow().get(line).map_or(0, |filled| filled.source_of(column)))
    }

    fn open_editor(self: &Rc<Self>, path: &Path, line: usize, column: usize) {
        let mut editor = ["VISUAL", "EDITOR"].iter().filter_map(|name| std::env::var(name).ok());
        let editor = editor.find(|name| !name.trim().is_empty()).unwrap_or("vim".into());
        let place = editor_place(&editor, line, column);
        // The variables may carry arguments, so a shell splits them, as Git does.
        let mut command = Command::new("sh");
        command.args(["-c", &format!(r#"exec {editor} "$@""#), "sh", &place]).arg(path).current_dir(&self.root);
        let terminal = TerminalView::new(&self.app).grow(1.0);
        let ui = self.clone();
        terminal.on_exit(move |_, status| {
            let ui = ui.clone();
            // The terminal is still running this handler, so remove it afterwards.
            ui.app.clone().defer(move |_| {
                ui.close_editor();
                if !status.success() {
                    ui.toast("The editor closed with an error. Check $EDITOR.");
                }
            });
        });
        self.editing.set(true);
        self.editor.add(&terminal);
        self.set_focusable(false);
        self.arrange();
        terminal.focus();
        if let Err(error) = terminal.spawn(command) {
            self.close_editor();
            self.toast(&format!("Could not start the editor: {error}"));
        }
    }

    /// While the editor is open, clicks beside it must not take its keys away.
    fn set_focusable(&self, focusable: bool) {
        self.list.focusable(focusable);
        self.filter.focusable(focusable);
        self.viewer.focusable(focusable);
    }

    fn close_editor(&self) {
        self.editing.set(false);
        self.editor.clear();
        self.opened.take();
        self.set_focusable(true);
        self.set_pane(self.pane.get());
    }

    // Variables.

    /// Opens a dialog with every variable of the request. Starts on `first`, else on the one under the cursor.
    fn set_variables(self: &Rc<Self>, first: Option<&str>, after: AfterSaving) {
        let Some(entry) = self.entry() else { return };
        let (request, app, theme) = (&entry.request, &self.app, self.theme);
        let mut names = send::variables(request, &|name| self.find(request, name));
        // Those come from sending the other request.
        names.retain(|name| http::reference(name).is_none());
        if names.is_empty() {
            return self.toast("This request has no variables");
        }
        let under_cursor = (self.pane.get() == Pane::Content).then(|| self.variable_under_cursor()).flatten();
        let start = first.map(str::to_owned).or(under_cursor);
        let width = names.iter().map(|name| name.chars().count()).max().unwrap_or(0).clamp(8, 28) as u32 + 2;
        let rows = View::new(app);
        let mut fields = Vec::new();
        for name in names {
            let found = self.find(request, &name);
            let source = match found.as_ref().map(|found| found.source) {
                None => "not set".fg(theme.error),
                Some(Source::Changed) => "changed".fg(theme.accent),
                Some(Source::Request) => "from the file".fg(theme.muted),
                Some(Source::Environment | Source::Response) => "environment".fg(theme.muted),
            };
            let input = Input::new(app).max_length(100_000).bind("ctrl+v", EditorAction::Paste).grow(1.0);
            input.set_value(found.map(|found| found.value).unwrap_or_default());
            let label = Text::new(app, &name).wrap(WrapMode::None).truncate(true).width(width).shrink(0.0);
            let source = Text::new(app, source).width(15).align(Alignment::Right).shrink(0.0);
            let row = View::new(app).row().shrink(0.0).child(&label).child(&input);
            let dots = (self.hiding.get() && secret::in_variable(&name)).then(|| {
                let dots = Text::new(app, secret::DOTS).selectable(false).grow(1.0).mouse_pointer(MousePointer::TEXT);
                let (ui, at) = (self.clone(), fields.len());
                dots.on_click(move |_, _| {
                    if let Some(Overlay::Variables(_, fields, _)) = &*ui.overlay.borrow() {
                        fields[at].focus();
                    }
                });
                row.add(&dots);
                let ui = self.clone();
                input.on_focus(move |_, focused| {
                    if let Some(Overlay::Variables(_, fields, _)) = &*ui.overlay.borrow()
                        && let Some(field) = fields.get(at)
                    {
                        field.show(focused);
                    }
                });
                dots
            });
            rows.add(&row.child(&source));
            let field = Field { name, input, dots };
            field.show(false);
            fields.push(field);
        }
        let action = if after == AfterSaving::Send { " Save and send   " } else { " Save   " };
        let key = |key: &'static str| key.fg(theme.foreground);
        let hint = Text::new(
            app,
            vec![
                key("enter"),
                action.into(),
                key("tab"),
                " Next   ".into(),
                key("ctrl+r"),
                " Reset   ".into(),
                key("esc"),
                " Cancel".into(),
            ],
        );
        rows.add(&hint.fg(theme.muted).margin_edge(Edge::Top, 1));
        let title = format!("Variables in {}", self.store.borrow().environment);
        let view = self.overlay_view(&title, 92, &rows);
        let focus = fields.iter().position(|field| Some(&field.name) == start.as_ref()).unwrap_or(0);
        fields[focus].focus();
        *self.overlay.borrow_mut() = Some(Overlay::Variables(view, fields, after));
    }

    fn variable_under_cursor(&self) -> Option<String> {
        let (line, column) = self.viewer.cursor();
        let filled = self.filled.borrow();
        filled.get(line)?.parts.iter().find(|part| part.range.contains(&column)).map(|part| part.name.clone())
    }

    fn save_variables(self: &Rc<Self>) {
        let Some(entry) = self.entry() else { return self.close_overlay() };
        let request = &entry.request;
        let (changes, after) = match &*self.overlay.borrow() {
            Some(Overlay::Variables(_, fields, after)) => {
                let values = fields.iter().map(|field| (field.name.clone(), field.input.value()));
                (values.collect::<Vec<_>>(), *after)
            }
            _ => return,
        };
        for (name, value) in changes {
            let found = self.find(request, &name);
            // A field has no line breaks. A value must not lose them unless it is changed.
            if found.as_ref().is_some_and(|found| found.value.replace(['\n', '\r'], "") == value) {
                continue;
            }
            let original = self.original(request, &name).map(|found| found.value);
            let same = original.as_ref() == Some(&value) || original.is_none() && value.is_empty();
            let scope = found.map(|found| found.scope).unwrap_or_default();
            self.store.borrow_mut().set(&scope, &name, (!same).then_some(value));
        }
        let saved = self.store.borrow().save();
        self.close_overlay();
        self.show_request();
        if let Err(error) = saved {
            self.toast(&format!("Kept until you quit, but could not be saved: {error}"));
        }
        let ready = send::variables(request, &|name| self.find(request, name))
            .iter()
            .all(|name| http::reference(name).is_some() || self.find(request, name).is_some());
        if after == AfterSaving::Send {
            if ready {
                self.send();
            } else {
                self.waiting.borrow_mut().clear();
                self.toast("Not sent: a variable is not set");
            }
        }
    }

    // Overlays and messages.

    fn overlay_key(self: &Rc<Self>, key: &KeyEvent) -> bool {
        let move_by = match key.code {
            KeyCode::Tab | KeyCode::Down => 1,
            KeyCode::BackTab | KeyCode::Up => -1,
            _ => 0,
        };
        let mut reset = None;
        if matches!(&*self.overlay.borrow(), Some(Overlay::Confirm(..))) {
            // Not enter: whoever presses it twice by accident must not agree to anything.
            if key.matches("y") {
                let overlay = self.overlay.take();
                if let Some(Overlay::Confirm(view, confirmed)) = overlay {
                    view.detach();
                    self.set_pane(self.pane.get());
                    self.go_on(confirmed);
                }
            } else if ["escape", "n", "q"].iter().any(|name| key.matches(*name)) {
                self.close_overlay();
                self.waiting.borrow_mut().clear();
            }
            return true;
        }
        match &*self.overlay.borrow() {
            Some(Overlay::Variables(_, fields, _)) => {
                let at = fields.iter().position(|field| field.input.is_focused()).unwrap_or(0);
                if move_by != 0 {
                    let to = (at as isize + move_by).rem_euclid(fields.len() as isize) as usize;
                    fields[to].focus();
                    return true;
                }
                if key.matches("ctrl+r") {
                    reset = Some((fields[at].name.clone(), fields[at].input.clone()));
                } else if !matches!(key.code, KeyCode::Escape | KeyCode::Enter) {
                    return false;
                }
            }
            _ => {
                if !["escape", "q", "?", "E"].iter().any(|name| key.matches(*name)) {
                    return false;
                }
            }
        }
        if let Some((name, input)) = reset {
            let original = self.entry().and_then(|entry| self.original(&entry.request, &name));
            input.set_value(original.map(|found| found.value).unwrap_or_default());
        } else if key.code == KeyCode::Enter {
            self.save_variables();
        } else {
            if matches!(&*self.overlay.borrow(), Some(Overlay::Variables(..))) {
                self.waiting.borrow_mut().clear();
            }
            self.close_overlay();
        }
        true
    }

    fn overlay_view(&self, title: &str, width: u32, content: &impl Widget) -> View {
        let theme = self.theme;
        let panel = View::new(&self.app)
            .border(BorderStyle::Rounded)
            .border_color(theme.accent)
            .title(format!(" {title} "))
            .bg(theme.surface)
            .padding_x(2)
            .padding_y(1)
            .width(width.min(u32::from(self.app.size().0)))
            .child(content);
        let backdrop = View::new(&self.app)
            .absolute()
            .position(Edge::Left, 0)
            .position(Edge::Top, 0)
            .size(Length::percent(100.0), Length::percent(100.0))
            .justify(Justify::Center)
            .align_items(Align::Center)
            .z_index(10)
            .bg(theme.background.with_alpha(170))
            .child(&panel);
        self.app.root().add(&backdrop);
        backdrop
    }

    /// Asks a question that `y` answers with yes.
    fn confirm(&self, title: &str, question: &str, confirmed: Confirmed) {
        let theme = self.theme;
        let hint = vec!["y".fg(theme.foreground), " Yes   ".into(), "esc".fg(theme.foreground), " Cancel".into()];
        let content = View::new(&self.app)
            .child(&Text::new(&self.app, question))
            .child(&Text::new(&self.app, hint).fg(theme.muted).margin_edge(Edge::Top, 1));
        let view = self.overlay_view(title, 76, &content);
        *self.overlay.borrow_mut() = Some(Overlay::Confirm(view, confirmed));
        self.app.blur();
    }

    fn go_on(self: &Rc<Self>, confirmed: Confirmed) {
        match confirmed {
            Confirmed::SendFirst { first, then } => {
                self.waiting.borrow_mut().push((first, then));
                self.select(Some(first));
                self.send();
            }
            Confirmed::Add { file, text } => self.add(file, &text),
            Confirmed::Send { id, prepared, environment } => {
                let entry = self.entries.borrow().iter().find(|entry| entry.id == id).cloned();
                if let Some(entry) = entry {
                    self.deliver(&entry, prepared, environment);
                }
            }
        }
    }

    fn close_overlay(&self) {
        if let Some(Overlay::Plain(view) | Overlay::Variables(view, ..) | Overlay::Confirm(view, _)) =
            self.overlay.take()
        {
            view.detach();
        }
        self.set_pane(self.pane.get());
    }

    fn show_keys(&self) {
        // In a low window it scrolls, rather than leaving keys out.
        let room = u32::from(self.app.size().1).saturating_sub(4).max(1);
        let keys = ScrollBox::new(&self.app).height((KEYS.len() as u32).min(room));
        for (key, action) in KEYS {
            let key = Text::new(&self.app, *key).fg(self.theme.accent).width(18);
            let key = if action.is_empty() { key.fg(self.theme.foreground).bold() } else { key };
            keys.add(
                &View::new(&self.app).row().height(1).shrink(0.0).child(&key).child(&Text::new(&self.app, *action)),
            );
        }
        let view = self.overlay_view("Keys", 68, &keys);
        *self.overlay.borrow_mut() = Some(Overlay::Plain(view));
        keys.focus();
    }

    fn pick_environment(self: &Rc<Self>) {
        let names = self.project.borrow().environments.names.clone();
        if names.len() < 2 {
            return self.toast(&format!("Add more environments to {}", crate::env::FILE));
        }
        let current = names.iter().position(|name| *name == self.store.borrow().environment).unwrap_or(0);
        let height = names.len().min(12) as u32;
        let select = Select::new(&self.app).options(names).show_description(false).select(current).height(height);
        let ui = self.clone();
        select.on_select(move |_, _, option| {
            ui.store.borrow_mut().environment = option.name.clone();
            let saved = ui.store.borrow().save();
            if let Err(error) = saved {
                ui.toast(&format!("Could not remember the environment: {error}"));
            }
            ui.show_environment();
            ui.show_request();
            let ui = ui.clone();
            ui.app.clone().defer(move |_| ui.close_overlay());
        });
        let view = self.overlay_view("Environment", 48, &select);
        *self.overlay.borrow_mut() = Some(Overlay::Plain(view));
        select.focus();
    }

    fn show_environment(&self) {
        let environment = self.store.borrow().environment.clone();
        let asks_first = self.asks_first(&environment);
        let color = if asks_first { self.theme.error } else { self.theme.foreground };
        self.environment_name.set_text(environment.fg(color).bold());
    }

    fn show_notice(&self) {
        let (text, color) = {
            let project = self.project.borrow();
            match &project.problem {
                Some(problem) => (problem.clone(), self.theme.error),
                None if project.files == 1 => ("Watching 1 file".into(), self.theme.muted),
                None => (format!("Watching {} files", project.files), self.theme.muted),
            }
        };
        self.set_notice(&text, color);
    }

    fn set_notice(&self, text: &str, color: Color) {
        self.notice.set_text(text).fg(color);
        self.notice_width.set(text.chars().count());
        self.show_focus();
    }

    /// Shows a message in the corner for a moment.
    fn toast(self: &Rc<Self>, message: &str) {
        self.set_notice(message, self.theme.warning);
        let ui = self.clone();
        let timer = self.app.set_timeout(Duration::from_secs(3), move |_| {
            ui.toast.set(None);
            ui.show_notice();
        });
        if let Some(previous) = self.toast.replace(Some(timer)) {
            self.app.cancel_timer(previous);
        }
    }
}

/// Text put together from pieces, some with a style.
#[derive(Default)]
struct Marked {
    text: String,
    marks: Vec<(Range<usize>, Style)>,
    /// Where secrets are, to put dots there.
    secrets: Vec<Range<usize>>,
}

impl Marked {
    fn push(&mut self, text: &str, style: Option<Style>) {
        let start = self.text.len();
        self.text += text;
        if let Some(style) = style {
            self.marks.push((start..self.text.len(), style));
        }
    }
}

/// Whether a placeholder will have a value when the request is sent.
fn is_known(part: &send::Part) -> bool {
    part.set || send::dynamic(&part.name).is_some()
}

/// The argument that opens an editor at a place. `+N` works in most, and Vim can go to a column too.
fn editor_place(editor: &str, line: usize, column: usize) -> String {
    let program = editor.split_whitespace().next().unwrap_or_default();
    let name = program.rsplit('/').next().unwrap_or_default();
    if ["vi", "vim", "nvim", "mvim"].contains(&name) {
        format!("+call cursor({line},{column})")
    } else {
        format!("+{line}")
    }
}

/// For each new request, the old one it continues: the same one if it is still there, else the one in its place.
fn carry_over(old: &[&Request], new: &[Request]) -> Vec<Option<usize>> {
    let mut free = vec![true; old.len()];
    let mut from: Vec<Option<usize>> = vec![None; new.len()];
    let same =
        |a: &Request, b: &Request| a.file == b.file && a.name == b.name && a.method == b.method && a.url == b.url;
    for (request, from) in new.iter().zip(&mut from) {
        *from = old.iter().zip(&free).position(|(old, free)| *free && same(old, request));
        if let Some(index) = *from {
            free[index] = false;
        }
    }
    for (index, request) in new.iter().enumerate() {
        if from[index].is_none() {
            let place = new[..index].iter().filter(|other| other.file == request.file).count();
            let in_place = (0..old.len()).filter(|&at| old[at].file == request.file).nth(place);
            if let Some(at) = in_place.filter(|&at| free[at]) {
                free[at] = false;
                from[index] = Some(at);
            }
        }
    }
    from
}

fn ago(time: Duration) -> String {
    match time.as_secs() {
        seconds @ 0..60 => format!("{seconds} s ago"),
        seconds @ 60..3600 => format!("{} min ago", seconds / 60),
        seconds => format!("{} h ago", seconds / 3600),
    }
}

fn milliseconds(ms: f64) -> String {
    if ms < 10.0 { format!("{ms:.1} ms") } else { format!("{ms:.0} ms") }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1000.0),
        _ => format!("{:.1} MB", bytes as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{send, theme, watch};
    use opentui::testing::TestApp;
    use std::fs;

    struct Test {
        app: TestApp,
        ui: Rc<Ui>,
        folder: PathBuf,
    }

    impl Drop for Test {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }

    fn start(name: &str, width: u16) -> Test {
        start_with(name, width, "")
    }

    /// Like `start`, with `more` at the end of the environment file.
    fn start_with(name: &str, width: u16, more: &str) -> Test {
        let folder = std::env::temp_dir().join(format!("httpick-ui-{name}-{}", std::process::id()));
        let root = folder.join("project");
        fs::create_dir_all(root.join("api")).unwrap();
        let host = send::tests::echo_server();
        fs::write(
            root.join("api/horses.http"),
            "### Show horse\nGET {{domain}}/json/{{horse_id}}\nAccept: application/json\n\n### Slow one\nGET {{domain}}/slow\n",
        )
        .unwrap();
        fs::write(root.join("other.http"), "### Create\nPOST {{domain}}/new\n\n{\"name\": \"{{name}}\"}\n").unwrap();
        fs::write(
            root.join(crate::env::FILE),
            format!("shared:\n  horse_id: 7\nlocal:\n  domain: http://{host}\nstage:\n  domain: http://stage\n{more}"),
        )
        .unwrap();
        let app = TestApp::with_options(width, 36, AppOptions::default().with_theme(theme::DARK));
        let store = Store::open_in(folder.join("state")).unwrap();
        let ui = Ui::build(app.app(), root.clone(), store);
        assert!(app.render().text().contains("Searching for .http and .rest files"));
        watch::start(root, app.app().proxy());
        assert!(app.wait_until(Duration::from_secs(10), || !ui.loading.get()));
        app.render();
        Test { app, ui, folder }
    }

    impl Test {
        fn screen(&self) -> String {
            self.app.render().text()
        }

        fn press(&self, keys: &str) {
            for key in keys.split(' ') {
                self.app.press(key);
                self.app.render();
            }
        }

        fn expect(&self, text: &str) {
            let screen = self.screen();
            assert!(screen.contains(text), "“{text}” is not in\n{screen}");
        }

        fn answered(&self) {
            assert!(self.app.wait_until(Duration::from_secs(10), || !matches!(self.ui.run(), Run::Sending { .. })));
        }
    }

    #[test]
    fn sends_and_opens_every_tab() {
        let test = start("tabs", 130);
        for (key, text) in [("4", "Nothing yet"), ("2", "Nothing yet"), ("3", "Accept: application/json")] {
            test.press(key);
            test.expect(text);
        }
        test.press("enter");
        test.expect("Sending");
        test.answered();
        test.expect("200 OK");
        test.expect("\"name\": \"Star\"");
        test.press("tab");
        test.expect("X-Test: yes");
        test.press("tab");
        test.expect("/json/7");
        test.press("tab");
        test.expect("127.0.0.1");
        test.press("shift+tab");
        assert_eq!(test.ui.shown_tab(), Tab::Request);
    }

    #[test]
    fn shows_what_it_loads() {
        let test = start("startup", 130);
        // Back to the start, as the first load is over too soon to look at.
        test.ui.loading.set(true);
        test.ui.startup.visible(true);
        test.ui.screen.visible(false);
        test.ui.show_progress(&Progress::Searching { folder: "api/v1".into(), found: 3 });
        test.expect("3 files found");
        test.expect("api/v1");
        test.ui.show_progress(&Progress::Reading { file: "api/horses.http".into(), at: 2, files: 5 });
        test.expect("Loading file 2 of 5");
        test.expect("api/horses.http");
        // Nothing to act on yet.
        test.press("enter / E ?");
        test.expect("Loading file 2 of 5");
    }

    #[test]
    fn takes_new_values_when_the_file_can_be_read() {
        let test = start("warning", 130);
        let root = test.folder.join("project");
        std::process::Command::new("git").args(["init", "-q"]).current_dir(&root).status().unwrap();
        // Git does not ignore the file, so it comes with a warning, and it names no environment.
        fs::write(root.join(crate::env::FILE), "shared:\n  confirm: true\n").unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.asks_first("default")));
        assert!(test.ui.project.borrow().problem.is_some());
        // Deleted, next to a JetBrains file, which comes with a hint.
        fs::write(root.join(crate::env::JETBRAINS[0]), "{}").unwrap();
        fs::remove_file(root.join(crate::env::FILE)).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || !test.ui.asks_first("default")));
        assert!(test.ui.project.borrow().problem.is_some());
    }

    #[test]
    fn reports_a_timeout_it_cannot_read() {
        let test = start("timeout", 130);
        let file = test.folder.join("project/z.http");
        fs::write(&file, "### Patient\n# @timeout 2 h\nGET {{domain}}/json\n").unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 4));
        test.press("G");
        let warning = "@timeout \"2 h\" ignored, no time limit";
        test.expect(warning);
        test.press("enter");
        test.answered();
        test.expect("200 OK");
        test.expect(warning);
    }

    /// Adds a request with made-up secrets and selects it.
    fn start_with_secrets(name: &str) -> Test {
        let test = start(name, 130);
        let text = "### Secrets\n@api_token = made-up\n@plain = harmless\n@base = {{domain}}/new?key={{api_token}}\n\
            # X-Api-Key: old-one\nPOST {{base}}&q={{plain}}&token=literal\nAuthorization: Bearer x://y {{plain}}\n\
            Cookie: id={{plain}}\nX-Secret: {{missing}}\nX-Url: {{plain}}\n\n{\"a\": \"{{API_TOKEN}}{{api_token}}\", \"token\": \"body\"}\n";
        fs::write(test.folder.join("project/z.http"), text).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 4));
        test.press("G");
        test
    }

    #[test]
    fn hides_secrets_until_told_to_show_them() {
        let test = start_with_secrets("secrets");
        let masked = [
            "/new?key=••••••••&q=harmless&token=literal",
            "@api_token = ••••••••",
            "# X-Api-Key: ••••••••",
            "Authorization: Bearer ••••••••",
            "Cookie: ••••••••",
            "X-Secret: {{missing}}",
            "X-Url: harmless",
            "{\"a\": \"{{API_TOKEN}}••••••••\", \"token\": \"body\"}",
        ];
        let secrets = ["made-up", "old-one", "x://y", "id="];
        masked.iter().for_each(|text| test.expect(text));
        let screen = test.screen();
        assert!(!secrets.iter().any(|secret| screen.contains(secret)), "{screen}");
        assert_eq!(screen.matches("/new?key=••••••••&q").count(), 2, "{screen}");

        // From the list, then from the view.
        test.press("*");
        for shown in ["key=made-up&q", "@api_token = made-up", "# X-Api-Key: old-one", "Bearer x://y harmless"] {
            test.expect(shown);
        }
        test.press("tab *");
        masked.iter().for_each(|text| test.expect(text));
        // In a text field it is just text.
        test.press("/ *");
        assert_eq!(test.ui.search.value(), "*");
        test.press("escape escape / *");
        assert_eq!(test.ui.filter.value(), "*");
        assert!(!test.screen().contains("made-up"));
    }

    #[test]
    fn hides_secrets_in_the_timing_tab() {
        let test = start("timing-url", 130);
        // The space is encoded on the way, so the URL curl reports holds another text than the variable.
        let text =
            "### in\n@api_token = made up\n@plain = harmless\nGET {{domain}}/json?key={{api_token}}&q={{plain}}\n";
        fs::write(test.folder.join("project/z.http"), text).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 4));
        test.press("G enter");
        test.answered();
        test.press("4");
        test.expect("/json?key=••••••••&q=harmless");
        assert!(!test.screen().contains("made%20up"), "{}", test.screen());
        test.press("*");
        test.expect("/json?key=made%20up&q=harmless");
    }

    #[test]
    fn hides_secrets_in_response_headers() {
        let test = start("set-cookie", 130);
        fs::write(test.folder.join("project/z.http"), "### in\nGET {{domain}}/login\n").unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 4));
        test.press("G enter");
        test.answered();
        test.press("2");
        test.expect("Set-Cookie: ••••••••");
        test.expect("Connection: close");
        assert!(!test.screen().contains("session=abc"));
        test.press("*");
        test.expect("Set-Cookie: session=abc; HttpOnly");
    }

    #[test]
    fn copies_and_sends_real_secrets() {
        let test = start_with_secrets("copy-secrets");
        let copied = || test.ui.copied.borrow().clone();
        fs::write(test.folder.join("project/y.http"), "GET {{domain}}/json\n").unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 5));

        // The request line: a harmless part, then a part of the dots with what follows.
        test.press("3 j j j j w v l l y");
        test.expect("Copied");
        assert!(!test.screen().contains("with credentials"));
        test.press("/");
        test.app.type_text("•");
        // From the third of eight dots to the `q`.
        test.press("enter l l v l l l l l l l y");
        assert_eq!(copied(), "made-up&q");
        test.expect("Copied, with credentials");
        test.press("escape y");
        assert!(copied().starts_with("POST http://") && copied().ends_with("key=made-up&q=harmless&token=literal"));
        test.press("Y");
        assert_eq!(copied(), {
            let filled = test.ui.filled.borrow();
            filled.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n")
        });
        assert!(copied().contains("Bearer x://y harmless") && !copied().contains('•'));

        // The mouse copies on its own. Cells of the URL line, then of the same dots in the view.
        let drag = |line: &str| {
            let screen = test.screen();
            let (row, text) = screen.lines().enumerate().find(|(_, text)| text.contains(line)).unwrap();
            let at = text[..text.find("••").unwrap()].chars().count() as u16;
            test.app.drag((at - 1, row as u16), (at + 3, row as u16));
            (at, row as u16)
        };
        for line in ["  http://", "POST http://"] {
            test.ui.copied.take();
            let (at, row) = drag(line);
            assert!(copied().contains("made-up") && !copied().contains('•'), "{line}: {}", copied());
            // It says so as well when they show.
            test.press("* tab shift+tab");
            test.ui.toast("Something else");
            test.app.drag((at, row), (at + 3, row));
            test.expect("Copied, with credentials");
            test.press("*");
        }

        test.press("c");
        test.expect("Copied as cURL, with credentials");
        assert!(copied().contains("key=made-up") && copied().contains("-H 'Cookie: id=harmless'"), "{}", copied());

        // It is sent as it is copied. The answer is what the server got.
        let missing =
            |missing| fs::read_to_string(test.folder.join("project/z.http")).unwrap().replace(missing, "plain");
        fs::write(test.folder.join("project/z.http"), missing("API_TOKEN").replace("{{missing}}", "x")).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.obstacle(&test.ui.entry().unwrap()).is_none()));
        test.press("enter");
        test.answered();
        for sent in ["key=made-up", "Bearer x://y harmless", "{\"a\": \"harmlessmade-up\", \"token\": \"body\"}"] {
            test.expect(sent);
        }

        test.ui.select(test.ui.entries.borrow().iter().find(|entry| entry.request.file == "y.http").map(|it| it.id));
        test.press("c");
        test.expect("Copied as cURL");
        assert!(!test.screen().contains("with credentials"));
    }

    #[test]
    fn copies_the_secret_the_mouse_selected_not_an_older_selection() {
        let test = start_with_secrets("older-selection");
        // All of the dots in `# X-Api-Key: ••••••••`.
        test.press("3 j j j w w w w w w w v l l l l l l l y");
        assert_eq!(*test.ui.copied.borrow(), "old-one");
        test.press("v l l l l l l l");
        let screen = test.screen();
        let (row, line) = screen.lines().enumerate().find(|(_, line)| line.contains("  http://")).unwrap();
        let at = line[..line.find('•').unwrap()].chars().count() as u16;
        test.app.drag((at, row as u16), (at + 7, row as u16));
        assert_eq!(*test.ui.copied.borrow(), "made-up");
    }

    #[test]
    fn copies_what_the_mouse_selects_after_windows_line_ends() {
        let test = start("windows", 130);
        let body = "a\r\nb\r\nüüü";
        let answer = Answer {
            response: Response { status: 200, body: body.into(), ..Response::default() },
            text: Some(body.into()),
            environment: "local".into(),
            at: Instant::now(),
        };
        test.ui.set_run(&test.ui.entry().unwrap(), Run::Done(Arc::new(answer)));
        test.press("1");
        let screen = test.screen();
        let (row, line) = screen.lines().enumerate().find(|(_, line)| line.contains("üüü")).unwrap();
        let at = line[..line.find('ü').unwrap()].chars().count() as u16;
        test.app.drag((at, row as u16), (at + 3, row as u16));
        test.press("y");
        assert_eq!(*test.ui.copied.borrow(), "üüü");
    }

    #[test]
    fn finds_its_place_after_hidden_secrets() {
        let test = start_with_secrets("place");
        let entry = test.ui.entry().unwrap();
        let (at, post) = entry.request.lines.iter().enumerate().find(|(_, line)| line.starts_with("POST")).unwrap();
        test.press("3");
        // Within the dots, and after them in the same line.
        for (search, source) in [("•", "{{base}}"), ("&token", "&token"), ("harmless&", "{{plain}}")] {
            test.ui.viewer.go_to_line(at);
            test.ui.viewer.start_search();
            test.ui.viewer.search(search);
            assert_eq!(test.ui.place_in_request(), (at, post.find(source).unwrap()), "{search}");
        }
        assert_eq!(test.ui.variable_under_cursor().as_deref(), Some("plain"));
        // Hiding keeps the line.
        test.press("*");
        assert_eq!(test.ui.viewer.cursor().0, at);
    }

    #[test]
    fn hides_secrets_in_the_variables_dialog() {
        let test = start_with_secrets("dialog");
        let row = |name: &str| {
            let screen = test.screen();
            screen.lines().find(|line| line.contains(&format!("│  {name} "))).unwrap().to_owned()
        };
        test.press("s");
        // In the order of the request: base, domain, api_token, plain.
        assert!(row("api_token").contains("•••••••• "), "{}", test.screen());
        assert!(row("plain").contains("harmless") && row("base").contains("key={{api_token}}"));
        test.press("tab tab");
        assert!(row("api_token").contains("made-up"));
        test.press("tab");
        assert!(row("api_token").contains("••••••••"));
        test.press("shift+tab");
        assert!(row("api_token").contains("made-up"));

        let stored = || fs::read_to_string(test.folder.join("state/values.yaml")).unwrap_or_default();
        test.press("tab enter");
        assert!(!stored().contains("api_token") && !stored().contains('•'), "{}", stored());
        let value = |name: &str| test.ui.find(&test.ui.entry().unwrap().request, name).unwrap().value;
        assert_eq!(value("api_token"), "made-up");

        // A click opens the field. Its value can be changed, with a `*` in it.
        test.press("s");
        let screen = test.screen();
        let (y, line) = screen.lines().enumerate().find(|(_, line)| line.contains("│  api_token ")).unwrap();
        test.app.click(line[..line.find('•').unwrap()].chars().count() as u16 + 1, y as u16);
        assert!(row("api_token").contains("made-up"));
        test.app.type_text("*2");
        test.press("shift+tab enter");
        assert_eq!(value("api_token"), "made-up*2");
        assert!(stored().contains("made-up*2") && !stored().contains('•'), "{}", stored());

        // A field has a single line, which is no change either.
        let file = test.folder.join("project").join(crate::env::FILE);
        let text = fs::read_to_string(&file).unwrap().replace("horse_id: 7", "horse_id: 7\n  missing: \"a\\nb\"");
        fs::write(&file, text).unwrap();
        let is_there = || test.ui.find(&test.ui.entry().unwrap().request, "missing").is_some();
        assert!(test.app.wait_until(Duration::from_secs(10), is_there));
        test.press("s enter");
        assert_eq!(value("missing"), "a\nb");

        // Without hiding, it is a field like any other.
        test.press("* s");
        assert!(row("api_token").contains("made-up*2"));
    }

    #[test]
    fn cancels() {
        let test = start("cancel", 130);
        test.press("j enter escape");
        test.expect("Not sent yet");
        test.expect("Canceled");
    }

    #[test]
    fn quitting_leaves_nothing_of_a_request_on_its_way() {
        let test = start("quit", 130);
        let file = test.folder.join("project/z.http");
        let body = format!("quitting-{}", std::process::id());
        fs::write(&file, format!("### Upload\nPOST {{{{domain}}}}/slow\n\n{body}\n")).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 4));
        test.press("G enter");
        // Other tests send at the same time, so the body tells which folder is this one's.
        let folder = || {
            let mut folders = fs::read_dir(std::env::temp_dir()).unwrap().flatten().map(|entry| entry.path());
            folders.find(|path| fs::read_to_string(path.join("request")).is_ok_and(|text| text.contains(&body)))
        };
        assert!(test.app.wait_until(Duration::from_secs(10), || folder().is_some()));
        // Still on its way when its request is gone from the list.
        fs::remove_file(file).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 3));
        test.press("q");
        assert!(test.app.is_quitting());
        drop(test);
        assert_eq!(folder(), None);
    }

    #[test]
    fn moves_searches_and_never_types_into_the_view() {
        let test = start("viewer", 130);
        test.press("3");
        let before = test.ui.viewer.cursor();
        assert_eq!(before, (0, 0));
        test.press("j w w l h");
        assert_eq!(test.ui.viewer.cursor(), (1, 8));
        test.press("/");
        test.app.type_text("json");
        test.press("enter");
        test.expect("2 of 2");
        assert_eq!(test.ui.viewer.cursor(), (1, 20));
        test.press("n");
        assert_eq!(test.ui.viewer.cursor().0, 0);
        let text = test.screen();
        test.press("x d p u ctrl+w ctrl+k backspace delete");
        test.app.paste("pasted");
        assert_eq!(test.screen(), text);
        test.press("g V j");
        assert!(test.ui.viewer.is_selecting());
        test.press("escape escape escape");
        assert!(test.ui.pane.get() == Pane::List);
    }

    #[test]
    fn asks_for_missing_variables_then_sends() {
        let test = start("variables", 130);
        test.press("G enter");
        test.expect("Variables in local");
        test.expect("not set");
        test.app.type_text("Rex");
        test.press("enter");
        test.answered();
        test.expect("{\"name\": \"Rex\"}");

        // It is stored outside of the project, and only for this environment.
        let stored = fs::read_to_string(test.folder.join("state/values.yaml")).unwrap();
        assert!(stored.contains("name: \"Rex\"") && !stored.contains("domain"), "{stored}");
        assert!(!fs::read_to_string(test.folder.join("project/other.http")).unwrap().contains("Rex"));

        // Back to nothing.
        test.press("s tab");
        test.expect("changed");
        test.press("ctrl+r enter 3");
        test.expect("{{name}}");
        assert!(!fs::read_to_string(test.folder.join("state/values.yaml")).unwrap().contains("Rex"));
    }

    #[test]
    fn sends_what_a_request_needs_first() {
        let test = start("chain", 130);
        let file = test.folder.join("project/chain.http");
        let text = "@id = {{first.response.body.$.id}}\n### first\nGET {{domain}}/json\n\n\
            ### second\nPOST {{domain}}/new\n\n{{id}} {{first.response.headers.X-Test}}\n\n\
            ### broken\nGET {{domain}}/{{first.response.body.$.nope}}\n\n### self\nGET {{self.response.body}}\n";
        fs::write(file, text).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.app.render().text().contains("self")));
        let choose = |name: &str| {
            let id = test.ui.entries.borrow().iter().find(|entry| entry.request.name == name).unwrap().id;
            test.ui.select(Some(id));
        };
        choose("second");
        // Enter alone never agrees.
        test.press("enter enter");
        test.expect("needs the response to “first”");
        test.press("escape");
        assert!(matches!(test.ui.run(), Run::Unsent) && test.ui.waiting.borrow().is_empty());

        test.press("enter y");
        let done = || test.ui.entry().unwrap().request.name == "second" && matches!(test.ui.run(), Run::Done(_));
        assert!(test.app.wait_until(Duration::from_secs(10), done), "{}", test.screen());
        test.expect("1 yes");

        choose("broken");
        test.press("enter");
        test.expect("answered 200, but its response has no body.$.nope");
        test.press("escape");
        choose("self");
        test.press("enter");
        test.expect("the other way round");

        // A response from one environment is of no use in another.
        test.press("E down enter");
        choose("second");
        test.press("enter");
        test.expect("needs the response to “first”");
    }

    #[test]
    fn asks_before_changing_something() {
        let test = start("confirm", 130);
        let file = test.folder.join("project").join(crate::env::FILE);
        let text = fs::read_to_string(&file).unwrap().replace("local:", "local:\n  confirm: true\n  name: Rex");
        fs::write(file, text).unwrap();
        let asks = || test.ui.project.borrow().environments.asks_first("local");
        assert!(test.app.wait_until(Duration::from_secs(10), asks));
        // Reading goes through.
        test.press("enter");
        test.answered();
        test.expect("200 OK");
        test.press("G enter enter");
        test.expect("Send this in local?");
        assert!(matches!(test.ui.run(), Run::Unsent));
        test.press("escape");
        assert!(matches!(test.ui.run(), Run::Unsent));
        test.press("enter y");
        test.answered();
        test.expect("201 Made");
    }

    #[test]
    fn hides_secrets_in_the_question_before_sending() {
        let test = start("confirm-secrets", 130);
        let file = test.folder.join("project").join(crate::env::FILE);
        let text = fs::read_to_string(&file).unwrap().replace("local:", "local:\n  confirm: true");
        fs::write(file, text).unwrap();
        let request = "### Secrets\n@api_token = made-up\nPOST {{domain}}/new?key={{api_token}}\n";
        fs::write(test.folder.join("project/z.http"), request).unwrap();
        let loaded =
            || test.ui.entries.borrow().len() == 4 && test.ui.project.borrow().environments.asks_first("local");
        assert!(test.app.wait_until(Duration::from_secs(10), loaded));
        test.press("G enter");
        test.expect("Send this in local?");
        assert!(!test.screen().contains("made-up"), "{}", test.screen());
        // The URL line and the Request tab behind, and the question.
        assert_eq!(test.screen().matches("/new?key=••••••••").count(), 3, "{}", test.screen());
        test.press("escape * enter");
        assert_eq!(test.screen().matches("/new?key=made-up").count(), 3, "{}", test.screen());
        test.press("escape * enter y");
        test.answered();
        // The Timing tab has the URL that curl was sent to.
        test.press("4 *");
        test.expect("/new?key=made-up");
    }

    #[test]
    fn asks_when_the_environments_were_never_readable() {
        let test = start_with("broken", 130, "broken: [\n");
        let file = test.folder.join("project/broken.http");
        let host = send::tests::echo_server();
        let write = |path: &str| fs::write(&file, format!("### Remove\nDELETE http://{host}/{path}\n")).unwrap();
        write("new");
        assert!(test.app.wait_until(Duration::from_secs(10), || test.app.render().text().contains("Remove")));
        let id = test.ui.entries.borrow().iter().find(|entry| entry.request.name == "Remove").unwrap().id;
        test.ui.select(Some(id));
        test.press("enter");
        test.expect("Send this in default?");
        assert!(matches!(test.ui.run(), Run::Unsent));
        test.press("escape a");
        write("other");
        let refused = || test.app.render().text().contains("Not sent on its own: default wants a confirmation");
        assert!(test.app.wait_until(Duration::from_secs(10), refused), "{}", test.screen());
        assert!(matches!(test.ui.run(), Run::Unsent));
    }

    #[test]
    fn keeps_and_compares_responses() {
        let test = start("history", 130);
        let entry = test.ui.entry().unwrap();
        for body in ["one\nsame", "two\nsame"] {
            let answer = Answer {
                response: Response { status: 200, body: body.into(), ..Response::default() },
                text: Some(body.into()),
                environment: "local".into(),
                at: Instant::now(),
            };
            test.ui.set_run(&entry, Run::Done(Arc::new(answer)));
        }
        test.expect("two");
        test.press("<");
        test.expect("1 of 2, 0 s ago in local");
        test.expect("one");
        test.press("<");
        test.expect("There is no older response");
        test.press("d");
        test.expect("There is no older response to compare with.");
        test.press(">");
        test.expect("-one");
        test.expect("+two");
        test.press("d");
        assert!(!test.screen().contains("+two"));

        // A failure does not hide what came before it.
        test.ui.set_run(&entry, Run::Failed("no luck".into()));
        test.expect("no luck");
        test.press("<");
        test.expect("2 of 2");
        test.press("<");
        test.expect("1 of 2");
        for _ in 0..KEPT + 3 {
            let shown = test.ui.latest(&entry).unwrap();
            test.ui.set_run(&entry, Run::Done(shown));
        }
        assert_eq!(entry.answers.borrow().len(), KEPT);
    }

    #[test]
    fn adds_a_pasted_curl_command() {
        let test = start("paste", 130);
        let file = test.folder.join("project/api/horses.http");
        let before = fs::read_to_string(&file).unwrap();
        test.app.paste("curl -F a=b http://x/");
        test.expect("does not know curl's option -F");
        test.app.paste("something else");
        assert!(test.ui.overlay.borrow().is_none());

        let command = "curl 'http://example.com/pasted' -H 'Authorization: Bearer x' -d a=1";
        test.app.paste(command);
        test.expect("Add this to api/horses.http?");
        test.expect("credentials");
        test.press("escape");
        assert_eq!(fs::read_to_string(&file).unwrap(), before);

        // The same from the right side, where the text must not end up in the view either.
        test.press("3");
        test.app.paste(command);
        test.press("y");
        assert!(
            fs::read_to_string(&file).unwrap().starts_with(&format!("{before}\n###\nPOST http://example.com/pasted\n"))
        );
        let selected = || test.ui.entry().unwrap().request.title() == "/pasted";
        assert!(test.app.wait_until(Duration::from_secs(10), selected), "{}", test.screen());

        // In a text field it is just text.
        test.press("escape /");
        test.app.paste("curl http://x/");
        assert!(test.ui.overlay.borrow().is_none());
    }

    #[test]
    fn runs_responses_through_commands() {
        let test = start("pipe", 130);
        test.press("|");
        test.expect("There is no response yet");
        test.press("enter");
        test.answered();
        let ended = || test.ui.piped.borrow().as_ref().is_some_and(|piped| piped.result.is_some());
        test.press("|");
        test.app.type_text("tr a-z A-Z");
        test.press("enter");
        assert!(test.app.wait_until(Duration::from_secs(10), ended));
        test.expect("| tr a-z A-Z");
        test.expect("\"NAME\":\"STAR\"");
        test.press("escape");
        test.expect("\"name\": \"Star\"");

        // The last command is still there to change.
        test.press("|");
        test.app.type_text("; exit 4");
        test.press("enter");
        assert!(test.app.wait_until(Duration::from_secs(10), ended));
        test.expect("exit status: 4");
        // Another response is not run through anything.
        test.press("enter");
        assert!(test.ui.piped.borrow().is_none());
        test.answered();
        test.expect("\"name\": \"Star\"");
    }

    #[test]
    fn quitting_ends_a_piped_command() {
        let test = start("quit-pipe", 130);
        test.press("enter");
        test.answered();
        test.press("|");
        test.app.type_text("sleep 30 & echo $! > child; wait");
        test.press("enter");
        let file = test.folder.join("project/child");
        let child = || fs::read_to_string(&file).ok().filter(|pid| pid.ends_with('\n'));
        assert!(test.app.wait_until(Duration::from_secs(10), || child().is_some()));
        let pid = child().unwrap().trim().parse::<u32>().unwrap().to_string();
        let alive = || {
            let mut kill = Command::new("kill");
            kill.args(["-0", &pid]).stderr(std::process::Stdio::null()).status().unwrap().success()
        };
        assert!(alive());
        test.press("q");
        assert!(test.app.is_quitting());
        drop(test);
        // It is no child of ours, so it is gone a moment after it is killed.
        let since = Instant::now();
        while alive() && since.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!alive());
    }

    #[test]
    fn saves_and_opens_responses() {
        let test = start("save", 130);
        test.press("S");
        test.expect("There is no response yet");
        test.press("enter");
        test.answered();
        test.press("S");
        test.expect("Save to");
        test.press("enter");
        let saved = test.folder.join("project/response.json");
        assert!(fs::read_to_string(&saved).unwrap().starts_with("{\"id\":1,"));
        fs::write(&saved, "mine").unwrap();
        test.press("S enter");
        test.expect("Not saved: response.json already exists");
        assert_eq!(fs::read_to_string(&saved).unwrap(), "mine");

        // The copy is there while the editor is open, and gone after.
        let copy = test.ui.write_copy("response.json", "text").unwrap();
        assert_eq!(fs::read_to_string(&copy).unwrap(), "text");
        test.ui.close_editor();
        assert!(!copy.exists());
    }

    #[test]
    fn sends_again_when_the_request_changes() {
        let test = start("resend", 130);
        let file = test.folder.join("project/api/horses.http");
        let text = fs::read_to_string(&file).unwrap();
        let change = |text: &str| {
            fs::write(&file, text).unwrap();
            let loaded = || {
                let entries = test.ui.entries.borrow();
                let read = entries.iter().filter(|entry| entry.request.file == "api/horses.http");
                let read: String = read.flat_map(|entry| entry.request.lines.clone()).collect();
                text.lines().filter(|line| !line.starts_with("###")).all(|line| read.contains(line))
            };
            assert!(test.app.wait_until(Duration::from_secs(10), loaded));
            test.answered();
        };
        let sent = || test.ui.entry().unwrap().answers.borrow().len();
        test.press("a");
        test.expect("sends on change");
        assert_eq!(sent(), 0);
        change(&text.replace("application/json", "text/plain"));
        assert_eq!(sent(), 1);
        // Neither a comment nor another request makes a difference.
        change(&text.replace("Accept: application/json", "# note\nAccept: text/plain").replace("/slow", "/slower"));
        assert_eq!(sent(), 1);
        change(&text.replace("{{horse_id}}", "{{unknown}}"));
        test.expect("a value is missing");
        assert_eq!(sent(), 1);
        change(&text.replace("GET {{domain}}/json", "DELETE {{domain}}/json"));
        test.expect("no longer sends on its own");
        change(&text);
        assert_eq!(sent(), 1);
    }

    #[test]
    fn keeps_cookies_until_told_to_forget() {
        let test = start("cookies", 130);
        let text = "### in\nGET {{domain}}/login\n\n### see\nGET {{domain}}/see\n";
        fs::write(test.folder.join("project/z.http"), text).unwrap();
        assert!(test.app.wait_until(Duration::from_secs(10), || test.ui.entries.borrow().len() == 5));
        test.press("C");
        test.expect("There are no cookies in local");
        test.press("G k enter");
        test.answered();
        test.press("j enter");
        test.answered();
        test.expect("Cookie: session=abc");
        test.press("C");
        test.expect("Forgot the cookies of local");
        test.press("enter");
        test.answered();
        assert!(!test.screen().contains("Cookie: session"));
    }

    #[test]
    fn switches_environment() {
        let test = start("environment", 130);
        test.press("E down enter");
        test.expect("http://stage/json/7");
        assert_eq!(fs::read_to_string(test.folder.join("state/environment")).unwrap(), "stage");
    }

    #[test]
    fn reloads_and_keeps_responses() {
        let test = start("reload", 130);
        test.press("enter");
        test.answered();
        let file = test.folder.join("project/api/horses.http");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, format!("### Brand new\nGET http://x/\n\n{}", text.replace("Slow one", "Renamed"))).unwrap();
        let shows = |text: &str| {
            assert!(test.app.wait_until(Duration::from_secs(10), || test.app.render().text().contains(text)), "{text}");
        };
        shows("Renamed");
        test.expect("Brand new");
        test.expect("200 OK");
        assert_eq!(test.ui.entry().unwrap().request.name, "Show horse");
        fs::write(test.folder.join("project/added.http"), "### Added later\nGET http://x/\n").unwrap();
        shows("Added later");
        fs::write(test.folder.join("project").join(crate::env::FILE), "local: [").unwrap();
        shows("httpick.env.yaml:");
        assert!(!test.ui.asks_first("local"));
        assert_eq!(test.ui.store.borrow().environment, "local");
    }

    #[test]
    fn filters_and_selects() {
        let test = start("filter", 130);
        test.press("/");
        test.app.type_text("post create");
        assert!(!test.screen().contains("Slow one"));
        test.press("escape J");
        assert_eq!(test.ui.entry().unwrap().request.file, "other.http");
        test.press("K");
        assert_eq!(test.ui.entry().unwrap().request.name, "Show horse");
        let row = test.screen().lines().position(|line| line.contains("Slow one")).unwrap();
        test.app.click(12, row as u16);
        assert_eq!(test.ui.entry().unwrap().request.name, "Slow one");
        test.press("/");
        test.app.type_text("nothing like this");
        test.expect("No request matches");
        test.press("enter enter i j c y s 1 2 3 4 tab V y");
    }

    #[test]
    fn shows_one_pane_when_narrow() {
        let test = start("narrow", 70);
        assert!(!test.screen().contains("Not sent yet"));
        test.press("tab");
        test.expect("Not sent yet");
    }

    #[test]
    fn shows_every_key_in_a_low_window() {
        let test = start("keys", 100);
        test.app.resize(100, 20);
        test.press("?");
        test.expect("Send the selected request");
        assert!(!test.screen().contains("or everything"));
        for _ in 0..KEYS.len() {
            test.press("down");
        }
        test.expect("or everything");
        test.press("escape");
        assert!(test.ui.overlay.borrow().is_none() && test.ui.pane.get() == Pane::List);
    }

    #[test]
    fn opens_the_editor_at_the_cursor() {
        assert_eq!(editor_place("/usr/bin/nvim -u NONE", 3, 5), "+call cursor(3,5)");
        assert_eq!(editor_place("nano", 3, 5), "+3");
    }

    #[test]
    fn phase_strip_fills_its_width() {
        for phases in
            [[0.0, 4.0, 11.0, 23.0, 96.0, 2.0], [0.0, 0.0, 0.0, 0.0, 5.0, 0.0], [0.1, 0.1, 0.1, 0.1, 9000.0, 0.1]]
        {
            assert_eq!(phase_cells(phases, 80).iter().sum::<u32>(), 80);
        }
    }
}
