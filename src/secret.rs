//! Decides by name what is a secret, and puts dots in its place.

use crate::http::{placeholders, reference};
use std::ops::Range;

/// Always as long, so that the length of a secret does not show.
pub const DOTS: &str = "••••••••";

/// A secret within a text that shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Secret {
    /// Where it is in the shown text, and in the real one.
    pub shown: Range<usize>,
    real: Range<usize>,
    /// What the dots stand for. `None` if the secret itself shows.
    pub value: Option<String>,
}

fn is_named_so(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["token", "secret", "password", "api-key", "api_key"].iter().any(|word| name.contains(word))
}

fn has_scheme(header: &str) -> bool {
    ["authorization", "proxy-authorization"].iter().any(|name| header.eq_ignore_ascii_case(name))
}

/// Whether the value of a variable, or what `{{name.response.…}}` takes from a response, is a secret.
pub fn in_variable(name: &str) -> bool {
    let header = reference(name).and_then(|(_, what)| what.strip_prefix("headers."));
    is_named_so(name) || header.is_some_and(|header| in_header(header, "").is_some())
}

/// Where the secret in a header's value starts. The scheme in `Authorization: Bearer …` is none.
pub fn in_header(name: &str, value: &str) -> Option<usize> {
    if has_scheme(name) {
        let start = value.len() - value.trim_start().len();
        let scheme = value[start..].find(char::is_whitespace).map(|length| start..start + length);
        let is_scheme = |word: &str| word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        return Some(scheme.filter(|at| is_scheme(&value[at.clone()])).map_or(start, |at| at.end));
    }
    let is_secret = ["cookie", "set-cookie"].iter().any(|known| name.eq_ignore_ascii_case(known)) || is_named_so(name);
    is_secret.then_some(0)
}

/// Where the secret starts in a `Name: value` or `@name = value` line, also in one that is commented out.
pub fn in_line(line: &str) -> Option<usize> {
    let text = line.trim_start_matches(['#', '/', ' ', '\t']);
    let start = line.len() - text.len();
    let (name, value) = text.split_once(if text.starts_with('@') { '=' } else { ':' })?;
    let at = start + name.len() + 1;
    match name.strip_prefix('@') {
        Some(name) => in_variable(name).then_some(at),
        // Words before a colon are just a comment.
        None => in_header(name.trim(), value)
            .filter(|_| !name.trim().contains(char::is_whitespace))
            .map(|offset| at + offset),
    }
}

/// What to hide of the ranges: not the white space around them, nor the placeholders in them that have no value.
pub fn find(text: &str, mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start < last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    let mut found = Vec::new();
    for Range { mut start, end } in merged {
        let from = start;
        let left = placeholders(&text[start..end]).into_iter().map(|(_, at)| from + at.start..from + at.end);
        for placeholder in left.chain(std::iter::once(end..end)) {
            let piece = &text[start..placeholder.start];
            let from = start + piece.len() - piece.trim_start().len();
            if !piece.trim().is_empty() {
                found.push(from..from + piece.trim().len());
            }
            start = placeholder.end;
        }
    }
    found
}

/// The text to show, with dots in place of the secrets if they are to be hidden.
pub fn mask(text: &str, ranges: Vec<Range<usize>>, hide: bool) -> (String, Vec<Secret>) {
    let (mut shown, mut secrets) = (String::with_capacity(text.len()), Vec::new());
    let mut at = 0;
    for real in find(text, ranges) {
        shown += &text[at..real.start];
        let start = shown.len();
        shown += if hide { DOTS } else { &text[real.clone()] };
        let value = hide.then(|| text[real.clone()].to_owned());
        at = real.end;
        secrets.push(Secret { shown: start..shown.len(), real, value });
    }
    shown += &text[at..];
    (shown, secrets)
}

/// The place in the real text for one in the shown text. Within dots, that is where their secret starts.
pub fn real_place(secrets: &[Secret], at: usize) -> usize {
    match secrets.iter().rfind(|secret| secret.shown.start <= at) {
        Some(secret) if at >= secret.shown.end => at - secret.shown.end + secret.real.end,
        Some(secret) if secret.value.is_some() => secret.real.start,
        _ => at,
    }
}

/// Where a range of the real text shows. One that touches a hidden secret covers all of its dots.
pub fn shown_range(secrets: &[Secret], range: &Range<usize>) -> Range<usize> {
    let hidden = || secrets.iter().filter(|secret| secret.value.is_some());
    let start = match hidden().rfind(|secret| secret.real.start <= range.start) {
        Some(secret) if range.start < secret.real.end => secret.shown.start,
        Some(secret) => range.start - secret.real.end + secret.shown.end,
        None => range.start,
    };
    let end = match hidden().rfind(|secret| secret.real.start < range.end) {
        Some(secret) if range.end <= secret.real.end => secret.shown.end,
        Some(secret) => range.end - secret.real.end + secret.shown.end,
        None => range.end,
    };
    start..end
}

