use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

const DEFAULT_PORT: u16 = 7420;
/// With the resource manager of the kernel, so that other programs can use the TPM, too.
const DEFAULT_TPM: &str = "/dev/tpmrm0";
/// The names of all settings in the environment, and whether each is a path.
const SETTINGS: [(&str, bool); 8] = [
    ("AGENT_MANAGER_DATA_DIR", true),
    ("AGENT_MANAGER_AGENTS_DIR", true),
    ("AGENT_MANAGER_PORT", false),
    ("AGENT_MANAGER_ALLOWED_HOSTS", false),
    ("AGENT_MANAGER_CLAUDE_BIN", true),
    ("AGENT_MANAGER_TPM", true),
    ("AGENT_MANAGER_OBSCURA_BIN", true),
    ("AGENT_MANAGER_STEALTH", false),
];

#[derive(Clone)]
pub struct Config {
    /// The real path of the operator's home folder.
    pub home_dir: PathBuf,
    /// HOME as it was written, if that is another path, such as a link.
    pub home_link: Option<PathBuf>,
    /// The folders of the PATH. Not all of them have to exist. The app looks there only
    /// for Claude Code, but the operator starts programs from them by their name.
    pub path_dirs: Vec<PathBuf>,
    pub data_dir: PathBuf,
    pub agents_dir: PathBuf,
    /// Where the sockets of the agent tools are, one folder for each channel. Runs
    /// without an agent, such as drafts, have their folders here too.
    pub runtime_dir: PathBuf,
    pub port: u16,
    pub allowed_hosts: Vec<String>,
    pub claude_bin: PathBuf,
    /// This program, which also has parts that run in and next to a sandbox.
    pub self_bin: PathBuf,
    /// The TPM for the SSH keys of the agents: a device, or the socket of `swtpm`.
    pub tpm: PathBuf,
    /// Where the operator says that Obscura is. [`Config::obscura`] finds it.
    pub obscura_bin: Option<PathBuf>,
    /// Whether Obscura hides from sites that it is not a usual browser.
    pub stealth: bool,
}

impl Config {
    /// Reads the defaults and the `AGENT_MANAGER_*` environment overrides.
    pub fn load() -> anyhow::Result<Config> {
        Config::from_vars(|name| std::env::var_os(name))
    }

    /// The settings that are set now, for another start of this program. Their
    /// paths are absolute, because it may start in another folder.
    pub fn overrides() -> anyhow::Result<Vec<(&'static str, String)>> {
        let mut found = Vec::new();
        for (name, is_path) in SETTINGS {
            let Some(mut value) = std::env::var_os(name).filter(|value| !value.is_empty()) else {
                continue;
            };
            if is_path {
                value = std::path::absolute(value)?.into();
            }
            let value = value.into_string();
            let value = value.map_err(|_| anyhow::anyhow!("{name} is not valid UTF-8"))?;
            found.push((name, value));
        }
        Ok(found)
    }

    /// Holds the token or API key that Claude Code logs in with.
    pub fn claude_token_file(&self) -> PathBuf {
        self.data_dir.join("claude-token")
    }

    /// The real path of Obscura, if it is installed. Looks each time, because that may
    /// happen while the app runs.
    pub fn obscura(&self) -> Option<PathBuf> {
        let found = self
            .obscura_places()
            .into_iter()
            .find(|bin| is_program(bin));
        found?.canonicalize().ok()
    }

    /// Where Obscura is looked for, in this order. Each one may be a link, or not be there.
    pub fn obscura_places(&self) -> Vec<PathBuf> {
        if let Some(bin) = &self.obscura_bin {
            return vec![bin.clone()];
        }
        // As for Claude Code: a service often has a PATH without this folder.
        let own = self.home_dir.join(".local/bin");
        let dirs = self.path_dirs.iter().chain([&own]);
        dirs.map(|dir| dir.join("obscura")).collect()
    }

