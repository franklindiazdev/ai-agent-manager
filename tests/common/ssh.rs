//! Keys for the tests of SSH.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use ai_agent_manager::ssh;
use ssh_key::{PrivateKey, PublicKey};
use tempfile::TempDir;

use super::PATIENCE;

/// A new key pair of `ssh-keygen`, such as `ed25519` or `ecdsa`. RSA has 2048 bits.
pub fn new_key(kind: &str) -> PrivateKey {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("key");
    let mut keygen = Command::new("ssh-keygen");
    keygen.args(["-q", "-N", "", "-t", kind, "-f"]).arg(&file);
    if kind == "rsa" {
        keygen.args(["-b", "2048"]);
    }
    assert!(keygen.status().unwrap().success(), "ssh-keygen {kind}");
    PrivateKey::from_openssh(fs::read_to_string(&file).unwrap()).unwrap()
}

/// A key as it is stored, whose parts for the TPM are only the bytes 1 and 2.
pub fn stored_key(public: &PublicKey) -> ssh::Key {
    ssh::Key {
        public: public.clone(),
        blobs: ssh::Blobs {
            public: vec![1],
            private: vec![2],
        },
    }
}

/// A TPM in software, with its state and its sockets in a temporary folder.
pub struct SwTpm {
    tmp: TempDir,
    device: PathBuf,
    process: Child,
}

impl SwTpm {
    pub fn start() -> SwTpm {
        let tmp = TempDir::new().unwrap();
        let mut tpm = SwTpm {
            device: tmp.path().join("data.sock"),
            process: SwTpm::spawn(tmp.path()),
            tmp,
        };
        tpm.wait_until_ready();
        tpm
    }

    /// Ends it and starts it again with the same state, like a restart of the computer.
    pub fn restart(&mut self) {
        self.stop().unwrap();
        self.process = SwTpm::spawn(self.tmp.path());
        self.wait_until_ready();
    }

    /// The socket for the commands to the TPM.
    pub fn device(&self) -> &Path {
        &self.device
    }

    /// The whole answer to a command.
    pub fn send(&self, command: &[u8]) -> Vec<u8> {
        let mut stream = UnixStream::connect(&self.device).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        stream.write_all(command).unwrap();
        let mut answer = vec![0; 10];
        stream.read_exact(&mut answer).unwrap();
        let size = u32::from_be_bytes(answer[2..6].try_into().unwrap());
        answer.resize(size as usize, 0);
        stream.read_exact(&mut answer[10..]).unwrap();
        answer
    }

    fn spawn(dir: &Path) -> Child {
        let option = |kind: &str, name: &str| format!("{kind}={}", dir.join(name).display());
        // What it says is only of use if it does not start.
        let log = File::create(dir.join("log")).unwrap();
        Command::new("swtpm")
            .args(["socket", "--tpm2", "--server"])
            .arg(option("type=unixio,path", "data.sock"))
            .arg("--ctrl")
            .arg(option("type=unixio,path", "control.sock"))
            .arg("--tpmstate")
            .arg(format!("dir={}", dir.display()))
            .args(["--flags", "not-need-init,startup-clear"])
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("swtpm does not start, is it installed?")
    }

    fn wait_until_ready(&mut self) {
        let start = Instant::now();
        while UnixStream::connect(&self.device).is_err() {
            let ended = self.process.try_wait().unwrap();
            if ended.is_some() || start.elapsed() > PATIENCE {
                let log = fs::read_to_string(self.tmp.path().join("log"));
                panic!("swtpm does not listen ({ended:?}): {log:?}");
            }
            sleep(Duration::from_millis(10));
        }
    }

    /// Ends it over its control socket. Its AppArmor profile can forbid that a test sends
    /// it a signal, and then it would stay until the computer is restarted.
    fn stop(&mut self) -> io::Result<()> {
        if self.process.try_wait()?.is_some() {
            return Ok(());
        }
        let mut control = UnixStream::connect(self.tmp.path().join("control.sock"))?;
        control.set_read_timeout(Some(PATIENCE))?;
        control.write_all(&[0, 0, 0, 3])?;
        let mut answer = [1; 4];
        control.read_exact(&mut answer)?;
        if answer != [0; 4] {
            return Err(io::Error::other(format!("swtpm answers {answer:?}")));
        }
        self.process.wait().map(drop)
    }
}

