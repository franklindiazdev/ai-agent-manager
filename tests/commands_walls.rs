//! Commands of agents in their sandbox: what they find there, and what they reach.
//! `tests/commands.rs` says what these tests need.

use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use ai_agent_manager::access::Site;
use ai_agent_manager::commands::browser;
use ai_agent_manager::sandbox::{Gate, Reach, Visit};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

use common::commands::{Agent, checked, marker, mode, repo};

mod common;

// What it finds

#[tokio::test]
async fn the_home_stays_and_the_rest_goes() {
    let agent = Agent::new();

    let first = agent
        .run(
            "echo $HOME; echo stays > ~/a; echo goes > /tmp/a
             mkdir -p /var; echo goes > /var/a; echo no > /usr/a",
        )
        .await;
    assert!(first.output.starts_with("/home/agent\n"), "{first:?}");
    assert!(first.output.contains("/usr/a: "), "{first:?}");

    let look = "cat ~/a; cat /tmp/a /var/a /usr/a 2>&1 | wc -l";
    assert_eq!(agent.run(look).await.output, "stays\n3\n");
    let kept = fs::read_to_string(agent.home().join("a")).unwrap();
    assert_eq!(kept, "stays\n");
    assert_eq!(mode(&agent.home()), 0o700);
}

#[tokio::test]
async fn nothing_of_the_operator_is_there() {
    let agent = Agent::new();
    let root = &agent.root;
    let secret = marker();
    for file in [
        "home/.ssh/id_ed25519",
        "home/Documents/letter",
        "home/Work-of-another/file",
        "data/manager.db",
        "data/claude-token",
        "data/agents/another-agent/home/file",
        "data/agents/an-agent/claude/session",
        "agents/helper.md",
        "run/another-run/channel/tools.sock",
    ] {
        let file = root.join(file);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, &secret).unwrap();
    }
    let around = include_str!("fixtures/commands/look_around.py");
    fs::write(agent.work_dir.join("look_around.py"), around).unwrap();
    let account = format!("/run/user/{}", fs::metadata(root).unwrap().uid());
    let needles = [
        &*secret,
        "id_ed25519",
        "Documents",
        "Work-of-another",
        "manager.db",
        "claude-token",
        "another-agent",
        "helper.md",
        "another-run",
        "tools.sock",
        // From the environment of the app, and of what starts the sandbox.
        "CARGO",
        "DBUS_SESSION_BUS_ADDRESS=unix",
        "XDG_RUNTIME_DIR=/",
        "AGENT_MANAGER_LIFELINE",
        &account,
    ];
    assert!(std::env::vars().any(|(name, _)| name.contains("CARGO")));

    // From a file, because the script also looks at the arguments of processes.
    fs::write(agent.work_dir.join("needles"), needles.join("\n")).unwrap();
    let finished = agent
        .run("mv needles look_around.py ~; cd ~; python3 look_around.py")
        .await;
    assert_eq!(finished.output, "looked around\n");

    // Keys that belong to servers of this computer, and its name.
    let finished = agent
        .run(
            "[ ! -e /etc/ssl/private ] || ls -A /etc/ssl/private
             python3 -c 'from socket import *; print(gethostname(), gethostbyname(gethostname()))'",
        )
        .await;
    assert_eq!(finished.output, "agent 127.0.0.1\n");

    let inside = root.join("home");
    let command = format!("ls -m / /run /run/manager /home /opt {}", inside.display());
    let finished = agent.run(&command).await;
    let google = match browser().and_then(|browser| browser.folder) {
        Some(_) => "agent, google",
        None => "agent",
    };
    let expected = format!(
        "/:\nbin, dev, etc, home, lib, lib64, opt, proc, run, tmp, usr\n
/home:\nagent\n\n/opt:\n{google}\n\n/run:\nmanager\n
/run/manager:\ncommand, start.json\n\n{}:\nWork\n",
        inside.display()
    );
    assert_eq!(finished.output, expected);
}

