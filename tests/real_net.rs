//! Checks with the real internet, through the tools as an agent uses them. They need
//! no token. They only run when asked, one after the other, and print what they saw:
//! `cargo test --test real_net -- --ignored --nocapture --test-threads=1`.
//!
//! They ask quotes.toscrape.com, github.com, pypi.org, registry.npmjs.org and the name
//! service for localtest.me. What is refused in them is never contacted, unless a rule
//! is broken.

use std::fs;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use ai_agent_manager::access::{self, Internet, Site};
use ai_agent_manager::chat::Chats;
use ai_agent_manager::commands::browser;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use serde_json::{Value, json};
use tokio::time::timeout;

use common::tools::{Caller, answer, call_to, parts_with, refusal};
use common::{Chat, SAVE_EVERY, start_with};

mod common;

/// Of a whole test. Installing something can take a while.
const PATIENCE: Duration = Duration::from_secs(5 * 60);
const NOT_PUBLIC: &str = "in the local network or not public";

/// A reply of an agent with commands and with these sites, or with all public ones if
/// there are none.
async fn agent_with(sites: &[&str]) -> (Chat, Caller) {
    let server = start_with(Chats::with_times(PATIENCE, PATIENCE, SAVE_EVERY)).await;
    let chat = Chat::with(server).await;
    let mut allowed = access::get(&chat.app, &chat.agent_id).await.unwrap();
    allowed.commands = true;
    allowed.internet = match sites {
        [] => Internet::Public,
        _ => Internet::Sites,
    };
    allowed.sites = sites.iter().map(|s| Site::parse(s).unwrap()).collect();
    let allowed = access::set(&chat.app, &chat.agent_id, allowed, false).await;
    allowed.unwrap();
    let caller = chat.caller().await;
    (chat, caller)
}

/// Calls a tool, and prints the call and the whole answer, also if it is a refusal.
async fn say(caller: &Caller, call: CallToolRequestParams) -> CallToolResult {
    let asked = serde_json::to_string(&call.arguments).unwrap();
    println!("\n>>> {} {asked}", call.name);
    let result = timeout(PATIENCE, caller.client.call_tool(call)).await;
    let result = result.expect("no answer came").unwrap();
    println!("{}", result.content[0].as_text().unwrap().text);
    result
}

/// What a command printed, once it has ended well.
async fn run(caller: &Caller, command: &str) -> String {
    let command = call_to(
        "command_run",
        json!({ "command": command, "time_limit": 240 }),
    );
    let ran = answer(&say(caller, command).await);
    let (before, output, _) = parts_with("output", &ran);
    assert!(before[0].starts_with("exit code 0, "), "{ran}");
    output.to_owned()
}

/// The last step, with its sites. They are printed, too.
async fn last_step(chat: &Chat) -> Value {
    let step = chat.steps().await.pop().unwrap();
    let detail = chat.detail(&step).await;
    println!("sites in the chat: {}", detail["visits"]);
    detail
}

#[tokio::test]
#[ignore = "needs the internet"]
async fn a_page_that_scripts_build_needs_the_browser() {
    let (chat, caller) = agent_with(&["quotes.toscrape.com"]).await;
    let url = "https://quotes.toscrape.com/js/";
    let quotes = |answer: &str| {
        let (before, page, _) = parts_with("page", answer);
        assert!(before[0].starts_with("The page was read, "), "{answer}");
        page.matches('“').count()
    };

    let without = answer(&say(&caller, call_to("page_read", json!({ "url": url }))).await);
    assert_eq!(quotes(&without), 0);
    assert!(without.contains("try browser=true"));

    let call = call_to("page_read", json!({ "url": url, "browser": true }));
    let with = answer(&say(&caller, call).await);
    assert!(
        browser().is_some(),
        "this computer has no browser for this test"
    );
    assert_eq!(quotes(&with), 10);
    let only = json!([{ "target": "quotes.toscrape.com", "refused": null }]);
    assert_eq!(last_step(&chat).await["visits"], only);
}

#[tokio::test]
#[ignore = "needs the internet"]
async fn a_redirect_within_the_allowed_site_works() {
    let (chat, caller) = agent_with(&["github.com"]).await;

    let call = call_to("page_read", json!({ "url": "http://github.com" }));
    let read = answer(&say(&caller, call).await);

    let (before, page, _) = parts_with("page", &read);
    assert!(before[0].starts_with("The page was read, "), "{read}");
    // It is encrypted from there on.
    assert!(page.starts_with("Address: https://github.com/\n"), "{read}");
    let only = json!([{ "target": "github.com", "refused": null }]);
    assert_eq!(last_step(&chat).await["visits"], only);
}

