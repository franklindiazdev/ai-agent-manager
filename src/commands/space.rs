//! What the sandbox of a command is made of: the agent's home and folders, the
//! programs of this computer, and small files of its own instead of `/etc`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Serialize;

use super::{Job, Program};
use crate::config::Config;
use crate::documents;
use crate::files;
use crate::pages;
use crate::run_folder::{CHANNEL, contents};
use crate::sandbox::inside::{Mount, START, Start};
use crate::sandbox::{AGENT_SOCKET, CHANNEL_DIR, PROXY_ADDRESS, isolation, system_program};
use crate::words::quoted;
use crate::zone::Zone;

const HOME: &str = "/home/agent";
const PATH: &str = "/home/agent/.local/bin:/opt/agent/bin:/usr/local/bin:/usr/bin:/bin";
/// Where the programs of the app are, as seen from inside.
const OWN_PROGRAMS: &str = "/opt/agent/bin";
/// The file with the command, in the channel folder.
const COMMAND: &str = "command";
/// The same for a page and a document: what `page-read` or `document-read` is asked for.
const PAGE: &str = "page.json";
const DOCUMENT: &str = "document.json";
const TMP_BYTES: u64 = 1024 * 1024 * 1024;

/// What programs need of `/etc`. None of it says anything about the operator.
const SYSTEM_FILES: &[&str] = &[
    "/etc/alternatives",
    "/etc/ssl",
    "/etc/ca-certificates",
    "/etc/pki",
    "/etc/fonts",
    "/etc/ld.so.cache",
    "/etc/mime.types",
    "/etc/protocols",
    "/etc/services",
    "/etc/localtime",
    // Without it, the Matplotlib of Debian and Ubuntu does not start.
    "/etc/matplotlibrc",
];

/// A folder in one of those that is empty here. Usually the operator cannot read it
/// either, but some accounts can.
const PRIVATE_KEYS: &str = "/etc/ssl/private";
/// Not that of the computer, which is often the name of the operator.
const HOSTNAME: &str = "agent";

/// The rest of `/etc`. Names are never looked up outside the proxy.
const OWN_FILES: &[(&str, &str)] = &[
    ("hosts", "127.0.0.1 localhost agent\n::1 localhost\n"),
    (
        "nsswitch.conf",
        "passwd: files\ngroup: files\nhosts: files\n",
    ),
];

/// `ssh` does not know the variables for the proxy.
const SSH_CONFIG: &str = "Host *\n    ProxyCommand /opt/agent/bin/ai-agent-manager connect %h %p\n";

/// Where Obscura is in the sandbox. It comes from a folder that no sandbox sees.
const OBSCURA: &str = "/opt/obscura/obscura";
/// A second program of Obscura, for work on many pages. It looks for it next to itself.
const OBSCURA_WORKER: &str = "obscura-worker";

/// The programs that `chrome` looks for, and the folder that each one needs besides
/// `/usr`. A browser from a snap does not run in a sandbox like this.
const CHROMES: &[(&str, Option<&str>)] = &[
    ("/opt/google/chrome/chrome", Some("/opt/google/chrome")),
    ("/usr/lib/chromium/chromium", None),
    ("/usr/lib64/chromium-browser/chromium-browser", None),
];

/// The browsers of this computer that work in the sandbox. In there, they are `obscura` and
/// `chrome`.
pub struct Browsers {
    obscura: Option<Obscura>,
    chrome: Option<Chrome>,
    stealth: bool,
}

struct Obscura {
    program: PathBuf,
    worker: Option<PathBuf>,
}

/// Chrome or Chromium.
pub struct Chrome {
    pub program: PathBuf,
    /// What the sandbox needs for it besides `/usr`.
    pub folder: Option<PathBuf>,
}

/// Looks each time, because a browser may be installed while the app runs.
pub fn chrome() -> Option<Chrome> {
    let (program, folder) = CHROMES
        .iter()
        .find(|(program, _)| Path::new(program).is_file())?;
    Some(Chrome {
        program: program.into(),
        folder: folder.map(PathBuf::from),
    })
}

impl Browsers {
    /// Looks each time, as `chrome` does.
    pub fn find(config: &Config) -> Browsers {
        let obscura = config.obscura().map(|program| Obscura {
            worker: Some(program.with_file_name(OBSCURA_WORKER)).filter(|worker| worker.is_file()),
            program,
        });
        Browsers {
            obscura,
            chrome: chrome(),
            stealth: config.stealth,
        }
    }