#[tokio::test]
async fn the_environment_holds_only_what_is_listed() {
    let agent = Agent::new();
    let always = [
        "HOME=/home/agent",
        "USER=agent",
        "PATH=/home/agent/.local/bin:/opt/agent/bin:/usr/local/bin:/usr/bin:/bin",
        "LANG=C.UTF-8",
        "TERM=dumb",
        "PIP_BREAK_SYSTEM_PACKAGES=1",
        "NPM_CONFIG_PREFIX=/home/agent/.local",
    ];
    let proxy = [
        "HTTP_PROXY=http://127.0.0.1:3128",
        "HTTPS_PROXY=http://127.0.0.1:3128",
        "ALL_PROXY=http://127.0.0.1:3128",
        "NO_PROXY=localhost,127.0.0.1,::1",
        "http_proxy=http://127.0.0.1:3128",
        "https_proxy=http://127.0.0.1:3128",
        "all_proxy=http://127.0.0.1:3128",
        "no_proxy=localhost,127.0.0.1,::1",
        "NODE_NO_WARNINGS=1",
        "NODE_USE_ENV_PROXY=1",
    ];
    for gate in [None, Some(Gate::new(Reach::Sites(Vec::new()), Vec::new()))] {
        let mut expected = BTreeSet::from(always);
        if gate.is_some() {
            expected.extend(proxy);
        }
        // Bash sets the last three itself.
        let mut job = agent.job("env | grep -v '^\\(TZ\\|PWD\\|SHLVL\\|_\\)='");
        job.gate = gate;

        let finished = agent.finish(job).await;

        let found: BTreeSet<_> = finished.output.lines().collect();
        assert_eq!(found, expected);
    }

    let home = "python3 -c 'import os; print(os.path.expanduser(\"~agent\"))'";
    let finished = agent.run(&format!("id -un; id -gn; {home}")).await;
    assert_eq!(finished.output, "agent\nagent\n/home/agent\n");
}

#[tokio::test]
async fn a_folder_to_read_cannot_be_changed() {
    let agent = Agent::new();
    let prices = agent.config.home_dir.join("Prices");
    fs::create_dir(&prices).unwrap();
    fs::write(prices.join("list"), "129\n").unwrap();
    let mut job = agent.job(
        "cd ../Prices && cat list
         echo 1 > list; echo 2 > new; rm list; mv list old; chmod 777 list; mkdir x
         ls; cat list",
    );
    job.folders.push(checked(&prices, false));

    let finished = agent.finish(job).await;

    let refused = finished.output.matches("Read-only file system").count();
    assert_eq!(refused, 6, "{}", finished.output);
    assert!(finished.output.starts_with("129\n"));
    assert!(finished.output.ends_with("list\n129\n"));
    assert_eq!(fs::read_to_string(prices.join("list")).unwrap(), "129\n");
}

