//! Keeps the first and the last part of what a program prints, however much comes.

use std::fmt;
use std::ops::Range;

use crate::documents::MAX_CHARS;
use crate::words::with_commas;

/// How many characters are kept of the beginning and of the end.
const FIRST: usize = 10_000;
const LAST: usize = 20_000;
/// The same for a page. Its text has up to 30,000 characters, and what is said before
/// and after it less than 5,000, so that nothing is left out.
const LAST_OF_PAGE: usize = 25_000;
/// When the last part has grown to this many bytes, it is shortened. Not each time,
/// because that takes a while. It is more than so many characters can have.
const TRIM: usize = 8 * LAST_OF_PAGE;

/// The middle of an output that was too long to keep. Shown as `10,001 characters`.
#[derive(Clone, Debug, PartialEq)]
pub struct LeftOut {
    pub characters: u64,
    /// Where the output says so in its place, with the line breaks around that.
    pub note: Range<usize>,
}

impl fmt::Display for LeftOut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} characters", with_commas(self.characters))
    }
}

pub(super) struct Output {
    first: String,
    first_chars: usize,
    /// The most characters of `first`.
    most_first: usize,
    last: String,
    /// The most characters of `last` that are kept.
    most_last: usize,
    /// The characters in between.
    left_out: u64,
    /// The beginning of a character whose other bytes have not come yet.
    begun: Vec<u8>,
}

impl Default for Output {
    fn default() -> Output {
        Output {
            first: String::new(),
            first_chars: 0,
            most_first: FIRST,
            last: String::new(),
            most_last: LAST,
            left_out: 0,
            begun: Vec::new(),
        }
    }
}

impl Output {
    /// For what `page-read` prints.
    pub(super) fn for_page() -> Output {
        Output {
            most_last: LAST_OF_PAGE,
            ..Output::default()
        }
    }

    /// For what `document-read` prints: only the first part, which is then the text.
    pub(super) fn for_document() -> Output {
        Output {
            most_first: MAX_CHARS,
            most_last: 0,
            ..Output::default()
        }
    }

    /// Adds what came next. It may end in the middle of a character.
    pub(super) fn push(&mut self, bytes: &[u8]) {
        let joined;
        let bytes = if self.begun.is_empty() {
            bytes
        } else {
            self.begun.extend(bytes);
            joined = std::mem::take(&mut self.begun);
            &joined
        };
        let mut chunks = bytes.utf8_chunks().peekable();
        while let Some(chunk) = chunks.next() {
            self.add(chunk.valid());
            let invalid = chunk.invalid();
            // No length means that more bytes could complete it.
            let is_begun = |e: std::str::Utf8Error| e.error_len().is_none();
            if chunks.peek().is_none() && str::from_utf8(invalid).is_err_and(is_begun) {
                self.begun = invalid.to_vec();
            } else if !invalid.is_empty() {
                self.add("\u{fffd}");
            }
        }
    }

    /// Everything, or its two parts with the number of characters in between.
    pub(super) fn into_text(mut self) -> (String, Option<LeftOut>) {
        if !self.begun.is_empty() {
            self.add("\u{fffd}");
        }
        self.trim();
        let mut text = self.first;
        let mut left_out = None;
        if self.left_out > 0 {
            let start = text.len();
            let characters = with_commas(self.left_out);
            // On a line of its own.
            let before = if text.ends_with('\n') { "" } else { "\n" };
            let after = if self.last.starts_with('\n') {
                ""
            } else {
                "\n"
            };
            text += &format!("{before}[... {characters} characters left out ...]{after}");
            left_out = Some(LeftOut {
                characters: self.left_out,
                note: start..text.len(),
            });
        }
        (text + &self.last, left_out)
    }

    fn add(&mut self, text: &str) {
        // It is valid, but some programs take it for the end of a text.
        if text.contains('\0') {
            return self.add(&text.replace('\0', "\u{fffd}"));
        }
        let mut rest = text;
        if self.first_chars < self.most_first {
            let end = text.char_indices().nth(self.most_first - self.first_chars);
            let (first, more) = text.split_at(end.map_or(text.len(), |(at, _)| at));
            self.first += first;
            self.first_chars += first.chars().count();
            rest = more;
        }
        self.last += rest;
        if self.last.len() > TRIM {
            self.trim();
        }
    }

