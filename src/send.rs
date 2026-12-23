//! Fills in a request's variables and sends it with the system's `curl`, which brings timings for every phase,
//! proxies, HTTP/2, and the system's certificates.

use crate::env::Found;
use crate::http::{Request, placeholders, reference};
use crate::json;
use crate::secret;
use std::cell::{Cell, RefCell};
use std::fs;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{Read, Write};
use std::ops::Range;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const PHASES: [&str; 6] = ["Redirects", "DNS lookup", "Connect", "TLS handshake", "Waiting", "Download"];

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Milliseconds per phase, in the order of [`PHASES`].
    pub phases: [f64; 6],
    /// Bytes received for the body, before decompression.
    pub received: u64,
    pub protocol: String,
    pub address: String,
    /// The URL that answered, after redirects.
    pub url: String,
    /// Where values of secret-named variables are in `url`.
    pub url_secrets: Vec<Range<usize>>,
    pub redirects: u32,
}

impl Response {
    pub fn total(&self) -> f64 {
        self.phases.iter().sum()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn is_json(&self) -> bool {
        self.header("content-type").is_some_and(|kind| kind.contains("json"))
    }

    /// The body as text, a JSON document laid out in lines. `None` if it is not text.
    pub fn text(&self) -> Option<String> {
        let latin = self.header("content-type").is_some_and(|kind| kind.to_lowercase().contains("iso-8859-1"));
        let text = match std::str::from_utf8(&self.body) {
            Ok(text) if !text.contains('\0') => text.to_owned(),
            Err(_) if latin => self.body.iter().map(|&byte| byte as char).collect(),
            _ => return None,
        };
        Some(if self.is_json() && json::is_document(&text) { pretty(&text) } else { text })
    }

    /// What to call a file with the body in it.
    pub fn file_name(&self) -> String {
        let kind = self.header("content-type").unwrap_or_default().to_lowercase();
        let endings =
            ["json", "html", "xml", "csv", "javascript", "css", "png", "jpeg", "gif", "webp", "svg", "pdf", "zip"];
        // `image/svg+xml` is both, and the more specific one is what it is.
        let ending = match endings.iter().rev().find(|ending| kind.contains(**ending)) {
            Some(&"javascript") => "js",
            Some(ending) => ending,
            None if kind.starts_with("text/") => "txt",
            None => "bin",
        };
        format!("response.{ending}")
    }

    /// What `{{name.response.…}}` asks for: `body`, `body.*`, `body.$.path`, or `headers.Name`.
    pub fn pick(&self, what: &str) -> Option<String> {
        match what.split_once('.') {
            Some(("headers", name)) => self.header(name).map(str::to_owned),
            Some(("body", path)) if path != "*" => json::get(std::str::from_utf8(&self.body).ok()?, path),
            _ => String::from_utf8(self.body.clone()).ok(),
        }
    }
}

/// A request with every variable filled in.
#[derive(Debug, PartialEq)]
pub struct Prepared {
    pub method: String,
    pub url: String,
    /// The URL with dots for its secrets, as the URL line shows it. `None` if it holds none.
    pub masked_url: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Whether a header or a variable in it is a secret.
    pub has_secrets: bool,
    /// The values of variables that are secret by name.
    secrets: Vec<String>,
    follow_redirects: bool,
    insecure: bool,
    cookies: bool,
    timeout: Option<Duration>,
}

/// The cookies of one environment, as curl writes them to a file. Only in memory: they are as good as passwords.
//
// ponytail: of requests sent at the same time, the last to finish decides what is kept. Merge them if that ever bites.
pub type Jar = Mutex<String>;

/// Text with its variables filled in, and where each part came from.
#[derive(Default)]
pub struct Filled {
    pub text: String,
    pub parts: Vec<Part>,
    /// Where values of variables that are secret by name are in the filled text.
    pub secrets: Vec<Range<usize>>,
}

/// One `{{name}}` that was looked at.
pub struct Part {
    pub name: String,
    /// Where the value, or the placeholder left standing, is in the filled text.
    pub range: Range<usize>,
    /// Where the placeholder is in the original.
    pub source: Range<usize>,
    pub set: bool,
}

impl Filled {
    /// The place in the original text for one in the filled text. Inside a value, that is its placeholder.
    pub fn source_of(&self, at: usize) -> usize {
        let mut shift = 0isize;
        for part in &self.parts {
            if at < part.range.start {
                break;
            }
            if at < part.range.end {
                return part.source.start;
            }
            shift = part.source.end as isize - part.range.end as isize;
        }
        at.saturating_add_signed(shift)
    }
}

/// Fills in `{{name}}` placeholders. Values may contain placeholders themselves. Those without a value stay.
pub fn fill(text: &str, find: &dyn Fn(&str) -> Option<String>) -> Filled {
    fill_nested(text, find, 0)
}

fn fill_nested(text: &str, find: &dyn Fn(&str) -> Option<String>, depth: u8) -> Filled {
    let mut filled = Filled::default();
    let mut at = 0;
    for (name, source) in placeholders(text) {
        filled.text += &text[at..source.start];
        let value = find(name).filter(|_| depth < 8).map(|value| match reference(name) {
            // A server must not get at variables by writing placeholders into its response.
            Some(_) => Filled { text: value, ..Filled::default() },
            None => fill_nested(&value, find, depth + 1),
        });
        let start = filled.text.len();
        let set = value.as_ref().is_some_and(|value| value.parts.iter().all(|part| part.set));
        filled.text += value.as_ref().map_or(&text[source.clone()], |value| &value.text);
        if let Some(value) = value {
            let whole = secret::in_variable(name).then_some(0..value.text.len());
            let secrets = whole.into_iter().chain(value.secrets);
            filled.secrets.extend(secrets.map(|range| start + range.start..start + range.end));
        }
        filled.parts.push(Part { name: name.into(), range: start..filled.text.len(), source: source.clone(), set });
        at = source.end;
    }
    filled.text += &text[at..];
    filled
}

/// The names of the variables a request needs, those inside other values included, each once.
pub fn variables(request: &Request, find: &dyn Fn(&str) -> Option<Found>) -> Vec<String> {
    fn collect(text: &str, find: &dyn Fn(&str) -> Option<Found>, names: &mut Vec<String>) {
        for (name, _) in placeholders(text) {
            if !name.starts_with('$') && !names.iter().any(|known| known == name) {
                names.push(name.into());
                if let Some(found) = find(name).filter(|_| reference(name).is_none()) {
                    collect(&found.value, find, names);
                }
            }
        }
    }
    let mut names = Vec::new();
    collect(&request.sent_text(), find, &mut names);
    names
}

/// The value of a `{{$name}}` placeholder. It is new each time.
pub fn dynamic(name: &str) -> Option<String> {
    // ponytail: hash seeds are random enough for test data. Not for secrets.
    let random = || RandomState::new().build_hasher().finish();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    Some(match name {
        "$uuid" | "$guid" | "$random.uuid" => {
            let (high, low) = (random(), random());
            let (high, low) = (high & !0xf000 | 0x4000, low & !(0b11 << 62) | 0b10 << 62);
            let hex = format!("{high:016x}{low:016x}");
            [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
        }
        "$timestamp" => now.to_string(),
        "$isoTimestamp" => iso(now),
        "$randomInt" => (random() % 1001).to_string(),
        _ => std::env::var(name.strip_prefix("$env.")?).ok()?,
    })
}

/// Seconds since 1970 as a UTC date and time. The date part is Howard Hinnant's `civil_from_days`.
fn iso(seconds: u64) -> String {
    let (days, time) = (seconds / 86_400 + 719_468, seconds % 86_400);
    let (era, day_of_era) = (days / 146_097, days % 146_097);
    let year = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z", time / 3600, time / 60 % 60, time % 60)
}

/// Fills in a request and reads the files its body names, relative to `folder`.
pub fn prepare(request: &Request, folder: &Path, find: &dyn Fn(&str) -> Option<String>) -> Result<Prepared, String> {
    let has_secrets = Cell::new(false);
    let secrets = RefCell::new(Vec::new());
    let fill = |text: &str| {
        let filled = fill(text, find);
        let found = secret::find(&filled.text, filled.secrets);
        has_secrets.set(has_secrets.get() || !found.is_empty());
        secrets.borrow_mut().extend(found.into_iter().map(|range| filled.text[range].to_owned()));
        filled.text
    };
    let mut headers = Vec::new();
    for (name, value) in &request.headers {
        let (name, mut value) = (fill(name), fill(value));
        if name.eq_ignore_ascii_case("authorization") {
            value = basic(&value);
        }
        if [&name, &value].iter().any(|text| text.contains(['\r', '\n', '\0'])) {
            return Err(format!("The header {name} has a line break in it."));
        }
        let hidden = secret::in_header(&name, &value).map(|start| start..value.len());
        has_secrets.set(has_secrets.get() || !secret::find(&value, hidden.into_iter().collect()).is_empty());
        headers.push((name, value));
    }
    let kind = headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    let kind = kind.map_or("", |(_, value)| value.as_str());
    let (multipart, form) = (kind.starts_with("multipart/"), kind.starts_with("application/x-www-form-urlencoded"));
    let mut body = Vec::new();
    for (index, line) in request.body_lines().iter().enumerate() {
        if index > 0 && !form {
            body.extend_from_slice(if multipart { b"\r\n" } else { b"\n" });
        }
        let (path, as_text) = match line.strip_prefix("<@ ") {
            Some(path) => (Some(path), true),
            None => (line.strip_prefix("< "), false),
        };
        if let Some(path) = path {
            let path = folder.join(fill(path.trim()));
            let bytes = fs::read(&path).map_err(|error| format!("Could not read {}: {error}", path.display()))?;
            if as_text {
                body.extend(fill(&String::from_utf8_lossy(&bytes)).into_bytes());
            } else {
                body.extend(bytes);
            }
        } else {
            body.extend(fill(if form { line.trim() } else { line }).into_bytes());
        }
    }
    if multipart && !body.is_empty() {
        body.extend_from_slice(b"\r\n");
    }
    // One that names its cookies gets exactly those.
    let cookies = request.cookies && !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("cookie"));
    let url = self::fill(&request.url, find);
    let (masked, hidden) = secret::mask(&url.text, url.secrets, true);
    let masked_url = (!hidden.is_empty()).then_some(masked);
    has_secrets.set(has_secrets.get() || masked_url.is_some());
    secrets.borrow_mut().extend(hidden.into_iter().filter_map(|secret| secret.value));
    Ok(Prepared {
        method: request.method.clone(),
        url: encode_url(&url.text),
        masked_url,
        headers,
        body,
        has_secrets: has_secrets.get(),
        secrets: secrets.take(),
        follow_redirects: request.follow_redirects,
        insecure: request.insecure,
        cookies,
        timeout: request.timeout,
    })
}

/// JetBrains takes `Basic user password` and encodes it. Values that are encoded already stay.
fn basic(value: &str) -> String {
    let Some(rest) = value.strip_prefix("Basic ").map(str::trim) else { return value.into() };
    let credentials = match rest.split_once(char::is_whitespace) {
        // A colon before the first space makes it `user:password`, spaces and all.
        Some((user, password)) if !user.contains(':') => format!("{user}:{}", password.trim_start()),
        _ if rest.contains(':') => rest.into(),
        _ => return value.into(),
    };
    format!("Basic {}", base64(credentials.as_bytes()))
}

pub fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for chunk in bytes.chunks(3) {
        let bits = (0..3).fold(0, |bits, index| bits << 8 | u32::from(chunk.get(index).copied().unwrap_or(0)));
        for index in 0..4 {
            let letter = LETTERS[(bits >> (18 - 6 * index) & 63) as usize] as char;
            text.push(if index <= chunk.len() { letter } else { '=' });
        }
    }
    text
}