#[tokio::test]
#[ignore = "needs the internet"]
async fn git_clones() {
    let (_chat, caller) = agent_with(&["github.com"]).await;
    let clone = "git clone --depth 1 https://github.com/octocat/Hello-World.git 2>&1
                 cat Hello-World/README";
    let output = run(&caller, clone).await;
    assert!(output.contains("Hello World!"), "{output}");
}

#[tokio::test]
#[ignore = "needs the internet"]
async fn pip_installs() {
    let (_chat, caller) = agent_with(&[]).await;
    run(&caller, "pip install --no-cache-dir cowsay").await;
    // In a command of its own, so what was installed has stayed.
    let output = run(&caller, "python3 -c 'import cowsay; cowsay.cow(\"moo\")'").await;
    assert!(output.contains("| moo |"), "{output}");
}

#[tokio::test]
#[ignore = "needs the internet"]
async fn npm_installs() {
    let (_chat, caller) = agent_with(&[]).await;
    run(&caller, "npm install --global --no-fund semver").await;
    let output = run(&caller, "semver --increment minor 1.2.3").await;
    assert_eq!(output, "1.3.0\n");
}

/// The agent has no key, so this is as far as it gets.
#[tokio::test]
#[ignore = "needs the internet"]
async fn ssh_reaches_the_server_and_is_refused_there() {
    let (_chat, caller) = agent_with(&["github.com:22"]).await;
    let command = "ssh -T -o StrictHostKeyChecking=accept-new git@github.com; [ $? = 255 ]";
    let output = run(&caller, command).await;
    assert!(output.contains("Permission denied (publickey)"), "{output}");
}

/// Neither a page nor a command reaches these hosts. The port is that of the app, which
/// may be running.
async fn assert_refused(hosts: &[String]) {
    let (chat, caller) = agent_with(&[]).await;
    for host in hosts {
        let target = format!("{host}:7420");
        let reason = format!("{target} is {NOT_PUBLIC}.");

        let call = call_to("page_read", json!({ "url": format!("http://{target}/") }));
        let page = say(&caller, call).await;
        // A name has to be looked up first, which happens only for the connection.
        if page.is_error == Some(true) {
            assert_eq!(refusal(&page).1, reason);
        } else {
            let read = answer(&page);
            let (before, _, after) = parts_with("page", &read);
            assert!(
                before[0].starts_with("The page could not be read, "),
                "{read}"
            );
            assert_eq!(after[0], format!("Not reached: {target} ({NOT_PUBLIC})"));
            assert_eq!(last_step(&chat).await["state"], "failed");
        }

        // `curl` would not ask the proxy for the names of this computer by itself.
        let command = format!("curl -sS -g --noproxy '' --max-time 20 'http://{target}/'");
        let output = run(&caller, &command).await;
        assert_eq!(output.trim(), format!("AI Agent Manager: {reason}"));
    }
}

/// Stays on this computer in every case.
#[tokio::test]
#[ignore = "belongs to the checks with the internet, but does not need it"]
async fn this_computer_is_refused() {
    assert_refused(&["127.0.0.1", "localhost", "[::1]"].map(str::to_owned)).await;
}

#[tokio::test]
#[ignore = "needs the internet and a local network"]
async fn the_local_network_and_a_name_for_this_computer_are_refused() {
    let mut hosts = vec!["localtest.me".to_owned()];
    let routes = fs::read_to_string("/proc/net/route").unwrap();
    let router = routes.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_ascii_whitespace().collect();
        let gateway = u32::from_str_radix(fields.get(2)?, 16).ok()?;
        let is_default = fields[1] == "00000000" && gateway != 0;
        is_default.then(|| Ipv4Addr::from(gateway.to_ne_bytes()).to_string())
    });
    let router = router.expect("this computer has no router");
    println!("the router is {router}");
    hosts.push(router);
    let own = own_addresses();
    println!("this computer is {}", own.join(", "));
    assert!(!own.is_empty());
    hosts.extend(own);

    assert_refused(&hosts).await;
}

/// All addresses of this computer but those that only it can use.
fn own_addresses() -> Vec<String> {
    let mut own = Vec::new();
    let known = fs::read_to_string("/proc/net/fib_trie").unwrap();
    let mut last = None;
    for line in known.lines().map(str::trim) {
        if let Some(address) = line.strip_prefix("|-- ") {
            last = address.parse::<Ipv4Addr>().ok();
        } else if line == "/32 host LOCAL" {
            own.extend(last.filter(|a| !a.is_loopback()).map(|a| a.to_string()));
        }
    }
    let known = fs::read_to_string("/proc/net/if_inet6").unwrap_or_default();
    for line in known.lines() {
        let digits = line.split(' ').next().unwrap();
        let address = Ipv6Addr::from(u128::from_str_radix(digits, 16).unwrap());
        if !address.is_loopback() {
            own.push(format!("[{address}]"));
        }
    }
    own.sort();
    own.dedup();
    own
}