    /// Shortens the last part to what is kept of it.
    fn trim(&mut self) {
        let start = match self.most_last.checked_sub(1) {
            Some(others) => {
                let mut kept = self.last.char_indices().rev();
                kept.nth(others).map(|(at, _)| at)
            }
            None => Some(self.last.len()),
        };
        if let Some(start) = start {
            self.left_out += self.last[..start].chars().count() as u64;
            self.last.drain(..start);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is kept if the bytes come in pieces of this size.
    fn kept(bytes: &[u8], size: usize) -> String {
        let mut output = Output::default();
        for piece in bytes.chunks(size) {
            output.push(piece);
        }
        output.into_text().0
    }

    #[test]
    fn a_character_may_come_in_parts() {
        let text = "año 🎉 \u{301}é";
        for size in 1..=text.len() {
            assert_eq!(kept(text.as_bytes(), size), text);
        }
    }

    #[test]
    fn what_is_no_text_is_replaced() {
        // A wrong byte, a character without its end, a wrong one after its
        // beginning, and one that is allowed but not readable.
        for (bytes, text) in [
            (&b"a\xffb"[..], "a\u{fffd}b"),
            (b"a\xf0\x9f\x8e", "a\u{fffd}"),
            (b"\xe2\x82z", "\u{fffd}z"),
            (b"a\0b", "a\u{fffd}b"),
        ] {
            for size in 1..=bytes.len() {
                assert_eq!(kept(bytes, size), text, "{bytes:?}");
            }
        }
    }

    #[test]
    fn up_to_the_limit_everything_is_kept() {
        let text = "ñ".repeat(FIRST) + &"🎉".repeat(LAST);

        assert_eq!(kept(text.as_bytes(), 1000), text);
        let shortened = kept(format!("{text}x").as_bytes(), 1000);
        let expected = format!(
            "{}\n[... 1 characters left out ...]\n{}x",
            "ñ".repeat(FIRST),
            "🎉".repeat(LAST - 1)
        );
        assert!(shortened == expected);
    }

    #[test]
    fn an_answer_about_a_page_is_kept_as_a_whole() {
        // The longest text of a part, and more before it than there can be.
        let answer = "x".repeat(5_000) + &"ñ".repeat(30_000);
        for (more, left_out) in [("", None), ("yz", Some(2))] {
            let mut output = Output::for_page();
            output.push(format!("{answer}{more}").as_bytes());

            let (text, found) = output.into_text();

            assert_eq!(found.map(|it| it.characters), left_out);
            assert_eq!(text.starts_with(&answer), left_out.is_none());
        }
    }

    #[test]
    fn of_a_document_only_the_beginning_is_kept() {
        let most = "ñ".repeat(MAX_CHARS);
        for (more, left_out) in [(0, None), (1, Some(1)), (TRIM, Some(TRIM as u64))] {
            let mut output = Output::for_document();
            for piece in [&*most, &"x".repeat(more)] {
                output.push(piece.as_bytes());
            }

            let (text, found) = output.into_text();

            assert_eq!(found.as_ref().map(|it| it.characters), left_out);
            let end = found.map_or(text.len(), |it| it.note.start);
            assert!(text[..end] == most);
        }
    }

    #[test]
    fn what_is_left_out_is_known_without_the_text() {
        // It says so itself, in the same words.
        let (first, last) = ("\n[... 5 characters left out ...]\n", "x".repeat(LAST));
        let first = "ñ".repeat(FIRST - first.len()) + first;
        for (between, note) in [("", None), ("y", Some("[... 1 characters left out ...]\n"))] {
            let mut output = Output::default();
            output.push(format!("{first}{between}{last}").as_bytes());

            let (text, left_out) = output.into_text();

            assert_eq!(left_out.as_ref().map(|it| &text[it.note.clone()]), note);
            if let Some(left_out) = left_out {
                assert_eq!(left_out.to_string(), "1 characters");
                assert!(text.starts_with(&first) && text.ends_with(&last));
                assert_eq!(left_out.note.start, first.len());
            }
        }
    }

    #[test]
    fn the_middle_of_a_long_output_is_counted() {
        // More than is ever held at the same time.
        let text = "0123456789\n".repeat(200_000);

        let shortened = kept(text.as_bytes(), 7777);

        let note = "\n[... 2,170,000 characters left out ...]\n";
        let (first, last) = shortened.split_once(note).unwrap();
        assert!(text.starts_with(first) && text.ends_with(last));
        assert_eq!((first.len(), last.len()), (FIRST, LAST));
    }

    #[test]
    fn memory_stays_limited() {
        let mut output = Output::default();
        for _ in 0..1000 {
            output.push(&[b'x'; 65536]);
            assert!(output.last.len() <= TRIM + 65536);
        }
        assert_eq!(output.first.len(), FIRST);
    }
}
