//! Reads `.http` and `.rest` files as the JetBrains HTTP client writes them.

use std::ops::Range;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// Path of the file, relative to the project, with `/` between folders.
    pub file: String,
    /// The text after `###`, or a `# @name`. Often empty.
    pub name: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// The request's lines exactly as in the file, without the `###` line.
    pub lines: Vec<String>,
    /// Line number of `lines[0]` in the file, from 1.
    pub first_line: usize,
    /// Which of `lines` are the body.
    pub body: Range<usize>,
    /// The file has a script for this request, which httpick does not run.
    pub has_script: bool,
    pub follow_redirects: bool,
    pub insecure: bool,
    /// Whether it takes part in keeping cookies.
    pub cookies: bool,
    /// From `# @timeout`.
    pub timeout: Option<Duration>,
    /// What to tell the user about a `# @timeout` that sets no limit because it cannot be read.
    pub timeout_problem: Option<String>,
}

impl Request {
    /// What to call the request in lists: its name, or its URL without the host when it has none.
    pub fn title(&self) -> &str {
        if !self.name.is_empty() {
            return &self.name;
        }
        let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, rest)| rest);
        rest.find('/').map_or(rest, |slash| &rest[slash..])
    }

    /// Whether the method promises to change nothing on the server.
    pub fn only_reads(&self) -> bool {
        matches!(self.method.as_str(), "GET" | "HEAD" | "OPTIONS")
    }

    pub fn body_lines(&self) -> &[String] {
        &self.lines[self.body.clone()]
    }

    /// Everything that is sent, for finding variables.
    pub fn sent_text(&self) -> String {
        let headers = self.headers.iter().flat_map(|(name, value)| [name.as_str(), value]);
        std::iter::once(self.url.as_str())
            .chain(headers)
            .chain(self.body_lines().iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Default)]
pub struct File {
    pub requests: Vec<Request>,
    /// `@name = value` lines.
    pub variables: Vec<(String, String)>,
}

pub fn parse(file: &str, text: &str) -> File {
    let lines: Vec<&str> = text.lines().collect();
    let mut result = File::default();
    let mut start = 0;
    let mut name = "";
    for end in 0..=lines.len() {
        if end < lines.len() && !lines[end].starts_with("###") {
            continue;
        }
        parse_request(file, name, &lines[start..end], start + 1, &mut result);
        if end < lines.len() {
            name = lines[end].trim_start_matches('#').trim();
            start = end + 1;
        }
    }
    result
}

fn parse_request(file: &str, name: &str, lines: &[&str], first_line: usize, result: &mut File) {
    let mut request = Request {
        file: file.into(),
        name: name.into(),
        method: String::new(),
        url: String::new(),
        headers: Vec::new(),
        lines: Vec::new(),
        first_line,
        body: 0..0,
        has_script: false,
        follow_redirects: true,
        insecure: false,
        cookies: true,
        timeout: None,
        timeout_problem: None,
    };
    let mut at = 0;
    // Everything before the request line: comments, settings, variables, and a script to run first.
    loop {
        let Some(&line) = lines.get(at) else { return };
        let line = line.trim();
        at += 1;
        if let Some(comment) = line.strip_prefix('#').or_else(|| line.strip_prefix("//")) {
            setting(&mut request, comment.trim());
        } else if let Some((name, value)) = line.strip_prefix('@').and_then(|rest| rest.split_once('=')) {
            result.variables.push((name.trim().into(), value.trim().into()));
        } else if line.starts_with('<') {
            request.has_script = true;
            if line.contains("{%") {
                while !lines[at - 1].contains("%}") && at < lines.len() {
                    at += 1;
                }
            }
        } else if !line.is_empty() {
            let Some((method, url)) = request_line(line) else { return };
            (request.method, request.url) = (method.into(), url.into());
            break;
        }
    }
    // A long URL may go on in indented lines.
    while let Some(line) = lines.get(at).filter(|line| line.starts_with([' ', '\t']) && !line.trim().is_empty()) {
        request.url += without_version(line.trim());
        at += 1;
    }
    while let Some(line) = lines.get(at).map(|line| line.trim()).filter(|line| !line.is_empty()) {
        if is_trailer(line) {
            break;
        }
        let comment = line.starts_with('#') || line.starts_with("//");
        if let Some((name, value)) = line.split_once(':').filter(|_| !comment) {
            request.headers.push((name.trim().into(), value.trim().into()));
        }
        at += 1;
    }
    while lines.get(at).is_some_and(|line| line.trim().is_empty()) {
        at += 1;
    }
    let trailer = lines[at..].iter().position(|line| is_trailer(line)).map_or(lines.len(), |found| at + found);
    let content = |range: Range<usize>| {
        let used = lines[range.clone()].iter().rposition(|line| !line.trim().is_empty()).map_or(0, |last| last + 1);
        range.start..range.start + used
    };
    request.body = content(at..trailer);
    request.has_script |= lines[trailer..].iter().any(|line| line.starts_with("> "));
    let used = content(0..lines.len());
    if request.body.is_empty() {
        // Blank lines at the end are not part of `lines`.
        request.body = request.body.start.min(used.end)..request.body.start.min(used.end);
    }
    request.lines = lines[used].iter().map(|line| line.to_string()).collect();
    result.requests.push(request);
}

