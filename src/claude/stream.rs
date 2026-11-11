//! Reads what Claude Code writes with `--output-format stream-json`: one JSON
//! object on each line.
//!
//! The reply comes twice. `stream_event` lines have it in small parts, while it
//! is written. They are only good for a preview: when a stream breaks, Claude
//! Code asks again, and parts come a second time or never. `assistant` lines
//! have each block once it is complete.
//!
//! The output is not trusted. The lines are read into types that skip what is
//! not needed, because a tree of JSON values can take many times the memory of
//! its text.

use std::borrow::Cow;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use serde_json::value::RawValue;

use crate::sandbox::Secret;

/// For the preview, for the complete reply and for a structured one.
const MAX_REPLY_BYTES: usize = 1024 * 1024;
/// How much of that a call takes besides its id, so that the calls have a limit too.
const CALL_BYTES: usize = 100;
/// For each text of a call and of its result.
const MAX_CALL_CHARS: usize = 30_000;
/// Between two blocks of text.
const BLANK_LINE: &str = "\n\n";

/// What a line of output means for the turn.
#[derive(Debug)]
pub enum Line {
    /// The next part of the preview.
    Text(String),
    /// The agent calls a tool. The input is JSON, unless it was so long that it was
    /// cut.
    Call {
        id: String,
        name: String,
        input: String,
    },
    /// What the tool answered to the call with this id. A long text is cut.
    Returned {
        id: String,
        failed: bool,
        text: String,
    },
    Result(Answer),
    /// The preview or the reply is over its limit.
    TooLong,
    /// Not JSON, or a result that does not say whether the turn failed.
    Unreadable,
}

/// How the turn went.
#[derive(Debug)]
pub struct Answer {
    pub cost_usd: f64,
    /// The complete reply, or Claude's own explanation if the turn failed.
    pub reply: Result<String, String>,
    /// The turn failed because the API refused the model: it knows none with this
    /// name, or the account may not use it.
    pub model_refused: bool,
    /// What Claude gave in the form asked for with `--json-schema`, or null.
    pub structured_output: Value,
    /// For each call the length of the complete reply before it, in UTF-16 units.
    pub places: Vec<(String, usize)>,
}

/// Puts the preview and the complete reply together.
#[derive(Default)]
pub struct Transcript<'a> {
    /// Hidden in what a tool gets and answers.
    secret: Option<&'a Secret>,
    preview_bytes: usize,
    /// A block has begun since the last text of the preview.
    new_block: bool,
    /// The blocks of the complete reply.
    blocks: Vec<String>,
    /// With the calls.
    reply_bytes: usize,
    /// The length of the text as JavaScript counts it.
    reply_units: usize,
    /// See [`Answer::places`].
    places: Vec<(String, usize)>,
    /// Where the blocks since the last tool result begin.
    step: usize,
    /// Set after a break: the model may now repeat the blocks from here on.
    repeating: Option<usize>,
    /// The last problem that Claude Code reported is that the model was not found.
    model_not_found: bool,
}

#[derive(Deserialize)]
struct Kind<'a> {
    #[serde(borrow, rename = "type")]
    kind: Cow<'a, str>,
}

/// A value of any type. A field that turns out odd is then no reason to refuse
/// the whole line.
type Any<'a> = Option<&'a RawValue>;

#[derive(Deserialize)]
struct StreamEvent<'a> {
    event: Event,
    /// Set for what happens inside a tool, such as another agent.
    #[serde(borrow)]
    parent_tool_use_id: Any<'a>,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    delta: Option<Delta>,
}

#[derive(Deserialize)]
struct Delta {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

#[derive(Deserialize)]
struct AssistantLine<'a> {
    #[serde(borrow)]
    message: Message<'a>,
    parent_tool_use_id: Any<'a>,
    /// Claude Code wrote this itself, to report a problem with the API.
    is_api_error_message: Any<'a>,
    /// Then this is the kind of the problem.
    error: Any<'a>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    content: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(borrow, rename = "type")]
    kind: Cow<'a, str>,
    text: Any<'a>,
    /// These three are those of a call.
    id: Any<'a>,
    name: Any<'a>,
    input: Any<'a>,
    /// And these three those of its result.
    tool_use_id: Any<'a>,
    is_error: Any<'a>,
    content: Any<'a>,
}

