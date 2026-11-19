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
