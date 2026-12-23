//! Checks JSON and picks single values out of it. Works on the text itself, so numbers stay exactly as they were sent.

const SPACE: [char; 4] = [' ', '\t', '\n', '\r'];

/// The value at a path such as `$.items[0]['first name']`. Strings come without quotes, anything else as written.
pub fn get(json: &str, path: &str) -> Option<String> {
    let mut value = json.trim();
    let mut path = path.trim().strip_prefix('$')?;
    while !path.is_empty() {
        let step;
        if let Some(rest) = path.strip_prefix('[') {
            let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'));
            (step, path) = match quote {
                Some(quote) => {
                    rest[1..].split_once(quote).and_then(|(step, rest)| Some((step, rest.strip_prefix(']')?)))?
                }
                None => rest.split_once(']')?,
            };
        } else {
            let rest = path.strip_prefix('.')?;
            (step, path) = rest.split_at(rest.find(['.', '[']).unwrap_or(rest.len()));
        }
        // As in most parsers, the last of several equal keys wins.
        value = items(value)?.into_iter().rev().find(|(key, _)| key == step)?.1;
    }
    if value.starts_with('"') { unquote(value) } else { Some(value.to_owned()).filter(|value| !value.is_empty()) }
}

/// Whether the text is exactly one valid JSON value, with nothing but white space around it.
pub fn is_document(json: &str) -> bool {
    // A byte order mark in front is not part of the value, and parsers may skip it.
    let mut rest = json.strip_prefix('\u{feff}').unwrap_or(json);
    // The brackets still open. A list rather than recursion, so that deep nesting cannot overflow the stack.
    let mut open = Vec::new();
    loop {
        rest = rest.trim_start_matches(SPACE);
        if let Some(inside) = rest.strip_prefix(['{', '[']) {
            let close = if rest.starts_with('{') { '}' } else { ']' };
            rest = inside.trim_start_matches(SPACE);
            if let Some(after) = rest.strip_prefix(close) {
                rest = after;
            } else {
                open.push(close);
                if close == '}' {
                    let Some(after) = key(rest) else { return false };
                    rest = after;
                }
                continue;
            }
        } else {
            let Some(after) = scalar(rest) else { return false };
            rest = after;
        }
        // After a value: close whatever ends here, up to the comma before the next one.
        loop {
            rest = rest.trim_start_matches(SPACE);
            let Some(&close) = open.last() else { return rest.is_empty() };
            if let Some(after) = rest.strip_prefix(close) {
                open.pop();
                rest = after;
                continue;
            }
            let Some(after) = rest.strip_prefix(',') else { return false };
            rest = after;
            if close == '}' {
                let Some(after) = key(rest) else { return false };
                rest = after;
            }
            break;
        }
    }
}

/// What follows the key and its colon at the start of the text.
fn key(json: &str) -> Option<&str> {
    string(json.trim_start_matches(SPACE))?.trim_start_matches(SPACE).strip_prefix(':')
}

/// What follows the string, number, or word at the start of the text.
fn scalar(json: &str) -> Option<&str> {
    if json.starts_with('"') {
        return string(json);
    }
    if let Some(rest) = ["true", "false", "null"].iter().find_map(|word| json.strip_prefix(word)) {
        return Some(rest);
    }
    let digits = |text: &'_ str| {
        let length = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        (length > 0).then_some(length)
    };
    let mut rest = json.strip_prefix('-').unwrap_or(json);
    rest = match rest.strip_prefix('0') {
        Some(rest) => rest,
        None => &rest[digits(rest)?..],
    };
    if let Some(fraction) = rest.strip_prefix('.') {
        rest = &fraction[digits(fraction)?..];
    }
    if let Some(exponent) = rest.strip_prefix(['e', 'E']) {
        let exponent = exponent.strip_prefix(['+', '-']).unwrap_or(exponent);
        rest = &exponent[digits(exponent)?..];
    }
    Some(rest)
}

/// What follows the string at the start of the text.
fn string(json: &str) -> Option<&str> {
    let mut chars = json.strip_prefix('"')?.chars();
    loop {
        match chars.next()? {
            '"' => return Some(chars.as_str()),
            '\\' => match chars.next()? {
                '"' | '\\' | '/' | 'b' | 'f' | 'n' | 'r' | 't' => {}
                'u' => {
                    for _ in 0..4 {
                        chars.next()?.to_digit(16)?;
                    }
                }
                _ => return None,
            },
            c if c < ' ' => return None,
            _ => {}
        }
    }
}