#[derive(Deserialize)]
struct UserLine<'a> {
    #[serde(borrow)]
    message: Any<'a>,
    parent_tool_use_id: Any<'a>,
    /// Claude Code wrote this itself.
    #[serde(rename = "isSynthetic")]
    is_synthetic: Any<'a>,
}

#[derive(Deserialize)]
struct ResultLine<'a> {
    is_error: bool,
    #[serde(borrow)]
    total_cost_usd: Any<'a>,
    result: Any<'a>,
    errors: Any<'a>,
    subtype: Any<'a>,
    /// The type of the API's own error, if that ended the turn.
    api_error_type: Any<'a>,
    structured_output: Any<'a>,
}

/// The value as a `T`, if it is one.
fn read_as<'a, T: Deserialize<'a>>(value: Any<'a>) -> Option<T> {
    serde_json::from_str(value?.get()).ok()
}

/// Whether the value is this text.
fn is_text(value: Any, text: &str) -> bool {
    read_as::<String>(value).is_some_and(|value| value == text)
}

/// At most `MAX_CALL_CHARS` of the text.
fn cut(text: &str) -> String {
    text.chars().take(MAX_CALL_CHARS).collect()
}

/// The text of the content of a result, which is a text or a list of blocks.
fn result_text(content: Any) -> String {
    read_as::<String>(content).unwrap_or_else(|| {
        let blocks: Vec<&RawValue> = read_as(content).unwrap_or_default();
        let texts = blocks.into_iter().filter_map(|block| {
            let block: Block = read_as(Some(block))?;
            read_as::<String>(block.text)
        });
        texts.collect::<Vec<_>>().join("\n")
    })
}

impl<'a> Transcript<'a> {
    pub fn new(secret: &'a Secret) -> Transcript<'a> {
        Transcript {
            secret: Some(secret),
            ..Transcript::default()
        }
    }

    /// What the line means, in the order in which it happened. Empty if it needs no
    /// reaction. May change the line, to make it readable.
    pub fn read(&mut self, line: &mut [u8]) -> Vec<Line> {
        if line.trim_ascii().is_empty() {
            return Vec::new();
        }
        replace_half_characters(line);
        let line = &*String::from_utf8_lossy(line);
        let Ok(Kind { kind }) = serde_json::from_str(line) else {
            return match serde_json::from_str::<IgnoredAny>(line) {
                Ok(_) => Vec::new(),
                Err(_) => vec![Line::Unreadable],
            };
        };
        match kind.as_ref() {
            "stream_event" => {
                let event = serde_json::from_str(line).ok();
                let text = event.and_then(|event| self.preview(event));
                text.into_iter().collect()
            }
            "assistant" => {
                serde_json::from_str(line).map_or(Vec::new(), |line| self.add_blocks(line))
            }
            "user" => serde_json::from_str(line).map_or(Vec::new(), |line| self.next_step(line)),
            "result" => {
                let end = serde_json::from_str(line).map(|line| self.end(line));
                vec![end.unwrap_or(Line::Unreadable)]
            }
            _ => Vec::new(),
        }
    }

    /// The text of an event, after a blank line if it begins another block.
    fn preview(&mut self, line: StreamEvent) -> Option<Line> {
        if line.parent_tool_use_id.is_some() {
            return None;
        }
        match (line.event.kind.as_str(), line.event.delta) {
            ("content_block_start", _) => {
                self.new_block = true;
                None
            }
            (
                "content_block_delta",
                Some(Delta {
                    kind: Some(kind),
                    text: Some(text),
                }),
            ) if kind == "text_delta" && !text.is_empty() => {
                let separate = self.new_block && self.preview_bytes > 0;
                self.new_block = false;
                let text = if separate {
                    format!("{BLANK_LINE}{text}")
                } else {
                    text
                };
                self.preview_bytes += text.len();
                if self.preview_bytes > MAX_REPLY_BYTES {
                    return Some(Line::TooLong);
                }
                Some(Line::Text(text))
            }
            _ => None,
        }
    }

    /// Adds one complete block, or several, to the reply. Returns the calls in them.
    fn add_blocks(&mut self, line: AssistantLine) -> Vec<Line> {
        let mut calls = Vec::new();
        if line.parent_tool_use_id.is_some() {
            return calls;
        }
        if read_as(line.is_api_error_message) == Some(true) {
            self.model_not_found = is_text(line.error, "model_not_found");
            return calls;
        }
        for block in line.message.content {
            let Some(block) = read_as::<Block>(Some(block)) else {
                continue;
            };
            match block.kind.as_ref() {
                "text" => self.add_text(block.text),
                "tool_use" => calls.extend(self.add_call(&block)),
                _ => {}
            }
            if self.reply_bytes > MAX_REPLY_BYTES {
                calls.push(Line::TooLong);
                break;
            }
        }
        calls
    }

    fn add_text(&mut self, text: Any) {
        let text: Option<String> = read_as(text);
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return;
        };
        if self.is_repeated(&text) {
            return;
        }
        if !self.blocks.is_empty() {
            self.reply_bytes += BLANK_LINE.len();
            self.reply_units += BLANK_LINE.len();
        }
        self.reply_bytes += text.len();
        self.reply_units += text.encode_utf16().count();
        self.blocks.push(text);
    }

