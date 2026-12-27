//! What the tests of the tools for commands and pages need: calls in the place of
//! Claude Code, and a look at what comes back.

use std::fs;
use std::time::Duration;

use ai_agent_manager::sandbox::Secret;
use ai_agent_manager::tools::{Channel, SessionContext, open_channel};
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, ClientRequest, ServerResult,
};
use rmcp::service::{PeerRequestOptions, RequestHandle, RunningService};
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{Chat, HANG, PATIENCE, Server, TOKEN};

/// The end of everything may take this long.
pub const END: Duration = Duration::from_secs(2);
/// Long enough to see that something does not happen.
pub const A_WHILE: Duration = Duration::from_millis(300);

pub type Client = RunningService<RoleClient, ()>;

/// Calls the tools for a reply, in the place of Claude Code.
pub struct Caller {
    /// The reply, which goes on for ever.
    pub reply: String,
    pub channel: Channel,
    pub client: Client,
}

impl Chat {
    /// Lets a reply begin that goes on for ever, for calls that belong to it.
    pub async fn begin_reply(&self, agent_id: &str, conversation: &str) -> SessionContext {
        fs::write(Server::work(self, agent_id, "script"), HANG).unwrap();
        let reply = Server::say(self, conversation, "Hello").await;
        Server::begun(self, conversation, "Let me look.").await;
        SessionContext {
            agent_id: agent_id.to_owned(),
            message_id: Some(reply),
            secret: Secret::parse(TOKEN).unwrap(),
            stop: CancellationToken::new(),
        }
    }

    pub async fn caller(&self) -> Caller {
        self.caller_in(&self.agent_id, &self.conversation).await
    }

    pub async fn caller_in(&self, agent_id: &str, conversation: &str) -> Caller {
        let context = self.begin_reply(agent_id, conversation).await;
        let reply = context.message_id.clone().unwrap();
        let channel = open_channel(&self.app, context).await.unwrap();
        Caller::new(reply, channel).await
    }

    pub async fn steps_in(&self, conversation: &str) -> Vec<Value> {
        let reply = self.messages(conversation).await.pop().unwrap();
        reply["steps"].as_array().unwrap().clone()
    }

    pub async fn steps(&self) -> Vec<Value> {
        self.steps_in(&self.conversation).await
    }

    /// Waits until the last step of a conversation is in this state.
    pub async fn state_in(&self, conversation: &str, state: &str) -> Value {
        let is_there = |reply: &Value| {
            let steps = reply["steps"].as_array().unwrap();
            steps.last().is_some_and(|step| step["state"] == state)
        };
        let reply = Server::wait(self, conversation, is_there).await.pop();
        reply.unwrap()["steps"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    }

    pub async fn state(&self, state: &str) -> Value {
        self.state_in(&self.conversation, state).await
    }

    /// Everything that the database has about steps.
    pub async fn stored(&self) -> String {
        let select = "SELECT group_concat(
                          concat_ws(' ', input, output, reason, visits, folders_left_out, ssh)
                      ) FROM steps";
        let stored = self
            .app
            .db
            .call(move |c| Ok(c.query_row(select, [], |row| row.get(0))?));
        stored.await.unwrap()
    }
}

pub async fn connect(channel: &Channel) -> Client {
    let stream = UnixStream::connect(channel.dir.join("tools.sock")).await;
    ().serve(stream.unwrap()).await.unwrap()
}

/// A call of the tool with this name.
pub fn call_to(tool: &'static str, arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(tool).with_arguments(arguments.as_object().unwrap().clone())
}

impl Caller {
    pub async fn new(reply: String, channel: Channel) -> Caller {
        Caller {
            reply,
            client: connect(&channel).await,
            channel,
        }
    }

    pub async fn send(&self, call: CallToolRequestParams) -> CallToolResult {
        let answer = timeout(PATIENCE, self.client.call_tool(call)).await;
        answer.expect("no answer came").unwrap()
    }

    /// Does not wait for the answer.
    pub async fn begin(&self, call: CallToolRequestParams) -> RequestHandle<RoleClient> {
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(call));
        let sent = self
            .client
            .send_cancellable_request(request, PeerRequestOptions::no_options());
        sent.await.unwrap()
    }
}

/// The answer to a call that was only started.
pub async fn answered(call: RequestHandle<RoleClient>) -> CallToolResult {
    let answer = timeout(PATIENCE, call.await_response()).await;
    match answer.expect("no answer came").unwrap() {
        ServerResult::CallToolResult(result) => result,
        other => panic!("{other:?}"),
    }
}

fn text(result: &CallToolResult) -> &str {
    assert_eq!(result.content.len(), 1);
    &result.content[0].as_text().unwrap().text
}

pub fn answer(result: &CallToolResult) -> String {
    assert_ne!(result.is_error, Some(true), "{}", text(result));
    text(result).to_owned()
}

/// The code and the message of a refusal.
pub fn refusal(result: &CallToolResult) -> (String, String) {
    assert_eq!(result.is_error, Some(true), "{}", text(result));
    let error: Value = serde_json::from_str(text(result)).unwrap();
    let field = |name: &str| error[name].as_str().unwrap().to_owned();
    (field("code"), field("message"))
}

/// The parts of an answer: the lines before the text with the marks around it, such as
/// the `output` of a command, that text, and the lines after it.
pub fn parts_with<'a>(what: &str, answer: &'a str) -> (Vec<&'a str>, &'a str, Vec<&'a str>) {
    let start = format!("--- {what} ");
    let begin = answer.find(&start).expect(answer);
    let (before, rest) = answer.split_at(begin);
    let (first, rest) = rest.split_once('\n').unwrap();
    let mark = first.strip_prefix(&start).unwrap();
    let mark = mark.strip_suffix(" ---").unwrap();
    assert_eq!(mark.len(), 8, "{first}");
    let last = format!("--- end of {what} {mark} ---");
    let (inside, after) = rest.split_once(&last).expect(answer);
    (
        before.lines().collect(),
        inside,
        after.trim().lines().collect(),
    )
}