/// `> {% script %}`, `> script.js`, `>> save.json`, and `<> old-response.json` end the body.
fn is_trailer(line: &str) -> bool {
    ["> ", ">> ", ">>! ", "<> "].iter().any(|start| line.starts_with(start))
}

fn setting(request: &mut Request, comment: &str) {
    let (key, value) = comment.split_once(char::is_whitespace).unwrap_or((comment, ""));
    match key {
        "@name" => request.name = value.trim().into(),
        "@no-redirect" => request.follow_redirects = false,
        "@insecure" => request.insecure = true,
        "@no-cookie-jar" => request.cookies = false,
        "@timeout" => {
            request.timeout = duration(value);
            let problem = || format!("@timeout {:?} ignored, no time limit", value.trim());
            request.timeout_problem = request.timeout.is_none().then(problem);
        }
        _ => {}
    }
}

/// `5`, `5 s`, `100 ms`, or `2 m`. Without a unit they are seconds.
fn duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len()));
    let number = u64::from(number.parse::<u32>().ok()?);
    match unit.trim_start() {
        "ms" => Some(Duration::from_millis(number)),
        "" | "s" => Some(Duration::from_secs(number)),
        "m" => Some(Duration::from_secs(number * 60)),
        _ => None,
    }
}

fn without_version(line: &str) -> &str {
    line.rsplit_once(char::is_whitespace).filter(|(_, last)| last.starts_with("HTTP/")).map_or(line, |(url, _)| url)
}

fn request_line(line: &str) -> Option<(&str, &str)> {
    let line = without_version(line);
    match line.split_once(char::is_whitespace) {
        Some((method, url)) if method.chars().all(|c| c.is_ascii_uppercase()) => Some((method, url.trim())),
        _ if line.contains("://") || line.starts_with("{{") => Some(("GET", line.trim())),
        _ => None,
    }
}

/// Splits `login.response.body.$.token` into the request it names and what to take from the response.
pub fn reference(name: &str) -> Option<(&str, &str)> {
    let (request, what) = name.split_once(".response.")?;
    (what == "body" || what.starts_with("body.") || what.starts_with("headers.")).then_some((request.trim(), what))
}

/// Which request a name means in `file`: one of the same file, else the only one with that name in the project.
pub fn named<'a>(requests: impl Iterator<Item = &'a Request> + Clone, file: &str, name: &str) -> Option<usize> {
    let mut all = requests.clone().enumerate().filter(|(_, request)| request.name == name);
    let same_file = all.clone().find(|(_, request)| request.file == file);
    same_file.or_else(|| all.next().filter(|_| all.next().is_none())).map(|(index, _)| index)
}

