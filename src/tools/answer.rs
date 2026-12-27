//! What an agent gets as the answer about a command or a page, and what is stored of it for
//! the operator. Also what every answer with words of others needs.
//!
//! What a command prints and what a page or a file says is never trusted. It is always between
//! two lines with a mark that nobody could know, and only the app says something
//! outside of them.

use std::iter;

use uuid::Uuid;

use super::Failure;
use crate::claude::runner::read_secret;
use crate::commands::{Finished, Limit};
use crate::config::Config;
use crate::sandbox::{Secret, Visit};
use crate::ssh::Use;
use crate::steps::{Kind, StepEnd};

/// How many sites that were not reached the agent is told of, and how many logins that were
/// refused. The operator sees more.
const MAX_NOT_REACHED: usize = 10;
/// Fewer than that if they are longer than this together. So many sites never are, but a
/// command can choose long names for a login.
const MAX_NOT_REACHED_BYTES: usize = 4_000;
/// Fewer characters of the token than this are not worth hiding: they say nothing, and
/// many a text ends with them.
const MIN_PART_BYTES: usize = 4;

const NO_BROWSER: &str = "This computer has no browser, so every page is read without one, also \
                          with browser=true.";

/// What became of a command or a page whose step was waiting.
pub(super) enum Outcome {
    /// Until its end, or until it was stopped.
    Ran(Finished, About),
    /// For this reason.
    Refused(String),
    NotStarted(anyhow::Error),
    /// While it was waiting.
    Stopped,
}

/// What the answer needs to know besides how a program has ended.
pub(super) enum About {
    Command {
        /// Why each folder that is missing cannot be used. The step has these already.
        missing: Vec<String>,
    },
    Page {
        /// Whether this computer has a browser for it.
        has_browser: bool,
    },
}

pub(super) fn not_allowed(reason: String) -> Failure {
    Failure::Refused("not_allowed", reason)
}

pub(super) fn stopped(kind: Kind) -> Failure {
    let what = match kind {
        Kind::Command => "The command",
        Kind::Page => "Reading the page",
        Kind::Search => "The search",
    };
    Failure::Refused("stopped", format!("{what} was stopped."))
}

/// The beginning of a sentence about something that never ran.
pub(super) fn not_started(kind: Kind) -> &'static str {
    match kind {
        Kind::Command => "The command could not start",
        Kind::Page => "The page could not be opened",
        Kind::Search => "The search could not start",
    }
}

/// What is stored of a step, without its time, and what the agent gets.
pub(super) fn ended(
    outcome: Outcome,
    kind: Kind,
    hidden: &Hidden,
) -> (StepEnd, Result<String, Failure>) {
    let without_output = |state, reason| StepEnd {
        state,
        reason,
        ..StepEnd::default()
    };
    match outcome {
        Outcome::Ran(mut finished, about) => {
            hidden.hide_in_output(&mut finished);
            for visit in &mut finished.visits {
                visit.target = hidden.hide_in(&visit.target);
            }
            for Use { login, refused } in &mut finished.ssh {
                for text in [login, refused].into_iter().flatten() {
                    *text = hidden.hide_in(text);
                }
            }
            let went_well = went_well(&finished);
            let (exit_code, reason, answer) = match about {
                About::Command { missing } => (
                    finished.exit_code,
                    finished.limit.map(|limit| limit.to_string()),
                    command_answer(&finished, &missing),
                ),
                // The exit code is that of the reader, which says nothing to the operator.
                About::Page { has_browser } => (
                    None,
                    (!went_well && !finished.stopped).then(|| page_problem(finished.limit)),
                    page_answer(&finished, has_browser),
                ),
            };
            let (state, answer) = if finished.stopped {
                // Whoever stopped it does not wait for this. The operator sees the rest.
                ("stopped", Err(stopped(kind)))
            } else {
                let state = if went_well { "done" } else { "failed" };
                (state, Ok(hidden.hide_in(&answer)))
            };
            let left_out = finished.left_out.map(|left_out| left_out.characters);
            let end = StepEnd {
                state,
                exit_code,
                reason,
                output: finished.output,
                characters_left_out: left_out.and_then(|number| i64::try_from(number).ok()),
                visits: finished.visits,
                ssh: finished.ssh,
                ..StepEnd::default()
            };
            (end, answer)
        }
        Outcome::Refused(reason) => {
            let reason = hidden.hide_in(&reason);
            let end = without_output("refused", Some(reason.clone()));
            (end, Err(not_allowed(reason)))
        }
        Outcome::NotStarted(error) => {
            let details = hidden.hide_in(&format!("{error:#}"));
            // A limit is a sentence for the agent, too. The rest is about the app.
            let limit = error.downcast_ref::<Limit>().map(|limit| match kind {
                Kind::Page => page_problem(Some(*limit)),
                Kind::Command | Kind::Search => limit.to_string(),
            });
            let (reason, told) = if let Some(limit) = limit {
                (limit.clone(), limit)
            } else {
                let problem = not_started(kind);
                eprintln!("{problem}: {details}");
                (
                    format!("{problem}: {details}"),
                    format!("{problem}. The operator can see the reason in the chat."),
                )
            };
            let end = without_output("failed", Some(reason));
            (end, Err(Failure::Refused("not_started", told)))
        }
        Outcome::Stopped => (without_output("stopped", None), Err(stopped(kind))),
    }
}