    fn add_call(&mut self, block: &Block) -> Option<Line> {
        let id = cut(&read_as::<String>(block.id)?);
        let name = cut(&read_as::<String>(block.name)?);
        self.reply_bytes += CALL_BYTES + id.len();
        self.places.push((id.clone(), self.reply_units));
        let input = self.without_secret(block.input.map_or("", RawValue::get));
        Some(Line::Call { id, name, input })
    }

    /// At most `MAX_CALL_CHARS` of the text. The secret is hidden first, or a part of
    /// it could stay at the end.
    fn without_secret(&self, text: &str) -> String {
        match self.secret {
            Some(secret) => cut(&secret.hide_in(text)),
            None => cut(text),
        }
    }

    /// Whether the model writes a block again that was complete before a break.
    ///
    /// Claude Code keeps such blocks and asks the model to go on after them,
    /// without a recap. If it does begin again, the repeated blocks come first
    /// and in their old order.
    fn is_repeated(&mut self, text: &str) -> bool {
        let Some(from) = self.repeating else {
            return false;
        };
        let found = self.blocks[from..].iter().position(|block| block == text);
        self.repeating = found.map(|at| from + at + 1);
        found.is_some()
    }

    /// Between two messages of the model there is always a `user` line: the
    /// result of a tool or, if a message was cut off, the request to go on.
    fn next_step(&mut self, line: UserLine) -> Vec<Line> {
        if line.parent_tool_use_id.is_some() {
            return Vec::new();
        }
        if read_as(line.is_synthetic) == Some(true) {
            self.repeating = Some(self.step);
        } else {
            self.step = self.blocks.len();
            self.repeating = None;
        }
        let message: Option<Message> = read_as(line.message);
        let blocks = message.map_or(Vec::new(), |message| message.content);
        let results = blocks.into_iter().filter_map(|block| {
            let block: Block = read_as(Some(block)).filter(|b: &Block| b.kind == "tool_result")?;
            Some(Line::Returned {
                id: cut(&read_as::<String>(block.tool_use_id)?),
                failed: read_as(block.is_error) == Some(true),
                text: self.without_secret(&result_text(block.content)),
            })
        });
        results.collect()
    }

    fn end(&mut self, line: ResultLine) -> Line {
        // As a tree of values, it takes many times the memory of its text.
        if line
            .structured_output
            .is_some_and(|output| output.get().len() > MAX_REPLY_BYTES)
        {
            return Line::TooLong;
        }
        // Claude Code blames the model for every answer 404, also for one that does
        // not come from the API. The API gives its errors a type.
        let model_refused = self.model_not_found && is_text(line.api_error_type, "not_found_error");
        let result: Option<String> = read_as(line.result);
        let reply = if line.is_error {
            // Some failures have no text of their own, only a list or a subtype.
            let errors: Option<Vec<String>> = read_as(line.errors);
            let explanation = [result, errors.map(|errors| errors.join("\n"))]
                .into_iter()
                .flatten()
                .find(|text| !text.trim().is_empty());
            Err(explanation.unwrap_or_else(|| {
                let subtype: Option<String> = read_as(line.subtype);
                let subtype = subtype.as_deref().unwrap_or("no reason given");
                format!("Claude Code reported an error ({subtype}).")
            }))
        } else if self.blocks.is_empty() {
            let text = result.unwrap_or_default();
            if text.len() > MAX_REPLY_BYTES {
                return Line::TooLong;
            }
            Ok(text)
        } else {
            Ok(self.blocks.join(BLANK_LINE))
        };
        Line::Result(Answer {
            cost_usd: read_as(line.total_cost_usd).unwrap_or_default(),
            reply,
            model_refused,
            structured_output: read_as(line.structured_output).unwrap_or_default(),
            places: std::mem::take(&mut self.places),
        })
    }
}

