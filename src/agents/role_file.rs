//! Claude Code agent files: a YAML header between `---` lines, then the role.
//!
//! People write these files by hand, so only the header lines of a changed
//! field are rewritten. Every other byte is written back as it was.

use std::fmt;
use std::ops::Range;

use serde_yaml_ng::{Mapping, Value};
use sha2::{Digest, Sha256};

pub(crate) const MAX_BYTES: usize = 64 * 1024;
pub(crate) const MAX_NAME_CHARS: usize = 40;
/// For agents that the app creates.
pub(crate) const MAX_DESCRIPTION_CHARS: usize = 200;
const BYTE_ORDER_MARK: char = '\u{feff}';
pub(crate) const BUILT_IN_NAMES: [&str; 7] = [
    "claude",
    "claude-code-guide",
    "explore",
    "general-purpose",
    "plan",
    "statusline-setup",
    "web-fetch",
];

#[derive(Clone, Debug)]
pub struct RoleFile {
    pub name: String,
    pub description: String,
    pub model: Option<String>,
    /// Any text, like the model: a file may also name a level that does not exist.
    pub effort: Option<String>,
    pub body: String,
    /// The whole header as parsed. Empty for a new file.
    fields: Mapping,
    line_ending: &'static str,
    original: Option<Original>,
}

/// A parsed file as it was, to tell what the caller has changed since.
#[derive(Clone, Debug)]
struct Original {
    name: String,
    description: String,
    model: Option<String>,
    effort: Option<String>,
    body: String,
    /// The first line, with the byte order mark if the file has one.
    opening: String,
    header: String,
    closing: String,
    /// The header is not strict YAML: see `quote_plain_values`.
    lenient: bool,
}

#[derive(Clone)]
struct HeaderLine {
    text: String,
    is_comment: bool,
}

#[derive(Debug)]
pub enum RoleError {
    NoHeader,
    BadHeader(String),
    BadName,
    MissingDescription,
    TooLarge,
}

impl fmt::Display for RoleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHeader => f.write_str("This file has no agent header (---)."),
            Self::BadHeader(problem) => {
                write!(f, "The agent header (---) has a problem: {problem}")
            }
            Self::BadName => f.write_str(
                "Use 2 to 40 characters for the name: lowercase letters, digits and \
                 hyphens, starting with a letter. Names that Claude Code already uses, \
                 such as plan or explore, are not allowed.",
            ),
            Self::MissingDescription => {
                f.write_str("Add a short description of what this agent does.")
            }
            Self::TooLarge => {
                f.write_str("This agent file is too large. Shorten it to 64 KiB or less.")
            }
        }
    }
}

impl std::error::Error for RoleError {}

impl RoleFile {
    pub fn new(
        name: &str,
        description: &str,
        model: Option<&str>,
        body: &str,
    ) -> Result<RoleFile, RoleError> {
        check_name(name)?;
        check_new_description(description)?;
        let file = RoleFile {
            name: name.into(),
            description: description.into(),
            model: model.map(Into::into),
            effort: None,
            body: body.into(),
            fields: Mapping::new(),
            line_ending: "\n",
            original: None,
        };
        file.validate()?;
        Ok(file)
    }