    /// What the app keeps for an agent: its home, and what Claude Code keeps for it.
    pub fn agent_dir(&self, agent_id: &str) -> PathBuf {
        self.data_dir.join("agents").join(agent_id)
    }

    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> anyhow::Result<Config> {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());
        let home = var("HOME").map(PathBuf::from).context("HOME is not set")?;
        let path = |name: &str, default: &str| match var(name) {
            Some(value) => PathBuf::from(value),
            None => home.join(default),
        };
        let text = |name: &str| {
            var(name)
                .map(|value| {
                    value
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("{name} is not valid UTF-8"))
                })
                .transpose()
        };

        let port = match text("AGENT_MANAGER_PORT")? {
            Some(port) => port
                .parse()
                .with_context(|| format!("AGENT_MANAGER_PORT is not a port number: {port}"))?,
            None => DEFAULT_PORT,
        };
        let allowed_hosts = text("AGENT_MANAGER_ALLOWED_HOSTS")?
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(String::from)
            .collect();
        let path_dirs: Vec<_> = var("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            // Where the others lead depends on the folder in which somebody is.
            .filter(|dir| dir.is_absolute())
            .collect();
        let claude_bin = match var("AGENT_MANAGER_CLAUDE_BIN") {
            Some(bin) => PathBuf::from(bin),
            None => match path_dirs
                .iter()
                .map(|dir| dir.join("claude"))
                .find(|bin| bin.is_file())
            {
                Some(bin) => bin,
                // A systemd user service often has a PATH without this folder.
                None => home.join(".local/bin/claude"),
            },
        };

        let stealth = match text("AGENT_MANAGER_STEALTH")?.as_deref() {
            Some("1") => true,
            Some("0") | None => false,
            Some(other) => bail!("AGENT_MANAGER_STEALTH is not 1 or 0: {other}"),
        };

        let data_dir = path("AGENT_MANAGER_DATA_DIR", ".local/share/agent-manager");
        // The XDG specification says to ignore a relative path.
        let runtime_dir = match var("XDG_RUNTIME_DIR").map(PathBuf::from) {
            Some(dir) if dir.is_absolute() => dir.join("agent-manager"),
            _ => data_dir.join("run"),
        };

        let agents_dir = path("AGENT_MANAGER_AGENTS_DIR", ".claude/agents");
        let home_dir = home.canonicalize().unwrap_or_else(|_| home.clone());

        Ok(Config {
            home_link: (home != home_dir).then_some(home),
            path_dirs,
            home_dir,
            data_dir,
            runtime_dir,
            agents_dir,
            port,
            allowed_hosts,
            claude_bin,
            self_bin: std::env::current_exe().context("cannot find the path of this program")?,
            tpm: var("AGENT_MANAGER_TPM").map_or_else(|| DEFAULT_TPM.into(), PathBuf::from),
            obscura_bin: var("AGENT_MANAGER_OBSCURA_BIN").map(PathBuf::from),
            stealth,
        })
    }
}

