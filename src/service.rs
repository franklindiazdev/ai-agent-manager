//! The systemd service of the operator. `install-service` only writes its unit.
//! The operator starts it, with the commands that are shown.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use ai_agent_manager::config::Config;
use anyhow::{Context, bail, ensure};

/// In the home folder.
const UNIT: &str = ".config/systemd/user/ai-agent-manager.service";
const NEXT_STEPS: &str = "
Start the service now, and each time you log in:
  systemctl --user daemon-reload
  systemctl --user enable --now ai-agent-manager

Start it with the computer, and keep it running while you are logged out:
  loginctl enable-linger";

pub fn install() -> anyhow::Result<()> {
    // Also finds a setting that would keep the service from starting.
    let config = Config::load()?;
    let program = &config.self_bin;
    let unit = unit(program, &Config::overrides()?)?;
    let home = env::var_os("HOME").context("HOME is not set")?;
    let path = PathBuf::from(home).join(UNIT);

    match fs::read(&path) {
        Ok(present) if present == unit.as_bytes() => {
            println!("{} is up to date.", path.display());
        }
        Ok(_) => bail!(
            "{} is there with other content, so it was not changed. If you do not need it any \
             more, delete it and run this command again.",
            path.display()
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            write_new(&path, &unit).with_context(|| format!("cannot write {}", path.display()))?;
            println!("Wrote {}", path.display());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", path.display()));
        }
    }
    if program.ancestors().any(|dir| dir.ends_with("target/debug")) {
        println!(
            "Note: the service runs a debug build, {}, which every build replaces.",
            program.display()
        );
    }
    println!("{NEXT_STEPS}");
    Ok(())
}

fn unit(program: &Path, settings: &[(&str, String)]) -> anyhow::Result<String> {
    let refused = |c: char| c.is_control() || ['"', '\'', '\\'].contains(&c);
    let path = program.to_str().filter(|path| !path.contains(refused));
    // Such a unit could be written, but systemd would not load it.
    let path = path.with_context(|| {
        format!(
            "systemd does not start {program:?}, because its path has a quote, a backslash or \
             another special character: move the program to another folder"
        )
    })?;
    let start = quoted(path)?;
    let mut environment = String::new();
    for (name, value) in settings {
        let setting = quoted(&format!("{name}={value}"));
        let setting = setting.with_context(|| format!("cannot use {name}"))?;
        environment += &format!("Environment={setting}\n");
    }
    Ok(format!(
        "\
[Unit]
Description=AI Agent Manager

[Service]
ExecStart={start} serve
{environment}Restart=on-failure

[Install]
WantedBy=default.target
"
    ))
}

/// One word of a unit file, which systemd reads as exactly this text.
fn quoted(text: &str) -> anyhow::Result<String> {
    ensure!(
        !text.contains(char::is_control),
        "it has a line break or a control character"
    );
    let text = text
        .replace('\\', r"\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    Ok(format!("\"{text}\""))
}

fn write_new(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(content.as_bytes())
}