/// The real text for a range of the shown one, with all of each hidden secret it touches, and whether it holds any.
pub fn reveal(text: &str, secrets: &[Secret], range: Range<usize>) -> (String, bool) {
    let (mut real, mut at, mut any) = (String::new(), range.start, false);
    for secret in secrets.iter().filter(|secret| secret.shown.start < range.end && secret.shown.end > range.start) {
        any = true;
        if let Some(value) = &secret.value {
            real += &text[at..secret.shown.start.max(at)];
            real += value;
            at = secret.shown.end;
        }
    }
    real += &text[at..range.end.max(at)];
    (real, any)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_secrets_by_name() {
        for name in ["token", "ACCESS_TOKEN", "clientSecret", "Password", "db-password", "x-api-key", "API_KEY"] {
            assert!(in_variable(name) && in_header(name, "x") == Some(0), "{name}");
        }
        for name in ["Cookie", "set-cookie", "AUTHORIZATION", "Proxy-Authorization"] {
            assert!(!in_variable(name) && in_header(name, "x") == Some(0), "{name}");
            assert!(in_variable(&format!("login.response.headers.{name}")), "{name}");
        }
        assert!(in_variable("login.response.body.$.token"));
        for name in ["domain", "apikey", "key", "tok", "pass", "Accept", "X-Authorization", "a.response.body.$.id"] {
            assert!(!in_variable(name) && in_header(name, "x").is_none(), "{name}");
        }
    }

    #[test]
    fn finds_secrets_in_lines() {
        let hidden = |line: &str| {
            let ranges = in_line(line).map(|start| start..line.len()).into_iter().collect();
            mask(line, ranges, true).0.replace(DOTS, "*")
        };
        for (line, shown) in [
            ("Authorization: Bearer abc", "Authorization: Bearer *"),
            ("authorization:Digest a=1, b=2", "authorization:Digest *"),
            ("Authorization: abc", "Authorization: *"),
            ("Authorization: me:pass word", "Authorization: *"),
            ("Proxy-Authorization: Basic  me pw ", "Proxy-Authorization: Basic  * "),
            ("Authorization: Bearer {{token}}", "Authorization: Bearer {{token}}"),
            ("Cookie: a=1; b={{b}}; c=3", "Cookie: *{{b}}*"),
            ("X-Token:", "X-Token:"),
            ("Accept: token", "Accept: token"),
            ("// X-Api-Key: abc", "// X-Api-Key: *"),
            ("#@my_token=abc", "#@my_token=*"),
            ("@domain = token", "@domain = token"),
            ("# About the token: get one", "# About the token: get one"),
        ] {
            assert_eq!(hidden(line), shown);
        }
    }

    #[test]
    fn maps_between_shown_and_real() {
        // Overlapping, and out of order.
        let (text, secrets) = mask("a=secret&b=xy!", vec![11..13, 4..8, 2..6], true);
        assert_eq!(text, format!("a={DOTS}&b={DOTS}!"));
        let dots = DOTS.len();
        assert_eq!(
            [0, 2, 2 + 3, 2 + dots, 5 + dots, 5 + 2 * dots].map(|at| real_place(&secrets, at)),
            [0, 2, 2, 8, 11, 13]
        );
        assert_eq!(shown_range(&secrets, &(0..14)), 0..text.len());
        assert_eq!(shown_range(&secrets, &(3..4)), 2..2 + dots);
        assert_eq!(shown_range(&secrets, &(8..11)), 2 + dots..5 + dots);
        assert_eq!(reveal(&text, &secrets, 0..text.len()), ("a=secret&b=xy!".into(), true));
        assert_eq!(reveal(&text, &secrets, 0..2), ("a=".into(), false));
        // Only a part of the dots.
        assert_eq!(reveal(&text, &secrets, 5..8), ("secret".into(), true));
        assert_eq!(reveal(&text, &secrets, 5..3 + dots), ("secret&".into(), true));

        let (text, secrets) = mask("a=secret&", vec![2..8, 8..8], false);
        assert_eq!((text.as_str(), real_place(&secrets, 4)), ("a=secret&", 4));
        assert_eq!(reveal(&text, &secrets, 3..5), ("ec".into(), true));
    }
}
