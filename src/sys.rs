//! Minimal unix terminal plumbing: raw mode, window size and polling.

use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, RawFd};
use std::time::Duration;

fn check(ret: libc::c_int) -> io::Result<()> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The number of online CPUs, at least one.
///
/// Cheaper than [`std::thread::available_parallelism`], which on Linux also
/// parses cgroup quotas: a few more encoding threads than CPUs do no harm.
pub(crate) fn cpus() -> usize {
    // SAFETY: sysconf only reads system information.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    usize::try_from(n).unwrap_or(1).max(1)
}

/// Terminal size as reported by the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TermSize {
    pub cols: u16,
    pub rows: u16,
    pub width_px: u16,
    pub height_px: u16,
}

impl TermSize {
    pub(crate) const fn is_empty(self) -> bool {
        self.cols == 0 || self.rows == 0 || self.width_px == 0 || self.height_px == 0
    }

    /// Whole terminal pixels per cell, excluding any padding around the grid.
    pub(crate) fn cell_size(self) -> (u16, u16) {
        (
            (self.width_px / self.cols).max(1),
            (self.height_px / self.rows).max(1),
        )
    }

    pub(crate) fn canvas_size(self, scale: u32) -> (usize, usize) {
        let (w, h) = self.cell_size();
        let scaled = |pixels: u16| (u32::from(pixels) / scale).max(1) as usize;
        (scaled(w * self.cols), scaled(h * self.rows))
    }
}

/// The controlling terminal, switched to raw mode for as long as this lives.
pub(crate) struct Tty {
    file: File,
    saved: libc::termios,
}

impl Tty {
    /// Opens `/dev/tty` and switches it to raw mode.
    pub(crate) fn open() -> io::Result<Self> {
        let file = File::options()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| io::Error::new(e.kind(), format!("kitbuf needs a terminal: {e}")))?;
        let fd = file.as_raw_fd();
        let mut saved = MaybeUninit::<libc::termios>::uninit();
        // SAFETY: tcgetattr fully initializes the termios on success.
        check(unsafe { libc::tcgetattr(fd, saved.as_mut_ptr()) })?;
        // SAFETY: initialized by the successful tcgetattr above.
        let saved = unsafe { saved.assume_init() };
        let mut raw = saved;
        // SAFETY: `raw` is a valid termios.
        unsafe { libc::cfmakeraw(&raw mut raw) };
        // SAFETY: `raw` is a valid termios.
        check(unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw const raw) })?;
        Ok(Self { file, saved })
    }

    pub(crate) const fn file(&self) -> &File {
        &self.file
    }

    pub(crate) fn size(&self) -> io::Result<TermSize> {
        let mut ws = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: TIOCGWINSZ writes a `struct winsize`.
        check(unsafe { libc::ioctl(self.fd(), libc::TIOCGWINSZ, &raw mut ws) })?;
        Ok(TermSize {
            cols: ws.ws_col,
            rows: ws.ws_row,
            width_px: ws.ws_xpixel,
            height_px: ws.ws_ypixel,
        })
    }

    /// Waits until input is available, returning false on timeout or a signal.
    pub(crate) fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        match self.wait(timeout) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
            result => result,
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn wait(&self, timeout: Duration) -> io::Result<bool> {
        let mut fds = libc::pollfd {
            fd: self.fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `fds` is a single valid pollfd.
        let ret = unsafe { libc::poll(&raw mut fds, 1, ms) };
        check(ret)?;
        Ok(ret > 0)
    }

    /// Waits with `select`, as `poll` on macOS does not support devices such
    /// as the terminal: it reports them as always readable.
    #[cfg(target_os = "macos")]
    fn wait(&self, timeout: Duration) -> io::Result<bool> {
        let fd = self.fd();
        if fd as usize >= libc::FD_SETSIZE {
            return Err(io::Error::other(format!(
                "the terminal's file descriptor ({fd}) is too large for select"
            )));
        }
        // SAFETY: all zeros is a valid, empty fd_set.
        let mut set: libc::fd_set = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is within the set, as checked above.
        unsafe { libc::FD_SET(fd, &raw mut set) };
        // Long timeouts are invalid for select, and callers wait again anyway.
        let micros = timeout.min(Duration::from_hours(24)).as_micros();
        let mut tv = libc::timeval {
            tv_sec: (micros / 1_000_000) as libc::time_t,
            tv_usec: (micros % 1_000_000) as libc::suseconds_t,
        };
        let null = std::ptr::null_mut();
        // SAFETY: the set and the timeval are valid for the call.
        let ret = unsafe { libc::select(fd + 1, &raw mut set, null, null, &raw mut tv) };
        check(ret)?;
        Ok(ret > 0)
    }

    fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

impl Drop for Tty {
    /// Restores the original terminal mode, discarding unread input.
    fn drop(&mut self) {
        // SAFETY: `saved` holds the termios read in `open`.
        unsafe { libc::tcsetattr(self.fd(), libc::TCSAFLUSH, &raw const self.saved) };
    }
}

impl std::fmt::Debug for Tty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tty")
            .field("fd", &self.fd())
            .finish_non_exhaustive()
    }
}