/// The `{{name}}` placeholders in a text, with their byte ranges.
pub fn placeholders(text: &str) -> Vec<(&str, Range<usize>)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(open) = text[at..].find("{{").map(|offset| at + offset) {
        let Some(close) = text[open..].find("}}").map(|offset| open + offset) else { break };
        let name = text[open + 2..close].trim();
        // `{{{` in JSON is a brace before a placeholder; a real name has none of these.
        if name.is_empty() || name.contains(['{', '\n', '"']) {
            at = open + 1;
            continue;
        }
        found.push((name, open..close + 2));
        at = close + 2;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
@host = example.com
# @name first
GET https://{{host}}/a
    ?x=1
    &y=two words HTTP/1.1
Accept: application/json
# a comment
X-Empty:

### Second one
// @no-redirect
# @no-cookie-jar
# @timeout 5
POST {{host}}/b HTTP/2
Content-Type: application/json

{
    \"id\": {{{id}}}

}

> {% client.test(\"x\", () => {}); %}

###
< {%
    request.variables.set(\"a\", 1);
%}
https://example.com/no-method

### only a comment
# nothing here
";

    #[test]
    fn reads_requests() {
        let file = parse("a/b.http", SAMPLE);
        assert_eq!(file.variables, [("host".into(), "example.com".into())]);
        let [first, second, third] = &file.requests[..] else { panic!("{:?}", file.requests.len()) };
        assert_eq!((first.name.as_str(), first.method.as_str(), first.first_line), ("first", "GET", 1));
        assert_eq!(first.url, "https://{{host}}/a?x=1&y=two words");
        assert_eq!(first.headers, [("Accept".into(), "application/json".into()), ("X-Empty".into(), String::new())]);
        assert!(first.body_lines().is_empty() && !first.has_script);

        assert_eq!((second.name.as_str(), second.url.as_str()), ("Second one", "{{host}}/b"));
        assert_eq!(second.body_lines(), ["{", "    \"id\": {{{id}}}", "", "}"]);
        assert!(second.has_script && !second.follow_redirects && !second.cookies && first.cookies);
        assert_eq!(second.timeout, Some(Duration::from_secs(5)));
        // Lines match the file, so the editor opens in the right place.
        assert_eq!(SAMPLE.lines().nth(second.first_line - 1), Some(second.lines[0].as_str()));

        assert_eq!((third.method.as_str(), third.title()), ("GET", "/no-method"));
        assert!(third.has_script);
    }

    #[test]
    fn reads_timeouts() {
        let millis = |value: &str| duration(value).map(|timeout| timeout.as_millis());
        assert_eq!(["5", " 5s ", "5 s"].map(millis), [Some(5_000); 3]);
        assert_eq!(["100ms", "100 ms", "2m", "2 m"].map(millis), [Some(100), Some(100), Some(120_000), Some(120_000)]);
        assert_eq!(["", "ms", "2 h", "1.5", "5ss"].map(millis), [None; 5]);
    }

    #[test]
    fn reports_timeouts_it_cannot_read() {
        let problem = |settings: &str| {
            parse("x.http", &format!("{settings}\nGET http://example.com/")).requests[0].timeout_problem.clone()
        };
        assert_eq!(problem("# @timeout 1.5"), Some("@timeout \"1.5\" ignored, no time limit".into()));
        assert_eq!(problem("# @timeout"), Some("@timeout \"\" ignored, no time limit".into()));
        // The last one counts.
        assert_eq!([problem("# @timeout 2 h\n# @timeout 5"), problem("# @name a")], [None, None]);
    }

    #[test]
    fn finds_named_requests() {
        assert_eq!(reference("log in.response.body.$.a.b"), Some(("log in", "body.$.a.b")));
        assert_eq!(reference("a.response.headers.X-Id"), Some(("a", "headers.X-Id")));
        assert_eq!([reference("a.response.time"), reference("token")], [None, None]);

        let requests: Vec<Request> = [("a.http", "### login"), ("b.http", "### login"), ("b.http", "### only")]
            .iter()
            .flat_map(|(file, name)| parse(file, &format!("{name}\nGET http://x/")).requests)
            .collect();
        let named = |file, name| named(requests.iter(), file, name);
        assert_eq!([named("a.http", "login"), named("b.http", "login")], [Some(0), Some(1)]);
        assert_eq!(named("a.http", "only"), Some(2));
        // Two files have one, so guessing could send the wrong token.
        assert_eq!([named("c.http", "login"), named("a.http", "missing")], [None, None]);
    }

    #[test]
    fn finds_placeholders() {
        let names = |text| placeholders(text).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        assert_eq!(names("a {{x}} {{ y-z }} {{{w}}} {{}} {{open"), ["x", "y-z", "w"]);
        assert_eq!(&"a {{x}}"[placeholders("a {{x}}")[0].1.clone()], "{{x}}");
    }
}