/// Encodes what people type into URLs but curl rejects, such as spaces and umlauts. Leaves `%` as it is.
fn encode_url(url: &str) -> String {
    let url = if url.contains("://") { url.to_owned() } else { format!("http://{url}") };
    let host = url.find("://").map_or(0, |at| at + 3);
    let path = url[host..].find(['/', '?']).map_or(url.len(), |at| host + at);
    url[..path].to_owned() + &encode(&url[path..])
}

/// [`encode_url`] for what comes after the host.
fn encode(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte <= b' ' || byte >= 0x7f || b"\"<>\\^`{|}".contains(&byte) {
            encoded += &format!("%{byte:02X}");
        } else {
            encoded.push(byte as char);
        }
    }
    encoded
}

impl Prepared {
    /// The command to run it in a shell.
    pub fn curl(&self) -> String {
        let quoted = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
        let mut command = String::from("curl --globoff");
        if self.follow_redirects {
            command += " -L";
        }
        if self.insecure {
            command += " -k";
        }
        if self.method == "HEAD" {
            command += " -I";
        } else {
            command += &format!(" -X {}", self.method);
        }
        command += &format!(" {}", quoted(&self.url));
        for (name, value) in &self.headers {
            command += &format!(" \\\n  -H {}", quoted(&header_line(name, value)));
        }
        if !self.body.is_empty() {
            command += &format!(" \\\n  --data-binary {}", quoted(&String::from_utf8_lossy(&self.body)));
        }
        command
    }