fn went_well(finished: &Finished) -> bool {
    finished.limit.is_none() && finished.exit_code == Some(0)
}

/// The result of a command for its agent.
fn command_answer(finished: &Finished, missing: &[String]) -> String {
    let mut lines: Vec<String> = finished.limit.iter().map(Limit::to_string).collect();
    lines.extend(
        missing
            .iter()
            .map(|reason| format!("Folder left out: {}", one_line(reason))),
    );
    let seconds = finished.duration.as_secs_f64();
    lines.push(match finished.exit_code {
        Some(code) => format!("exit code {code}, {seconds:.1} s"),
        None => format!("ended after {seconds:.1} s"),
    });
    if finished.output.is_empty() {
        lines.push("No output.".to_owned());
    }
    lines.extend(marked("output", finished));
    lines.extend(not_reached(&finished.visits));
    lines.extend(refused_logins(&finished.ssh));
    lines.join("\n")
}

/// The result of `page_read`. Also what the reader says about a page that it could not
/// read is between the marks: it names what the page leads to, and the page may have
/// harmed the reader.
fn page_answer(finished: &Finished, has_browser: bool) -> String {
    let seconds = finished.duration.as_secs_f64();
    let mut lines = vec![match finished.exit_code {
        Some(0) => format!("The page was read, {seconds:.1} s."),
        _ => format!("The page could not be read, {seconds:.1} s."),
    }];
    lines.extend(finished.limit.map(|limit| page_problem(Some(limit))));
    lines.extend(marked("page", finished));
    lines.extend(not_reached(&finished.visits));
    if !has_browser {
        // The reader cannot know it, and may have said to try it.
        lines.push(NO_BROWSER.to_owned());
    }
    lines.join("\n")
}

/// Why a page could not be read, as far as the app itself knows it.
fn page_problem(limit: Option<Limit>) -> String {
    let problem = match limit {
        None => "The page could not be read.",
        Some(Limit::Time(_)) => "The page took too long, so it was given up.",
        Some(Limit::Memory) => {
            "The page needed more memory than it may use, so the system ended the reader or a \
             part of it."
        }
        Some(Limit::Home | Limit::Disk | Limit::FileSize) => {
            "The page needed more space than it may use."
        }
    };
    problem.to_owned()
}

