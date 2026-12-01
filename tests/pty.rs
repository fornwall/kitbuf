//! Runs a window in a pseudo-terminal, with the test playing the terminal.
//!
//! The test runs itself again as a child process, with the pseudo-terminal as
//! its controlling terminal (`/dev/tty`), and the child opens the window. The
//! test answers the startup queries and frame acknowledgements like a terminal
//! with kitty graphics, checks that frames keep coming without any input, and
//! closes the window with ctrl+c.

#![cfg(unix)]

use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use kitbuf::Window;

/// This test's name, which the child process is told to run.
const TEST: &str = "window_runs_in_a_pseudo_terminal";
/// Set for the child process, which opens the window.
const CHILD_ENV: &str = "KITBUF_TEST_CHILD";
/// The request kitbuf sends after each frame.
const FRAME_END: &[u8] = b"\x1b[5n";
/// Requests the fake terminal answers, besides kitty graphics commands.
const REPLIES: [(&[u8], &[u8]); 7] = [
    // Kitty keyboard protocol flags.
    (b"\x1b[?u", b"\x1b[?0u"),
    // SGR-pixel mouse reporting and in-band resize reports: both supported.
    (b"\x1b[?1016$p", b"\x1b[?1016;2$y"),
    (b"\x1b[?2048$p", b"\x1b[?2048;2$y"),
    // Cell size: 20 pixels high and 10 wide.
    (b"\x1b[16t", b"\x1b[6;20;10t"),
    // Terminal name and version.
    (b"\x1b[>0q", b"\x1bP>|fake(1.0)\x1b\\"),
    // Device attributes.
    (b"\x1b[c", b"\x1b[?62;22c"),
    // Device status: the frame has been processed.
    (FRAME_END, b"\x1b[0n"),
];

#[test]
fn window_runs_in_a_pseudo_terminal() {
    if std::env::var_os(CHILD_ENV).is_some() {
        show_window();
        return;
    }
    let mut term = FakeTerminal::start();
    term.run_until(Duration::from_secs(10), |t| t.frames > 0);
    assert!(term.frames > 0, "no frame within 10 s:\n{}", term.tail());

    // At the default 60 fps, a second gives about 60 frames. They stop if
    // waiting for input blocks instead of timing out, as it does when `poll`
    // wrongly reports input.
    let before = term.frames;
    term.run_until(Duration::from_secs(1), |_| false);
    let frames = term.frames - before;
    assert!(
        frames >= 10,
        "only {frames} frames in a second without input:\n{}",
        term.tail()
    );

    // Ctrl+c in the kitty keyboard protocol.
    term.pty
        .write_all(b"\x1b[99;5u")
        .expect("ctrl+c is written");
    term.run_until(Duration::from_secs(10), |t| {
        matches!(t.child.try_wait(), Ok(Some(_)))
    });
    let status = term.child.try_wait().expect("the child can be waited for");
    let status =
        status.unwrap_or_else(|| panic!("no exit within 10 s of ctrl+c:\n{}", term.tail()));
    assert!(
        status.success(),
        "the child failed ({status}):\n{}",
        term.tail()
    );
    assert!(
        term.contains(b"a=d,d=I") && term.contains(b"\x1b[?1049l"),
        "the image was not deleted or the alternate screen not left:\n{}",
        term.tail()
    );
}

/// The child process: shows frames until closed.
fn show_window() {
    let mut window = Window::open().expect("the window opens");
    let mut frame = 0;
    while window.is_open() {
        window.events();
        // A pixel changes in each frame, which keeps the frames cheap to encode.
        let pixels = window.pixels();
        let i = frame % pixels.len();
        pixels[i] ^= 0xff_ffff;
        frame += 1;
        window.present().expect("the frame is presented");
    }
}

/// The terminal side of a pseudo-terminal, with the child process on the other side.
struct FakeTerminal {
    child: Child,
    pty: File,
    /// What the child writes, read by a thread.
    output: Receiver<Vec<u8>>,
    /// Everything the child wrote so far.
    written: Vec<u8>,
    /// How much of `written` has been answered.
    answered: usize,
    /// Frames the child sent.
    frames: usize,
}

impl FakeTerminal {
    fn start() -> Self {
        let mut size = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 800,
            ws_ypixel: 480,
        };
        let (mut pty, mut tty) = (0, 0);
        // SAFETY: the pointers are valid for the call, and the name and
        // terminal attributes may be null.
        let ret = unsafe {
            libc::openpty(
                &raw mut pty,
                &raw mut tty,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut size,
            )
        };
        assert_eq!(ret, 0, "openpty failed: {}", io::Error::last_os_error());
        // SAFETY: openpty opened it, and nothing else owns it.
        let pty = File::from(unsafe { OwnedFd::from_raw_fd(pty) });
        // SAFETY: as above.
        let tty = unsafe { OwnedFd::from_raw_fd(tty) };

