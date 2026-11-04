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