/// The output between two lines with a mark, after a line that says so if something of
/// it is left out. Nothing without any output.
///
/// A program can print everything that the app could say, and a page can have it in its
/// text. So the mark is made up only now, when the program has ended.
fn marked(what: &str, finished: &Finished) -> Vec<String> {
    let mut output = finished.output.clone();
    if output.is_empty() {
        return Vec::new();
    }
    let mark = mark(&output);
    let mut lines = Vec::new();
    // A program can print the line that stands there. So it is said here, too, and the
    // agent gets that line with the mark.
    if let Some(left_out) = &finished.left_out {
        lines.push(format!(
            "{left_out} were left out in the middle of the {what}."
        ));
        let note = &output[left_out.note.clone()];
        let place = format!("--- {left_out} left out {mark} ---");
        let note = note.replace(note.trim_matches('\n'), &place);
        output.replace_range(left_out.note.clone(), &note);
    }
    let output = output.strip_suffix('\n').unwrap_or(&output);
    lines.extend(between(what, &mark, output));
    lines
}

/// The text of a file between two lines like those around an output. It is there exactly as
/// it is, also a line break at its end.
pub(super) fn marked_file(text: &str) -> String {
    between("file", &mark(text), text).join("\n")
}

fn between(what: &str, mark: &str, text: &str) -> [String; 3] {
    [
        format!("--- {what} {mark} ---"),
        text.to_owned(),
        format!("--- end of {what} {mark} ---"),
    ]
}

/// Eight characters that are not in the output.
fn mark(output: &str) -> String {
    let new = || Uuid::new_v4().simple().to_string()[..8].to_owned();
    let mut marks = iter::repeat_with(new);
    marks
        .find(|mark| !output.contains(mark))
        .expect("there is always another one")
}

/// Such as `Not reached: example.net (not one of the sites of this agent)`.
fn not_reached(visits: &[Visit]) -> Option<String> {
    let refused = visits.iter().filter_map(|Visit { target, refused }| {
        let reason = refused.as_ref()?;
        Some(format!("{target} ({reason})"))
    });
    a_few("Not reached", &refused.collect::<Vec<_>>())
}

/// Such as `SSH refused: root@example.com (not in the list)`. Without this, the agent would
/// only know that the server did not let it in.
fn refused_logins(uses: &[Use]) -> Option<String> {
    let refused = uses.iter().filter_map(|Use { login, refused }| {
        let reason = refused.as_ref()?;
        Some(match login {
            Some(login) => format!("{login} ({reason})"),
            None => reason.clone(),
        })
    });
    a_few("SSH refused", &refused.collect::<Vec<_>>())
}

/// A line with the first ones of `all`, and how many more there are.
fn a_few(what: &str, all: &[String]) -> Option<String> {
    let mut room = MAX_NOT_REACHED_BYTES;
    let first = all.iter().take(MAX_NOT_REACHED).take_while(|text| {
        let rest = room.checked_sub(text.len());
        room = rest.unwrap_or_default();
        rest.is_some()
    });
    let first: Vec<&str> = first.map(String::as_str).collect();
    let more = match all.len() - first.len() {
        0 => String::new(),
        more => format!(", and {more} more"),
    };
    (!first.is_empty()).then(|| format!("{what}: {}{more}", first.join(", ")))
}

/// A path in the text can have a line break, and must not begin a line of its own.
fn one_line(text: &str) -> String {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    text.replace(breaks, "\u{fffd}")
}

/// Takes the token of Claude out of every text of a step or a file, in case the operator has
/// a copy of it in one of the folders or files. The first one is what the reply is written
/// with.
pub(super) struct Hidden(pub(super) Vec<Secret>);

impl Hidden {
    /// Adds what the operator has entered since then, if so.
    pub(super) fn learn(&mut self, config: &Config) -> anyhow::Result<()> {
        let now = read_secret(&config.claude_token_file())?;
        self.0.extend(now.filter(|now| !self.0.contains(now)));
        Ok(())
    }

    pub(super) fn hide_in(&self, text: &str) -> String {
        let secrets = self.0.iter();
        secrets.fold(text.to_owned(), |text, secret| secret.hide_in(&text))
    }

