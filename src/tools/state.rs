//! The tool with which an agent reads who it is, what it knows and which files there are.

use jiff::Timestamp;
use rmcp::model::{JsonObject, Tool};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Failure, Place, Tools, author, invalid, parse, tool};
use crate::agents::store;
use crate::files::{self, StoredFile};
use crate::notes::{self, Mark, Note};
use crate::section::Section;
use crate::zone::Zone;

/// The own notes together with who the agent is, in bytes. Also an answer with only one
/// part of a section, which cannot push anything else out. No limit for notes counts the
/// first one, see `Notes::new`.
const MAX_BYTES: usize = 8192;
/// What is left of that for the part itself.
const MAX_PART_BYTES: usize = MAX_BYTES - r#"{"general":}"#.len();
/// The notes of General.
const MAX_GENERAL_BYTES: usize = 4096;
/// The files of each section.
const MAX_FILES_BYTES: usize = 2048;
/// Files that people wrote may hold descriptions that alone would fill the
/// state. At six bytes for each character, this still leaves room for notes.
const MAX_DESCRIPTION_CHARS: usize = 1000;
/// More notes than can ever fit in the state.
const CANDIDATES: u32 = 100;

pub(super) fn definition() -> Tool {
    tool(
        "state_read",
        "Read who you are, the time now, and the notes and files of both sections: `own` is \
         only yours, newest first, and `general` is for all agents, first what the operator \
         wrote there and then the rest, each newest first. If there are more notes than those, \
         the answer says so, and `before` reads them. If there are more files, `files_of` and \
         `after` do. Use only one of `before` and `files_of`. The author of a note or a file is \
         `operator` or the name of an agent, and in your own notes `agent` is you. A note can \
         have a mark: `outdated` was true until something changed, and `wrong` never was true. \
         Do not tell what such a note says as if it were true. A file that is `secret` cannot \
         be read, only the operator can change that. The content of one that is `missing` was \
         lost.",
        json!({
            "before": {
                "type": "string",
                "minLength": 1,
                "description": "The id of a note. Only those that come after it in the list of \
                                its section are read.",
            },
            "files_of": {
                "enum": Place::NAMES,
                "description": "Only the files of this section are read.",
            },
            "after": {
                "type": "string",
                "minLength": 1,
                "description": "The name of a file. Only those that come after it in the list \
                                of `files_of` are read.",
            },
        }),
        &[],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Which {
    before: Option<String>,
    files_of: Option<Place>,
    after: Option<String>,
}

/// An answer has only what was asked for.
#[derive(Default, Serialize)]
struct State {
    #[serde(flatten)]
    head: Option<Head>,
    #[serde(skip_serializing_if = "Option::is_none")]
    own: Option<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    general: Option<Part>,
}

#[derive(Serialize)]
struct Head {
    agent: StateAgent,
    now: String,
    time_zone: String,
}

#[derive(Serialize)]
struct StateAgent {
    name: String,
    description: String,
}

/// What there is of a section.
#[derive(Default, Serialize)]
struct Part {
    #[serde(flatten)]
    notes: Option<Notes>,
    #[serde(flatten)]
    files: Option<Files>,
}

#[derive(Serialize)]
struct Notes {
    notes: Vec<StateNote>,
    /// How many notes come after the last one here.
    omitted: usize,
    /// The same in words, with the way to read them.
    #[serde(skip_serializing_if = "Option::is_none")]
    more_notes: Option<String>,
}

#[derive(Serialize)]
struct Files {
    files: Vec<StateFile>,
    files_omitted: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    more_files: Option<String>,
}

#[derive(Serialize)]
struct StateNote {
    id: String,
    created_at: String,
    author: String,
    body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mark: Option<Mark>,
    #[serde(skip_serializing_if = "Option::is_none")]
    marked_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    marked_at: Option<String>,
}

/// Of a secret file, an agent gets only its name and that it is secret.
#[derive(Serialize)]
#[serde(untagged)]
enum StateFile {
    Secret {
        name: String,
        secret: bool,
    },
    Open {
        name: String,
        size: u64,
        kind: files::Kind,
        author: String,
        saved_at: String,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        missing: bool,
    },
}

/// The local time, as `now` has it, so that an agent need not calculate to know what was
/// yesterday.
pub(super) fn local(time: String, zone: &Zone) -> String {
    match time.parse() {
        Ok(moment) => zone.show(moment),
        Err(_) => time,
    }
}

impl StateNote {
    fn new(note: Note, section: &Section, zone: &Zone) -> StateNote {
        StateNote {
            id: note.id,
            created_at: local(note.created_at, zone),
            // In its own section, the agent is the only one that writes.
            author: match section {
                Section::Agent(_) => note.author,
                Section::General => author(&note.author, note.author_name),
            },
            body: note.body,
            mark: note.mark,
            marked_by: note.marked_by,
            marked_at: note.marked_at.map(|time| local(time, zone)),
        }
    }
}

impl StateFile {
    fn new(file: StoredFile, zone: &Zone) -> StateFile {
        if file.secret {
            return StateFile::Secret {
                name: file.name,
                secret: true,
            };
        }
        StateFile::Open {
            name: file.name,
            size: file.size,
            kind: file.kind,
            author: author(&file.author, file.author_name),
            saved_at: local(file.saved_at, zone),
            missing: file.missing,
        }
    }
}

fn to_json(value: &impl Serialize) -> Result<String, Failure> {
    serde_json::to_string(value).map_err(|error| Failure::Internal(error.into()))
}

impl Notes {
    /// As many of these notes as fit into `room`, in this order. There are `total`. The first
    /// one is always there and does not count, because each note must be whole in some answer.
    fn new(found: Vec<StateNote>, total: usize, room: usize) -> Result<Notes, Failure> {
        let first = found.first().map(to_json).transpose()?;
        let room = room + first.map_or(0, |note| note.len());
        let mut state = Notes {
            notes: Vec::new(),
            omitted: total,
            more_notes: None,
        };
        for note in found {
            state.notes.push(note);
            state.omitted -= 1;
            if state.notes.len() > 1 && !state.fits(room)? {
                state.notes.pop();
                state.omitted += 1;
                break;
            }
        }
        // It says how to go on from the last one.
        state.fits(room)?;
        Ok(state)
    }

    fn fits(&mut self, room: usize) -> Result<bool, Failure> {
        let last = self.notes.last().filter(|_| self.omitted > 0);
        self.more_notes = last.map(|last| {
            format!(
                "Not shown here: {} more. To read them, call state_read with before: {}",
                self.omitted, last.id
            )
        });
        Ok(to_json(self)?.len() <= room)
    }
}

impl Files {
    /// As many of these files as fit into `room`. Even the longest name does.
    fn new(found: Vec<StateFile>, place: Place, room: usize) -> Result<Files, Failure> {
        let mut state = Files {
            files_omitted: found.len(),
            files: Vec::new(),
            more_files: None,
        };
        for file in found {
            state.files.push(file);
            state.files_omitted -= 1;
            if !state.fits(place, room)? {
                state.files.pop();
                state.files_omitted += 1;
                state.fits(place, room)?;
                break;
            }
        }
        Ok(state)
    }

    fn fits(&mut self, place: Place, room: usize) -> Result<bool, Failure> {
        let place = place.name();
        // Without the name of the last one, which can say whatever somebody wants.
        self.more_files = (self.files_omitted > 0).then(|| {
            format!(
                "Not shown here: {} more. To read them, call state_read with files_of: {place} \
                 and after: the name of the last file here",
                self.files_omitted
            )
        });
        Ok(to_json(self)?.len() <= room)
    }
}

impl State {
    fn of(place: Place, part: Part) -> State {
        match place {
            Place::Own => State {
                own: Some(part),
                ..State::default()
            },
            Place::General => State {
                general: Some(part),
                ..State::default()
            },
        }
    }
}

impl Place {
    /// What the operator has put into General has rules for all agents, and what these add
    /// must not push it out of what they see first.
    fn operator_first(self) -> bool {
        self == Place::General
    }
}

impl Tools {
    pub(super) async fn state_read(&self, arguments: JsonObject) -> Result<String, Failure> {
        let which: Which = parse(arguments)?;
        let zone = Zone::current();
        let state = match which {
            Which {
                before: None,
                files_of: None,
                after: None,
            } => self.whole_state(&zone).await?,
            Which {
                before: Some(before),
                files_of: None,
                after: None,
            } => self.notes_after(&before, &zone).await?,
            Which {
                before: None,
                files_of: Some(place),
                after,
            } => {
                let files = self.files(place, after.as_deref(), MAX_PART_BYTES, &zone);
                let files = Some(files.await?);
                State::of(place, Part { files, notes: None })
            }
            _ => {
                return Err(invalid(
                    "Give either before, or files_of with or without after.",
                ));
            }
        };
        to_json(&state)
    }

    async fn whole_state(&self, zone: &Zone) -> Result<State, Failure> {
        let agent = store::get(&self.app, &self.agent_id)
            .await
            .map_err(|error| Failure::Internal(error.into()))?;
        let description = agent.description.chars().take(MAX_DESCRIPTION_CHARS);
        let head = Head {
            agent: StateAgent {
                name: agent.name,
                description: description.collect(),
            },
            now: zone.show(Timestamp::now()),
            time_zone: zone.name().to_owned(),
        };
        let used = to_json(&head)?.len() + r#","own":"#.len();
        let (own, general) = (Place::Own, Place::General);
        Ok(State {
            own: Some(Part {
                notes: Some(self.notes(own, None, MAX_BYTES - used, zone).await?),
                files: Some(self.files(own, None, MAX_FILES_BYTES, zone).await?),
            }),
            general: Some(Part {
                notes: Some(self.notes(general, None, MAX_GENERAL_BYTES, zone).await?),
                files: Some(self.files(general, None, MAX_FILES_BYTES, zone).await?),
            }),
            head: Some(head),
        })
    }

    /// The notes that come after this one in its section, which can be either of them.
    async fn notes_after(&self, before: &str, zone: &Zone) -> Result<State, Failure> {
        for place in [Place::Own, Place::General] {
            match self.notes(place, Some(before), MAX_PART_BYTES, zone).await {
                Ok(notes) => {
                    let notes = Some(notes);
                    return Ok(State::of(place, Part { notes, files: None }));
                }
                Err(Failure::Refused("not_found", _)) => {}
                Err(failure) => return Err(failure),
            }
        }
        let problem = "There is no such note. It may have been deleted. Use the id of another \
                       note that you have read, or read the first ones again without `before`.";
        Err(Failure::Refused("not_found", problem.to_owned()))
    }

    async fn notes(
        &self,
        place: Place,
        before: Option<&str>,
        room: usize,
        zone: &Zone,
    ) -> Result<Notes, Failure> {
        let section = self.section(place);
        let first = place.operator_first();
        let (notes, total) = notes::page(&self.app, &section, first, before, CANDIDATES).await?;
        let notes = notes.into_iter();
        let notes = notes.map(|note| StateNote::new(note, &section, zone));
        Notes::new(notes.collect(), total, room)
    }

    /// The files of a section, starting after the one with this name.
    async fn files(
        &self,
        place: Place,
        after: Option<&str>,
        room: usize,
        zone: &Zone,
    ) -> Result<Files, Failure> {
        let mut files = files::list(&self.app, &self.section(place)).await?;
        if place.operator_first() {
            // Each group keeps its order.
            files.sort_by_key(|file| file.author != "operator");
        }
        if let Some(after) = after {
            let is_it = |file: &StoredFile| files::is_same_name(&file.name, after);
            let Some(last) = files.iter().position(is_it) else {
                let problem = "There is no such file in this section. It may have been deleted. \
                               Use the name of another file that you have read, or read the list \
                               again without `after`.";
                return Err(Failure::Refused("not_found", problem.to_owned()));
            };
            files.drain(..=last);
        }
        let files = files.into_iter().map(|file| StateFile::new(file, zone));
        Files::new(files.collect(), place, room)
    }
}