fn is_program(path: &Path) -> bool {
    let about = path.metadata();
    about.is_ok_and(|about| about.is_file() && about.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeSet;
    use std::fs::{self, Permissions};

    use super::*;

    fn load(vars: &[(&str, &str)]) -> anyhow::Result<Config> {
        Config::from_vars(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }

    #[test]
    fn defaults_live_under_home() {
        let config = load(&[("HOME", "/h")]).unwrap();

        assert_eq!(
            config.data_dir,
            PathBuf::from("/h/.local/share/agent-manager")
        );
        assert_eq!(config.agents_dir, PathBuf::from("/h/.claude/agents"));
        assert_eq!(config.home_dir, PathBuf::from("/h"));
        assert_eq!(config.home_link, None);
        assert_eq!(config.port, 7420);
        assert!(config.allowed_hosts.is_empty());
        assert_eq!(config.claude_bin, PathBuf::from("/h/.local/bin/claude"));
        assert_eq!(config.self_bin, std::env::current_exe().unwrap());
        assert_eq!(config.tpm, PathBuf::from("/dev/tpmrm0"));
        assert_eq!(config.obscura_bin, None);
        assert!(!config.stealth);
    }

    #[test]
    fn environment_overrides_the_defaults() {
        let config = load(&[
            ("HOME", "/h"),
            ("AGENT_MANAGER_DATA_DIR", "/d"),
            ("AGENT_MANAGER_AGENTS_DIR", "/a"),
            ("AGENT_MANAGER_PORT", "8000"),
            (
                "AGENT_MANAGER_ALLOWED_HOSTS",
                "one.example, two.example:8000,",
            ),
            ("AGENT_MANAGER_CLAUDE_BIN", "/c"),
            ("AGENT_MANAGER_TPM", "/t"),
            ("AGENT_MANAGER_OBSCURA_BIN", "/o"),
            ("AGENT_MANAGER_STEALTH", "1"),
        ])
        .unwrap();

        assert_eq!(config.data_dir, PathBuf::from("/d"));
        assert_eq!(config.agents_dir, PathBuf::from("/a"));
        assert_eq!(config.port, 8000);
        assert_eq!(config.allowed_hosts, ["one.example", "two.example:8000"]);
        assert_eq!(config.claude_bin, PathBuf::from("/c"));
        assert_eq!(config.tpm, PathBuf::from("/t"));
        assert_eq!(config.obscura_bin, Some(PathBuf::from("/o")));
        assert!(config.stealth);
    }

    #[test]
    fn the_list_of_settings_is_complete() {
        let read = RefCell::new(BTreeSet::new());
        let home = |name: &str| {
            read.borrow_mut().insert(name.to_owned());
            (name == "HOME").then(|| "/h".into())
        };
        Config::from_vars(home).unwrap();

        let mut read = read.into_inner();
        read.retain(|name| name.starts_with("AGENT_MANAGER_"));
        assert_eq!(read, SETTINGS.map(|(name, _)| name.to_owned()).into());
    }

    #[test]
    fn tool_sockets_go_in_the_runtime_folder_or_else_with_the_data() {
        let without = load(&[("HOME", "/h")]).unwrap();
        let with = load(&[("HOME", "/h"), ("XDG_RUNTIME_DIR", "/run/user/7")]).unwrap();
        let relative = load(&[("HOME", "/h"), ("XDG_RUNTIME_DIR", "run")]).unwrap();

        assert_eq!(with.runtime_dir, PathBuf::from("/run/user/7/agent-manager"));
        let fallback = PathBuf::from("/h/.local/share/agent-manager/run");
        assert_eq!(without.runtime_dir, fallback);
        assert_eq!(relative.runtime_dir, fallback);
    }

    #[test]
    fn a_home_folder_behind_a_link_is_known_by_both_paths() {
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().canonicalize().unwrap().join("real");
        let link = tmp.path().join("link");
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let config = load(&[("HOME", link.to_str().unwrap())]).unwrap();

        assert_eq!(config.home_dir, real);
        assert_eq!(config.home_link, Some(link));
    }

    #[test]
    fn the_folders_of_the_path_are_known() {
        let config = load(&[("HOME", "/h"), ("PATH", "/h/new:relative::/usr/bin")]).unwrap();

        let expected = ["/h/new", "/usr/bin"].map(PathBuf::from);
        assert_eq!(config.path_dirs, expected);
        assert!(load(&[("HOME", "/h")]).unwrap().path_dirs.is_empty());
    }

    #[test]
    fn obscura_is_found_as_soon_as_it_is_there() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let place = |name: &str, mode: u32| {
            let path = home.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            path
        };
        let text = |path: &Path| path.to_str().unwrap().to_owned();
        let bin = text(&home.join("bin"));
        let vars = [("HOME", &*text(&home)), ("PATH", &bin)];
        let config = load(&vars).unwrap();
        assert_eq!(config.obscura(), None);

        // Not a program.
        place("bin/obscura", 0o644);
        assert_eq!(config.obscura(), None);
        let own = place(".local/bin/obscura", 0o755);
        assert_eq!(config.obscura(), Some(own));
        // The PATH comes first.
        let in_path = place("bin/obscura", 0o755);
        assert_eq!(config.obscura(), Some(in_path));

        // What the operator says comes before both, also if nothing is there.
        let elsewhere = home.join("Downloads/obscura");
        let named = text(&elsewhere);
        let set = [&vars[..], &[("AGENT_MANAGER_OBSCURA_BIN", &named)]].concat();
        let config = load(&set).unwrap();
        assert_eq!(config.obscura(), None);
        place("Downloads/obscura", 0o755);
        assert_eq!(config.obscura(), Some(elsewhere));
    }

    #[test]
    fn stealth_is_only_on_if_somebody_says_so() {
        let stealth = |value: &str| {
            let config = load(&[("HOME", "/h"), ("AGENT_MANAGER_STEALTH", value)]);
            config.map(|config| config.stealth)
        };

        assert!(stealth("1").unwrap());
        assert!(!stealth("0").unwrap());
        assert!(!stealth("").unwrap());
        for wrong in ["true", "on", "2", " 1"] {
            assert!(stealth(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_port_that_is_not_a_number_is_refused() {
        assert!(load(&[("HOME", "/h"), ("AGENT_MANAGER_PORT", "http")]).is_err());
    }
}