    /// `hide_in` for an output whose middle may be left out. That can begin or end inside
    /// a token, and then one part of it is still there.
    fn hide_in_output(&self, finished: &mut Finished) {
        let Some(left_out) = &mut finished.left_out else {
            finished.output = self.hide_in(&finished.output);
            return;
        };
        let (first, rest) = finished.output.split_at(left_out.note.start);
        let (note, last) = rest.split_at(left_out.note.len());
        let (mut first, mut last) = (self.hide_in(first), self.hide_in(last));
        for Secret::SubscriptionToken(token) | Secret::ApiKey(token) in &self.0 {
            let sizes = || (MIN_PART_BYTES..token.len()).rev();
            let mut beginnings = sizes().filter_map(|size| token.get(..size));
            if let Some(before) = beginnings.find_map(|part| first.strip_suffix(part)) {
                first = format!("{before}[hidden]");
            }
            let mut ends = sizes().filter_map(|size| token.get(token.len() - size..));
            if let Some(after) = ends.find_map(|part| last.strip_prefix(part)) {
                last = format!("[hidden]{after}");
            }
        }
        left_out.note = first.len()..first.len() + note.len();
        finished.output = [&first, note, &last].concat();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::anyhow;

    use super::*;
    use crate::commands::LeftOut;

    #[test]
    fn only_a_limit_is_told_when_a_command_did_not_start() {
        let hidden = Hidden(vec![Secret::ApiKey("sk-ant-1".to_owned())]);
        let limit = Limit::Disk.to_string();
        for (error, stored, told) in [
            (anyhow!(Limit::Disk), &*limit, &*limit),
            (
                anyhow!("no file sk-ant-1").context("cannot begin"),
                "The command could not start: cannot begin: no file [hidden]",
                "The command could not start. The operator can see the reason in the chat.",
            ),
        ] {
            let (end, answer) = ended(Outcome::NotStarted(error), Kind::Command, &hidden);

            assert_eq!(end.state, "failed");
            assert_eq!(end.reason.as_deref(), Some(stored));
            let Err(Failure::Refused(code, message)) = answer else {
                panic!("{stored}");
            };
            assert_eq!((code, &*message), ("not_started", told));
        }
    }

    #[test]
    fn a_page_that_did_not_start_is_not_called_a_command() {
        for (error, stored, told) in [
            (
                anyhow!(Limit::Disk),
                "The page needed more space than it may use.",
                "The page needed more space than it may use.",
            ),
            (
                anyhow!("no systemd"),
                "The page could not be opened: no systemd",
                "The page could not be opened. The operator can see the reason in the chat.",
            ),
        ] {
            let outcome = Outcome::NotStarted(error);
            let (end, answer) = ended(outcome, Kind::Page, &Hidden(Vec::new()));

            assert_eq!((end.state, end.reason.as_deref()), ("failed", Some(stored)));
            let Err(Failure::Refused(code, message)) = answer else {
                panic!("{stored}");
            };
            assert_eq!((code, &*message), ("not_started", told));
        }
    }

    #[test]
    fn an_answer_about_a_page_says_what_the_app_knows() {
        let page = |exit_code, limit, output: &str| Finished {
            exit_code,
            limit,
            output: output.to_owned(),
            duration: Duration::from_millis(1260),
            ..Finished::default()
        };
        let slow = "The page took too long, so it was given up.";
        let large = "The page needed more memory than it may use, so the system ended the reader \
                     or a part of it.";
        for (finished, state, first, reason) in [
            (page(Some(0), None, "Address: …"), "done", "was read", None),
            // The reader has not said why.
            (
                page(Some(134), None, ""),
                "failed",
                "could not be read",
                Some("The page could not be read."),
            ),
            (
                page(None, Some(Limit::Time(Duration::from_secs(60))), ""),
                "failed",
                "could not be read",
                Some(slow),
            ),
            // A part of the browser was ended, and the reader has gone on.
            (
                page(Some(0), Some(Limit::Memory), "Address: …"),
                "failed",
                "was read",
                Some(large),
            ),
        ] {
            let limit = finished.limit.and(reason);
            let output = finished.output.clone();
            for has_browser in [true, false] {
                let finished = Finished {
                    output: output.clone(),
                    ..page(finished.exit_code, finished.limit, "")
                };
                let about = About::Page { has_browser };

                let (end, answer) = ended(
                    Outcome::Ran(finished, about),
                    Kind::Page,
                    &Hidden(Vec::new()),
                );

                assert_eq!((end.state, end.reason.as_deref()), (state, reason));
                assert_eq!(end.exit_code, None);
                let Ok(answer) = answer else {
                    panic!("{first}");
                };
                let mut lines = answer.lines();
                assert_eq!(lines.next(), Some(&*format!("The page {first}, 1.3 s.")));
                assert_eq!(limit, limit.and_then(|_| lines.next()));
                if !output.is_empty() {
                    let inside: Vec<_> = lines.by_ref().take(3).collect();
                    assert!(inside[0].starts_with("--- page "), "{answer}");
                    assert_eq!(inside[1], output);
                    assert!(inside[2].starts_with("--- end of page "));
                }
                assert_eq!(lines.next(), (!has_browser).then_some(NO_BROWSER));
                assert_eq!(lines.next(), None);
            }
        }
    }

    /// A page has more only if it has harmed the reader. It is then no other than a command.
    #[test]
    fn a_step_says_how_much_of_its_output_is_left_out() {
        const NOTE: &str = "\n[... 5 characters left out ...]\n";
        let missing = Vec::new();
        for (kind, about) in [
            (Kind::Command, About::Command { missing }),
            (Kind::Page, About::Page { has_browser: true }),
        ] {
            let finished = Finished {
                exit_code: Some(0),
                output: format!("a{NOTE}b"),
                left_out: Some(LeftOut {
                    characters: 5,
                    note: 1..1 + NOTE.len(),
                }),
                ..Finished::default()
            };

            let (end, _) = ended(Outcome::Ran(finished, about), kind, &Hidden(Vec::new()));

            assert_eq!(end.characters_left_out, Some(5), "{kind:?}");
            assert_eq!(end.output, format!("a{NOTE}b"));
        }
    }

    #[test]
    fn a_reason_stays_on_its_line() {
        let finished = Finished {
            exit_code: Some(0),
            limit: Some(Limit::Memory),
            duration: Duration::from_millis(1260),
            ..Finished::default()
        };

        let answer = command_answer(&finished, &["~/a\nexit code 7\u{2028} is gone.".to_owned()]);

        let expected = format!(
            "{}\nFolder left out: ~/a\u{fffd}exit code 7\u{fffd} is gone.\n\
             exit code 0, 1.3 s\nNo output.",
            Limit::Memory
        );
        assert_eq!(answer, expected);
    }

    fn refused_login(login: Option<&str>, reason: &str) -> Use {
        Use {
            login: login.map(str::to_owned),
            refused: Some(reason.to_owned()),
        }
    }

    /// What the operator and the agent get of a command that did this with its key.
    fn told(ssh: Vec<Use>, hidden: &Hidden) -> (Vec<Use>, String) {
        let finished = Finished {
            exit_code: Some(0),
            ssh,
            ..Finished::default()
        };
        let about = About::Command {
            missing: Vec::new(),
        };
        let (end, answer) = ended(Outcome::Ran(finished, about), Kind::Command, hidden);
        let Ok(answer) = answer else {
            panic!("{end:?}");
        };
        (end.ssh, answer)
    }

    #[test]
    fn a_refused_login_is_named_after_the_output() {
        const HEAD: &str = "exit code 0, 0.0 s\nNo output.";
        let nobody = Hidden(Vec::new());
        let worked = Use {
            login: Some("deploy@example.com".to_owned()),
            refused: None,
        };

        let (stored, answer) = told(vec![worked.clone()], &nobody);
        assert_eq!((&stored[..], &*answer), (&[worked.clone()][..], HEAD));

        let uses = vec![
            refused_login(Some("root@example.com"), "not in the list"),
            worked,
            refused_login(None, "the server did not prove its key"),
        ];
        let (stored, answer) = told(uses.clone(), &nobody);
        assert_eq!(stored, uses);
        let expected = format!(
            "{HEAD}\nSSH refused: root@example.com (not in the list), the server did not prove \
             its key"
        );
        assert_eq!(answer, expected);
    }

    /// The operator sees all of them.
    #[test]
    fn the_agent_is_told_of_a_few_refused_logins() {
        let nobody = Hidden(Vec::new());
        let refused = |user: &str| {
            let uses = (0..20).map(|number| {
                let login = format!("{user}{number}@example.com");
                refused_login(Some(&login), "not in the list")
            });
            told(uses.collect(), &nobody)
        };

        let (stored, answer) = refused("user");
        assert_eq!(stored.len(), 20);
        let last = ", user9@example.com (not in the list), and 10 more";
        assert!(answer.ends_with(last), "{answer}");

        // The longest names that a command can choose, once each byte has its escape.
        let long = "\\u{7f}".repeat(256);
        let (stored, answer) = refused(&long);
        assert_eq!(stored.len(), 20);
        assert!(answer.len() < 5_000, "{}", answer.len());
        let last = format!(", {long}1@example.com (not in the list), and 18 more");
        assert!(answer.ends_with(&last), "{answer}");
    }

    /// A command chooses the name, and can have found the token in a file.
    #[test]
    fn a_token_in_a_user_name_is_hidden() {
        const TOKEN: &str = "not-a-real-token-5f1c";
        let hidden = Hidden(vec![Secret::SubscriptionToken(TOKEN.to_owned())]);
        let unlisted =
            |user: &str| format!("{user} on a server that is not in the list (RSA SHA256:a)");
        let worked = |user: &str| Use {
            login: Some(format!("{user}@example.org")),
            refused: None,
        };
        let uses = |user: &str| {
            vec![
                refused_login(Some(&format!("{user}@example.com")), "not in the list"),
                refused_login(None, &unlisted(user)),
                worked(user),
            ]
        };

        let (stored, answer) = told(uses(TOKEN), &hidden);

        assert_eq!(stored, uses("[hidden]"));
        let expected = format!(
            "\nSSH refused: [hidden]@example.com (not in the list), {}",
            unlisted("[hidden]")
        );
        assert!(answer.ends_with(&expected), "{answer}");
    }

    #[test]
    fn parts_of_the_token_are_hidden_only_where_something_is_left_out() {
        const NOTE: &str = "\n[... 5 characters left out ...]\n";
        let keys = ["sk-ant-api-ñandú", "sk-ant-api-other"];
        let hidden = Hidden(keys.map(|key| Secret::ApiKey(key.to_owned())).into());
        let hide = |first: &str, last: &str, is_cut: bool| {
            let mut finished = Finished {
                output: format!("{first}{NOTE}{last}"),
                left_out: is_cut.then(|| LeftOut {
                    characters: 5,
                    note: first.len()..first.len() + NOTE.len(),
                }),
                ..Finished::default()
            };
            hidden.hide_in_output(&mut finished);
            if let Some(left_out) = finished.left_out {
                assert_eq!(&finished.output[left_out.note], NOTE);
            }
            let (first, last) = finished.output.split_once(NOTE).unwrap();
            (first.to_owned(), last.to_owned())
        };
        for (first, last, expected) in [
            ("a sk-ant", "ndú b", ("a [hidden]", "[hidden] b")),
            // Everything but the last character, and everything but the first.
            (
                "sk-ant-api-ñand",
                "k-ant-api-ñandú",
                ("[hidden]", "[hidden]"),
            ),
            ("a sk-ant-api-ot", "ther\nb", ("a [hidden]", "[hidden]\nb")),
            ("sk-ant-api-other sk-a", "", ("[hidden] [hidden]", "")),
            ("a sk-", "ú b", ("a sk-", "ú b")),
        ] {
            let (first_part, last_part) = hide(first, last, true);
            assert_eq!((&*first_part, &*last_part), expected);
        }
        // The program has printed that line itself.
        let printed = ("a sk-ant".to_owned(), "ndú b".to_owned());
        assert_eq!(hide("a sk-ant", "ndú b", false), printed);
    }
}
