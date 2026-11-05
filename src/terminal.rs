//! Asks on the terminal for a secret that has to be one line.
//!
//! What follows the first line of a paste would otherwise wait in the terminal
//! for the next program. A shell would run it as a command.

use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;

/// How long the parts of a paste may be apart, in tenths of a second.
const PAUSE: libc::cc_t = 2;
/// If the last line has no end yet, Enter will probably follow. This many
/// pauses is how long to wait for it.
const PAUSES_BEFORE_ENTER: u32 = 15;

/// Asks without echo. `None` if more than one line came: all of it is then
/// gone from the terminal, and none of it was shown.
pub fn ask_for_one_line(question: &str) -> io::Result<Option<String>> {
    // Before the question, because the answer may come at once.
    let mut terminal = SilentTerminal::new()?;
    // This leaves the terminal as it finds it, so it stays silent.
    let answer = match rpassword::prompt_password(question) {
        // Ctrl+C. It ends the program as usual, but the terminal comes first.
        Err(error) if error.kind() == ErrorKind::Interrupted => {
            drop(terminal);
            // SAFETY: takes no pointers.
            unsafe { libc::raise(libc::SIGINT) };
            return Err(error);
        }
        answer => answer?,
    };
    let more = terminal.discard_rest()?;
    Ok((!more).then_some(answer))
}

/// The terminal without echo, and with every key readable at once: otherwise a
/// line without an end would not be seen. Dropping it restores the settings.
struct SilentTerminal {
    file: File,
    settings: libc::termios,
    on_interrupt: libc::sighandler_t,
}

impl SilentTerminal {
    fn new() -> io::Result<SilentTerminal> {
        let file = File::open("/dev/tty")?;
        // SAFETY: plain numbers, for which zeros are fine.
        let mut settings: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: the settings outlive the call.
        check(unsafe { libc::tcgetattr(file.as_raw_fd(), &mut settings) })?;

        let terminal = SilentTerminal {
            file,
            settings,
            // `rpassword` answers Ctrl+C with this signal. It would end the
            // program while the terminal is still silent.
            // SAFETY: ignoring a signal runs no code.
            on_interrupt: unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) },
        };
        settings.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG);
        // A read returns what there is, or nothing after a pause.
        settings.c_cc[libc::VMIN] = 0;
        settings.c_cc[libc::VTIME] = PAUSE;
        let number = terminal.file.as_raw_fd();
        // SAFETY: the settings outlive the call.
        check(unsafe { libc::tcsetattr(number, libc::TCSANOW, &settings) })?;
        Ok(terminal)
    }

    /// Reads until nothing more comes. Returns whether there was anything.
    fn discard_rest(&mut self) -> io::Result<bool> {
        let mut found = false;
        let mut pauses_left = 1;
        let mut buffer = [0; 1024];
        while pauses_left > 0 {
            let read = self.file.read(&mut buffer)?;
            match buffer[..read].last() {
                None => pauses_left -= 1,
                Some(last) => {
                    found = true;
                    let is_line_end = matches!(last, b'\n' | b'\r');
                    pauses_left = if is_line_end { 1 } else { PAUSES_BEFORE_ENTER };
                }
            }
        }
        Ok(found)
    }
}

impl Drop for SilentTerminal {
    fn drop(&mut self) {
        // Also discards what came since the last look.
        // SAFETY: the settings outlive the call, and the handler is the one that
        // was there before.
        unsafe {
            libc::tcsetattr(self.file.as_raw_fd(), libc::TCSAFLUSH, &self.settings);
            libc::signal(libc::SIGINT, self.on_interrupt);
        }
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