    fn config(&self, folder: &Path) -> String {
        let mut config = String::from("silent\nshow-error\ngloboff\ncompressed\npath-as-is\nconnect-timeout = 30\n");
        let mut option = |name: &str, value: &str| {
            let escaped = value.replace('\\', r"\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r");
            config += &format!("{name} = \"{escaped}\"\n");
        };
        let path = |name: &str| folder.join(name).to_string_lossy().into_owned();
        option("url", &self.url);
        option("proto", "=http,https");
        option("proto-redir", "=http,https");
        option("output", &path("body"));
        option("dump-header", &path("headers"));
        option("write-out", WRITE_OUT);
        option("user-agent", concat!("httpick/", env!("CARGO_PKG_VERSION")));
        for (name, value) in &self.headers {
            option("header", &header_line(name, value));
        }
        if self.cookies {
            option("cookie", &path("cookies"));
            option("cookie-jar", &path("cookies"));
        }
        let has_body = !self.body.is_empty();
        if has_body {
            option("data-binary", &format!("@{}", path("request")));
            if !self.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type")) {
                option("header", "Content-Type:");
            }
        }
        // Naming the method keeps it on redirects, so leave it to curl where it picks the right one anyway.
        match self.method.as_str() {
            "GET" if !has_body => {}
            "POST" if has_body => {}
            "POST" => {
                option("data", "");
                if !self.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type")) {
                    option("header", "Content-Type:");
                }
            }
            "HEAD" if !has_body => config += "head\n",
            method => option("request", method),
        }
        if self.follow_redirects {
            config += "location\n";
        }
        if self.insecure {
            config += "insecure\n";
        }
        if let Some(timeout) = self.timeout {
            config += &format!("max-time = {}\n", timeout.as_secs_f64());
        }
        config
    }
}