/// The values in an object or an array, with their keys or positions.
fn items(json: &str) -> Option<Vec<(String, &str)>> {
    let object = json.starts_with('{');
    if !object && !json.starts_with('[') {
        return None;
    }
    let mut rest = json[1..].trim_start();
    let mut items = Vec::new();
    while !rest.is_empty() && !rest.starts_with(['}', ']']) {
        let mut key = items.len().to_string();
        if object {
            let (name, after) = rest.split_at(end(rest)?);
            key = unquote(name)?;
            rest = after.trim_start().strip_prefix(':')?.trim_start();
        }
        let (value, after) = rest.split_at(end(rest)?);
        items.push((key, value));
        let after = after.trim_start();
        rest = after.strip_prefix(',').unwrap_or(after).trim_start();
    }
    Some(items)
}

/// Where the value at the start of the text ends. Never zero, so that whoever loops over values moves on.
fn end(json: &str) -> Option<usize> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for (at, c) in json.char_indices() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => {
                    in_string = false;
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' | '[' => depth += 1,
            '}' | ']' if depth > 1 => depth -= 1,
            '}' | ']' if depth == 1 => return Some(at + 1),
            _ if depth == 0 && (matches!(c, ',' | ':' | '}' | ']') || c.is_whitespace()) => {
                return Some(at).filter(|&at| at > 0);
            }
            _ => {}
        }
    }
    Some(json.len()).filter(|&end| end > 0 && depth == 0 && !in_string)
}

fn unquote(string: &str) -> Option<String> {
    let mut chars = string.strip_prefix('"')?.strip_suffix('"')?.chars();
    // Characters outside of the basic plane come as two `\u` escapes, so collect the units before decoding them.
    let mut units: Vec<u16> = Vec::new();
    while let Some(c) = chars.next() {
        let c = match c {
            '\\' => match chars.next()? {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'u' => {
                    units.push(u16::from_str_radix(chars.as_str().get(..4)?, 16).ok()?);
                    chars.nth(3);
                    continue;
                }
                c => c,
            },
            c => c,
        };
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    Some(String::from_utf16_lossy(&units))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_one_document() {
        let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        for json in [
            r#" {"a": [1, -0.5e+10, 2E3, true, false, null, {}, []], "b\"\\\u00fc": {"c": "d"}} "#,
            "\"text\"",
            "0",
            "\r\n[1]\t\n",
            "\u{feff}{}",
            &deep,
        ] {
            assert!(is_document(json), "{json:.40}");
        }
        for json in [
            "",
            " ",
            "{",
            "[1",
            "[1,]",
            "{\"a\":1,}",
            "{a:1}",
            "{\"a\"}",
            "{\"a\" 1}",
            "[1 2]",
            "[1}",
            "{} {}",
            "1\n2",
            "01",
            "1.",
            ".5",
            "-",
            "1e",
            "+1",
            "NaN",
            "nulls",
            "\"open",
            "\"a\nb\"",
            r#""\x""#,
            r#""\u12""#,
            "// c\n1",
            "\u{a0}1",
            "Internal server error",
        ] {
            assert!(!is_document(json), "{json:?}");
        }
    }

    #[test]
    fn picks_values() {
        let json = r#" {"token": "a\"b\\\u00fc\ud83d\ude00\/", "n": 1.10, "none": null, "empty": {}, "a b": [1, {"c": [true]}, "x,]}"],
            "twice": 1, "twice": 2} "#;
        for (path, value) in [
            ("$.token", Some("a\"b\\ü😀/")),
            ("$.n", Some("1.10")),
            ("$.none", Some("null")),
            ("$.empty", Some("{}")),
            ("$['a b'][1].c[0]", Some("true")),
            ("$[\"a b\"][2]", Some("x,]}")),
            ("$['a b'][1]", Some(r#"{"c": [true]}"#)),
            ("$.twice", Some("2")),
            ("$.missing", None),
            ("$.n.deeper", None),
            ("$['a b'][9]", None),
            ("token", None),
            ("$[", None),
        ] {
            assert_eq!(get(json, path).as_deref(), value, "{path}");
        }
        assert_eq!(get("[[1,2],[3]]", "$[1][0]").as_deref(), Some("3"));
        // Broken JSON gives nothing and never hangs.
        for json in ["", "{", "{\"a\"", "{\"a\":", "{\"a\":,}", "{:}", "[}", "\"open", "<html>", "{\"a\": \"\\u12"] {
            assert_eq!(get(json, "$.a"), None, "{json}");
        }
    }
}