        let tty_fd = tty.as_raw_fd();
        let controlling_terminal = move || {
            // SAFETY: `tty` stays open until the child has started.
            if unsafe { libc::login_tty(tty_fd) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        };
        let mut command = Command::new(std::env::current_exe().expect("the test has a path"));
        command
            .args([TEST, "--exact", "--nocapture"])
            .env(CHILD_ENV, "1")
            .env_remove("KITBUF_SNAPSHOT");
        // SAFETY: login_tty makes the pseudo-terminal the child's controlling
        // terminal and standard streams with system calls only (setsid, ioctl,
        // dup2 and close), which is fine between fork and exec.
        unsafe { command.pre_exec(controlling_terminal) };
        let child = command.spawn().expect("the child starts");
        // Closed here too, so that reads of `pty` fail once the child exits.
        drop(tty);

        let mut reader = pty.try_clone().expect("the pty can be cloned");
        let (sender, output) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = vec![0; 65536];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                if sender.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            pty,
            output,
            written: Vec::new(),
            answered: 0,
            frames: 0,
        }
    }

    /// Answers the child until `done` or the timeout, whichever comes first.
    fn run_until(&mut self, timeout: Duration, done: impl Fn(&mut Self) -> bool) {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match self
                .output
                .recv_timeout(left.min(Duration::from_millis(50)))
            {
                Ok(bytes) => {
                    self.written.extend_from_slice(&bytes);
                    self.answer();
                }
                Err(RecvTimeoutError::Timeout) => {}
                // The child has gone: give it a moment to finish exiting.
                Err(RecvTimeoutError::Disconnected) => thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// Answers the requests written since the last call.
    fn answer(&mut self) {
        while let Some(start) = self.written[self.answered..]
            .iter()
            .position(|&b| b == 0x1b)
        {
            let at = self.answered + start;
            match reply(&self.written[at..]) {
                Reply::Incomplete => {
                    self.answered = at;
                    return;
                }
                Reply::None => self.answered = at + 1,
                Reply::Answer(len, answer) => {
                    if &self.written[at..at + len] == FRAME_END {
                        self.frames += 1;
                    }
                    self.pty.write_all(&answer).expect("the answer is written");
                    self.answered = at + len;
                }
            }
        }
        self.answered = self.written.len();
    }

    fn contains(&self, bytes: &[u8]) -> bool {
        self.written.windows(bytes.len()).any(|w| w == bytes)
    }

    /// The end of what the child wrote, which includes any panic message.
    fn tail(&self) -> String {
        let start = self.written.len().saturating_sub(2000);
        String::from_utf8_lossy(&self.written[start..])
            .escape_debug()
            .to_string()
    }
}

impl Drop for FakeTerminal {
    /// Stops the child if a failed check left it running.
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

enum Reply {
    /// The start of what may be a request: more is needed.
    Incomplete,
    /// No request starts here.
    None,
    /// A request of this length, and its answer.
    Answer(usize, Vec<u8>),
}

/// The fake terminal's reply to the request at the start of `bytes`.
fn reply(bytes: &[u8]) -> Reply {
    // A kitty graphics command, which is answered unless it has an id and no `q`.
    if let Some(command) = bytes.strip_prefix(b"\x1b_G") {
        let Some(end) = command.iter().position(|&b| b == b';') else {
            return Reply::Incomplete;
        };
        let keys = String::from_utf8_lossy(&command[..end]);
        let quiet = keys.split(',').any(|kv| kv.starts_with("q="));
        return match keys.split(',').find_map(|kv| kv.strip_prefix("i=")) {
            Some(id) if !quiet => {
                let answer = format!("\x1b_Gi={id};OK\x1b\\").into_bytes();
                Reply::Answer(3 + end + 1, answer)
            }
            _ => Reply::None,
        };
    }
    if let Some((request, answer)) = REPLIES.iter().find(|(r, _)| bytes.starts_with(r)) {
        return Reply::Answer(request.len(), answer.to_vec());
    }
    let prefix = |request: &[u8]| request.starts_with(bytes);
    if prefix(b"\x1b_G") || REPLIES.iter().any(|(r, _)| prefix(r)) {
        Reply::Incomplete
    } else {
        Reply::None
    }
}
