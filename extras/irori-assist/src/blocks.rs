//! A dashboard's files written in the words of an answer, so they can be shown as they arrive.
//!
//! Some providers send a tool call's arguments only once they are whole, but every provider
//! streams the words of an answer. So the model writes each of a dashboard's files in its answer,
//! between a line `` ```file:<path> `` and a line `` ``` ``, and then names them in its call. This
//! takes the answer as it streams, a piece at a time, and tells the words from the files.

/// What a piece of an answer turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Words for the person.
    Said(String),
    /// More of the file at `path`.
    File { path: String, text: String },
    /// A file at `path` begins: one written again in the same answer starts over.
    Opened(String),
}

/// The line that starts a file: the path follows.
const OPENS: &str = "```file:";
/// The line that ends one.
const CLOSES: &str = "```";

/// Splits an answer, as it streams, into words and files.
#[derive(Debug, Default)]
pub struct FileBlocks {
    /// The line so far, held back while it may yet be a fence.
    line: String,
    /// The file being written, when the answer is inside one.
    file: Option<String>,
    /// Some of the line has already gone on, so what is left of it is never a fence.
    mid_line: bool,
}

impl FileBlocks {
    /// Takes the next piece of the answer.
    pub fn push(&mut self, piece: &str) -> Vec<Block> {
        let mut out = Vec::new();
        for c in piece.chars() {
            self.line.push(c);
            if c == '\n' {
                if self.mid_line {
                    let text = std::mem::take(&mut self.line);
                    self.emit(&mut out, text);
                } else {
                    self.end_line(&mut out);
                }
                self.mid_line = false;
            } else if self.mid_line || !self.may_be_fence() {
                // Not a fence: what there is of the line goes on now.
                let text = std::mem::take(&mut self.line);
                self.emit(&mut out, text);
                self.mid_line = true;
            }
        }
        merge(out)
    }

    /// The answer has ended: whatever was held back is what it is.
    pub fn finish(&mut self) -> Vec<Block> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.line);
        if !rest.is_empty() {
            match self.file.as_ref() {
                _ if self.mid_line => self.emit(&mut out, rest),
                // An unclosed file ends with the answer; a closing fence on its last line
                // without a newline is still a fence.
                Some(_) if rest.trim() == CLOSES => self.file = None,
                _ => self.emit(&mut out, rest),
            }
        }
        merge(out)
    }

    /// Whether the line held so far could still turn out to be a fence.
    fn may_be_fence(&self) -> bool {
        let line = self.line.trim_start();
        let fence = if self.file.is_some() { CLOSES } else { OPENS };
        fence.starts_with(line)
            || (self.file.is_none() && line.starts_with(OPENS))
            || (self.file.is_some() && line.trim_end() == CLOSES)
    }

    fn end_line(&mut self, out: &mut Vec<Block>) {
        let line = std::mem::take(&mut self.line);
        let bare = line.trim();
        match self.file.as_ref() {
            None => match bare.strip_prefix(OPENS) {
                Some(path) if !path.trim().is_empty() => {
                    let path = path.trim().to_owned();
                    out.push(Block::Opened(path.clone()));
                    self.file = Some(path);
                }
                _ => self.emit(out, line),
            },
            Some(_) if bare == CLOSES => self.file = None,
            Some(_) => self.emit(out, line),
        }
    }

    fn emit(&self, out: &mut Vec<Block>, text: String) {
        if text.is_empty() {
            return;
        }
        out.push(match &self.file {
            Some(path) => Block::File {
                path: path.clone(),
                text,
            },
            None => Block::Said(text),
        });
    }
}