    pub fn parse(text: &str) -> Result<RoleFile, RoleError> {
        if text.len() > MAX_BYTES {
            return Err(RoleError::TooLarge);
        }
        let mut lines = text.split_inclusive('\n');
        let opening = lines.next().unwrap_or_default();
        if !is_delimiter(opening.trim_start_matches(BYTE_ORDER_MARK)) {
            return Err(RoleError::NoHeader);
        }

        let mut end = opening.len();
        let closing = loop {
            let line = lines.next().ok_or_else(|| {
                bad_header("it is not closed. Add a line with only --- after it.")
            })?;
            if is_delimiter(line) {
                break line;
            }
            end += line.len();
        };
        let header = &text[opening.len()..end];
        let body = &text[end + closing.len()..];

        let (fields, lenient) = match read_fields(header, false) {
            Ok(fields) => (fields, false),
            Err(strict) => (read_fields(header, true).map_err(|_| strict)?, true),
        };
        let name = match fields.get("name") {
            Some(Value::String(name)) => name.clone(),
            _ => return Err(RoleError::BadName),
        };
        // A block description (`>` or `|`) ends with a line break of its own.
        let description = match fields.get("description") {
            Some(Value::String(text)) => text.strip_suffix('\n').unwrap_or(text).to_owned(),
            None | Some(Value::Null) => return Err(RoleError::MissingDescription),
            Some(_) => {
                return Err(bad_header(
                    "the description must be text. Put it in quotes.",
                ));
            }
        };
        let model = match fields.get("model") {
            Some(Value::String(model)) if !model.trim().is_empty() => Some(model.clone()),
            None | Some(Value::Null | Value::String(_)) => None,
            Some(_) => return Err(bad_header("the model must be text.")),
        };
        // Anything else counts as absent. The file could be read before the app
        // knew this field, and still can.
        let effort = match fields.get("effort") {
            Some(Value::String(effort)) if is_one_line(effort) => Some(effort.clone()),
            _ => None,
        };

        let file = RoleFile {
            name: name.clone(),
            description: description.clone(),
            model: model.clone(),
            effort: effort.clone(),
            body: body.to_owned(),
            fields,
            line_ending: if opening.ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            },
            original: Some(Original {
                name,
                description,
                model,
                effort,
                body: body.to_owned(),
                opening: opening.to_owned(),
                header: header.to_owned(),
                closing: closing.to_owned(),
                lenient,
            }),
        };
        file.check()?;
        Ok(file)
    }

    /// Checks the fields, which are public, before the file is written. What
    /// would be written is read again: a file that cannot be is of no use.
    pub fn validate(&self) -> Result<(), RoleError> {
        let text = self.check()?;
        if RoleFile::parse(&text).is_ok_and(|read| self.says_the_same(&read)) {
            Ok(())
        } else {
            Err(unreadable())
        }
    }

    /// Whether both have the same fields. The line breaks of the body follow the
    /// file, and those that end a description do not count.
    fn says_the_same(&self, other: &RoleFile) -> bool {
        let description = |role: &RoleFile| role.description.trim_end_matches('\n').to_owned();
        let body = |role: &RoleFile| role.body.replace("\r\n", "\n");
        self.name == other.name
            && description(self) == description(other)
            && self.model == other.model
            && self.effort == other.effort
            && body(self) == body(other)
    }

    /// The rules for the fields. Returns the text to write.
    fn check(&self) -> Result<String, RoleError> {
        check_name(&self.name)?;
        if self.description.trim().is_empty() {
            return Err(RoleError::MissingDescription);
        }
        for (key, value) in self.optional_fields() {
            if value.is_some_and(|value| !is_one_line(value)) {
                let problem = format!("the {key} must be one line of text, or absent.");
                return Err(bad_header(problem));
            }
        }
        let text = self.try_render()?;
        if text.len() > MAX_BYTES {
            return Err(RoleError::TooLarge);
        }
        Ok(text)
    }

    /// The fields that can be absent, in the order of a new file.
    fn optional_fields(&self) -> [(&'static str, Option<&String>); 2] {
        [
            ("model", self.model.as_ref()),
            ("effort", self.effort.as_ref()),
        ]
    }

    /// The text to write. Call `validate` first after changing a field: if the
    /// header cannot be edited safely, this returns the file as it was.
    pub fn render(&self) -> String {
        self.try_render().unwrap_or_else(|_| {
            self.original.as_ref().map_or_else(String::new, |original| {
                [
                    original.opening.as_str(),
                    &original.header,
                    &original.closing,
                    &original.body,
                ]
                .concat()
            })
        })
    }

    fn try_render(&self) -> Result<String, RoleError> {
        let eol = self.line_ending;
        let Some(original) = &self.original else {
            let mut header = field_line("name", &self.name, eol)
                + &field_line("description", &self.description, eol);
            for (key, value) in self.optional_fields() {
                if let Some(value) = value {
                    header += &field_line(key, value, eol);
                }
            }
            return Ok(format!("---{eol}{header}---{eol}{}", self.body));
        };

        let header = self.edit_header(original)?;

        // A browser sends edited text with plain newlines. Text that still has
        // a carriage return is left exactly as the caller wrote it.
        let body = if eol == "\r\n" && self.body != original.body && !self.body.contains('\r') {
            self.body.replace('\n', eol)
        } else {
            self.body.clone()
        };

        let mut text = [original.opening.as_str(), &header, &original.closing].concat();
        if !body.is_empty() && !text.ends_with('\n') {
            text.push_str(eol);
        }
        text.push_str(&body);
        Ok(text)
    }

    /// The original header with the lines of each changed field replaced, then
    /// read back to make sure that it says what was meant and nothing else.
    fn edit_header(&self, original: &Original) -> Result<String, RoleError> {
        let mut changes = Vec::new();
        if self.name != original.name {
            changes.push(("name", Some(&self.name)));
        }
        if self.description != original.description {
            changes.push(("description", Some(&self.description)));
        }
        if self.model != original.model {
            changes.push(("model", self.model.as_ref()));
        }
        if self.effort != original.effort {
            changes.push(("effort", self.effort.as_ref()));
        }
        if changes.is_empty() {
            return Ok(original.header.clone());
        }
        for (key, value) in &changes {
            if value.is_some_and(|value| read_fields(&field_line(key, value, "\n"), false).is_err())
            {
                return Err(unreadable());
            }
        }

        let unsafe_edit = || {
            bad_header(
                "it cannot be changed without changing other settings. \
                 Edit this file by hand.",
            )
        };
        let mut lines: Vec<HeaderLine> = original
            .header
            .split_inclusive('\n')
            .map(|text| HeaderLine {
                text: text.to_owned(),
                is_comment: false,
            })
            .collect();
        // Comments among the lines of a changed field stay. This is settled
        // here, while the header is still as it was read.
        for (key, _) in &changes {
            for index in field_lines(&lines, key).unwrap_or_default() {
                lines[index].is_comment = self.is_comment(&lines, index, original.lenient);
            }
        }
        let mut expected = self.fields.clone();
        for (key, value) in changes {
            match value {
                Some(value) => expected.insert(key.into(), value.as_str().into()),
                None => expected.shift_remove(key),
            };
            let new_line = |eol_of: &HeaderLine, value: &str| HeaderLine {
                text: field_line(key, value, ending_of(&eol_of.text)),
                is_comment: false,
            };
            match field_lines(&lines, key) {
                Some(range) => {
                    let mut replacement: Vec<HeaderLine> = value
                        .map(|value| new_line(&lines[range.end - 1], value))
                        .into_iter()
                        .collect();
                    replacement.extend(
                        lines[range.clone()]
                            .iter()
                            .filter(|l| l.is_comment)
                            .cloned(),
                    );
                    lines.splice(range, replacement);
                }
                // Only the model and the effort can be absent. They go after the
                // description, in this order.
                None => {
                    let value = value.ok_or_else(unsafe_edit)?;
                    let at = ["model", "description"]
                        .iter()
                        .find_map(|before| field_lines(&lines, before))
                        .ok_or_else(unsafe_edit)?
                        .end;
                    let line = new_line(&lines[at - 1], value);
                    lines.insert(at, line);
                }
            }
        }

        let header: String = lines.into_iter().map(|line| line.text).collect();
        match read_fields(&header, original.lenient) {
            Ok(fields) if fields == expected => Ok(header),
            _ => Err(unsafe_edit()),
        }
    }

    /// Whether an indented line that starts with `#` is a comment, and not part
    /// of a block or quoted value: changing its text changes no field. The
    /// change goes right after the `#`, because a line that closes a quoted
    /// value may go on with a real comment.
    fn is_comment(&self, lines: &[HeaderLine], index: usize, lenient: bool) -> bool {
        let line = &lines[index].text;
        if !line.starts_with([' ', '\t']) || !line.trim_start().starts_with('#') {
            return false;
        }
        let hash = line.len() - line.trim_start().len();
        let changed: String = lines
            .iter()
            .enumerate()
            .map(|(other, line)| {
                let mut text = line.text.clone();
                if other == index {
                    text.insert(hash + 1, 'x');
                }
                text
            })
            .collect();
        matches!(read_fields(&changed, lenient), Ok(fields) if fields == self.fields)
    }
}