    /// Whether there is one for pages.
    pub fn is_any(&self) -> bool {
        self.obscura.is_some() || self.chrome.is_some()
    }

    /// Those that open a page, as they are called in the sandbox: Obscura, and Chrome in its
    /// place or for a second try.
    fn for_page(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let own = |name: &str| Some(Path::new(OWN_PROGRAMS).join(name));
        match &self.obscura {
            // A second visit from the same address, by a browser that says what it is, would
            // give the first one away.
            Some(_) if self.stealth || self.chrome.is_none() => (own("obscura"), None),
            Some(_) => (own("obscura"), own("chrome")),
            // Also if there is none any more. Then it is an error that it does not start.
            None => (None, own("chrome")),
        }
    }

    /// Puts them into the sandbox. `run` is the folder for its files.
    fn mount(&self, arguments: &mut Arguments, run: &Path, proxy: bool) -> anyhow::Result<()> {
        let mut scripts = Vec::new();
        if let Some(chrome) = &self.chrome {
            scripts.push(("chrome", chrome.script(proxy)));
            if let Some(folder) = &chrome.folder {
                arguments.mount("--ro-bind", folder, folder);
            }
        }
        if let Some(obscura) = &self.obscura {
            scripts.push(("obscura", self.obscura_script(proxy)));
            let inside = Path::new(OBSCURA);
            arguments.mount("--ro-bind", &obscura.program, inside);
            if let Some(worker) = &obscura.worker {
                arguments.mount("--ro-bind", worker, &inside.with_file_name(OBSCURA_WORKER));
            }
        }
        for (name, script) in scripts {
            let path = run.join(name);
            write(&path, script)?;
            fs::set_permissions(&path, Permissions::from_mode(0o700))?;
            arguments.mount("--ro-bind", &path, &Path::new(OWN_PROGRAMS).join(name));
        }
        Ok(())
    }

    /// Starts Obscura. Options of the caller come last.
    fn obscura_script(&self, proxy: bool) -> String {
        let proxy = match proxy {
            true => format!(" --proxy http://{PROXY_ADDRESS}"),
            false => String::new(),
        };
        let stealth = if self.stealth { " --stealth" } else { "" };
        format!("#!/bin/sh\nexec {OBSCURA}{proxy}{stealth} \"$@\"\n")
    }
}

/// For the log.
impl fmt::Display for Browsers {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let missing = match self.stealth {
            true => ", stealth is set, but Obscura is not installed",
            false => "",
        };
        match (&self.obscura, &self.chrome) {
            (Some(obscura), _) => {
                let stealth = if self.stealth { "on" } else { "off" };
                let program = obscura.program.display();
                write!(f, "Obscura ({program}), stealth {stealth}")
            }
            (None, Some(chrome)) => {
                let program = chrome.program.display();
                write!(f, "{} ({program}){missing}", chrome.name())
            }
            (None, None) => write!(f, "none{missing}"),
        }
    }
}

impl Chrome {
    fn name(&self) -> &'static str {
        match self.program.ends_with("chrome") {
            true => "Chrome",
            false => "Chromium",
        }
    }

    /// Starts the browser without a window and without a sandbox of its own, which
    /// it cannot make in this one. Its settings are new each time, so that several
    /// can run at once. Options of the caller come last, and win.
    fn script(&self, proxy: bool) -> String {
        let proxy = match proxy {
            true => format!(" --proxy-server=http://{PROXY_ADDRESS}"),
            false => String::new(),
        };
        format!(
            "#!/bin/sh\n\
             exec {} --headless=new --no-sandbox --disable-gpu --disable-dev-shm-usage \
             --disable-background-networking{proxy} --user-data-dir=\"$(mktemp -d)\" \"$@\"\n",
            self.program.display()
        )
    }
}