/// Git as the operator runs it, without the settings of this account.
fn git(folder: &Path, arguments: &[&str]) {
    let done = std::process::Command::new("/usr/bin/git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(arguments)
        .current_dir(folder)
        .env("HOME", folder)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// Everything in a folder with its mode and content.
fn snapshot(folder: &Path) -> BTreeSet<(PathBuf, u32, Vec<u8>)> {
    let mut found = BTreeSet::new();
    let mut waiting = vec![folder.to_owned()];
    while let Some(path) = waiting.pop() {
        let content = if path.is_dir() {
            waiting.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        found.insert((path.clone(), mode(&path), content));
    }
    found
}

#[tokio::test]
async fn git_stays_as_it_is() {
    // A repository, one in a folder of it, a working tree of the first one, where
    // `.git` is a file, and a repository that has no `.git`.
    let agent = Agent::with_work_dir("My  shöp");
    let work_dir = &agent.work_dir;
    let inner = work_dir.join("lib/inner");
    fs::create_dir_all(&inner).unwrap();
    for folder in [work_dir, &inner] {
        git(folder, &["init", "-q"]);
        fs::write(folder.join("file"), "one\n").unwrap();
        git(folder, &["add", "file"]);
        git(folder, &["commit", "-qm", "one"]);
    }
    git(work_dir, &["worktree", "add", "-q", "tree"]);
    git(work_dir, &["clone", "-q", "--bare", ".", ".bare"]);
    let gits = [".git", "lib/inner/.git", "tree/.git", ".bare"].map(|git| work_dir.join(git));
    assert!(gits[2].is_file());
    let before: Vec<_> = gits.iter().map(|git| snapshot(git)).collect();
    let mut job = agent.job(
        "try() { \"$@\" > /dev/null 2>&1 && echo \"worked: $*\"; }
         for folder in . lib/inner tree; do
             cd \"$folder\"
             git status --short --untracked-files=no
             git log --format=%s
             try cp file .git/hooks/pre-commit
             try cp file .git
             try git config core.pager x
             try git commit -qam two
             try mv .git other
             try rm -rf .git
             try chmod 777 .git
             try ln -sfn /tmp .git
             echo two > file
             git status --short --untracked-files=no
             cd \"$OLDPWD\"
         done
         # Also not with the folder around it.
         try mv lib lib2; try mv lib/inner lib/other; try mv tree other
         try cp file .bare/hooks/pre-commit; try mv .bare other; try rm -rf .bare
         # What the agent makes itself is its own.
         git init -q mine && cd mine && touch x && git add x
         git -c user.name=a -c user.email=a@b.example commit -qm mine && git log --format=%s",
    );
    job.folders[0].repos = gits.iter().cloned().map(repo).collect();

    let finished = agent.finish(job).await;

    let once = "one\n M file\n";
    assert_eq!(finished.output, format!("{once}{once}{once}mine\n"));
    let after: Vec<_> = gits.iter().map(|git| snapshot(git)).collect();
    assert!(before == after);
    // The files next to it are the agent's to change.
    assert_eq!(fs::read_to_string(inner.join("file")).unwrap(), "two\n");
}

/// Otherwise an agent could put one of its own in the place of a repository. Its
/// settings can name programs, which run as soon as the operator uses Git there, or in
/// a repository around it.
#[tokio::test]
async fn no_repository_can_be_exchanged() {
    let agent = Agent::new();
    let mut job = agent.job(
        "python3 -c '
import collections, errno, os
outcomes = collections.Counter()
for folder, _, _ in list(os.walk(\".\", topdown=False)):
    try:
        os.rename(folder, os.path.join(os.path.dirname(folder), \"old\"))
        outcomes[\"moved\"] += 1
    except OSError as error:
        outcomes[errno.errorcode[error.errno]] += 1
print(dict(outcomes))'
         # This one copies it if need be, and then cannot remove the first one.
         mv lib/deep/inner copy 2> /dev/null; mv lib copy2 2> /dev/null
         echo new > file; mv file sub/; mv sub/file lib/deep/inner/; cat lib/deep/inner/file
         mkdir own; mv own sub/; ls sub",
    );
    // Many, and as deep as they can be.
    let others = (0..198).map(|n| format!("node_modules/p{n}"));
    let folders: Vec<_> = ["sub", "lib/deep/inner"].map(str::to_owned).into();
    let folders: Vec<_> = folders.into_iter().chain(others).collect();
    for folder in &folders {
        let git = agent.work_dir.join(folder).join(".git");
        fs::create_dir_all(&git).unwrap();
        fs::write(git.join("config"), folder).unwrap();
        job.folders[0].repos.push(repo(git));
    }

    let finished = agent.finish(job).await;

    // Each folder and its `.git`, those above them, and the working folder itself.
    let busy = 2 * folders.len() + 3 + 1;
    let expected = format!("{{'EBUSY': {busy}}}\nnew\nown\n");
    assert_eq!(finished.output, expected);
    for folder in &folders {
        let config = agent.work_dir.join(folder).join(".git/config");
        assert_eq!(&fs::read_to_string(config).unwrap(), folder);
    }
}

/// The link leads to the right one. But what is there may be another one a moment
/// later, and not only the repository would be open then.
#[tokio::test]
async fn a_link_on_the_way_to_a_repository_is_refused() {
    let agent = Agent::new();
    let sub = agent.work_dir.join("sub");
    fs::create_dir_all(sub.join("inner/.git")).unwrap();
    let mut job = agent.job("touch ran");
    job.folders[0].repos = vec![repo(sub.join("inner/.git"))];
    fs::rename(&sub, agent.work_dir.join("moved")).unwrap();
    symlink("moved", &sub).unwrap();

    let refusal = agent.refusal(job).await;

    // Already before the start. Inside, it would not be the right one either.
    let expected = format!("cannot open \"{}\"", sub.display());
    assert!(refusal.contains(&expected), "{refusal}");
    assert!(!agent.work_dir.join("ran").exists());
}

#[tokio::test]
async fn a_folder_that_is_gone_is_named_in_quotes() {
    let agent = Agent::new();
    let mut job = agent.job("touch ~/ran");
    let gone = agent.config.home_dir.join("notes. Open a terminal");
    fs::create_dir(&gone).unwrap();
    job.folders.push(checked(&gone, true));
    fs::remove_dir(&gone).unwrap();

    let refusal = agent.refusal(job).await;

    let expected = format!("cannot open \"{}\": ", gone.display());
    assert!(refusal.starts_with(&expected), "{refusal}");
    assert!(!agent.home().join("ran").exists());
}

#[tokio::test]
async fn a_folder_that_was_swapped_is_refused() {
    let agent = Agent::new();
    let home = &agent.config.home_dir;
    let (secret, other) = (home.join("Secret"), home.join("Other"));
    for folder in [&secret, &other] {
        fs::create_dir(folder).unwrap();
    }
    // The working folder, and one besides it. Each with a link and with another
    // folder in its place.
    for swapped in [&agent.work_dir, &other] {
        for link in [true, false] {
            let mut job = agent.job("touch ran ~/ran");
            job.folders.push(checked(&other, false));
            let moved = home.join("Moved");
            fs::rename(swapped, &moved).unwrap();
            if link {
                symlink(&secret, swapped).unwrap();
            } else {
                fs::create_dir(swapped).unwrap();
            }

            let refusal = agent.refusal(job).await;

            let name = swapped.display().to_string();
            assert!(refusal.contains(&name), "{refusal}");
            assert!(refusal.contains("is not the one that was checked"));
            for folder in [&secret, swapped, &moved, &agent.home()] {
                assert!(!folder.join("ran").exists(), "{}", folder.display());
            }
            if link {
                fs::remove_file(swapped).unwrap();
            } else {
                fs::remove_dir(swapped).unwrap();
            }
            fs::rename(&moved, swapped).unwrap();
        }
    }
}

/// Another agent with the same folder can do this. The real one would then be open
/// for programs that Git starts.
#[tokio::test]
async fn a_repository_that_was_swapped_is_refused() {
    let agent = Agent::new();
    let sub = agent.work_dir.join("sub");
    fs::create_dir_all(sub.join(".git/hooks")).unwrap();
    let mut job = agent.job("touch ran");
    job.folders[0].repos = vec![repo(sub.join(".git"))];
    fs::rename(&sub, agent.work_dir.join("moved")).unwrap();
    fs::create_dir_all(sub.join(".git/hooks")).unwrap();

    let refusal = agent.refusal(job).await;

    let name = sub.join(".git").display().to_string();
    assert!(refusal.contains(&name), "{refusal}");
    assert!(refusal.contains("is not the one that was checked"));
    assert!(!agent.work_dir.join("ran").exists());
}

/// A command can write to its output and to its folders. None of that may pass for
/// something that the app itself says.
#[tokio::test]
async fn a_command_cannot_speak_for_the_app() {
    // Also into everything that is open anywhere in the sandbox.
    let script = "rm -rf /run/manager/* 2> /dev/null
         printf '\\0began\\0oom_kill 7\\n'
         for file in /proc/[0-9]*/fd/[0-9]*; do
             { echo 'oom_kill 7' > $file; } 2> /dev/null
         done
         exit 3";

    let finished = Agent::new().run(script).await;

    assert_eq!((finished.exit_code, finished.limit), (Some(3), None));
    let text = "\u{fffd}began\u{fffd}oom_kill 7\n";
    assert!(finished.output.starts_with(text), "{finished:?}");
}

/// The rest of what every command has, whatever its agent may do.
#[tokio::test]
async fn what_the_app_adds_cannot_be_changed_or_filled() {
    let command = "ulimit -c; ulimit -c 1 2> /dev/null || echo refused
         df --output=size --block-size=1 /tmp | tail -n 1
         for file in /run/manager/{new,command,start.json} \\
             /opt/agent/bin/ai-agent-manager /etc/{hosts,passwd,ssh/ssh_config}; do
             { echo x >> $file; } 2> /dev/null && echo \"$file was changed\"
         done
         true";

    let finished = Agent::new().run(command).await;

    assert_eq!(finished.output, "0\nrefused\n1073741824\n");
}

/// The keys of all agents could be used there, without the rules of the app.
#[tokio::test]
async fn no_tpm_is_there() {
    // The first one shows that this looks in the right place.
    let command = "ls -A /dev | grep -i '^null$\\|tpm'";

    assert_eq!(Agent::new().run(command).await.output, "null\n");
}

#[tokio::test]
async fn it_cannot_make_a_sandbox_of_its_own() {
    let command = "unshare --user true 2> /dev/null || echo refused";

    assert_eq!(Agent::new().run(command).await.output, "refused\n");
}

#[tokio::test]
async fn only_system_calls_that_stay_inside_work() {
    let agent = Agent::new();
    let calls = include_str!("fixtures/sandbox/system_calls.py");
    fs::write(agent.work_dir.join("calls.py"), calls).unwrap();

    let finished = agent.run("python3 calls.py; cat /proc/keys").await;

    let mut expected = include_str!("fixtures/sandbox/system_calls.txt").to_owned();
    expected += "cat: /proc/keys: Permission denied\n";
    assert_eq!(finished.output, expected);
}

// The network

#[tokio::test]
async fn without_a_gate_there_is_no_network() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    // Says what there is instead of trying it, so that nothing leaves this
    // computer if there is a network after all.
    let finished = Agent::new()
        .run(&format!(
            "tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d ' '
             tail -n +2 /proc/net/route
             for port in {port} 3128; do
                 (exec 3<> /dev/tcp/127.0.0.1/$port) 2> /dev/null || echo refused
             done
             ai-agent-manager connect example.com 22; echo $?"
        ))
        .await;

    let expected = "lo\nrefused\nrefused\nThis agent has no internet.\n1\n";
    assert_eq!(finished.output, expected);
    assert!(finished.visits.is_empty());
}

#[tokio::test]
async fn with_a_gate_the_app_is_not_reachable() {
    let agent = Agent::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut job = agent.job(&format!(
        "(exec 3<> /dev/tcp/127.0.0.1/{port}) 2> /dev/null || echo refused
         exec 3<> /dev/tcp/127.0.0.1/3128
         printf 'CONNECT 127.0.0.1:{port} HTTP/1.1\\r\\n\\r\\n' >&3
         tail -n 1 <&3"
    ));
    job.gate = Some(Gate::new(Reach::Public, Vec::new()));

    let finished = agent.finish(job).await;

    let target = format!("127.0.0.1:{port}");
    let reason = "in the local network or not public";
    let expected = format!("refused\nAI Agent Manager: {target} is {reason}.\n");
    assert_eq!(finished.output, expected);
    let refused = Some(reason.to_owned());
    assert_eq!(finished.visits, [Visit { target, refused }]);
    let connected = timeout(Duration::from_millis(100), listener.accept()).await;
    assert!(connected.is_err(), "it was reached");
}

/// A gate for `shop.example` and `git.example`, which lead to a server of the test.
fn gate(server: SocketAddr) -> Gate {
    let site = |host: &str, port| Site {
        host: host.to_owned(),
        port,
    };
    let sites = vec![site("shop.example", None), site("git.example", Some(22))];
    let lookup = move |_: &str, _| vec![(server, true)];
    Gate::with_lookup(Reach::Sites(sites), Vec::new(), lookup)
}

#[tokio::test]
async fn a_program_reaches_an_allowed_site_through_the_proxy() {
    let agent = Agent::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut job = agent.job(
        "python3 -c '
import urllib.request as r
print(r.urlopen(\"http://shop.example/ssd\").read().decode())
try:
    r.urlopen(\"http://other.example/\")
except Exception as error:
    print(error)'",
    );
    job.gate = Some(gate(listener.local_addr().unwrap()));

    let serving = async {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut start = [0; 14];
        client.read_exact(&mut start).await.unwrap();
        assert_eq!(&start, b"GET /ssd HTTP/");
        let answer = b"HTTP/1.0 200 OK\r\n\r\n129";
        client.write_all(answer).await.unwrap();
        // Closing before the rest of the request is read could lose the answer.
        client.shutdown().await.unwrap();
        let _ = client.read_to_end(&mut Vec::new()).await;
    };
    let (finished, ()) = tokio::join!(agent.finish(job), serving);

    assert_eq!(finished.output, "129\nHTTP Error 403: Forbidden\n");
    let visits: Vec<_> = finished
        .visits
        .iter()
        .map(|visit| (&*visit.target, visit.refused.as_deref()))
        .collect();
    let refused = Some("not one of the sites of this agent");
    assert_eq!(visits, [("shop.example", None), ("other.example", refused)]);
}

#[tokio::test]
async fn ssh_goes_through_the_proxy() {
    let agent = Agent::new();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut job = agent.job(
        "ai-agent-manager connect other.example 22; echo $?
         ai-agent-manager connect git.example 22 < <(echo ping; sleep 60)
         ssh git@git.example 2> /dev/null",
    );
    job.gate = Some(gate(listener.local_addr().unwrap()));

    let serving = async {
        // Both ways, until the server ends.
        let (mut client, _) = listener.accept().await.unwrap();
        let mut word = [0; 5];
        client.read_exact(&mut word).await.unwrap();
        client.write_all(b"pong\n").await.unwrap();
        drop(client);
        let (mut client, _) = listener.accept().await.unwrap();
        let mut hello = [0; 8];
        client.read_exact(&mut hello).await.unwrap();
        (word, hello)
    };
    let (finished, received) = tokio::join!(agent.finish(job), serving);

    assert_eq!(received, (*b"ping\n", *b"SSH-2.0-"));
    let refused = "other.example:22 is not one of the sites of this agent.";
    assert_eq!(finished.output, format!("{refused}\n1\npong\n"));
}