pub fn content_hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A line with only `---`, possibly followed by spaces.
fn is_delimiter(line: &str) -> bool {
    line.trim_end() == "---"
}

fn read_fields(header: &str, lenient: bool) -> Result<Mapping, RoleError> {
    let quoted;
    let header = if lenient {
        quoted = quote_plain_values(header);
        &quoted
    } else {
        header
    };
    match serde_yaml_ng::from_str(header) {
        Ok(Value::Mapping(fields)) => Ok(fields),
        Ok(Value::Null) => Ok(Mapping::new()),
        Ok(_) => Err(bad_header(
            "it must be a list of settings, one `key: value` per line.",
        )),
        Err(error) => Err(bad_header(format!(
            "it could not be read. A common cause is text with a colon that is not in quotes. \
             ({error})"
        ))),
    }
}

/// Claude Code accepts `key: Use when: asked`, which strict YAML refuses. This
/// quotes such values, so that they are read as the rest of the line.
fn quote_plain_values(header: &str) -> String {
    header
        .split_inclusive('\n')
        .map(|line| {
            let content = line.trim_end_matches(['\r', '\n']);
            let Some((key, value)) = content.split_once(": ") else {
                return line.to_owned();
            };
            let value = value.trim();
            let top_level = !key.starts_with([' ', '\t', '#', '-']);
            let plain = !value.starts_with(['"', '\'', '[', '{', '|', '>', '&', '*', '!', '#']);
            // A colon that only appears in a comment is no error.
            let before_comment = value.split(" #").next().unwrap_or(value);
            if top_level && plain && before_comment.contains(": ") {
                format!("{key}: {}{}", quote(value), ending_of(line))
            } else {
                line.to_owned()
            }
        })
        .collect()
}

