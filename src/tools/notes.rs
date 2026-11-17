//! The tools with which an agent adds notes and marks them as outdated.

use rmcp::model::{JsonObject, Tool};
use serde::Deserialize;
use serde_json::json;

use super::state::local;
use super::{Failure, Place, Tools, parse, request_id, tool};
use crate::notes;
use crate::section::Writer;
use crate::zone::Zone;

pub(super) fn add_definition() -> Tool {
    tool(
        "note_add",
        "Write down something to remember in later conversations, or in General something \
         that all agents need to know.",
        json!({
            "request_id": request_id(""),
            "body": { "type": "string", "minLength": 1, "maxLength": notes::MAX_BODY_CHARS },
            "section": {
                "enum": Place::NAMES,
                "description": "Without it, the note is only for you and the operator.",
            },
        }),
        &["request_id", "body"],
    )
}

pub(super) fn outdated_definition() -> Tool {
    tool(
        "note_outdated",
        "Mark one of your notes as outdated, because something has changed since. Add a note \
         with how it is now, too. A note that has a mark already keeps it, and the answer \
         says which. In General, this is only for notes that you wrote yourself.",
        json!({
            "id": { "type": "string", "minLength": 1, "description": "The id of the note." },
        }),
        &["id"],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewNote {
    request_id: String,
    body: String,
    #[serde(default)]
    section: Place,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhichNote {
    id: String,
}

impl Tools {
    pub(super) async fn note_add(&self, arguments: JsonObject) -> Result<String, Failure> {
        let NewNote {
            request_id,
            body,
            section,
        } = parse(arguments)?;
        let text = notes::checked_body(&body).map_err(anyhow::Error::from)?;
        // That of the own section is as it was before there was another one.
        let mut arguments = json!({ "body": body });
        if section == Place::General {
            arguments["section"] = json!(section);
        }
        let request = self.request("note_add", request_id, &arguments)?;
        let (app, section) = (self.app.clone(), self.section(section));
        let zone = Zone::current();
        self.once(
            request,
            move |c, agent_id| {
                let writer = Writer::Agent(agent_id.to_owned());
                let note = notes::insert(c, &section, &writer, &text)?;
                let created_at = local(note.created_at, &zone);
                let result = json!({ "id": note.id, "created_at": created_at });
                Ok((result, section))
            },
            move |_, section| notes::announce(&app, &section),
        )
        .await
    }

    pub(super) async fn note_outdated(&self, arguments: JsonObject) -> Result<String, Failure> {
        let WhichNote { id } = parse(arguments)?;
        let app = self.app.clone();
        self.change(
            move |c, agent_id| {
                let (note, section, changed) = notes::outdate(c, agent_id, &id)?;
                let result = json!({
                    "id": note.id,
                    "changed": changed,
                    "mark": note.mark,
                    "marked_by": note.marked_by,
                });
                Ok((result.to_string(), changed.then_some(section)))
            },
            move |_, section| notes::announce(&app, &section),
        )
        .await
    }
}