/// Writes the files for a command to the folder of its run, and returns Bubblewrap
/// with its arguments, up to the first program inside and its first argument.
pub(super) fn set_up(
    run: &Path,
    home: &Path,
    self_bin: &Path,
    browsers: &Browsers,
    job: &Job,
) -> anyhow::Result<Vec<OsString>> {
    let proxy = job.gate.is_some();
    let channel = run.join(CHANNEL);
    // What to run is in a file, and not in the arguments, which everyone on this
    // computer can read.
    let program = match &job.program {
        Program::Shell(command) => {
            write(&channel.join(COMMAND), command)?;
            let bash = ["/usr/bin/bash", "--noprofile", "--norc"].map(str::to_owned);
            [&bash[..], &[format!("{CHANNEL_DIR}/{COMMAND}")]].concat()
        }
        Program::Page {
            url,
            start,
            browser,
        } => {
            let (obscura, chrome) = match browser {
                true => browsers.for_page(),
                false => (None, None),
            };
            let request = pages::Request {
                url: url.clone(),
                start: *start,
                obscura,
                chrome,
            };
            reader("page-read", &channel, PAGE, &request)?
        }
        Program::Document {
            format, converter, ..
        } => {
            let request = documents::Request {
                format: *format,
                converter: converter.program.clone(),
            };
            reader("document-read", &channel, DOCUMENT, &request)?
        }
    };
    let start = Start {
        mounts: mounts(job)?,
        program,
        work_dir: match job.folders.first() {
            Some(folder) => folder.path.clone(),
            None => HOME.into(),
        },
        proxy,
        file_limit: job.limits.file,
    };
    write(&channel.join(START), serde_json::to_string(&start)?)?;

    let mut arguments = Arguments(vec![system_program("bwrap").into()]);
    arguments.add(isolation());
    arguments.add(["--unshare-user", "--disable-userns", "--clearenv"]);
    arguments.add(["--hostname", HOSTNAME]);
    arguments.add(["--size", &TMP_BYTES.to_string(), "--tmpfs", "/tmp"]);
    for file in SYSTEM_FILES {
        arguments.add(["--ro-bind-try", file, file]);
    }
    if Path::new(PRIVATE_KEYS).is_dir() {
        arguments.add(["--tmpfs", PRIVATE_KEYS]);
    }
    let etc = run.join("etc");
    for (name, content) in own_files(job) {
        write(&etc.join(&name), content)?;
        arguments.mount("--ro-bind", &etc.join(&name), &Path::new("/etc").join(name));
    }
    let programs = Path::new(OWN_PROGRAMS);
    arguments.mount("--ro-bind", self_bin, &programs.join("ai-agent-manager"));
    // It has no use for one, and a document may take over what is there.
    if !matches!(job.program, Program::Document { .. }) {
        browsers.mount(&mut arguments, run, proxy)?;
    }
    arguments.mount("--ro-bind", &channel, Path::new(CHANNEL_DIR));

    if let Program::Document { format, .. } = &job.program {
        // From stdin, where the open file is. By a path, it could be another one by now.
        arguments.add(["--ro-bind-data", "0", &format.path()]);
    }

    match job.program {
        Program::Shell(_) => arguments.mount("--bind", home, Path::new(HOME)),
        // In memory, which counts for the limit. So nothing of it stays, and it cannot
        // fill the disk of the folder of this run, which is often small.
        Program::Page { .. } | Program::Document { .. } => {
            arguments.add(["--size", &TMP_BYTES.to_string(), "--tmpfs", HOME]);
        }
    }
    // In this order, each one comes on top of those before it.
    for mount in &start.mounts {
        let kind = if mount.read_only {
            "--ro-bind"
        } else {
            "--bind"
        };
        arguments.mount(kind, &mount.path, &mount.path);
    }

    if let Some(view) = &job.view {
        // The files themselves are in there. Only these mounts keep the command from
        // changing them.
        for section in [files::OWN, files::GENERAL] {
            let inside = Path::new(files::INSIDE).join(section);
            arguments.mount("--ro-bind", &view.join(section), &inside);
        }
    }

    for (name, value) in variables(job) {
        arguments.add(["--setenv", name, &value]);
    }
    let own_program = format!("{OWN_PROGRAMS}/ai-agent-manager");
    // To be followed by the number of the mark.
    arguments.add(["--chdir", "/", "--", &own_program, "sandbox-init", "run"]);
    Ok(arguments.0)
}

/// Writes what a program of the app is asked for to the channel folder, and returns how to
/// start it.
fn reader(
    name: &str,
    channel: &Path,
    file: &str,
    request: &impl Serialize,
) -> anyhow::Result<Vec<String>> {
    write(&channel.join(file), serde_json::to_string(request)?)?;
    Ok(vec![
        format!("{OWN_PROGRAMS}/ai-agent-manager"),
        name.to_owned(),
        format!("{CHANNEL_DIR}/{file}"),
    ])
}