/// The lines that hold a top-level field: the one with its key, and the
/// indented or blank lines that continue its value, up to the last one that is
/// neither blank nor a comment.
fn field_lines(lines: &[HeaderLine], key: &str) -> Option<Range<usize>> {
    let written = [key.to_owned(), format!("\"{key}\""), format!("'{key}'")];
    let start = lines.iter().position(|line| {
        written.iter().any(|written| {
            line.text
                .strip_prefix(written.as_str())
                .is_some_and(|rest| rest.trim_start_matches([' ', '\t']).starts_with(':'))
        })
    })?;
    let length = lines[start + 1..]
        .iter()
        .take_while(|line| line.text.starts_with([' ', '\t']) || line.text.trim().is_empty())
        .enumerate()
        .filter(|(_, line)| !line.is_comment && !line.text.trim().is_empty())
        .last()
        .map_or(0, |(index, _)| index + 1);
    Some(start..start + 1 + length)
}

fn ending_of(line: &str) -> &'static str {
    if line.ends_with("\r\n") { "\r\n" } else { "\n" }
}

fn field_line(key: &str, value: &str, eol: &str) -> String {
    let value = if reads_as_plain_text(value) {
        value.to_owned()
    } else {
        quote(value)
    };
    format!("{key}: {value}{eol}")
}

/// Whether the value can be written without quotes. This is deliberately
/// narrow, and leaves out words that some YAML readers take for other types.
fn reads_as_plain_text(value: &str) -> bool {
    const OTHER_TYPES: [&str; 9] = ["true", "false", "null", "yes", "no", "on", "off", "y", "n"];
    value.starts_with(|c: char| c.is_ascii_alphabetic())
        && !value.ends_with(' ')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_./,()".contains(c))
        && !OTHER_TYPES.contains(&value.to_ascii_lowercase().as_str())
}

/// A double-quoted YAML string on one line. JSON's escapes are valid YAML, but
/// JSON leaves some characters as they are that YAML does not allow or reads as
/// line breaks.
fn quote(value: &str) -> String {
    let json = Value::String(value.to_owned());
    let json = serde_json::to_string(&json).expect("a string is always valid JSON");
    json.chars()
        .map(|c| match c {
            '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' => {
                format!("\\u{:04x}", u32::from(c))
            }
            c => c.to_string(),
        })
        .collect()
}

/// `^[a-z][a-z0-9-]{1,39}$`, and not a built-in name.
pub(crate) fn check_name(name: &str) -> Result<(), RoleError> {
    let valid = (2..=MAX_NAME_CHARS).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !BUILT_IN_NAMES.contains(&name);
    if valid {
        Ok(())
    } else {
        Err(RoleError::BadName)
    }
}

/// The rule for agents that the app creates. Files that people wrote may hold
/// longer descriptions, which Claude Code accepts.
fn check_new_description(description: &str) -> Result<(), RoleError> {
    if description.trim().is_empty() {
        Err(RoleError::MissingDescription)
    } else if description.contains(is_line_break) {
        Err(bad_header("the description must be on one line."))
    } else if description.chars().count() > MAX_DESCRIPTION_CHARS {
        Err(bad_header(
            "the description is too long. Use 200 characters or fewer.",
        ))
    } else {
        Ok(())
    }
}

/// Whether the text is one line, and not blank.
fn is_one_line(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains(is_line_break)
}

/// The characters that YAML or Unicode read as the end of a line.
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// For the few characters that YAML does not have, such as U+FFFE.
fn unreadable() -> RoleError {
    bad_header(
        "it would have unusual characters that cannot be read again. Write the description, \
         the model and the effort without them.",
    )
}

fn bad_header(problem: impl Into<String>) -> RoleError {
    RoleError::BadHeader(problem.into())
}