/// Joins neighbours of the same kind, so a piece of an answer is a few blocks, not one a
/// character.
fn merge(blocks: Vec<Block>) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for block in blocks {
        match (out.last_mut(), block) {
            (Some(Block::Said(said)), Block::Said(more)) => said.push_str(&more),
            (
                Some(Block::File { path, text }),
                Block::File {
                    path: next,
                    text: more,
                },
            ) if *path == next => {
                text.push_str(&more);
            }
            (_, block) => out.push(block),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(pieces: &[&str]) -> (String, Vec<(String, String)>) {
        let mut blocks = FileBlocks::default();
        let mut found: Vec<Block> = pieces.iter().flat_map(|piece| blocks.push(piece)).collect();
        found.extend(blocks.finish());
        let mut said = String::new();
        let mut files: Vec<(String, String)> = Vec::new();
        for block in found {
            match block {
                Block::Said(text) => said.push_str(&text),
                Block::File { path, text } => match files.iter_mut().find(|(p, _)| *p == path) {
                    Some((_, whole)) => whole.push_str(&text),
                    None => files.push((path, text)),
                },
                Block::Opened(path) => files.retain(|(p, _)| *p != path),
            }
        }
        (said, files)
    }

    #[test]
    fn files_are_told_from_words_however_the_answer_is_cut() {
        let answer = "Here it is.\n```file:index.html\n<h1>Hall</h1>\n<p>```code```</p>\n```\n```file:app.js\nlet a = 1;\n```\nDone.";
        let whole = all(&[answer]);
        for size in [1, 2, 3, 7] {
            let chars: Vec<char> = answer.chars().collect();
            let pieces: Vec<String> = chars.chunks(size).map(|c| c.iter().collect()).collect();
            let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
            assert_eq!(all(&pieces), whole, "cut every {size}");
        }
        assert_eq!(whole.0, "Here it is.\nDone.");
        assert_eq!(
            whole.1,
            vec![
                (
                    "index.html".into(),
                    "<h1>Hall</h1>\n<p>```code```</p>\n".into()
                ),
                ("app.js".into(), "let a = 1;\n".into()),
            ]
        );
    }

    #[test]
    fn other_code_stays_in_the_words() {
        let (said, files) = all(&["Try:\n```js\nirori.ask()\n```\n"]);
        assert_eq!(said, "Try:\n```js\nirori.ask()\n```\n");
        assert!(files.is_empty());
    }

    #[test]
    fn a_file_cut_off_keeps_what_was_written() {
        let (said, files) = all(&["```file:index.html\n<h1>Ha"]);
        assert_eq!(said, "");
        assert_eq!(files, vec![("index.html".into(), "<h1>Ha".into())]);
    }

    #[test]
    fn a_fence_after_other_text_on_its_line_is_text() {
        // Inside a file, a line that only ends in a fence does not close it.
        let (said, files) =
            all(&["Here:\n```file:app.js\nconst s = ```;\nconst t = 1;\n```\nDone."]);
        assert_eq!(said, "Here:\nDone.");
        assert_eq!(
            files,
            [(
                "app.js".to_owned(),
                "const s = ```;\nconst t = 1;\n".to_owned()
            )]
        );
        // Outside one, words that end in a fence do not open a file.
        let (said, files) = all(&["See ```file:x.html\nand more\n"]);
        assert_eq!(said, "See ```file:x.html\nand more\n");
        assert!(files.is_empty());
        // The same, a character at a time.
        let text = "```file:a.css\nb { c: \"```\"; }\n```\n";
        let pieces: Vec<String> = text.chars().map(String::from).collect();
        let pieces: Vec<&str> = pieces.iter().map(String::as_str).collect();
        let (said, files) = all(&pieces);
        assert_eq!(said, "");
        assert_eq!(
            files,
            [("a.css".to_owned(), "b { c: \"```\"; }\n".to_owned())]
        );
    }

    #[test]
    fn a_file_written_twice_in_one_answer_is_the_second() {
        let (said, files) = all(&[
            "```file:index.html\n<p>one</p>\n```\nOops, again:\n```file:index.html\n<p>two</p>\n```\n",
        ]);
        assert_eq!(said, "Oops, again:\n");
        assert_eq!(
            files,
            [("index.html".to_owned(), "<p>two</p>\n".to_owned())]
        );
    }
}