/// Puts U+FFFD in the place of every escape that is only half of a character,
/// such as `\ud83d` alone. JSON can hold those, but no text in Rust can.
fn replace_half_characters(line: &mut [u8]) {
    let mut at = 0;
    while let Some(found) = line
        .get(at..)
        .and_then(|rest| rest.iter().position(|byte| *byte == b'\\'))
    {
        at += found;
        at += match escaped_unit(&line[at..]) {
            // Another escape, such as `\n` or `\\`.
            None => 2,
            Some(0xD800..=0xDBFF)
                if matches!(escaped_unit(&line[at + 6..]), Some(0xDC00..=0xDFFF)) =>
            {
                12
            }
            Some(0xD800..=0xDFFF) => {
                line[at..at + 6].copy_from_slice(b"\\ufffd");
                6
            }
            Some(_) => 6,
        };
    }
}

/// The UTF-16 unit of an escape like `\u00e9` at the start of the text.
fn escaped_unit(text: &[u8]) -> Option<u16> {
    let digits = text.strip_prefix(b"\\u")?.get(..4)?;
    u16::from_str_radix(str::from_utf8(digits).ok()?, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a line means that means one thing, or nothing.
    fn read(line: &str) -> Option<Line> {
        let mut read = Transcript::default().read(&mut line.to_owned().into_bytes());
        assert!(read.len() < 2, "{read:?}");
        read.pop()
    }

    /// What a turn with these lines gives.
    struct Turn {
        preview: String,
        /// `None` without a result.
        reply: Option<Result<String, String>>,
        /// Those of the calls, with their ids.
        places: Vec<(String, usize)>,
        /// Id, failed and text of each result.
        returned: Vec<(String, bool, String)>,
        /// Id, name and input.
        calls: Vec<[String; 3]>,
        too_long: bool,
    }

    fn turn(lines: &[impl AsRef<str>]) -> Turn {
        let mut turn = Turn {
            preview: String::new(),
            reply: None,
            places: Vec::new(),
            returned: Vec::new(),
            calls: Vec::new(),
            too_long: false,
        };
        let mut transcript = Transcript::default();
        for line in lines {
            for line in transcript.read(&mut line.as_ref().to_owned().into_bytes()) {
                match line {
                    Line::Text(text) => turn.preview.push_str(&text),
                    Line::Call { id, name, input } => turn.calls.push([id, name, input]),
                    Line::Returned { id, failed, text } => turn.returned.push((id, failed, text)),
                    Line::Result(answer) => {
                        turn.reply = Some(answer.reply);
                        turn.places = answer.places;
                    }
                    Line::TooLong => turn.too_long = true,
                    Line::Unreadable => {}
                }
            }
        }
        turn
    }

    fn preview(lines: &[&str]) -> String {
        turn(lines).preview
    }

    /// The reply of a turn that goes well after these lines.
    fn reply(lines: &[&str]) -> String {
        let end = r#"{"type":"result","is_error":false,"result":"From the result."}"#;
        turn(&[lines, &[end]].concat()).reply.unwrap().unwrap()
    }

    fn event(event: &str) -> String {
        format!(r#"{{"type":"stream_event","event":{event},"parent_tool_use_id":null}}"#)
    }

    fn block() -> String {
        event(r#"{"type":"content_block_start","index":0,"content_block":{"type":"text"}}"#)
    }

    fn delta(text: &str) -> String {
        event(&format!(
            r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}}"#
        ))
    }

    fn assistant(blocks: &str) -> String {
        format!(
            r#"{{"type":"assistant","message":{{"content":[{blocks}]}},"parent_tool_use_id":null}}"#
        )
    }

    fn says(text: &str) -> String {
        assistant(&format!(r#"{{"type":"text","text":"{text}"}}"#))
    }

    /// Claude Code asks the model to go on where its message was cut off.
    const GO_ON: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"Resume directly."}]},"parent_tool_use_id":null,"isSynthetic":true}"#;
    const TOOL_RESULT: &str = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"a"}]},"parent_tool_use_id":null}"#;

    fn answer(line: &str) -> Answer {
        match read(line) {
            Some(Line::Result(answer)) => answer,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_blocks_with_text_are_separated_in_the_preview() {
        let (block, a, nothing) = (block(), delta("a"), delta(""));

        assert_eq!(preview(&[&block, &a, &a]), "aa");
        assert_eq!(preview(&[&block, &a, &block, &a]), "a\n\na");
        // A block for a tool, or one that stayed empty.
        assert_eq!(
            preview(&[&block, &a, &block, &nothing, &block, &a]),
            "a\n\na"
        );
        assert_eq!(preview(&[&block, &nothing, &block, &a]), "a");
    }

    #[test]
    fn the_preview_is_only_what_the_agent_itself_writes() {
        let thinking = r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Hm.","text":"Hm."}}"#;
        let from_a_tool = delta("a").replace("null", r#""toolu_1""#);
        let block_from_a_tool = block().replace("null", r#""toolu_1""#);

        assert_eq!(preview(&[&event(thinking)]), "");
        assert_eq!(preview(&[&from_a_tool]), "");
        assert_eq!(
            preview(&[&delta("a"), &block_from_a_tool, &delta("b")]),
            "ab"
        );
        assert_eq!(preview(&[&says("a")]), "");
    }

    #[test]
    fn the_reply_is_the_text_of_the_assistant_lines() {
        let tool = r#"{"type":"tool_use","id":"toolu_1","name":"t","input":{"text":"no"}}"#;
        let mixed = format!(
            r#"{{"type":"thinking","thinking":"no","text":"no"}},{{"type":"text","text":"b"}},{tool},7,{{"type":"text","text":""}},{{"type":"text","text":["odd"]}},{{"type":"text","text":"c"}}"#
        );
        let from_a_tool = says("no").replace("null", r#""toolu_1""#);

        assert_eq!(reply(&[&says("a")]), "a");
        assert_eq!(
            reply(&[
                &delta("no"),
                &says("a"),
                &assistant(tool),
                TOOL_RESULT,
                &from_a_tool,
                &assistant(&mixed),
            ]),
            "a\n\nb\n\nc"
        );
    }

    #[test]
    fn without_a_text_in_assistant_lines_the_reply_is_that_of_the_result() {
        assert_eq!(reply(&[&delta("a")]), "From the result.");
        assert_eq!(reply(&[&says("")]), "From the result.");
        assert_eq!(
            reply(&[r#"{"type":"assistant","message":{"content":"odd"}}"#]),
            "From the result."
        );
    }

    #[test]
    fn what_claude_code_itself_says_about_an_error_is_not_the_reply() {
        let notice = says("API Error: Connection lost.").replace(
            r#""type":"assistant""#,
            r#""type":"assistant","is_api_error_message":true"#,
        );

        assert_eq!(
            reply(&[&says("a"), &notice, TOOL_RESULT, &says("b")]),
            "a\n\nb"
        );
    }

    #[test]
    fn a_block_that_the_model_repeats_after_a_break_is_kept_once() {
        let (a, b, c, d) = (&*says("a"), &*says("b"), &*says("c"), &*says("d"));

        // As it is asked to: it goes on.
        assert_eq!(reply(&[a, GO_ON, b]), "a\n\nb");
        // It begins again, or with the last block.
        assert_eq!(reply(&[a, GO_ON, a, b]), "a\n\nb");
        assert_eq!(reply(&[a, b, GO_ON, a, b, c]), "a\n\nb\n\nc");
        assert_eq!(reply(&[a, b, GO_ON, b, c]), "a\n\nb\n\nc");
        // Several breaks.
        assert_eq!(
            reply(&[a, GO_ON, a, GO_ON, a, b, GO_ON, b, c]),
            "a\n\nb\n\nc"
        );
        // With other kinds of blocks in between.
        let thinking = assistant(r#"{"type":"thinking","thinking":"Hm."}"#);
        assert_eq!(reply(&[&thinking, a, GO_ON, &thinking, a, b]), "a\n\nb");
        // Only what comes at once is a repetition.
        assert_eq!(reply(&[a, GO_ON, b, a]), "a\n\nb\n\na");
        assert_eq!(reply(&[a, b, GO_ON, a, c, b, d]), "a\n\nb\n\nc\n\nb\n\nd");
    }

    #[test]
    fn a_block_that_comes_twice_without_a_break_is_kept_twice() {
        let a = &*says("a");

        assert_eq!(reply(&[a, a]), "a\n\na");
        assert_eq!(reply(&[a, TOOL_RESULT, a]), "a\n\na");
        // The message before the tool call was complete.
        assert_eq!(
            reply(&[a, TOOL_RESULT, &says("b"), GO_ON, a]),
            "a\n\nb\n\na"
        );
        assert_eq!(reply(&[a, GO_ON, TOOL_RESULT, a]), "a\n\na");
        // Something in a tool was told to go on.
        let elsewhere = GO_ON.replace("null", r#""toolu_1""#);
        assert_eq!(reply(&[a, &elsewhere, a]), "a\n\na");
    }

    fn call(id: &str, input: &str) -> String {
        assistant(&format!(
            r#"{{"type":"tool_use","id":"{id}","name":"t","input":{input}}}"#
        ))
    }

    fn result(blocks: &str) -> String {
        format!(r#"{{"type":"user","message":{{"content":[{blocks}]}},"parent_tool_use_id":null}}"#)
    }

    const END: &str = r#"{"type":"result","is_error":false,"result":""}"#;

    #[test]
    fn a_call_stands_after_the_text_before_it() {
        let places = |lines: &[&str]| -> Vec<usize> {
            let turn = turn(&[lines, &[END]].concat());
            assert_eq!(turn.calls.len(), turn.places.len());
            turn.places.into_iter().map(|(_, place)| place).collect()
        };
        let (a, b) = (&*says("¡Olé! 🎉"), &*says("b"));
        let (first, second) = (&*call("1", "{}"), &*call("2", "{}"));

        assert_eq!(places(&[first, a]), [0]);
        assert_eq!(places(&[a, first, TOOL_RESULT, second, b]), [8, 8]);
        assert_eq!(places(&[a, b, first]), [11]);
        // In the reply, what the model repeats is there once.
        assert_eq!(places(&[a, b, GO_ON, a, first, TOOL_RESULT, b]), [11]);
        // Several blocks in one line.
        let call = r#"{"type":"tool_use","id":"1","name":"t","input":{}}"#;
        let text = r#"{"type":"text","text":"a"}"#;
        let line = assistant(&format!("{text},{call},{text},{call}"));
        assert_eq!(places(&[&line]), [1, 4]);
        // Not one of the agent itself.
        let elsewhere = first.replace("null", r#""toolu_1""#);
        assert_eq!(places(&[&elsewhere]), [0; 0]);
    }

    #[test]
    fn a_result_has_the_text_of_its_blocks() {
        let returned = |fields: &str| {
            let result = format!(r#"{{"type":"tool_result","tool_use_id":"1"{fields}}}"#);
            let mut returned = turn(&[self::result(&result)]).returned;
            let (id, failed, text) = returned.remove(0);
            assert_eq!((&*id, returned.len()), ("1", 0));
            (failed, text)
        };
        let text = |text: &str| (false, text.to_owned());

        assert_eq!(returned(r#","content":"a\nb""#), text("a\nb"));
        let blocks = r#"{"type":"text","text":"a"},{"type":"image"},7,{"type":"text","text":"b"}"#;
        assert_eq!(returned(&format!(r#","content":[{blocks}]"#)), text("a\nb"));
        assert_eq!(returned(""), text(""));
        assert_eq!(returned(r#","content":7,"is_error":"odd""#), text(""));
        let failed = returned(r#","content":"No.","is_error":true"#);
        assert_eq!(failed, (true, "No.".to_owned()));

        let two =
            r#"{"type":"tool_result","tool_use_id":"1"},{"type":"tool_result","tool_use_id":"2"}"#;
        assert_eq!(turn(&[result(two)]).returned.len(), 2);
        let elsewhere = result(two).replace("null", r#""toolu_1""#);
        assert_eq!(turn(&[elsewhere]).returned.len(), 0);
    }

    #[test]
    fn calls_and_results_have_limits() {
        let long = "é".repeat(MAX_CALL_CHARS + 1);
        let cut = &long[2..];
        let block = format!(r#"{{"type":"text","text":"{long}"}}"#);
        for content in [format!(r#""{long}""#), format!("[{block},{block}]")] {
            let line = result(&format!(
                r#"{{"type":"tool_result","tool_use_id":"{long}","content":{content}}}"#
            ));
            let returned = turn(&[line]).returned;
            assert!(returned == [(cut.to_owned(), false, cut.to_owned())]);
        }
        let called = turn(&[call(&long, &format!(r#""{long}""#))]);
        let input = format!("\"{}", &cut[2..]);
        assert!(called.calls == [[cut.to_owned(), "t".to_owned(), input]]);

        // Their number, whether in one line or in many.
        let one = r#"{"type":"tool_use","id":"","name":"","input":{}}"#;
        let most = MAX_REPLY_BYTES / CALL_BYTES;
        for (number, too_long) in [(most, false), (most + 1, true)] {
            let line = assistant(&vec![one; number].join(","));
            assert_eq!(turn(&[line]).too_long, too_long);
            assert_eq!(turn(&vec![assistant(one); number]).too_long, too_long);
        }
    }

    #[test]
    fn a_reply_has_a_limit() {
        let half = "é".repeat(MAX_REPLY_BYTES / 4);
        let second = &half[..half.len() - 2];

        // The blank line between two blocks counts.
        let fits = turn(&[says(&half), says(second)]);
        assert!(!fits.too_long);
        assert!(turn(&[says(&half), says(&format!("{second}a"))]).too_long);

        let fits = turn(&[block(), delta(&half), block(), delta(second)]);
        assert!(!fits.too_long);
        assert_eq!(fits.preview.len(), MAX_REPLY_BYTES);
        let over = turn(&[block(), delta(&half), block(), delta(&format!("{second}a"))]);
        assert!(over.too_long);
        assert_eq!(over.preview, half);

        let result = |text: &str| {
            [format!(
                r#"{{"type":"result","is_error":false,"result":"{text}"}}"#
            )]
        };
        assert!(!turn(&result(&half.repeat(2))).too_long);
        let over = turn(&result(&format!("{}a", half.repeat(2))));
        assert!(over.too_long && over.reply.is_none());
        // Then it is not the reply.
        let long = result(&format!("{}a", half.repeat(2)));
        assert!(!turn(&[says("a"), long[0].clone()]).too_long);
    }

    #[test]
    fn half_a_character_does_not_lose_the_text() {
        let cases = [
            (r"a\ud83d", "a\u{fffd}"),
            (r"\ud83d now", "\u{fffd} now"),
            (r"\uDE00\uD83D", "\u{fffd}\u{fffd}"),
            (r"\ud83d\ud83d\ude00", "\u{fffd}😀"),
            (r"\ud83d\n\\ud83d", "\u{fffd}\n\\ud83d"),
            (r"\ud83d\u0041", "\u{fffd}A"),
            // Whole ones stay as they are.
            (r"\ud83d\ude00 \u00e9", "😀 é"),
        ];
        for (json, text) in cases {
            assert_eq!(preview(&[&block(), &delta(json)]), text, "{json}");
            assert_eq!(reply(&[&says(json)]), text, "{json}");
            let line = |failed: bool| {
                answer(&format!(
                    r#"{{"type":"result","is_error":{failed},"result":"{json}"}}"#
                ))
            };
            assert_eq!(line(false).reply, Ok(text.to_owned()), "{json}");
            assert_eq!(line(true).reply, Err(text.to_owned()), "{json}");
        }
        // A character that arrives in two parts is whole in the reply.
        let parts = [
            &*delta(r"\ud83d"),
            &delta(r"\ude00"),
            &says(r"\ud83d\ude00"),
        ];
        assert_eq!(reply(&parts), "😀");
        // Broken escapes at the end of a line that is not JSON.
        for line in [r"\", r"\u", r"\ud83d", r"\ud83d\", r"\ud83d\ude"] {
            assert!(matches!(read(line), Some(Line::Unreadable)), "{line}");
        }
    }

    #[test]
    fn unknown_lines_are_skipped() {
        for line in [
            r#"{"type":"something_new","event":7,"result":{"a":[1]}}"#,
            r#"{"type":["odd"]}"#,
            r#"{"type":"stream_event","event":{"type":"something_new","delta":7}}"#,
            r#"{"type":"assistant","message":7}"#,
            r#"{"type":"user"}"#,
            r#"{"no_type":true}"#,
            "7",
            "",
            " \r\n",
        ] {
            assert!(read(line).is_none(), "{line}");
        }
    }

    #[test]
    fn a_line_that_is_not_json_is_unreadable() {
        for line in ["Hello", "[ERROR] No.", "7 errors", r#"{"type":"result","#] {
            assert!(matches!(read(line), Some(Line::Unreadable)), "{line}");
        }
    }

    #[test]
    fn a_result_has_a_cost_and_maybe_an_error() {
        let good =
            answer(r#"{"type":"result","is_error":false,"result":"a","total_cost_usd":0.5}"#);
        assert_eq!((good.cost_usd, good.reply), (0.5, Ok("a".to_owned())));

        let bad =
            answer(r#"{"type":"result","is_error":true,"result":"No.","total_cost_usd":0.5}"#);
        assert_eq!((bad.cost_usd, bad.reply), (0.5, Err("No.".to_owned())));
    }

    #[test]
    fn a_result_may_have_a_structured_output() {
        let output = |fields: &str| {
            answer(&format!(
                r#"{{"type":"result","is_error":false,"result":"{{\"a\":1}}"{fields}}}"#
            ))
            .structured_output
        };

        assert_eq!(
            output(r#","structured_output":{"a":["\u00e9\ud83d"]}"#),
            serde_json::json!({ "a": ["é\u{fffd}"] })
        );
        // The text is never taken for it.
        assert_eq!(output(""), Value::Null);
        assert_eq!(output(r#","structured_output":null"#), Value::Null);
        // More than any schema of the app asks for.
        let deep = format!("{}{}", "[".repeat(1000), "]".repeat(1000));
        let deep = format!(r#","structured_output":{deep}"#);
        assert_eq!(output(&deep), Value::Null);
    }

    #[test]
    fn a_structured_output_has_a_limit() {
        let line = |length: usize| {
            let output = "x".repeat(length - 2);
            format!(r#"{{"type":"result","is_error":false,"structured_output":"{output}"}}"#)
        };

        assert!(matches!(
            read(&line(MAX_REPLY_BYTES)),
            Some(Line::Result(_))
        ));
        assert!(matches!(
            read(&line(MAX_REPLY_BYTES + 1)),
            Some(Line::TooLong)
        ));
    }

    #[test]
    fn a_result_only_has_to_say_whether_it_failed() {
        for odd in [
            "",
            r#","result":null,"errors":null,"total_cost_usd":null,"subtype":null"#,
            r#","result":{"a":[1]},"errors":"No.","total_cost_usd":"free","subtype":7"#,
            r#","result":7,"errors":[7],"total_cost_usd":1e999"#,
        ] {
            let line = format!(r#"{{"type":"result","is_error":false{odd}}}"#);
            let answer = answer(&line);
            assert_eq!(answer.cost_usd, 0.0, "{odd}");
            assert_eq!(answer.reply, Ok(String::new()), "{odd}");
            // The reply was already there.
            let turn = turn(&[says("a"), line]);
            assert_eq!(turn.reply, Some(Ok("a".to_owned())), "{odd}");
        }
    }

    #[test]
    fn an_error_without_a_text_is_described_by_what_there_is() {
        let error = |fields: &str| {
            answer(&format!(r#"{{"type":"result","is_error":true{fields}}}"#))
                .reply
                .unwrap_err()
        };

        let subtype = r#","subtype":"error_during_execution""#;
        let errors = r#","errors":["One.","Two."]"#;
        assert_eq!(error(&format!("{subtype}{errors}")), "One.\nTwo.");
        assert_eq!(error(r#","result":" ","errors":["One."]"#), "One.");
        assert!(error(subtype).contains("error_during_execution"));
        assert!(error(&format!(r#"{subtype},"result":7,"errors":7"#)).contains("error_during"));
        assert!(!error("").is_empty());
    }

    #[test]
    fn a_result_that_does_not_say_whether_it_failed_is_unreadable() {
        for line in [
            r#"{"type":"result","result":"a"}"#,
            r#"{"type":"result","result":"a","is_error":"no"}"#,
        ] {
            assert!(matches!(read(line), Some(Line::Unreadable)), "{line}");
        }
    }
}