/// The folders of the agent, each one before what lies in it. What is only to be read
/// is protected as a whole. In the others, the repositories are.
///
/// That alone would not keep an agent from moving the folder around a repository away,
/// and making another one in its place. So each folder on the way to one is mounted
/// too, on top of itself: what is mounted cannot be moved or removed.
fn mounts(job: &Job) -> anyhow::Result<Vec<Mount>> {
    let mut mounts = Vec::new();
    for folder in &job.folders {
        mounts.push(Mount {
            path: folder.path.clone(),
            device: folder.device,
            inode: folder.inode,
            read_only: !folder.change,
        });
        if !folder.change {
            continue;
        }
        let mut repos = Vec::new();
        // In the order of their paths, where a folder comes before what is in it.
        let mut on_the_way = BTreeMap::new();
        for repo in &folder.repos {
            let failed = || format!("cannot find {}", quoted(repo.path.display()));
            let way = repo.path.strip_prefix(&folder.path).with_context(failed)?;
            let mut path = folder.path.clone();
            let mut around = open(&path).with_context(failed)?;
            for name in way.parent().into_iter().flatten() {
                path.push(name);
                // From one to the next, so that no link can lead somewhere else.
                around = open(&contents(&around).join(name))
                    .with_context(|| format!("cannot open {}", quoted(path.display())))?;
                let there = around.metadata().with_context(failed)?;
                on_the_way.entry(path.clone()).or_insert(Mount {
                    path: path.clone(),
                    device: there.dev(),
                    inode: there.ino(),
                    read_only: false,
                });
            }
            let name = way.file_name().with_context(failed)?;
            let there = contents(&around).join(name).symlink_metadata();
            repos.push(Mount {
                path: repo.path.clone(),
                // Usually that of the folder, unless it is on a disk of its own.
                device: there.with_context(failed)?.dev(),
                inode: repo.inode,
                read_only: true,
            });
        }
        mounts.extend(on_the_way.into_values());
        mounts.extend(repos);
    }
    if let Program::Document { converter, .. } = &job.program
        && let Some(folder) = &converter.folder
    {
        let there = folder.symlink_metadata();
        let there = there.with_context(|| format!("cannot find {}", folder.display()))?;
        mounts.push(Mount {
            path: folder.clone(),
            device: there.dev(),
            inode: there.ino(),
            read_only: true,
        });
    }
    Ok(mounts)
}

/// Opens a folder only to find what is in it. A link is refused.
fn open(folder: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(folder)
}

/// Files of `/etc` with their content.
fn own_files(job: &Job) -> Vec<(String, String)> {
    // The account is the same inside as outside, so that files have the right owner.
    // SAFETY: only return numbers and cannot fail.
    let (user, group) = unsafe { (libc::geteuid(), libc::getegid()) };
    let mut files = vec![
        (
            "passwd".to_owned(),
            format!("agent:x:{user}:{group}:agent:{HOME}:/bin/bash\n"),
        ),
        ("group".to_owned(), format!("agent:x:{group}:\n")),
    ];
    let others = OWN_FILES.iter();
    files.extend(others.map(|(name, content)| (name.to_string(), content.to_string())));
    let mut ssh_config = SSH_CONFIG.to_owned();
    if let Some(agent) = &job.ssh {
        // For programs that do not pass on their variables. `IdentityAgent` would win over the
        // variable, so without the test, `ssh` would not ask an agent that a command starts.
        ssh_config += &format!(
            "Match exec \"test -z $SSH_AUTH_SOCK\"\n    IdentityAgent {CHANNEL_DIR}/{AGENT_SOCKET}\n"
        );
        let known_hosts = agent.known_hosts().to_owned();
        files.push(("ssh/ssh_known_hosts".to_owned(), known_hosts));
    }
    files.push(("ssh/ssh_config".to_owned(), ssh_config));
    files
}

