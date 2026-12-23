//! The files of a dashboard while the model is still writing them: what a `propose_dashboard`
//! call's arguments hold so far, read from JSON that has not finished arriving.
//!
//! Nothing here is trusted or kept. It is only for showing the page taking shape; the call is
//! checked as a whole when it ends.

/// The files the arguments so far hold, from path to text, in the order they were written,
/// and whether the last one is still being written. Some models send `files` as an object and
/// some as the text of one: both are read.
pub fn partial_files(arguments: &str) -> Vec<(String, String, bool)> {
    let chars: Vec<char> = arguments.chars().collect();
    let mut at = 0;
    skip_space(&chars, &mut at);
    if chars.get(at) != Some(&'{') {
        return Vec::new();
    }
    at += 1;
    loop {
        skip_space(&chars, &mut at);
        match chars.get(at) {
            Some(',') => {
                at += 1;
                continue;
            }
            Some('"') => {}
            _ => return Vec::new(),
        }
        let (key, done) = string(&chars, &mut at);
        if !done {
            return Vec::new();
        }
        skip_space(&chars, &mut at);
        if chars.get(at) != Some(&':') {
            return Vec::new();
        }
        at += 1;
        skip_space(&chars, &mut at);
        if key == "files" {
            return match chars.get(at) {
                Some('{') => strings_of(&chars, at),
                Some('"') => {
                    let (inner, _) = string(&chars, &mut at);
                    let inner: Vec<char> = inner.chars().collect();
                    let mut start = 0;
                    skip_space(&inner, &mut start);
                    if inner.get(start) == Some(&'{') {
                        strings_of(&inner, start)
                    } else {
                        Vec::new()
                    }
                }
                _ => Vec::new(),
            };
        }
        if !skip_value(&chars, &mut at) {
            return Vec::new();
        }
    }
}

/// The string members of the object that starts at `at`, as far as it goes.
fn strings_of(chars: &[char], mut at: usize) -> Vec<(String, String, bool)> {
    let mut found = Vec::new();
    at += 1;
    loop {
        skip_space(chars, &mut at);
        match chars.get(at) {
            Some(',') => {
                at += 1;
                continue;
            }
            Some('"') => {}
            _ => return found,
        }
        let (key, done) = string(chars, &mut at);
        if !done {
            return found;
        }
        skip_space(chars, &mut at);
        if chars.get(at) != Some(&':') {
            return found;
        }
        at += 1;
        skip_space(chars, &mut at);
        if chars.get(at) == Some(&'"') {
            let (text, done) = string(chars, &mut at);
            found.push((key, text, !done));
            if !done {
                return found;
            }
        } else if !skip_value(chars, &mut at) {
            return found;
        }
    }
}

fn skip_space(chars: &[char], at: &mut usize) {
    while chars.get(*at).is_some_and(|c| c.is_whitespace()) {
        *at += 1;
    }
}

/// Reads the string that starts at `at` (on its quote), as far as it goes. Answers its text and
/// whether it ended; `at` is left after it.
fn string(chars: &[char], at: &mut usize) -> (String, bool) {
    let mut out = String::new();
    *at += 1;
    while let Some(&c) = chars.get(*at) {
        match c {
            '"' => {
                *at += 1;
                return (out, true);
            }
            '\\' => {
                let Some(&escaped) = chars.get(*at + 1) else {
                    return (out, false);
                };
                *at += 2;
                match escaped {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => {
                        let Some(unit) = hex4(chars, *at) else {
                            return (out, false);
                        };
                        *at += 4;
                        if (0xD800..0xDC00).contains(&unit) {
                            // The first half of a pair: the second follows as \uXXXX.
                            if chars.get(*at) == Some(&'\\') && chars.get(*at + 1) == Some(&'u') {
                                let Some(low) = hex4(chars, *at + 2) else {
                                    return (out, false);
                                };
                                *at += 6;
                                let joined = 0x10000
                                    + ((unit - 0xD800) << 10)
                                    + (low.wrapping_sub(0xDC00) & 0x3FF);
                                out.push(char::from_u32(joined).unwrap_or('\u{FFFD}'));
                            } else if *at >= chars.len() {
                                return (out, false);
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else {
                            out.push(char::from_u32(unit).unwrap_or('\u{FFFD}'));
                        }
                    }
                    other => out.push(other),
                }
            }
            other => {
                out.push(other);
                *at += 1;
            }
        }
    }
    (out, false)
}

fn hex4(chars: &[char], at: usize) -> Option<u32> {
    let digits: String = chars.get(at..at + 4)?.iter().collect();
    u32::from_str_radix(&digits, 16).ok()
}

/// Steps over one value of any kind. False when the arguments end inside it.
fn skip_value(chars: &[char], at: &mut usize) -> bool {
    match chars.get(*at) {
        Some('"') => string(chars, at).1,
        Some('{' | '[') => {
            let mut depth = 0usize;
            while let Some(&c) = chars.get(*at) {
                match c {
                    '"' => {
                        if !string(chars, at).1 {
                            return false;
                        }
                        continue;
                    }
                    '{' | '[' => depth += 1,
                    '}' | ']' => {
                        depth -= 1;
                        if depth == 0 {
                            *at += 1;
                            return true;
                        }
                    }
                    _ => {}
                }
                *at += 1;
            }
            false
        }
        Some(_) => {
            while chars
                .get(*at)
                .is_some_and(|c| !matches!(c, ',' | '}' | ']'))
            {
                *at += 1;
            }
            *at < chars.len()
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_so_far_are_read_from_an_unfinished_call() {
        let whole = r#"{"id":"hall","dashboard":{"name":"Hall","entities":["light.*"]},"files":{"index.html":"<h1>Hall \"lights\"</h1>\n<p>é","app.js":"import"#;
        let files = partial_files(whole);
        assert_eq!(
            files,
            vec![
                (
                    "index.html".into(),
                    "<h1>Hall \"lights\"</h1>\n<p>é".into(),
                    false
                ),
                ("app.js".into(), "import".into(), true),
            ]
        );
    }

    #[test]
    fn files_given_as_text_are_read_too() {
        let inner = r#"{"index.html":"<b>on</b>","style.css":"body{"#;
        let outer = format!(
            r#"{{"id":"x","files":{}"#,
            serde_json::to_string(inner).expect("text")
        );
        // Cut off before the text's closing quote, as it would be mid-stream.
        let cut = &outer[..outer.len() - 1];
        let files = partial_files(cut);
        assert_eq!(files[0], ("index.html".into(), "<b>on</b>".into(), false));
        assert_eq!(files[1].0, "style.css");
        assert!(files[1].2);
    }

    #[test]
    fn nothing_comes_of_what_is_not_there_yet() {
        assert!(partial_files("").is_empty());
        assert!(partial_files(r#"{"id":"ha"#).is_empty());
        assert!(partial_files(r#"{"dashboard":{"name":"Hall"#).is_empty());
        assert!(
            partial_files(r#"{"files":{"index.html":"\u00"#)[0]
                .1
                .is_empty()
        );
        assert!(partial_files("not json").is_empty());
    }
}
