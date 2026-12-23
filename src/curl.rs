//! Turns a `curl` command, such as browsers copy it, into a request for an `.http` file.

use crate::http::{self, Request};
use crate::send;

/// The text of the request, as it goes into a file. Says so if the command does something a file cannot hold.
pub fn import(command: &str) -> Result<String, String> {
    let mut words = words(command)?.into_iter();
    if words.next().as_deref() != Some("curl") {
        return Err("this is not a curl command".into());
    }
    let (mut method, mut url) = (None, None);
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut settings = String::new();
    let mut data: Vec<String> = Vec::new();
    let (mut json, mut get, mut head) = (false, false, false);
    while let Some(word) = words.next() {
        // `-XPOST` and `-sSL` hold several things in one word. Take the first and put the rest back.
        let (option, mut attached) = match word.strip_prefix('-') {
            Some(rest) if !rest.starts_with('-') && rest.len() > 1 => {
                let first = rest.chars().next().map_or(0, char::len_utf8);
                (format!("-{}", &rest[..first]), Some(rest[first..].to_owned()))
            }
            _ => (word, None),
        };
        let mut value = || attached.take().or_else(|| words.next()).ok_or(format!("{option} needs a value"));
        match option.as_str() {
            "-X" | "--request" => method = Some(value()?),
            "--url" => url = Some(value()?),
            "-H" | "--header" => {
                let header = value()?;
                match (header.split_once(':'), header.strip_suffix(';')) {
                    (Some((_, text)), _) if text.trim().is_empty() => {}
                    (Some((name, text)), _) => headers.push((name.trim().into(), text.trim().into())),
                    (None, Some(name)) => headers.push((name.trim().into(), String::new())),
                    (None, None) => return Err(format!("the header {header} has no value")),
                }
            }
            "-d" | "--data" | "--data-ascii" | "--data-binary" => {
                let text = value()?;
                data.push(text.strip_prefix('@').map_or(text.clone(), |path| format!("< {path}")));
            }
            "--data-raw" => data.push(value()?),
            "--data-urlencode" => {
                let text = value()?;
                data.push(match text.split_once('=') {
                    Some(("", text)) => encode(text),
                    Some((name, text)) => format!("{name}={}", encode(text)),
                    None if text.contains('@') => return Err("--data-urlencode from a file is not supported".into()),
                    None => encode(&text),
                });
            }
            "--json" => {
                json = true;
                data.push(value()?);
            }
            "-u" | "--user" => {
                let mut user = value()?;
                if !user.contains(':') {
                    user.push(':');
                }
                // Sending reads `a b:c` as JetBrains' `user password`. Variables have to stay readable.
                if user.split(':').next().is_some_and(|name| name.contains(' ')) && !user.contains("{{") {
                    user = send::base64(user.as_bytes());
                }
                headers.push(("Authorization".into(), format!("Basic {user}")));
            }
            "-A" | "--user-agent" => headers.push(("User-Agent".into(), value()?)),
            "-e" | "--referer" => headers.push(("Referer".into(), value()?)),
            "-b" | "--cookie" => {
                let cookies = value()?;
                if !cookies.contains('=') {
                    return Err("cookies from a file are not supported".into());
                }
                headers.push(("Cookie".into(), cookies));
            }
            "-m" | "--max-time" => {
                let seconds = value()?.parse::<f64>().map_err(|_| "--max-time needs a number")?;
                settings += &format!("# @timeout {}\n", seconds.ceil());
            }
            // Where the output goes and how long to try is up to httpick.
            "-o" | "--output" | "-w" | "--write-out" | "--connect-timeout" | "--retry" => drop(value()?),
            "-k" | "--insecure" => settings += "# @insecure\n",
            "-G" | "--get" => get = true,
            "-I" | "--head" => head = true,
            "-L" | "--location" | "-s" | "--silent" | "-S" | "--show-error" | "-v" | "--verbose" | "-i"
            | "--include" | "-f" | "--fail" | "-g" | "--globoff" | "-N" | "--no-buffer" | "-#" | "--progress-bar"
            | "--compressed" | "--http1.1" | "--http2" | "--path-as-is" => {}
            option if option.starts_with('-') => return Err(format!("httpick does not know curl's option {option}")),
            _ if url.is_some() => return Err("it has more than one URL".into()),
            _ => url = Some(option),
        }
        if let Some(rest) = attached.filter(|rest| !rest.is_empty()) {
            words = std::iter::once(format!("-{rest}")).chain(words).collect::<Vec<_>>().into_iter();
        }
    }
    let mut url = url.ok_or("it has no URL")?;
    if data.len() > 1 && data.iter().any(|text| text.starts_with("< ")) {
        return Err("data from a file next to other data is not supported".into());
    }
    // httpick puts the line breaks of multipart bodies back when it sends them.
    let mut body = data.join(if json { "" } else { "&" }).replace("\r\n", "\n");
    if get && !body.is_empty() {
        url += if url.contains('?') { "&" } else { "?" };
        url += &std::mem::take(&mut body);
    }
    if !url.contains("://") && !url.starts_with("{{") {
        url.insert_str(0, "http://");
    }
    let has_body = !body.is_empty();
    let method = method.unwrap_or(match (head, has_body) {
        (true, _) => "HEAD".into(),
        (_, true) => "POST".into(),
        _ => "GET".into(),
    });
    // httpick unpacks what curl can. Asking for more, as browsers do, would bring bodies nobody can read.
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("accept-encoding"));
    let mut default = |name: &str, value: &str| {
        if !headers.iter().any(|(known, _)| known.eq_ignore_ascii_case(name)) {
            headers.push((name.into(), value.into()));
        }
    };
    if json {
        default("Content-Type", "application/json");
        default("Accept", "application/json");
    } else if has_body {
        default("Content-Type", "application/x-www-form-urlencoded");
    }

    let mut text = format!("{settings}{method} {url}\n");
    for (name, value) in &headers {
        text += &format!("{name}: {value}\n");
    }
    if has_body {
        text += &format!("\n{}\n", body.trim_end());
    }
    // Rather than knowing everything that means something else in a file, read it back.
    let lines = |text: &str| text.trim_end().lines().map(str::to_owned).collect::<Vec<_>>();
    let same = |request: &Request| {
        request.method == method
            && request.url == url
            && request.headers == headers
            && request.body_lines() == lines(&body)
            && !request.has_script
    };
    match &http::parse("", &text).requests[..] {
        [request] if same(request) => Ok(text),
        _ => Err("it has something in it that an .http file cannot hold".into()),
    }
}