/// All variables that a program has.
fn variables(job: &Job) -> Vec<(&'static str, String)> {
    let mut variables = vec![
        ("HOME", HOME.to_owned()),
        ("USER", "agent".to_owned()),
        ("PATH", PATH.to_owned()),
        ("LANG", "C.UTF-8".to_owned()),
        ("TERM", "dumb".to_owned()),
        // Both install to the home of the agent. Without the first one, pip refuses.
        ("PIP_BREAK_SYSTEM_PACKAGES", "1".to_owned()),
        ("NPM_CONFIG_PREFIX", format!("{HOME}/.local")),
    ];
    variables.extend(Zone::current().into_variable().map(|zone| ("TZ", zone)));
    if job.gate.is_some() {
        let address = format!("http://{PROXY_ADDRESS}");
        // Programs do not agree on the spelling.
        for name in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            variables.push((name, address.clone()));
        }
        // For servers that a command starts itself. A page that leads to this computer is
        // refused by the gate, which remembers it.
        if let Program::Shell(_) = job.program {
            for name in ["NO_PROXY", "no_proxy"] {
                variables.push((name, "localhost,127.0.0.1,::1".to_owned()));
            }
        }
        variables.push(("NODE_USE_ENV_PROXY", "1".to_owned()));
        // Otherwise each program of Node warns of that one, and the warning is in every
        // output. An agent that needs the warnings can unset this. An option for only this
        // warning would stop older versions of Node.
        variables.push(("NODE_NO_WARNINGS", "1".to_owned()));
    }
    if job.ssh.is_some() {
        variables.push(("SSH_AUTH_SOCK", format!("{CHANNEL_DIR}/{AGENT_SOCKET}")));
    }
    variables
}

/// Writes a file, and before it the folder that it is in.
fn write(path: &Path, content: impl AsRef<[u8]>) -> anyhow::Result<()> {
    let failed = || format!("cannot write {}", path.display());
    if let Some(folder) = path.parent() {
        let mut private = DirBuilder::new();
        let made = private.recursive(true).mode(0o700).create(folder);
        made.with_context(failed)?;
    }
    fs::write(path, content).with_context(failed)
}

struct Arguments(Vec<OsString>);

impl Arguments {
    fn add<'a>(
        &mut self,
        arguments: impl IntoIterator<Item = &'a (impl AsRef<str> + ?Sized + 'a)>,
    ) {
        let texts = arguments.into_iter();
        self.0
            .extend(texts.map(|text| OsString::from(text.as_ref())));
    }

    fn mount(&mut self, kind: &str, from: &Path, to: &Path) {
        self.0.extend([kind.into(), from.into(), to.into()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browsers(obscura: bool, chrome: bool, stealth: bool) -> Browsers {
        Browsers {
            obscura: obscura.then(|| Obscura {
                program: "/home/you/.local/bin/obscura".into(),
                worker: None,
            }),
            chrome: chrome.then(|| Chrome {
                program: "/opt/google/chrome/chrome".into(),
                folder: None,
            }),
            stealth,
        }
    }

    #[test]
    fn chrome_comes_after_obscura_except_with_stealth() {
        let obscura = || Some(PathBuf::from("/opt/agent/bin/obscura"));
        let chrome = || Some(PathBuf::from("/opt/agent/bin/chrome"));
        for (has_obscura, has_chrome, stealth, expected) in [
            (true, true, false, (obscura(), chrome())),
            (true, true, true, (obscura(), None)),
            (true, false, false, (obscura(), None)),
            (false, true, false, (None, chrome())),
            // Then stealth does nothing.
            (false, true, true, (None, chrome())),
            // It went away just now, and does not start.
            (false, false, false, (None, chrome())),
        ] {
            let browsers = browsers(has_obscura, has_chrome, stealth);
            assert_eq!(browsers.for_page(), expected);
            assert_eq!(browsers.is_any(), has_obscura || has_chrome);
        }
    }

    #[test]
    fn the_log_says_which_browser_there_is() {
        let obscura = "Obscura (/home/you/.local/bin/obscura), stealth";
        let chrome = "Chrome (/opt/google/chrome/chrome)";
        let missing = "stealth is set, but Obscura is not installed";
        for (browsers, expected) in [
            (browsers(true, true, false), format!("{obscura} off")),
            (browsers(true, false, true), format!("{obscura} on")),
            (browsers(false, true, false), chrome.to_owned()),
            (browsers(false, true, true), format!("{chrome}, {missing}")),
            (browsers(false, false, false), "none".to_owned()),
            (browsers(false, false, true), format!("none, {missing}")),
        ] {
            assert_eq!(browsers.to_string(), expected);
        }
        let chromium = Chrome {
            program: "/usr/lib/chromium/chromium".into(),
            folder: None,
        };
        assert_eq!(chromium.name(), "Chromium");
    }
}
