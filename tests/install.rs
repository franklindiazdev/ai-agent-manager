use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use tempfile::TempDir;

const UNIT: &str = ".config/systemd/user/ai-agent-manager.service";
const COMMANDS: [&str; 3] = [
    "\n  systemctl --user daemon-reload\n",
    "\n  systemctl --user enable --now ai-agent-manager\n",
    "\n  loginctl enable-linger\n",
];

/// A home folder with some files, and next to it a folder with everything that
/// `install-service` could run by mistake.
struct Computer {
    tmp: TempDir,
}

impl Computer {
    fn new() -> Computer {
        let tmp = TempDir::new().unwrap();
        let computer = Computer { tmp };
        let agents = computer.home().join(".claude/agents");
        fs::create_dir_all(&agents).unwrap();
        fs::write(agents.join("helper.md"), "---\nname: helper\n---\n").unwrap();
        let bin = computer.path("bin");
        fs::create_dir(&bin).unwrap();
        for name in ["systemctl", "loginctl"] {
            let program = bin.join(name);
            fs::write(&program, "#!/bin/sh\n: >\"$0.was-run\"\n").unwrap();
            fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
        }
        computer
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn home(&self) -> PathBuf {
        self.path("home")
    }

    fn unit(&self) -> PathBuf {
        self.home().join(UNIT)
    }

    /// This program in a folder with this name.
    fn copy_program(&self, folder: &str) -> PathBuf {
        let program = self.path(folder).join("ai-agent-manager");
        fs::create_dir(self.path(folder)).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_ai-agent-manager"), &program).unwrap();
        program
    }

    fn install(&self, settings: &[(&str, &str)]) -> Output {
        self.install_with(env!("CARGO_BIN_EXE_ai-agent-manager").as_ref(), settings)
    }

    fn install_with(&self, program: &Path, settings: &[(&str, &str)]) -> Output {
        Command::new(program)
            .arg("install-service")
            .current_dir(self.tmp.path())
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", self.path("bin"))
            .envs(settings.iter().copied())
            .output()
            .unwrap()
    }

    /// Everything below the home folder and the folder with the programs.
    fn files(&self) -> BTreeMap<PathBuf, (u32, SystemTime, Vec<u8>)> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.home(), self.path("bin")];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let content = if metadata.is_dir() {
                    folders.push(path.clone());
                    Vec::new()
                } else {
                    fs::read(&path).unwrap()
                };
                let changed = metadata.modified().unwrap();
                found.insert(path, (metadata.mode(), changed, content));
            }
        }
        found
    }
}

fn stdout(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.is_empty(), "{stderr}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn refusal(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn install_service_writes_unit_and_changes_nothing_else() {
    let computer = Computer::new();
    let before = computer.files();

    let output = computer.install(&[]);

    let program = env!("CARGO_BIN_EXE_ai-agent-manager");
    let unit = format!(
        "\
[Unit]
Description=AI Agent Manager

[Service]
ExecStart=\"{program}\" serve
Restart=on-failure

[Install]
WantedBy=default.target
"
    );
    let mut after = computer.files();
    let (mode, _, content) = after.remove(&computer.unit()).expect("there is no unit");
    assert_eq!(String::from_utf8(content).unwrap(), unit);
    assert_eq!(mode & 0o777, 0o600);
    // The folders that lead to it are new too.
    for folder in Path::new(UNIT).ancestors().skip(1) {
        after.remove(&computer.home().join(folder));
    }
    assert_eq!(after, before);

    let shown = stdout(&output);
    assert!(shown.contains(computer.unit().to_str().unwrap()), "{shown}");
    for command in COMMANDS {
        assert!(shown.contains(command), "{command}{shown}");
    }
}

#[test]
fn the_unit_has_the_settings_of_the_app_and_nothing_else_from_the_environment() {
    let computer = Computer::new();

    let output = computer.install(&[
        ("AGENT_MANAGER_DATA_DIR", r#"/data/100% "mine"\new"#),
        // Relative to the current folder, which is another one for a service.
        ("AGENT_MANAGER_AGENTS_DIR", "my agents"),
        ("AGENT_MANAGER_PORT", "7500"),
        ("AGENT_MANAGER_ALLOWED_HOSTS", "one.example, two.example"),
        ("AGENT_MANAGER_CLAUDE_BIN", ""),
        ("AGENT_MANAGER_TOKEN", "secret-1"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "secret-2"),
        ("XDG_RUNTIME_DIR", "/run/user/7"),
    ]);

    stdout(&output);
    let unit = fs::read_to_string(computer.unit()).unwrap();
    let settings: Vec<&str> = unit
        .lines()
        .filter(|line| line.starts_with("Environment"))
        .collect();
    let agents = computer.path("my agents");
    assert_eq!(
        settings,
        [
            r#"Environment="AGENT_MANAGER_DATA_DIR=/data/100%% \"mine\"\\new""#,
            &format!(
                r#"Environment="AGENT_MANAGER_AGENTS_DIR={}""#,
                agents.display()
            ),
            r#"Environment="AGENT_MANAGER_PORT=7500""#,
            r#"Environment="AGENT_MANAGER_ALLOWED_HOSTS=one.example, two.example""#,
        ]
    );
    assert!(!unit.contains("secret") && !unit.contains("/run/user"));
}

#[test]
fn a_setting_that_does_not_work_is_refused_before_anything_is_written() {
    let computer = Computer::new();
    let before = computer.files();

    for (name, value) in [
        ("AGENT_MANAGER_PORT", "http"),
        ("AGENT_MANAGER_DATA_DIR", "/data\nExecStart=/bin/false"),
    ] {
        let error = refusal(&computer.install(&[(name, value)]));
        assert!(error.contains(name), "{error}");
    }

    assert_eq!(computer.files(), before);
}

#[test]
fn a_unit_that_is_there_is_never_changed() {
    let computer = Computer::new();
    stdout(&computer.install(&[]));
    let before = computer.files();

    let shown = stdout(&computer.install(&[]));
    assert!(shown.contains("is up to date"), "{shown}");
    assert!(shown.contains(COMMANDS[1]), "{shown}");
    assert_eq!(computer.files(), before);

    let error = refusal(&computer.install(&[("AGENT_MANAGER_PORT", "7500")]));
    assert!(error.contains(computer.unit().to_str().unwrap()), "{error}");
    assert!(error.contains("delete it"), "{error}");
    assert_eq!(computer.files(), before);
}

#[test]
fn only_a_build_for_tests_is_told_so() {
    let computer = Computer::new();
    let note = "debug build";
    let shown = stdout(&computer.install(&[]));
    assert!(shown.contains(note), "{shown}");
    fs::remove_file(computer.unit()).unwrap();

    let program = computer.copy_program("100% $HOME");
    let shown = stdout(&computer.install_with(&program, &[]));

    assert!(!shown.contains(note), "{shown}");
    let unit = fs::read_to_string(computer.unit()).unwrap();
    let start = format!(
        r#"ExecStart="{}/100%% $HOME/ai-agent-manager" serve"#,
        computer.tmp.path().display()
    );
    assert!(unit.lines().any(|line| line == start), "{unit}");
}

/// Systemd does not start such a program, even if the unit has it right.
#[test]
fn a_program_that_systemd_would_not_start_is_refused() {
    let computer = Computer::new();
    let before = computer.files();

    for folder in ["operator's", r#"my "tools""#, r"back\slash", "line\nbreak"] {
        let program = computer.copy_program(folder);
        let error = refusal(&computer.install_with(&program, &[]));
        assert!(error.contains("move the program"), "{error}");
    }

    assert_eq!(computer.files(), before);
}
