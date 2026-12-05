# Agent Manager

A web app to create AI agents and chat with them. It's made for one person and runs on your own computer as a single program. [Claude Code](https://code.claude.com/docs) writes the replies.

Each agent has a role, notes and files that it keeps between conversations. What all agents should know goes in [General](#general).

An agent can also run commands, work in your folders, read web pages, search and use the internet. All of that is off until you [allow it](#what-an-agent-may-use).

## Requirements

- Linux 5.11 or later on x86_64 or aarch64. Commands, pages and documents need 5.14. Tested on Ubuntu with Linux 7.0 on x86_64.
- [Bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`). Tested with 0.9.0. The app won't start without a working sandbox.
- Claude Code (`claude`), installed as one program file. Tested with 2.1.358. With another version, run the [Claude tests](#tests) first.
- A Claude subscription or an API key.
- systemd with user services, to run the app as a service. Commands, pages and documents need version 253 or later. Tested with 255.

Optional:

- Chrome or Chromium, to read pages built by JavaScript. The snap version doesn't work.
- `pdftotext` and [MarkItDown](https://github.com/microsoft/markitdown), to [read PDF and Office files](#read-pdf-and-office-files). Tested with 24.02.0 and 0.1.10.

Older versions than the tested ones haven't been tried.

To build it you need Rust 1.95 or later, Node (tested with 22) and a C compiler (tested with GCC 13).

## Install

Build the web interface first. It becomes part of the program.

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --release
install -Dm755 target/release/agent-manager ~/.local/bin/agent-manager
```

Get a Claude token. This opens a browser and then prints the token:

```sh
claude setup-token
```

Set a password for the web interface and enter the token when asked:

```sh
~/.local/bin/agent-manager init
```

Never put the token on a command line. Other programs could read it there and your shell history would keep it.

You can enter an API key instead, but its use is billed. With a subscription, the agents share its limits with your own work. Run `init` again to change the password or the token. Leave the token empty to keep the old one.

Each agent can have its own model and effort. More effort is slower and uses more of your limits. "Other…" accepts any model name that Claude Code knows. Depending on your plan, Fable is billed to usage credits and Claude Code doesn't ask first.

### Start it as a service

```sh
~/.local/bin/agent-manager install-service
```

This only writes `~/.config/systemd/user/agent-manager.service`. Then start it yourself:

```sh
systemctl --user daemon-reload
systemctl --user enable --now agent-manager
loginctl enable-linger
```

The last line is optional. It keeps the app running when you're not logged in. To see the log, run `journalctl --user -u agent-manager`.

### Start it by hand

```sh
~/.local/bin/agent-manager serve
```

Press Ctrl+C to stop it.

Open <http://127.0.0.1:7420> and log in.

## The role of an agent

The role is a Claude Code agent file, `~/.claude/agents/<name>.md`. You can use the same agent in a terminal:

```sh
claude --agent <name>
```

There it has your own Claude Code permissions and no sandbox. It doesn't have its notes, its files or General. What you allow or forbid in the app doesn't apply.

The file also has the model and the effort if you chose them. The effort can be `low`, `medium`, `high`, `xhigh` or `max`. With any other value the agent uses the default of its model.

- Claude Code uses the current Opus instead of Opus 4 and 4.1 (tested with 2.1.358).
- `claude --agent` ignores the effort in the file (tested with `-p` and 2.1.332). Add `--effort <level>`.

You can import agent files that you already have. If a file was changed outside the app, you see the difference before anything is replaced.

## What an agent may use

A new or imported agent can talk, keep its own notes and files and read [General](#general). You decide the rest. The agent doesn't ask again before it uses what you allowed and it can't change your decision.

### Allow it

Open the agent, go to "Settings", then "What this agent may use" and save.

| Setting | What it does |
|---|---|
| May add to General | The agent can write notes and save files for all agents. Read [General](#general) first |
| Commands | Runs programs in a closed space. The agent has the programs in `/usr`. With internet it can install others with pip, npm or micromamba. `apt` doesn't work |
| Working folder | Where the agent works. The app suggests `~/Agents/<name>` and creates it. An existing project works too |
| Internet | "None", "Only these sites" or "All public sites". It applies to commands and pages. Search needs "All public sites" |
| More folders | Extra folders for commands, with "Read" or "Read and change" |

#### Sites

`example.com` includes everything below it, like `www.example.com`, on ports 80 and 443. For another port, write it with the name. `example.com:22` opens only port 22. "All public sites" opens every port except 25 (mail).

To install programs with "Only these sites", add:

- pip: `pypi.org` and `pythonhosted.org`
- npm: `registry.npmjs.org`
- micromamba: `micro.mamba.pm` and `conda.anaconda.org`

#### Folders

A folder must be inside your home folder or on another disk. The app refuses your home folder itself, folders in it that start with a dot (like `~/.ssh`), system folders and its own folders.

- The agent can read everything in its folders. Check for passwords first, for example in `.env` files.
- Never give a folder with a [backup of this app](#data-and-backups). It contains the token and your secret files. The app won't warn you.
- Folders with programs that you start by name can only be given with "Read". These are `~/bin`, the folders in the app's `PATH` and any folder that contains one of them. If Claude Code or this app is in there too, you can't give the folder at all.
- Never add a folder to your `PATH` if an agent can change it or could before. Its programs would run with all your rights. The app could even start a fake `claude` from there and give it your token.

#### SSH

Let the agent make its own key and allow the public half on the server. Every command of the agent can read that key, so give it few rights. To take access away, delete the public half on the server.

#### In the chat

Each command, page and search is a line in the chat. Click it to see the command, its output and the sites it reached or was refused. "Stop" ends the reply and its command at once.

The chat doesn't show which notes and files the agent read or saved. For pages in Chrome or Chromium, it doesn't show what the scripts or the browser contact by themselves.

### What can go wrong

A page or a file can contain instructions for your agent and the agent may follow them. Only the limits you set protect you.

- With internet, the agent can send out everything it knows: its notes and files, General, the conversation, its folders and its SSH key. It can't send [secret files](#secret-files). "Only these sites" makes this harder but not impossible. Without internet, what it reads still goes to Claude.
- It changes your real files at once and the app keeps no copy. Only give folders that are in Git or have a copy. uv and pnpm share files between projects (hard links), so a change in one `.venv` or `node_modules` can reach your other projects.
- What it writes can run later with all your rights, for example a `Makefile`, a `package.json` or editor settings. Check the changes before you build, run, open or commit anything. Do the same with what you download from "Files".
- It uses your internet address. What it started on another computer goes on after "Stop".
- You see each command but not the contents of a script that it ran.
- Every command is one more request to Claude. It uses more of your limits or costs more with an API key.

Git doesn't show you everything and can start programs itself:

- It hides changes in ignored files, like those in `node_modules`.
- `git commit` can run files of the project, for example with Husky or pre-commit.
- `git status` can start a program that the agent chose. This happens in repositories that the agent made, even inside yours. It also happens in yours if a submodule isn't fetched or is more than three levels deep.

### Undo it

- Permissions: change them in Settings and save. This applies from the next command or page on. A running command goes on until you press "Stop". Search stays until the reply ends.
- Changed files: use Git or your own copy. The app can't undo changes, not even in [Files](#files). Commit your work before the agent starts.
- Installed programs: press "Remove what this agent installed" in Settings. This empties the agent's home, with its programs, settings, keys and logins. Do it too if you think the agent was tricked. Then delete the public half of its key on the server, because the key may have been copied.
- Folders: choose another folder or turn Commands off. Then delete the folder yourself. The app never deletes folders like `~/Agents/<name>`.

An archived agent runs nothing. Its notes, files, folders and home stay.

### What stays closed

Commands and pages never get:

- the token, the data of this app or the files and programs of other agents
- [secret files](#secret-files)
- your files outside the folders you gave
- your running programs
- this computer, your local network and the names in `AGENT_MANAGER_ALLOWED_HOSTS`

This has limits:

- The closed space isn't a virtual machine. A bug in the Linux kernel could let a command out.
- Your router has a public address too. Some routers show their admin page there, so use a good password. An agent can reach anything in your home that the internet can reach.
- With a VPN, the app may not see that a network is local. This can happen if it has public addresses and the VPN uses its own routing table.
- Some programs, like databases, have a socket file. If it's in a folder you gave, the agent can talk to the program, even with "Read".
- With "Only these sites", the app sees the name of a site but not the encrypted data. A large network with many sites could be used to reach one that isn't in your list.
- Commands can read and copy the agent's [files](#files) and those in General. They can't change them there.
- Commands see the real paths of their folders, usually with your user name.

### Git repositories

In a folder with "Read and change", the agent changes the files and you commit. The app looks for repositories up to three levels deep and protects them. The agent can read their `.git` but can't change, move or replace it. Read [What can go wrong](#what-can-go-wrong) before you commit.

- You added a repository later: it isn't protected until you press "Check folders again" in Settings.
- A repository is deeper than three levels: it isn't protected. Give a folder closer to it.
- A repository was moved, replaced or deleted: commands no longer get that folder and the chat says `Folder left out: …`. If it's the working folder, commands don't run at all. If you made the change, press "Check folders again". Do it too after you copy a folder back from a backup. Some disks, like USB sticks with FAT, need it every time you connect them.
- The agent made the repository: it can commit there until you press "Check folders again". To let it commit again, move the `.git` out of the folder and press the button. The agent can then make a new repository without the old history.
- A repository without working files, like `shop.git`: everything in it is read-only, even a copy made with `git worktree`.

### Limits

You can't change these. The chat says which one ended a command.

| | |
|---|---|
| A command | 2 minutes, up to 10 if the agent asks. 512 processes. 4 GB of memory or a quarter of the computer's if that's less. No input and no window. Nothing goes on after it ends |
| Commands of one agent | One at a time |
| What an agent installs | 5 GB |
| Its other folders | At least 2 GB must be free on the disk. 5 GB for each file |
| Folders and sites | 20 folders besides the working folder. 500 Git repositories in total. 200,000 files and folders in each folder it may change. 100 sites |
| Output | 30,000 characters. Longer output keeps the first 10,000 and the last 20,000 |
| A page | 1 minute and 5 MB. 2 GB of memory or a quarter of the computer's if that's less. The agent gets it in parts of 30,000 characters |
| A reply | 10 minutes. 30 with Commands or Internet |

## Notes

An agent sees its own notes and those in [General](#general). It doesn't see notes of other agents.

The text of a note never changes. You can mark it or delete it:

| | When | What the agent sees |
|---|---|---|
| Outdated | It was true but something changed | The note, that it's outdated and since when |
| Wrong | It was never true | The note and that it's wrong |
| Deleted | You don't want it to exist | Nothing in a new conversation |

When you mark a note as outdated, you can write how it is now. That becomes a new note.

Agents can mark their own notes as outdated. In General they can only mark what they wrote there and only while they [may add to it](#general). Only you can mark a note as wrong, remove a mark or delete a note.

You can't undo a delete. The text can still be in:

- The daily copies, for a week or longer.
- The copies from before an [update](#update), like `backups/before-005.db`. They stay until you delete them.
- Your own backups and the folders with `replaced-` in their name from a [restore](#data-and-backups). They stay until you delete them.
- Conversations in which an agent read the note or that mention it. Agents read their notes at the start, so this is usual. [Delete the conversation](#conversations) too.

## Conversations

A conversation is named after its first message until you give it a title. The agent doesn't see the title.

Deleting a conversation removes its messages, its commands and what Claude Code kept of it. Wait for a running reply or stop it first. For an archived agent, restore the agent first.

You can't undo it. The text can still be in:

- Notes and files that the agent made from it, also in General.
- Files that its commands wrote in the agent's folders and home.
- The daily copies, for a week or longer.
- The copies from before an [update](#update), like `backups/before-005.db`. They stay until you delete them.
- Your own backups and the folders with `replaced-` in their name from a [restore](#data-and-backups).
- `agents/` in the data folder, if you restored a copy from `backups/` that is older than the conversation.
- `agents/` too, if Claude lost the context of the conversation before the update that added titles.

## Settings

Settings are environment variables. `init`, `serve` and `install-service` must see the same ones.

| Variable | Default | Meaning |
|---|---|---|
| `AGENT_MANAGER_DATA_DIR` | `~/.local/share/agent-manager` | The data folder |
| `AGENT_MANAGER_AGENTS_DIR` | `~/.claude/agents` | The folder with the agent files |
| `AGENT_MANAGER_PORT` | `7420` | The port on `127.0.0.1` |
| `AGENT_MANAGER_ALLOWED_HOSTS` | empty | Other host names for the app, separated by commas, like `agents.example` |
| `AGENT_MANAGER_CLAUDE_BIN` | the first `claude` in `PATH`, else `~/.local/bin/claude` | The Claude Code program |

`install-service` writes the current settings into the service file. It never changes a file that already exists. To change a setting later, edit the file or delete it and run the command again. Then run `systemctl --user daemon-reload` and `systemctl --user restart agent-manager`.

A service often has a shorter `PATH` than your shell. If it can't find `claude`, set `AGENT_MANAGER_CLAUDE_BIN` when you run `install-service`.

The app also needs `HOME`. Login sessions and services of your account have it.

Agents use the time zone of this computer. To change it, set `TZ`, for example to `Europe/Madrid`. For the service, add `Environment=TZ=Europe/Madrid` to its file. Without a valid zone, agents get UTC.

The app only listens on this computer. To reach it from another one, use a reverse proxy with HTTPS. It must keep the `Host` header and set `X-Forwarded-Proto`. Add its host name to `AGENT_MANAGER_ALLOWED_HOSTS`. Agents can't reach that name or other sites at the same address.