/// Splits a command as a shell does, without running or expanding anything.
fn words(command: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    // Whether the next word is where a redirect goes to or comes from.
    let mut target = false;
    let mut end = |word: Option<String>, target: &mut bool| {
        if let Some(word) = word
            && !std::mem::take(target)
        {
            words.push(word);
        }
    };
    let mut chars = command.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                // The command goes on in the next line.
                Some('\n') => {}
                Some('\r') if chars.peek() == Some(&'\n') => drop(chars.next()),
                Some(c) => word.get_or_insert_default().push(c),
                None => {}
            },
            '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or("a quote is not closed")? {
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '"' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next().ok_or("a quote is not closed")? {
                        '"' => break,
                        '\\' => match chars.next().ok_or("a quote is not closed")? {
                            '\n' => {}
                            c @ ('"' | '\\' | '$' | '`' | '!') => word.push(c),
                            c => word.extend(['\\', c]),
                        },
                        c => word.push(c),
                    }
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                escaped(&mut chars, word.get_or_insert_default())?;
            }
            // The `&` of `&>` belongs to the redirect.
            '&' if chars.peek() == Some(&'>') => {}
            // Only the first command counts. Inside a word, `&` is kept for URLs pasted without quotes.
            '&' if word.is_none() || target => break,
            '|' | ';' | '\n' => break,
            // Output that goes elsewhere is none of a request's business, but the command goes on after it.
            '>' | '<' => {
                end(word.take(), &mut target);
                while chars.next_if(|c| matches!(c, '>' | '<' | '&' | '|')).is_some() {}
                target = true;
            }
            // The `2` of `2>&1` belongs to the redirect.
            '0'..='9' if word.is_none() && matches!(chars.clone().find(|c| !c.is_ascii_digit()), Some('>' | '<')) => {}
            c if c.is_whitespace() => end(word.take(), &mut target),
            c => word.get_or_insert_default().push(c),
        }
    }
    end(word, &mut target);
    Ok(words)
}

/// Reads the rest of `$'…'`, in which browsers put bodies with line breaks or quotes.
fn escaped(chars: &mut std::iter::Peekable<std::str::Chars>, word: &mut String) -> Result<(), String> {
    let mut units: Vec<u16> = Vec::new();
    loop {
        let mut c = chars.next().ok_or("a quote is not closed")?;
        if c == '\'' {
            break;
        }
        if c == '\\' {
            c = match chars.next().ok_or("a quote is not closed")? {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                kind @ ('u' | 'x') => {
                    let mut code = 0;
                    for _ in 0..if kind == 'u' { 4 } else { 2 } {
                        let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) else { break };
                        code = code * 16 + digit as u16;
                        chars.next();
                    }
                    units.push(code);
                    continue;
                }
                c => c,
            };
        }
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    word.push_str(&String::from_utf16_lossy(&units));
    Ok(())
}