impl Drop for SwTpm {
    fn drop(&mut self) {
        // A second panic would end the whole test program, and leave the processes of the
        // other tests.
        if let Err(error) = self.stop() {
            eprintln!("swtpm {} could not be ended: {error}", self.process.id());
        }
    }
}

/// An SSH server without root on a port of this computer, where only the user of this test
/// can log in. All of its files are in a temporary folder.
///
/// It has an `sshd` for each connection, which ends with it. So none stays, also if the test
/// program is killed.
pub struct Sshd {
    tmp: TempDir,
    address: SocketAddr,
    connections: Connections,
}

/// Those that there were up to now, each with its `sshd`. None once the server has ended.
type Connections = Arc<Mutex<Option<Vec<(TcpStream, Child)>>>>;

impl Sshd {
    /// `authorized` are lines for `authorized_keys`. Every login runs `forced`, in the
    /// account of this test, and nothing else.
    pub fn start(authorized: &str, forced: &str) -> Sshd {
        let tmp = TempDir::new().unwrap();
        let file = |name: &str| tmp.path().join(name).display().to_string();
        let config = format!(
            "HostKey {}\n\
             AuthorizedKeysFile {}\n\
             PasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n\
             UsePAM no\n\
             StrictModes no\n\
             PermitUserRC no\n\
             PidFile none\n\
             ForceCommand {forced}\n",
            file("host_key"),
            file("authorized_keys"),
        );
        fs::write(file("sshd_config"), config).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let sshd = Sshd {
            address: listener.local_addr().unwrap(),
            connections: Arc::new(Mutex::new(Some(Vec::new()))),
            tmp,
        };
        sshd.authorize(authorized);
        sshd.new_host_key();
        let (dir, connections) = (sshd.tmp.path().to_owned(), sshd.connections.clone());
        thread::spawn(move || {
            for connection in listener.incoming() {
                let mut connections = connections.lock().unwrap();
                let Some(connections) = &mut *connections else {
                    return;
                };
                let connection = connection.unwrap();
                let process = Sshd::spawn(&dir, &connection);
                connections.push((connection, process));
            }
        });
        sshd
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Lets these keys in from now on, and no others.
    pub fn authorize(&self, lines: &str) {
        fs::write(self.tmp.path().join("authorized_keys"), lines).unwrap();
    }

    /// Gives it another host key, as if it was installed again.
    pub fn new_host_key(&self) {
        let file = self.tmp.path().join("host_key");
        let key = new_key("ed25519");
        key.write_openssh_file(file, Default::default()).unwrap();
    }

    /// The host key that it has now.
    pub fn host_key(&self) -> PublicKey {
        let key = PrivateKey::read_openssh_file(self.tmp.path().join("host_key"));
        key.unwrap().public_key().clone()
    }

    fn spawn(dir: &Path, connection: &TcpStream) -> Child {
        let mut options = File::options();
        let log = options.create(true).append(true).open(dir.join("log"));
        let connection = || OwnedFd::from(connection.try_clone().unwrap());
        // With `-e`, it does not write to the log of this computer.
        Command::new("/usr/sbin/sshd")
            .args(["-i", "-e", "-f"])
            .arg(dir.join("sshd_config"))
            .stdin(connection())
            .stdout(connection())
            .stderr(log.unwrap())
            .spawn()
            .expect("sshd does not start, is it installed?")
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let connections = connections.take().unwrap_or_default();
        for (connection, _) in &connections {
            // It has ended already if this fails.
            let _ = connection.shutdown(Shutdown::Both);
        }
        for (_, mut process) in connections {
            // Without its connection, it ends by itself.
            let _ = process.wait();
        }
        if thread::panicking() {
            let log = fs::read_to_string(self.tmp.path().join("log"));
            eprintln!("sshd on {}: {}", self.address, log.unwrap_or_default());
        }
    }
}