fn header_line(name: &str, value: &str) -> String {
    // `Name:` tells curl to leave a header out, `Name;` to send it empty.
    if value.is_empty() { format!("{name};") } else { format!("{name}: {value}") }
}

const WRITE_OUT: &str = "%{time_redirect}\n%{time_namelookup}\n%{time_connect}\n%{time_appconnect}\n\
    %{time_starttransfer}\n%{time_total}\n%{size_download}\n%{http_version}\n%{remote_ip}\n%{num_redirects}\n\
    %{url_effective}";

/// A folder only the user can open, removed when dropped.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new() -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = RandomState::new().build_hasher().finish();
        let name = format!("httpick-{}-{}-{unique:x}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Sends a request and waits for the response, or until `cancel` is set. The error says what went wrong.
pub fn send(prepared: &Prepared, jar: &Jar, cancel: &AtomicBool) -> Result<Response, String> {
    let failed = |error: std::io::Error| format!("Could not run curl: {error}");
    let folder = Folder::new().map_err(failed)?;
    if !prepared.body.is_empty() {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(folder.0.join("request"));
        file.as_mut().map_err(|error| error.to_string())?.write_all(&prepared.body).map_err(failed)?;
    }
    if prepared.cookies {
        let cookies = jar.lock().map_err(|error| error.to_string())?.clone();
        fs::write(folder.0.join("cookies"), cookies).map_err(failed)?;
    }
    // Options go through stdin: arguments, and the tokens in them, would show up in every process list.
    let mut child = Command::new("curl")
        .args(["-q", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => "curl is not installed. httpick needs it to send requests.".into(),
            _ => failed(error),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        // If curl stops early, its error message says more than the broken pipe.
        let _ = stdin.write_all(prepared.config(&folder.0).as_bytes());
    }
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Canceled".into());
        }
        match child.try_wait().map_err(failed)? {
            Some(status) => break status,
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let (mut written, mut error) = (String::new(), String::new());
    let _ = child.stdout.take().map(|mut out| out.read_to_string(&mut written));
    let _ = child.stderr.take().map(|mut out| out.read_to_string(&mut error));
    if !status.success() {
        let message = error.trim().trim_start_matches("curl: ");
        let message = message.split_once(") ").map_or(message, |(_, message)| message);
        return Err(if message.is_empty() { format!("curl stopped with {status}") } else { message.into() });
    }
    let headers = fs::read(folder.0.join("headers")).unwrap_or_default();
    let mut response = read_headers(&String::from_utf8_lossy(&headers));
    // For HEAD, curl writes the headers there.
    if prepared.method != "HEAD" {
        response.body = fs::read(folder.0.join("body")).unwrap_or_default();
    }
    read_details(&written, &mut response);
    // ponytail: found by their text, so one that a redirect encodes in another way shows.
    for value in prepared.secrets.iter().flat_map(|value| [value.clone(), encode(value)]) {
        response.url_secrets.extend(response.url.match_indices(&value).map(|(at, found)| at..at + found.len()));
    }
    if prepared.cookies
        && let (Ok(cookies), Ok(mut jar)) = (fs::read_to_string(folder.0.join("cookies")), jar.lock())
    {
        *jar = cookies;
    }
    Ok(response)
}

/// Reads the last block of a header dump. Earlier ones are redirects, proxies, and `100 Continue`.
fn read_headers(text: &str) -> Response {
    let mut response = Response::default();
    for line in text.lines() {
        if line.starts_with("HTTP/") {
            let mut words = line.splitn(3, ' ').skip(1);
            response.status = words.next().and_then(|status| status.parse().ok()).unwrap_or(0);
            response.reason = words.next().map(str::trim).filter(|text| !text.is_empty()).unwrap_or_default().into();
            response.headers.clear();
        } else if let Some((name, value)) = line.split_once(':') {
            response.headers.push((name.trim().into(), value.trim().into()));
        }
    }
    if response.reason.is_empty() {
        response.reason = reason(response.status).into();
    }
    response
}

fn read_details(written: &str, response: &mut Response) {
    let mut lines = written.lines();
    let mut next = || lines.next().unwrap_or_default();
    // curl reports when each phase ended, counted from the start. A phase that did not happen reports zero.
    let mut last = 0.0;
    for phase in &mut response.phases {
        let end = next().replace(',', ".").parse::<f64>().unwrap_or(0.0) * 1000.0;
        *phase = (end - last).max(0.0);
        last = end.max(last);
    }
    response.received = next().parse().unwrap_or(0);
    response.protocol = format!("HTTP/{}", next());
    response.address = next().into();
    response.redirects = next().parse().unwrap_or(0);
    response.url = next().into();
}

/// HTTP/2 and later send no reason with the status.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        418 => "I'm a teapot",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

/// Lays JSON out in lines. Only changes white space, so numbers, escapes, and duplicate keys stay as they were sent.
pub fn pretty(json: &str) -> String {
    let mut text = String::with_capacity(json.len() * 2);
    let mut depth = 0usize;
    let mut chars = json.trim().chars().peekable();
    let line = |text: &mut String, depth: usize| {
        text.push('\n');
        text.extend(std::iter::repeat_n("  ", depth));
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                text.push(c);
                while let Some(c) = chars.next() {
                    text.push(c);
                    match c {
                        '\\' => text.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                text.push(c);
                while chars.next_if(|c| c.is_whitespace()).is_some() {}
                match chars.next_if(|c| matches!(c, '}' | ']')) {
                    Some(close) => text.push(close),
                    None => {
                        depth += 1;
                        line(&mut text, depth);
                    }
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                line(&mut text, depth);
                text.push(c);
            }
            ',' => {
                text.push(c);
                line(&mut text, depth);
            }
            ':' => text += ": ",
            c if c.is_whitespace() => {}
            c => text.push(c),
        }
    }
    text
}

/// What changed from one text to another, as `diff -U` shows it without the file names. Empty if nothing did.
pub fn diff(before: &str, after: &str) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("Could not run diff: {error}");
    let folder = Folder::new().map_err(failed)?;
    for (name, text) in [("before", before), ("after", after)] {
        // With a line break at the end, diff does not go on about a missing one.
        fs::write(folder.0.join(name), format!("{text}\n")).map_err(failed)?;
    }
    let output =
        Command::new("diff").args(["-U", "3", "before", "after"]).current_dir(&folder.0).output().map_err(failed)?;
    if output.status.code().is_none_or(|code| code > 1) {
        return Err(format!("diff failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).lines().skip(2).collect::<Vec<_>>().join("\n"))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::http::parse;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// A server that answers every request with what it received. `/slow` never answers, `/moved` redirects,
    /// `/missing` is a 404, `/login` sets a cookie.
    pub fn echo_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let (mut head, mut length) = (String::new(), 0);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap();
                        }
                        head += &line;
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    if head.contains(" /slow") {
                        std::thread::sleep(Duration::from_secs(20));
                    }
                    let text = format!("{head}\n{}", String::from_utf8_lossy(&body));
                    let mut stream = stream;
                    let _ = if head.contains(" /moved") {
                        write!(
                            stream,
                            "HTTP/1.1 302 Found\r\nLocation: /new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                    } else if head.contains(" /login") {
                        write!(
                            stream,
                            "HTTP/1.1 204 No Content\r\nSet-Cookie: session=abc; HttpOnly\r\nConnection: close\r\n\r\n"
                        )
                    } else if head.contains(" /missing") {
                        write!(stream, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    } else if head.contains(" /json") {
                        let json = r#"{"id":1,"name":"Star","tags":["a","b"],"none":{}}"#;
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Test: yes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        )
                    } else {
                        write!(
                            stream,
                            "HTTP/1.1 201 Made\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                            text.len()
                        )
                    };
                });
            }
        });
        address
    }

    fn sent(text: &str, host: &str) -> Result<Response, String> {
        let find = |name: &str| match name {
            "host" => Some(host.to_owned()),
            "user" => Some("me".into()),
            _ => dynamic(name),
        };
        let prepared = prepare(&parse("x.http", text).requests[0], Path::new("/"), &find)?;
        send(&prepared, &Jar::default(), &AtomicBool::new(false))
    }

    #[test]
    fn encodes_basic_credentials() {
        for (value, sent) in [
            ("Basic me:correct horse", "Basic bWU6Y29ycmVjdCBob3JzZQ=="),
            ("Basic name:", "Basic bmFtZTo="),
            ("Basic me correct horse", "Basic bWU6Y29ycmVjdCBob3JzZQ=="),
            ("Basic me pa:ss", "Basic bWU6cGE6c3M="),
            ("Basic bWU6cHc=", "Basic bWU6cHc="),
        ] {
            assert_eq!(basic(value), sent, "{value}");
        }
    }

    #[test]
    fn sends_what_the_file_says() {
        let host = echo_server();
        let get = |text: &str| sent(text, &host).unwrap();

        let response =
            get("GET {{host}}/a b?q[x]=ü&k={{user}}\nAuthorization: Basic {{user}} pa ss\nX-Quote: a\"b\\c\nX-Empty:");
        let text = response.text().unwrap();
        assert_eq!((response.status, response.reason.as_str()), (201, "Made"));
        for expected in [
            "GET /a%20b?q[x]=%C3%BC&k=me HTTP/1.1",
            "Authorization: Basic bWU6cGEgc3M=",
            "X-Quote: a\"b\\c",
            "X-Empty:",
            "httpick/",
        ] {
            assert!(text.contains(expected), "{expected} is not in {text}");
        }
        assert!(response.total() > 0.0 && response.address == "127.0.0.1");

        let text =
            get("POST {{host}}/a\nContent-Type: application/json\n\n{\n  \"a\": \"{{user}}\"\n}").text().unwrap();
        assert!(text.contains("POST /a") && text.ends_with("{\n  \"a\": \"me\"\n}"), "{text}");

        let text =
            get("POST {{host}}/a\nContent-Type: application/x-www-form-urlencoded\n\na=1&\n  b=2").text().unwrap();
        assert!(text.ends_with("a=1&b=2"), "{text}");

        let text =
            get("POST {{host}}/a\nContent-Type: multipart/form-data; boundary=x\n\n--x\n\nhi\n--x--").text().unwrap();
        assert!(text.ends_with("--x\r\n\r\nhi\r\n--x--\r\n"), "{text}");

        let text = get("POST {{host}}/empty").text().unwrap();
        assert!(text.contains("Content-Length: 0") && !text.contains("Content-Type"), "{text}");
        assert!(get("DELETE {{host}}/a").text().unwrap().starts_with("DELETE /a"));
        assert_eq!(get("HEAD {{host}}/a").body, b"");

        let moved = get("POST {{host}}/moved\n\nx");
        assert_eq!((moved.status, moved.redirects), (201, 1));
        assert!(moved.text().unwrap().starts_with("GET /new"));
        assert_eq!(get("# @no-redirect\nGET {{host}}/moved").status, 302);
    }

    #[test]
    fn keeps_cookies() {
        let host = echo_server();
        let jar = Jar::default();
        let get = |text: &str| {
            let request = &parse("x.http", &text.replace("HOST", &host)).requests[0];
            let prepared = prepare(request, Path::new("/"), &|_| None).unwrap();
            send(&prepared, &jar, &AtomicBool::new(false)).unwrap().text().unwrap()
        };
        assert!(!get("GET HOST/a").contains("Cookie"));
        get("# @no-cookie-jar\nGET HOST/login");
        assert!(!get("GET HOST/a").contains("Cookie"));
        get("GET HOST/login");
        assert!(get("GET HOST/a").contains("Cookie: session=abc"));
        // Still there after a response without any.
        assert!(get("GET HOST/a").contains("Cookie: session=abc"));
        assert!(!get("# @no-cookie-jar\nGET HOST/a").contains("Cookie"));
        let own = get("GET HOST/a\nCookie: mine=1");
        assert!(own.contains("Cookie: mine=1") && !own.contains("session"), "{own}");
        // Other hosts do not get them.
        assert!(!get(&format!("GET {}/a", host.replace("127.0.0.1", "localhost"))).contains("Cookie"));
    }

    #[test]
    fn says_what_went_wrong() {
        let error = sent("GET http://127.0.0.1:1/", "").unwrap_err();
        assert!(error.contains("connect"), "{error}");
        assert!(sent("POST http://127.0.0.1:1/\n\n< ./no-such-file", "").unwrap_err().starts_with("Could not read"));
        assert!(sent("GET file:///etc/passwd", "").is_err());
        let host = echo_server();
        assert!(sent("# @timeout 1\nGET {{host}}/slow", &host).unwrap_err().contains("timed out"));
        assert!(sent("# @timeout 100 ms\nGET {{host}}/slow", &host).unwrap_err().contains("timed out"));
    }

    #[test]
    fn fills_and_maps_back() {
        let find = |name: &str| match name {
            "a" => Some("{{b}}!".to_owned()),
            "b" => Some("long value".to_owned()),
            "loop" => Some("{{loop}}".to_owned()),
            _ => None,
        };
        let filled = fill("x {{a}} y {{c}} z", &find);
        assert_eq!(filled.text, "x long value! y {{c}} z");
        assert_eq!(filled.parts.iter().map(|part| part.set).collect::<Vec<_>>(), [true, false]);
        assert_eq!([0, 5, 15, 22].map(|at| filled.source_of(at)), [0, 2, 9, 16]);
        assert!(!fill("{{loop}}", &find).parts[0].set);
    }

    #[test]
    fn knows_where_secrets_are() {
        let find = |name: &str| match name {
            "token" => Some("abc{{part}}".to_owned()),
            "url" => Some("/x?key={{token}}".to_owned()),
            "part" => Some("def".to_owned()),
            "my_password" => Some("{{none}}".to_owned()),
            _ => None,
        };
        let filled = fill("{{url}} {{part}} {{token}}", &find);
        let secrets: Vec<_> = filled.secrets.iter().map(|range| &filled.text[range.clone()]).collect();
        assert_eq!(secrets, ["abcdef", "abcdef"]);

        let has_secrets =
            |text: &str| prepare(&parse("x.http", text).requests[0], Path::new("/"), &find).unwrap().has_secrets;
        for text in ["GET http://a{{url}}", "GET a\nCookie: b=c", "POST a\nX: y\n\n{{token}}"] {
            assert!(has_secrets(text), "{text}");
        }
        for text in ["GET http://a/{{part}}?token=b", "GET a\nCookie:", "GET a\nAuthorization: Bearer {{my_password}}"]
        {
            assert!(!has_secrets(text), "{text}");
        }
    }

    #[test]
    fn takes_values_from_responses() {
        let response = Response {
            headers: vec![("Location".into(), "/new".into())],
            body: br#"{"token": "{{secret}}"}"#.into(),
            ..Response::default()
        };
        assert_eq!(response.pick("headers.location").as_deref(), Some("/new"));
        assert_eq!(response.pick("body.*"), response.pick("body"));
        assert_eq!(response.pick("body.$.none"), None);
        let named = |kind: &str| {
            Response { headers: vec![("content-type".into(), kind.into())], ..Response::default() }.file_name()
        };
        assert_eq!(
            ["application/problem+json", "image/svg+xml", "text/plain; charset=utf-8", ""].map(named),
            ["response.json", "response.svg", "response.txt", "response.bin"]
        );
        let find = |name: &str| match reference(name) {
            Some((_, what)) => response.pick(what),
            None => Some("top secret".into()),
        };
        // What a server sends is never filled in itself.
        assert_eq!(fill("{{a.response.body.$.token}}", &find).text, "{{secret}}");
    }

    #[test]
    fn leaves_what_is_not_one_json_value() {
        let shown = |body: &str| {
            let headers = vec![("content-type".into(), "application/json".into())];
            Response { headers, body: body.into(), ..Response::default() }.text().unwrap()
        };
        // NDJSON, and an error message that claims to be JSON.
        for body in ["{\"a\":1}\n{\"a\":2}\n", "Internal server error"] {
            assert_eq!(shown(body), body);
        }
        assert_eq!(shown(" {\"a\":1}\n"), "{\n  \"a\": 1\n}");
    }

    #[test]
    fn formats() {
        assert_eq!(
            pretty(r#"{"a":[1.10,{"b":"x,\"{"}],"c":[ ],"d":{}}"#),
            "{\n  \"a\": [\n    1.10,\n    {\n      \"b\": \"x,\\\"{\"\n    }\n  ],\n  \"c\": [],\n  \"d\": {}\n}"
        );
        assert_eq!(["", "f", "fo", "foo"].map(|text| base64(text.as_bytes())), ["", "Zg==", "Zm8=", "Zm9v"]);
        assert_eq!(
            [0, 951_782_400, 1_798_761_599].map(iso),
            ["1970-01-01T00:00:00Z", "2000-02-29T00:00:00Z", "2026-12-31T23:59:59Z"]
        );
        let uuid = dynamic("$uuid").unwrap();
        assert!(uuid.len() == 36 && &uuid[14..15] == "4" && uuid != dynamic("$uuid").unwrap(), "{uuid}");
    }

    #[test]
    fn compares() {
        assert_eq!(diff("a\nb\nc", "a\nB\nc").unwrap(), "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c");
        assert_eq!(diff("a", "a").unwrap(), "");
    }

    #[test]
    fn copies_as_curl() {
        let request = &parse("x.http", "POST http://a/b\nX-A: it's\n\n{\"a\": 1}").requests[0];
        let prepared = prepare(request, Path::new("/"), &|_| None).unwrap();
        assert_eq!(
            prepared.curl(),
            "curl --globoff -L -X POST 'http://a/b' \\\n  -H 'X-A: it'\\''s' \\\n  --data-binary '{\"a\": 1}'"
        );
    }
}