fn encode(text: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
    text.bytes().map(|byte| if plain(byte) { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_browsers_copy() {
        let chrome = r#"curl 'https://example.com/api/items?q=a%20b' \
  -H 'accept: application/json' \
  -H 'accept-encoding: gzip, deflate, br, zstd' \
  -b 'session=abc; theme=dark' \
  -H 'content-type: application/json' \
  --data-raw $'{"name":"it\'s","text":"a\\nb \u00fc\u0021"}' \
  --compressed ;"#;
        assert_eq!(
            import(chrome).unwrap(),
            "POST https://example.com/api/items?q=a%20b\naccept: application/json\nCookie: session=abc; theme=dark\n\
             content-type: application/json\n\n{\"name\":\"it's\",\"text\":\"a\\nb ü!\"}\n"
        );
    }

    #[test]
    fn reads_options() {
        for (command, text) in [
            (
                "curl http://x/ -H 'Content-Type: multipart/form-data; boundary=b' --data-raw $'--b\\r\\n\\r\\nhi\\r\\n--b--\\r\\n'",
                "POST http://x/\nContent-Type: multipart/form-data; boundary=b\n\n--b\n\nhi\n--b--\n",
            ),
            ("curl example.com", "GET http://example.com\n"),
            ("curl -sSLXPUT \"http://x/\\\"a\" -k -m 2.5", "# @insecure\n# @timeout 3\nPUT http://x/\"a\n"),
            ("curl -I http://x/ | head", "HEAD http://x/\n"),
            ("curl http://x/ 2>/dev/null", "GET http://x/\n"),
            ("curl http://x/ 2>&1 | head", "GET http://x/\n"),
            ("curl http://x/ >out -H 'A: b'", "GET http://x/\nA: b\n"),
            ("curl 2>/dev/null http://x/", "GET http://x/\n"),
            ("curl http://x/ 2>&1 -H 'A: b' >>\"the log\" | head -H 'C: d'", "GET http://x/\nA: b\n"),
            ("curl <in http://x/ > out -H 'A: b'; curl http://y/", "GET http://x/\nA: b\n"),
            ("curl http://x/ -H >out 'A: b' >|log 2>&1& curl http://y/", "GET http://x/\nA: b\n"),
            ("curl &>/dev/null http://x/ &>>log -H 'A: b'", "GET http://x/\nA: b\n"),
            ("curl http://x/ >out\ncurl http://y/", "GET http://x/\n"),
            // Quoted, or part of a longer word, digits are not the number of a stream.
            ("curl http://x/ -d '2'>out", "POST http://x/\nContent-Type: application/x-www-form-urlencoded\n\n2\n"),
            ("curl http://x/ -d a2>out", "POST http://x/\nContent-Type: application/x-www-form-urlencoded\n\na2\n"),
            ("curl -u me:pw http://x/ -o out.txt", "GET http://x/\nAuthorization: Basic me:pw\n"),
            ("curl -u name http://x/", "GET http://x/\nAuthorization: Basic name:\n"),
            // A space in the name would read as JetBrains' `user password`, so this one is encoded here.
            ("curl -u 'a b:c' http://x/", "GET http://x/\nAuthorization: Basic YSBiOmM=\n"),
            ("curl -u '{{ user }}:pw' http://x/", "GET http://x/\nAuthorization: Basic {{ user }}:pw\n"),
            ("curl http://x/ -H 'X-None:' -H 'X-Empty;'", "GET http://x/\nX-Empty: \n"),
            ("curl http://x/?a=1&b=2", "GET http://x/?a=1&b=2\n"),
            ("curl -G http://x/ -d a=1 --data-urlencode 'b=c d'", "GET http://x/?a=1&b=c%20d\n"),
            (
                "curl http://x/ -d a=1 -d b=2",
                "POST http://x/\nContent-Type: application/x-www-form-urlencoded\n\na=1&b=2\n",
            ),
            (
                "curl http://x/ --json '{}'",
                "POST http://x/\nContent-Type: application/json\nAccept: application/json\n\n{}\n",
            ),
            (
                "curl http://x/ -H 'Content-Type: a/b' --data-binary @body.bin",
                "POST http://x/\nContent-Type: a/b\n\n< body.bin\n",
            ),
        ] {
            assert_eq!(import(command).as_deref(), Ok(text), "{command}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_keep() {
        for command in [
            "wget http://x/",
            "curl",
            "curl 'http://x/",
            "curl -F a=b http://x/",
            "curl http://x/ http://y/",
            "curl http://x/ -H",
            // Each of these would become something else in a file.
            "curl http://x/ -H 'A: b' --data-raw $'a\\n### b\\nc'",
            "curl http://x/ -H 'A: b' --data-raw $'a\\n> b'",
            "curl http://x/ -H $'A: b\\nC: d'",
            "curl -X get http://x/",
        ] {
            assert!(import(command).is_err(), "{command}: {:?}", import(command));
        }
    }
}
