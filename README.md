# AI Agent Manager

A web app to create AI agents and chat with them. An agent is a helper with one job, like doing research, writing texts or looking after a server. You decide for each one what it may use and the app keeps it inside those limits. It's made for one person and runs on your own computer as a single program. [Claude Code](https://code.claude.com/docs) writes the replies with your Claude subscription or an API key.

![Allowing commands for an agent, asking it a question and changing the palette](screenshots/how-it-works.gif)

What an agent can do:

- Keep a role, notes and files between conversations. What all agents should know goes in [General](#general).
- Read the [PDF and Office files](#read-pdf-and-office-files) you upload.
- Run commands, install programs and work in the folders you give it.
- Read web pages, search and use the internet, on all public sites or only on the ones you list.
- Log in to your servers [over SSH](#ssh), also for `git`, `scp` and `rsync`.

The last three are off until you [allow them](#what-an-agent-may-use).

What keeps it safe:

- Each reply is written in a sandbox. It doesn't see your files, the other agents or the database and it can only connect to Anthropic.
- Commands and pages run in a second sandbox without your token. They don't reach your computer, your local network or any folder you didn't give.
- [Secret files](#secret-files) like keys and passwords never go to an agent. It only sees their names.
- An SSH key is made in the TPM of your computer. The agent can use it for the servers you listed but can't read or copy it.
- The chat shows each command, page and search with the sites it reached. "Stop" ends a reply and its command at once.
- The app only listens on your own computer and asks for a password. Only your user account can read its data.

It has limits. [What stays closed](#what-stays-closed) and [Safety](#safety) say where they are.

Also:

- No Docker and no database server. One program, one data folder and a daily copy of the database.
- An agent is a normal [Claude Code file](#the-role-of-an-agent), so you can import the agents you have and use the new ones in a terminal.
- You can [archive or delete](#archive-or-delete-an-agent) an agent you don't need.
- It fits a phone, a tablet and a large screen and has seven [palettes](#palette).

## Contents

- [Requirements](#requirements)
- [Install](#install) and [update](#update)
- [The role of an agent](#the-role-of-an-agent)
- [What an agent may use](#what-an-agent-may-use)
- [Git repositories](#git-repositories)
- [Notes](#notes), [files](#files) and [General](#general)
- [Conversations](#conversations)
- [Archive or delete an agent](#archive-or-delete-an-agent)
- [Palette](#palette)
- [Settings](#settings)
- [Data and backups](#data-and-backups)
- [Remove](#remove)
- [Safety](#safety)
- [If something does not work](#if-something-does-not-work)
- [Tests](#tests)
- [License](#license)

## Requirements

- Linux 5.11 or later on x86_64 or aarch64. Commands, pages and documents need 5.14. Tested on Ubuntu with Linux 7.0 on x86_64.
- [Bubblewrap](https://github.com/containers/bubblewrap) (`bwrap`). Tested with 0.9.0. The app won't start without a working sandbox.
- Claude Code (`claude`), installed as one program file. Tested with 2.1.358. With another version, run the [Claude tests](#tests) first.
- A Claude subscription or an API key.
- systemd with user services, to run the app as a service. Commands, pages and documents need version 253 or later. Tested with 255.

Optional:

- [Obscura](https://github.com/h4ckf0r0day/obscura), Chrome or Chromium, to read [pages built by JavaScript](#pages-in-a-browser). Tested with Obscura 0.3.0. The snap version of Chromium doesn't work.
- `pdftotext` and [MarkItDown](https://github.com/microsoft/markitdown), to [read PDF and Office files](#read-pdf-and-office-files). Tested with 24.02.0 and 0.1.10.
- A TPM 2.0 and OpenSSH 8.9 or later, to [log in to servers over SSH](#ssh). Tested with 9.6 and a TPM in software (`swtpm`). Your account must be in the group `tss`. On Debian and Ubuntu the package `tpm-udev` makes it. Run `sudo usermod -aG tss $USER` and restart the computer. After that, every program you run can use the TPM. It could use the agents' keys without the checks of the app or clear the TPM. The commands of agents can't.

Older versions than the tested ones haven't been tried.

To build it you need Rust 1.95 or later, Node (tested with 22) and a C compiler (tested with GCC 13).

## Install

Build the web interface first. It becomes part of the program.

```sh
npm --prefix web ci
npm --prefix web run build
cargo build --release
install -Dm755 target/release/ai-agent-manager ~/.local/bin/ai-agent-manager
```

Get a Claude token. This opens a browser and then prints the token:

```sh
claude setup-token
```

Set a password for the web interface and enter the token when asked:

```sh
~/.local/bin/ai-agent-manager init
```

Never put the token on a command line. Other programs could read it there and your shell history would keep it.

You can enter an API key instead, but its use is billed. With a subscription, the agents share its limits with your own work. Run `init` again to change the password or the token. Leave the token empty to keep the old one.

Each agent can have its own model and effort. More effort is slower and uses more of your limits. "Other…" accepts any model name that Claude Code knows. Depending on your plan, Fable is billed to usage credits and Claude Code doesn't ask first.

### Start it as a service

```sh
~/.local/bin/ai-agent-manager install-service
```

This only writes `~/.config/systemd/user/ai-agent-manager.service`. Then start it yourself:

```sh
systemctl --user daemon-reload
systemctl --user enable --now ai-agent-manager
loginctl enable-linger
```

The last line is optional. It keeps the app running when you're not logged in. To see the log, run `journalctl --user -u ai-agent-manager`.

### Start it by hand

```sh
~/.local/bin/ai-agent-manager serve
```

Press Ctrl+C to stop it.

Open <http://127.0.0.1:7420> and log in.

### Update

Run this in the folder with the new code:

```sh
npm --prefix web ci &&
npm --prefix web run build &&
cargo build --release &&
systemctl --user stop ai-agent-manager &&
cp ~/.local/bin/ai-agent-manager ~/.local/bin/ai-agent-manager.old &&
install -Dm755 target/release/ai-agent-manager ~/.local/bin/ai-agent-manager &&
systemctl --user start ai-agent-manager
```

If your program has another name, change it in the block. If you start the app by hand, stop it with Ctrl+C, skip the `stop` line and end with `~/.local/bin/ai-agent-manager serve`.

The block stops at the first error. Fix it and run only the lines from that step on. Running the whole block again would overwrite `ai-agent-manager.old` with the new program.

Reload any page that was open during the update.

Some updates change the database. The app copies it to `backups/` first:

| Copy | Made before the update that added |
|---|---|
| `before-002.db` | Marks for notes |
| `before-003.db` | Titles for conversations |
| `before-004.db` | Commands and internet. Both are off until you allow them |
| `before-005.db` | General and files. Every agent can read General. None can add to it until you allow it |
| `before-006.db` | SSH keys. No agent has one until you make it |
| `before-007.db` | Deleting agents |

If one update makes several of these changes, you only get the copy with the lowest number. If the copy fails, the app changes nothing and doesn't start. If you restore an older database and it's upgraded again, the copy with the same name is overwritten.

### Go back to the older version

An older program can't use the new database, so you restore the copy from before the update. You lose what was added since then.

1. Before you stop the new version, check what the old one doesn't have. Without files, download the ones you need. Without commands, [remove what your agents installed](#undo-it) to free the space.
2. Stop the app and put the old program back. If you start it by hand, use Ctrl+C and skip the first line.

   ```sh
   systemctl --user stop ai-agent-manager &&
   mv ~/.local/bin/ai-agent-manager.old ~/.local/bin/ai-agent-manager
   ```

3. [Restore the copy](#restore-a-copy-from-backups), for example `before-005.db`. This also starts the old program.

If the old version has no files, their contents stay in the data folder, even the secret ones. You can only see them again if you update and [take back the newer database](#take-back-the-database-from-before-a-restore). To delete them, run `rm -r ~/.local/share/agent-manager/files`.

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
- Folders with programs that you start by name can only be given with "Read". These are `~/bin`, the folders in the app's `PATH`, the one with Obscura and any folder that contains one of them. If Claude Code or this app is in there too, you can't give the folder at all.
- Never add a folder to your `PATH` if an agent can change it or could before. Its programs would run with all your rights. The app could even start a fake `claude` from there and give it your token.

#### Pages in a browser

Some pages only show their text after their scripts have run. An agent with internet can open them in Obscura or Chrome if you have one of them. The browser runs in the sandbox for pages and only reaches the sites you allow.

[Obscura](https://github.com/h4ckf0r0day/obscura) is lighter and faster than Chrome. Download it from its releases and put the file `obscura` in `~/.local/bin`. The app uses it from the next page on.

- If you have Chrome too, the app tries a page there when Obscura can't open it or finds almost no text. The site then gets two visits.
- Obscura can miss text that a page adds late and doesn't follow a page that leads on with a `<meta>` tag. It's a young project, so expect a page that fails now and then.
- It tells sites that it's Chrome on Windows.

Some sites refuse a browser without a person in front of it. With `AGENT_MANAGER_STEALTH=1`, Obscura tries to hide that. For all of it you need the download with `stealth` in its name. The app doesn't try Chrome then, because Chrome would give it away. Some sites forbid this in their terms, so check them first.

#### SSH

An agent with Commands can log in to servers with a key in the TPM of this computer. Its commands can use the key but not read it. This needs [a TPM and OpenSSH](#requirements).

1. Open the agent, go to "Settings", then "SSH key" and press "Make a key".
2. Press "Copy" and add the line to `~/.ssh/authorized_keys` on the server. Sites like GitHub have a page for it.
3. Write the server under "Server", like `deploy@example.com` or `deploy@example.com:2222`. Press "Add". A server in your local network can't be added.
4. The app asks the server for its host keys and shows their fingerprints. Compare them with what your provider says. On the server, `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` shows one of them.
5. Allow the server under "Internet" too. With "Only these sites", write it with its port, for example `example.com:22`. A server given as an IP address needs "All public sites". Without that, the key doesn't work for this server.

The app only signs a login for a server in this list and only for the user you wrote. If a server gets new host keys, the login fails until you press "Look up again". Find out first why they changed. Then compare the new fingerprints.

This works with `ssh`, `scp`, `rsync` and `git`. The app has to know which server a program is connected to. OpenSSH says that since version 8.9. Older versions and other clients like Paramiko don't, so they get no signature.

An agent can also make a key in its home. Every command can read that one, so give it few rights.

#### In the chat

Each command, page and search is a line in the chat. Click it to see the command, its output and the sites it reached or was refused. For SSH you also see each login and each refusal, up to 20. "Stop" ends the reply and its command at once.

The chat doesn't show which notes and files the agent read or saved. For pages in a browser, it doesn't show what the scripts or the browser contact by themselves.

### What can go wrong

A page or a file can contain instructions for your agent and the agent may follow them. Only the limits you set protect you.

- With internet, the agent can send out everything it knows: its notes and files, General, the conversation, its folders and an SSH key in its home. It can't send [secret files](#secret-files). "Only these sites" makes this harder but not impossible. Without internet, what it reads still goes to Claude.
- It changes your real files at once and the app keeps no copy. Only give folders that are in Git or have a copy. uv and pnpm share files between projects (hard links), so a change in one `.venv` or `node_modules` can reach your other projects.
- What it writes can run later with all your rights, for example a `Makefile`, a `package.json` or editor settings. Check the changes before you build, run, open or commit anything. Do the same with what you download from "Files".
- On a server in its [SSH](#ssh) list, the agent can do whatever that account may do. With internet, a command can let somebody outside log in there while it runs. That login can go on after the command and leave another key behind. Use an account with few rights. `restrict` and `command=` in `authorized_keys` help too.
- Servers with the same host keys count as the same one, for example two that were made from one image.
- Agents that share a folder can let each other use their SSH keys while their commands run.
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
- Installed programs: press "Remove what this agent installed" in Settings. This empties the agent's home, with its programs, settings, keys and logins. Do it too if you think the agent was tricked. If it had a key in its home, delete the public half on the server, because the key may have been copied. The key in the TPM stays.
- SSH: press "Delete the key" or remove the server in Settings. This counts at once, also for a running command. A change of "Commands" or "Internet" also counts at once for the key. An open login ends with its command. Then delete the public line on the server. If you think the agent was tricked, also look there for open logins and keys that you don't know.
- Folders: choose another folder or turn Commands off. Then delete the folder yourself. The app never deletes folders like `~/Agents/<name>`.

An [archived agent](#archive-or-delete-an-agent) runs nothing. Its notes, files, folders and home stay.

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

## Files

You and an agent hand each other files here, like a price list, a logo or a report. Open the agent, go to "Files" and press "Upload" or drop files on the page. Files for all agents belong in [General](#general).

These are copies inside the app. The [folders](#allow-it) of an agent with Commands are real folders on your computer.

Before you upload something:

- What agents read is sent to Claude and stays in the conversation. At the start an agent only gets a list with the names, sizes, types, dates and who saved each file. It opens a file when it needs it.
- An agent can change and delete the files in its section, even yours. There is no bin, so don't keep your only copy here. To get a file back you need a complete backup: [restore it](#restore-a-complete-backup), download the file and go back to the present state before you write to an agent.
- An agent with Internet can send out what it can read. With Commands, that includes files of any type.
- The app finds only some keys and passwords. Mark them as [secret](#secret-files) yourself.

If a name is taken, the page asks whether to replace the file, keep both or skip it. Upper and lower case count as the same. To change the files of an archived agent, restore the agent first.

Deleting or replacing a file can't be undone. The content can still be in:

- Conversations in which an agent read or saved it. [Delete them](#conversations) too.
- Notes that an agent made from it.
- The folders and the home of an agent whose commands copied it.
- Your own backups and the folders `agent-manager-replaced-…` from a [restore](#data-and-backups).
- The daily copies, the copies from before an [update](#update) and the `replaced-…` folders. They don't have the file but can have text that quotes it.

### Which files agents can read

You can upload any type of file. The app checks the content and ignores the name. If agents can't read a file, the page says why.

| File | What an agent gets |
|---|---|
| Texts, like Markdown, CSV, HTML and scripts | The text |
| PNG, JPEG, GIF and WebP | The picture, up to 10 MB |
| PDF | The text. Needs `pdftotext` |
| Word (`.docx`), Excel (`.xlsx` and `.xls`), PowerPoint (`.pptx`) and EPUB | The text. Needs MarkItDown |
| Everything else, like archives, sound and old Word files (`.doc`) | Name, size and type |

The text of a document can be incomplete and doesn't include what is only in a picture. For exact numbers from a large table, use CSV.

Without Commands, an agent can only save texts. With Commands, it can work with any file and save what it makes. Commands find the files in `/run/files/own` and `/run/files/general`.

### Read PDF and Office files

Two optional programs turn these files into text. They run in a closed space without internet and see only that one file.

For PDF on Debian and Ubuntu (on other systems, install `poppler-utils` or `poppler`):

```sh
sudo apt install poppler-utils
```

For Word, Excel, PowerPoint and EPUB (300 to 400 MB):

```sh
/usr/bin/python3 -m venv ~/.local/share/markitdown && ~/.local/share/markitdown/bin/pip install 'markitdown[docx,pptx,xlsx,xls]==0.1.10'
```

If Python says that `ensurepip` is not available, install the package it names and try again. Then reload the page. You don't need to restart the app or upload the files again.

A new Python version can break MarkItDown. The page tells you. Remove it with `rm -r ~/.local/share/markitdown` and install it again.

### Secret files

Use this for keys, passwords and anything else that agents shouldn't see. Tick "Secret: agents only see its name" before you upload or press "Mark as secret" next to a file. No agent in this app can read it and no command gets it. You can still download it.

Don't wait for the app to find secrets. Agents can read a file until it's marked. The app only marks these by itself:

- private keys as text: OpenSSH, PEM, PGP, PuTTY, WireGuard and age
- certificates with their key (`.p12` and `.pfx`)
- KeePass databases
- files called `.env` or `.env.…`
- texts with some known tokens, like those of GitHub, Slack or AWS

It doesn't find passwords or other keys, like one in a `.der` file. It doesn't look inside documents or archives. If it marked a file by mistake, press "Let agents read it".

- Marking a file later takes nothing back. What agents read stays in their conversations, notes and copies. If it was a key, make a new one and block the old one.
- For now the app only stores secret files. No agent can use the key in one.
- A file that replaces a secret file is secret too. So is one that you add with "Keep both".
- An agent can't replace a secret file but can delete one in its own section. A new file with that name isn't secret.
- Secret files aren't encrypted. Anyone with your account or a complete backup can read them. So can programs you run, like Claude Code in a terminal.

### Limits for files

| | |
|---|---|
| A file | 20 MB |
| A name | 100 characters and 255 bytes. Emoji and accents use more bytes |
| A text that an agent writes in one go | 1 MB |
| Files saved by an agent | 200 in its own section and 200 in General. Yours don't count |
| What an agent reads at a time | 30,000 characters. Longer texts come in parts |
| Turning a document into text | 2 minutes. 2 GB of memory or a quarter of the computer's if that's less. The first 5,000,000 characters. One document at a time. If it takes too long, the app waits an hour before it tries again |
| Space on the disk | Agents can't save if less than about 2 GB would stay free. You can |

## General

General has notes and files that every agent can read, like facts about your company or a style guide. It's below the agents in the side bar. Don't put things there that only some agents should know.

Agents look at their own notes and files and at General at the start of each conversation. This counts toward your limits. If you add something later, tell the agent to look again.

At first only you can add something. To let an agent do it, turn on "May add to General" in its settings and save. Then it can:

- add notes and mark its own as outdated
- add files and replace those that it saved last

It can't delete anything there or change what you or other agents added. If you replace a file of an agent, the file becomes yours.

Every agent reads what this one writes. If a page or a file tricks it, it can trick the others too, even those with Internet or Commands. What it knows can get out through them. Turn this on only for agents that need it and check General from time to time. It shows who wrote each note and saved each file.

When you turn it off and save, it stops at once. What the agent already wrote stays. Delete it if you don't trust it.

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

## Archive or delete an agent

An archived agent runs nothing but keeps everything. Press "Archive agent" in its settings. You can restore it at any time.

To delete it, archive it first. Then press "Delete agent" at the end of the same page. This deletes its notes, files, conversations, SSH key, what it installed and what Claude Code kept of it. You can't undo it, so download the files you need first.

These stay:

- What it added to [General](#general). It shows the name of the agent with "(deleted)". Delete it there if you don't want it.
- `~/.claude/agents/<name>.md`, unless you tick the box to delete it too. If it stays, you can import the agent again but not create a new one with that name.
- Its working folder and its other folders.
- The public line of its SSH key on your servers. Delete it there.
- The daily copies, for a week or longer, the copies from before an [update](#update) and your own backups.
- `replaced-…` folders from a [restore](#data-and-backups).

If you restore an older copy from `backups/`, the agent is back. What it installed is gone and its files have no content.

If the page says that the agent is still stopping, wait a moment and try again.

## Palette

The gear at the top right opens the app settings. Choose one of seven palettes there or "Automatic", which follows the light or dark setting of your system. The app changes at once.

The choice is kept in a cookie of that browser, so other browsers and devices have their own.

## Settings

Settings are environment variables. `init`, `serve` and `install-service` must see the same ones.

| Variable | Default | Meaning |
|---|---|---|
| `AGENT_MANAGER_DATA_DIR` | `~/.local/share/agent-manager` | The data folder |
| `AGENT_MANAGER_AGENTS_DIR` | `~/.claude/agents` | The folder with the agent files |
| `AGENT_MANAGER_PORT` | `7420` | The port on `127.0.0.1` |
| `AGENT_MANAGER_ALLOWED_HOSTS` | empty | Other host names for the app, separated by commas, like `agents.example` |
| `AGENT_MANAGER_CLAUDE_BIN` | the first `claude` in `PATH`, else `~/.local/bin/claude` | The Claude Code program |
| `AGENT_MANAGER_OBSCURA_BIN` | the first `obscura` in `PATH`, else `~/.local/bin/obscura` | The [Obscura](#pages-in-a-browser) program |
| `AGENT_MANAGER_STEALTH` | `0` | `1` makes Obscura [harder to recognize](#pages-in-a-browser) |
| `AGENT_MANAGER_TPM` | `/dev/tpmrm0` | The TPM for [SSH keys](#ssh) |

`install-service` writes the current settings into the service file. It never changes a file that already exists. To change a setting later, edit the file or delete it and run the command again. Then run `systemctl --user daemon-reload` and `systemctl --user restart ai-agent-manager`.

A service often has a shorter `PATH` than your shell. If it can't find `claude`, set `AGENT_MANAGER_CLAUDE_BIN` when you run `install-service`.

The app also needs `HOME`. Login sessions and services of your account have it.

Agents use the time zone of this computer. To change it, set `TZ`, for example to `Europe/Madrid`. For the service, add `Environment=TZ=Europe/Madrid` to its file. Without a valid zone, agents get UTC.

The app only listens on this computer. To reach it from another one, use a reverse proxy with HTTPS. It must keep the `Host` header and set `X-Forwarded-Proto`. Add its host name to `AGENT_MANAGER_ALLOWED_HOSTS`. Agents can't reach that name or other sites at the same address.

## Data and backups

Only your user account can read the data folder.

| Path | Content |
|---|---|
| `manager.db`, `manager.db-wal`, `manager.db-shm` | The database: agents, conversations, notes, the list of files, SSH keys that only this TPM can use, their servers and the password as a hash |
| `claude-token` | The token or API key |
| `agents/` | Claude Code's files for each agent. `home/` has what its commands installed |
| `files/` | The contents of all files, even secret ones. The names are internal, so download files in the app |
| `backups/` | Daily copies of the database and a `before-….db` for each [update](#update) that changed it |
| `manager.lock` | Empty. It stops a second app from using the same data |

Sockets are in `$XDG_RUNTIME_DIR/agent-manager`. Without that variable, they are in `run/` in the data folder.

The app copies the database once a day (UTC) and keeps the last seven copies. Each one has the state from before that day's work. They're on the same disk. They don't have the contents of files, the token, the agent files, `agents/` or the folders of your agents. After you restore one, conversations go on but Claude may have lost their earlier context.

Don't copy `manager.db` alone. The newest changes are often only in `manager.db-wal`.

An [SSH key](#ssh) only works with the TPM of this computer. On another computer or after the TPM was cleared, delete the key in Settings and make a new one. The list of servers is deleted with the key. Add the servers again and put the new line on each of them. A restore on this computer can bring back a key that you deleted.

The commands below use the default folders and the service. Copy each block as a whole. If a step fails, the app stays stopped and your data is still in its place or in the new `replaced` folder. You can run the block again. If you start the app by hand, stop it with Ctrl+C, skip the `stop` line and end with `~/.local/bin/ai-agent-manager serve`.

Before you restore anything:

- Download the files that you added or replaced after the backup. They won't be in the app.
- Write down which files are marked as secret. Newer marks are lost and agents can read those files.

### Make a complete backup

This copies the data folder and your agent files to a new folder in your home folder. It contains the token and your secret files, so keep it private. To use another disk, change the first line.

```sh
to=~/agent-manager-backup-$(date +%F-%H%M%S) &&
systemctl --user stop ai-agent-manager &&
mkdir -p ~/.claude/agents &&
mkdir -m 700 "$to-unfinished" &&
cp -a ~/.local/share/agent-manager/. "$to-unfinished/data" &&
cp -a ~/.claude/agents/. "$to-unfinished/agents" &&
mv -T "$to-unfinished" "$to" &&
systemctl --user start ai-agent-manager
```

It includes what your agents installed, about 5 GB each at most. It doesn't include their working folders, like `~/Agents`. Copy those yourself. [MarkItDown](#read-pdf-and-office-files) isn't included either.

A folder with `-unfinished` in its name is a failed backup with the same private data. Delete it with `chmod -R u+rwX` and then `rm -r`.

If `cp` says `Permission denied`, run `chmod -R u+rwX ~/.local/share/agent-manager` and then the block again.

### Restore a complete backup

Put the folder of the backup in the first line. On a new computer, install the app first.

```sh
from=~/agent-manager-backup-2026-12-24-180000 &&
old=~/.local/share/agent-manager-replaced-$(date +%F-%H%M%S) &&
systemctl --user stop ai-agent-manager &&
mkdir -p ~/.local/share/agent-manager ~/.claude/agents &&
mkdir -m 700 "$old" &&
cp -a ~/.claude/agents/. "$old/agents" &&
cp -a "$from/data/." "$old/new" &&
cp -a --remove-destination "$from/agents/." ~/.claude/agents &&
mv -T ~/.local/share/agent-manager "$old/data" &&
mv -T "$old/new" ~/.local/share/agent-manager &&
systemctl --user start ai-agent-manager
```

The previous state is now in `~/.local/share/agent-manager-replaced-…`. To go back to it, run the same commands with that folder in the first line. Agent files that aren't in the backup stay in `~/.claude/agents`.

If you also copied the folders of your agents back, press ["Check folders again"](#git-repositories) for each agent with Commands. If its working folder is missing, that makes an empty one.

### Restore a copy from `backups/`

Put the name of the copy in the first line.

```sh
copy=manager-2026-12-24.db &&
old=replaced-$(date +%F-%H%M%S) &&
systemctl --user stop ai-agent-manager &&
cd ~/.local/share/agent-manager &&
cp -p "backups/$copy" restored.db &&
mkdir "$old" &&
find . -maxdepth 1 -name 'manager.db*' -exec cp -p -t "$old" {} + &&
rm -f manager.db manager.db-wal manager.db-shm &&
mv restored.db manager.db &&
systemctl --user start ai-agent-manager
```

The previous database is now in `replaced-…` in the data folder. Notes and conversations that you deleted after the copy are back, but Claude has lost the earlier context of those conversations.

Only the list of files goes back, not their contents:

- A file deleted or replaced after the copy is in the list without content. The page says `The content of this file is missing.` Upload it again and choose "Replace" or delete it.
- A file added or replaced after the copy isn't in the list. Its content stays in `files/` and the log mentions it at each start. Only the database in `replaced-…` knows it, so keep that folder while you may need the file.

### Take back the database from before a restore

This undoes a restore from `backups/`, with the files and their secret marks. Put the name of the folder in the first line. If you went back to an older version of the app, [update](#update) first.

```sh
from=replaced-2026-12-26-130017 &&
old=replaced-$(date +%F-%H%M%S) &&
systemctl --user stop ai-agent-manager &&
cd ~/.local/share/agent-manager &&
ls "$from/manager.db" &&
mkdir "$old" &&
find . -maxdepth 1 -name 'manager.db*' -exec cp -p -t "$old" {} + &&
rm -f manager.db manager.db-wal manager.db-shm &&
cp -p "$from"/manager.db* . &&
systemctl --user start ai-agent-manager
```

What you did since the restore is now in the new `replaced-…` folder. Files that you deleted or replaced since then have no content.

### After every restore

1. Mark your secret files again before you write to an agent. Until then, agents can read them.
2. Check what each agent may use, including "May add to General". It's as it was at the time of the copy.
3. Import agents that are newer than the copy. Their agent files are still there.
4. SSH keys, servers and agents that you deleted after the copy are back. Delete them again.

## Remove

```sh
systemctl --user disable --now ai-agent-manager
rm ~/.config/systemd/user/ai-agent-manager.service
systemctl --user daemon-reload
rm ~/.local/bin/ai-agent-manager
chmod -R u+rwX ~/.local/share/agent-manager
rm -r ~/.local/share/agent-manager
rm -rf "${XDG_RUNTIME_DIR:?}/agent-manager"
```

This deletes all conversations, notes, files, daily copies, the token and what your agents installed. Download the files you need first.

These stay until you delete them:

- Complete backups, `-unfinished` folders and the `agent-manager-replaced-…` folders in `~/.local/share`. They contain the token and your files.
- The working folders, like those in `~/Agents`.
- The agent files in `~/.claude/agents`.
- MarkItDown. Remove it with `rm -r ~/.local/share/markitdown`.
- The public lines of SSH keys on your servers.
- Your account in the group `tss`. Take it out with `sudo gpasswd -d $USER tss`.

If only this app needed it, run `loginctl disable-linger`. The token stays valid until it expires or you revoke it.

## Safety

- Claude Code writes each reply in a sandbox. It sees the programs in `/usr` and its own files for that agent. It doesn't see your files, the other agents or the database. It can only connect to `api.anthropic.com`.
- Each command and each page runs in a second sandbox without the token. Its only way out is a part of the app that checks every address. [What stays closed](#what-stays-closed) lists what this doesn't cover.
- If a copy of the token is in a folder or a file of an agent, the app shows `[hidden]` instead. This doesn't protect the token. A command can still send it away or print it in pieces.
- The log shows refused addresses as `a sandbox was refused a connection to …`, up to 20 for each reply, command or page. It doesn't show those of pages in the browser. A page refused before it starts is only in the chat.
- Browsers share cookies between ports. Another web program on `127.0.0.1` or `localhost` can get the login cookie of this app. Open programs you don't trust in another browser profile.

## If something does not work

| Message | What to do |
|---|---|
| `not set up yet` | Run `ai-agent-manager init` with the same settings |
| `Bubblewrap is required and could not start` | Install Bubblewrap with your package manager. The app only looks in system folders like `/usr/bin`. If it's there, the rest of the message says what the system blocks |
| `There is no Claude token yet` | Run `ai-agent-manager init` and enter one |
| `Failed to authenticate` | The token is wrong or expired. Get a new one and run `ai-agent-manager init` |
| `cannot listen on port` | Another program uses the port. Set `AGENT_MANAGER_PORT` |
| `HOME is not set` | Start the app from a login session or as a service of your account |
| `Commands do not work on this computer`, `Pages cannot be read on this computer`, `Documents cannot be read on this computer` | The rest of the message says why, for example that the systemd user services aren't running. The app tries again about every minute, so you don't need to restart it |
| `… does not exist`, about a folder of an agent | Working folder: press "Check folders again" in Settings to make an empty one or choose another. Other folders: put the folder back or remove it in Settings |
| `A Git repository was moved or replaced` | See [Git repositories](#git-repositories). If you don't know who did it, check the repository before you use Git there |
| `Read-only file system` | The agent can only read that folder, system file or protected `.git`. See [Git repositories](#git-repositories) |
| `This computer has no TPM that the app can find` | It's often switched off in the firmware settings, where it can be called fTPM or PTT |
| `The app can't open the TPM` | Your account isn't in the group `tss` or you haven't restarted the computer since. See [Requirements](#requirements) |
| `PDF files need pdftotext, which is not installed`, `… files need MarkItDown, which is not installed` | [Install it](#read-pdf-and-office-files) |
| `MarkItDown in … cannot be used, because …` | The rest of the message says why. Remove that folder and [install it](#read-pdf-and-office-files) again |
| `Agents cannot read this document, because it has no text` | It's probably a scan. Upload its pages as pictures. `pdftoppm -png scan.pdf page` makes one of each page |
| `This PDF has a password`, `This document cannot be read. It may be damaged` | Open it in its program, save it again without the password and upload that |
| `Turning this document into text took more than …` | Upload smaller parts. For a large table, use CSV. After 2 minutes, the app waits an hour before it tries again |
| `This looks like a key, so agents cannot read it` | See [Secret files](#secret-files) |
| `The content of this file is missing` | You [restored an older copy](#restore-a-copy-from-backups). Upload the file again and choose "Replace" or delete it |
| `… files that the database does not know` | You [restored an older copy](#restore-a-copy-from-backups). These are contents of newer files. Only the [database from before](#take-back-the-database-from-before-a-restore) can show them |
| `This page has almost no text, also in the browser` | With "Only these sites", the scripts of the page may be on a site that isn't in your list |
| `less than 2 GB of free space`, `hardly any free space left` | Free space on the disks with the data folder and the agent's folders |
| `is over its limit of 5 GB` | Let the agent delete something in its home or [remove what it installed](#undo-it) |
| `already running with the data folder` | The app already runs as a service or in another terminal. Use that one or stop it |
| `belongs to a newer version of AI Agent Manager` | A newer version changed the database. Install that version again. Nothing was changed |
| `cannot copy the database before changing it`, `cannot change the database for this version` | The update changed nothing. The rest of the message says why, for example a full disk. Fix it and start the app again |
| `This agent cannot be read` | The rest of the message says why. Fix the file at that path or archive the agent |
| `the socket path … is too long` | Use a shorter data folder or `XDG_RUNTIME_DIR` |

## Tests

These need Bubblewrap, the systemd user services, Git, the OpenSSH client and Python 3. Some need Chrome. They don't use the token or the internet. Without `pdftotext`, the PDF tests check nothing.

```sh
cargo test
npm --prefix web test -- --run
```

These are off by default:

```sh
# opens pages of a local server in Chrome, about a minute
cargo test --test pages_browser -- --ignored

# the same in Obscura
cargo test --test pages_obscura --test page_read -- --ignored

# needs the internet
cargo test --test real_net -- --ignored --nocapture --test-threads=1

# needs MarkItDown
MARKITDOWN_VENV=~/.local/share/markitdown cargo test --test documents -- --ignored

# needs swtpm and sshd
cargo test --test ssh_tpm --test ssh_api --test ssh_real -- --ignored

# talks to the real Claude with your token, which counts toward your limits
cargo test --test real_claude -- --ignored --test-threads=1
```

## License

[MIT](LICENSE)
