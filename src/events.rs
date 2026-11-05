use serde::Serialize;
use tokio::sync::broadcast;

use crate::steps::Step;

/// How many events a client may fall behind before it is disconnected.
const CAPACITY: usize = 1024;

/// Something the browser should know about, as it happens.
#[derive(Clone, Serialize)]
#[serde(tag = "type")]
pub enum Event {
    /// The first one of every connection, only for that one: which web interface
    /// the server has. A page that is still open after an update has another.
    #[serde(rename = "web.version")]
    WebVersion { id: String },
    #[serde(rename = "agent.changed")]
    AgentChanged { agent_id: String },
    /// In the section of this agent, or in General without one.
    #[serde(rename = "note.changed")]
    NoteChanged { agent_id: Option<String> },
    /// As for notes.
    #[serde(rename = "file.changed")]
    FileChanged { agent_id: Option<String> },
    /// What this computer can do for agents.
    #[serde(rename = "system.changed")]
    SystemChanged,
    /// One was renamed or deleted. A new one or a new message does not count.
    #[serde(rename = "conversation.changed")]
    ConversationChanged { agent_id: String },
    #[serde(rename = "chat.delta")]
    ChatDelta {
        conversation_id: String,
        message_id: String,
        /// The length of the reply before this part, in UTF-16 units, which is
        /// how JavaScript counts. Tells a page which parts it already has.
        offset: usize,
        text: String,
    },
    /// A step of a reply has begun or changed.
    #[serde(rename = "chat.step")]
    ChatStep {
        conversation_id: String,
        message_id: String,
        step: Step,
    },
    #[serde(rename = "chat.ended")]
    ChatEnded {
        conversation_id: String,
        message_id: String,
    },
}

/// Delivers events to every connected browser.
#[derive(Clone)]
pub struct Events(broadcast::Sender<Event>);

impl Default for Events {
    fn default() -> Events {
        Events(broadcast::Sender::new(CAPACITY))
    }
}

impl Events {
    pub fn send(&self, e: Event) {
        // An error only means that no browser is connected.
        let _ = self.0.send(e);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.0.subscribe()
    }
}
