//! Minimal unix terminal plumbing: raw mode, window size and polling.

use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read as _, Write as _};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn check(ret: libc::c_int) -> io::Result<()> {
    (ret >= 0).ok_or_else(io::Error::last_os_error)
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

/// Blocks all signals in the calling thread and the threads it starts.
///
/// The kernel may deliver a signal sent to the process to any thread that
/// does not block it. Blocking them in kitbuf's own threads leaves them to
/// the application's threads, where they can interrupt a wait for input.
pub(crate) fn block_signals() {
    let mut set = MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigfillset initializes the set.
    unsafe { libc::sigfillset(set.as_mut_ptr()) };
    // SAFETY: the set is initialized, and the old mask may be null.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), std::ptr::null_mut()) };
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
    /// Fits a terminal report to its whole-cell grid, using the last known
    /// cell size when the kernel only reports rows and columns.
    pub(crate) fn grid(mut self, (w, h): (u16, u16)) -> Option<Self> {
        if self.cols == 0 || self.rows == 0 {
            return None;
        }
        let extent = |pixels: u16, cells: u16, fallback| {
            let cell = if pixels == 0 {
                fallback
            } else {
                (pixels / cells).max(1)
            };
            cells.saturating_mul(cell)
        };
        self.width_px = extent(self.width_px, self.cols, w);
        self.height_px = extent(self.height_px, self.rows, h);
        (self.width_px > 0 && self.height_px > 0).then_some(self)
    }

    pub(crate) const fn cell_size(self) -> (u16, u16) {
        (self.width_px / self.cols, self.height_px / self.rows)
    }

    pub(crate) fn canvas_size(self, scale: u32) -> (usize, usize) {
        let scaled = |pixels: u16| (u32::from(pixels) / scale).max(1) as usize;
        (scaled(self.width_px), scaled(self.height_px))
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
            .custom_flags(libc::O_NONBLOCK)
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

    /// Reads one batch, returning zero on timeout. With a `wake`, the wait
    /// also ends when it is woken, which the flag returned tells. A signal
    /// interrupts the wait with [`io::ErrorKind::Interrupted`].
    pub(crate) fn read(
        &self,
        buf: &mut [u8],
        timeout: Duration,
        wake: Option<&Wake>,
    ) -> io::Result<(usize, bool)> {
        let wake_fd = wake.map(|wake| wake.read.as_raw_fd());
        let [ready, woken] = wait_fd(self.fd(), Interest::Read, wake_fd, timeout)?;
        let woken = woken && wake.is_some_and(Wake::clear);
        if !ready {
            return Ok((0, woken));
        }
        match (&self.file).read(buf) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Err(e) if retry_io(&e) => Ok((0, woken)),
            result => Ok((result?, woken)),
        }
    }

    pub(crate) fn write_until(&self, mut bytes: &[u8], deadline: Instant) -> io::Result<()> {
        while !bytes.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if !write_some(&self.file, &mut bytes)? {
                wait(&self.file, Interest::Write, left)?;
            }
        }
        Ok(())
    }

    fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}

fn retry_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

/// Advances the slice by one nonblocking write. False means to wait for room.
pub(crate) fn write_some(mut file: &File, bytes: &mut &[u8]) -> io::Result<bool> {
    match file.write(bytes) {
        Ok(0) => Err(io::ErrorKind::WriteZero.into()),
        Ok(n) => {
            *bytes = &bytes[n..];
            Ok(true)
        }
        Err(e) if retry_io(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Interest {
    Read,
    Write,
}

/// A signal wakes the caller so it can check its deadline again.
pub(crate) fn wait(file: &File, interest: Interest, timeout: Duration) -> io::Result<bool> {
    match wait_fd(file.as_raw_fd(), interest, None, timeout) {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(false),
        result => result.map(|[ready, _]| ready),
    }
}

/// Waits until `fd` is ready or, if given, `wake` is readable, and tells
/// which are. A signal interrupts the wait with [`io::ErrorKind::Interrupted`].
#[cfg(not(target_os = "macos"))]
fn wait_fd(
    fd: RawFd,
    interest: Interest,
    wake: Option<RawFd>,
    timeout: Duration,
) -> io::Result<[bool; 2]> {
    let events = match interest {
        Interest::Read => libc::POLLIN,
        Interest::Write => libc::POLLOUT,
    };
    // poll ignores negative file descriptors.
    let mut fds =
        [(fd, events), (wake.unwrap_or(-1), libc::POLLIN)].map(|(fd, events)| libc::pollfd {
            fd,
            events,
            revents: 0,
        });
    // Rounding down would busy-poll for the last fraction of every frame.
    let ms =
        libc::c_int::try_from(timeout.as_nanos().div_ceil(1_000_000)).unwrap_or(libc::c_int::MAX);
    // SAFETY: `fds` holds two valid pollfds.
    let ret = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
    check(ret)?;
    Ok(fds.map(|fd| fd.revents != 0))
}

/// Waits with `select`, as `poll` on macOS does not support devices such
/// as the terminal: it reports them as always readable.
#[cfg(target_os = "macos")]
fn wait_fd(
    fd: RawFd,
    interest: Interest,
    wake: Option<RawFd>,
    timeout: Duration,
) -> io::Result<[bool; 2]> {
    let max = wake.map_or(fd, |wake| wake.max(fd));
    if max as usize >= libc::FD_SETSIZE {
        return Err(io::Error::other(format!(
            "file descriptor {max} is too large for select"
        )));
    }
    // Read and write sets.
    // SAFETY: all zeros is a valid, empty fd_set.
    let mut sets: [libc::fd_set; 2] = unsafe { std::mem::zeroed() };
    let fds = [
        Some((fd, interest)),
        wake.map(|wake| (wake, Interest::Read)),
    ];
    for &(fd, interest) in fds.iter().flatten() {
        // SAFETY: `fd` is within the set, as checked above.
        unsafe { libc::FD_SET(fd, &raw mut sets[interest as usize]) };
    }
    // Long timeouts are invalid for select, and callers wait again anyway.
    let micros = timeout.min(Duration::from_hours(24)).as_micros();
    let mut tv = libc::timeval {
        tv_sec: (micros / 1_000_000) as libc::time_t,
        tv_usec: (micros % 1_000_000) as libc::suseconds_t,
    };
    let [read, write] = &mut sets;
    // SAFETY: the sets and the timeval are valid for the call.
    let ret = unsafe { libc::select(max + 1, read, write, std::ptr::null_mut(), &raw mut tv) };
    check(ret)?;
    Ok(fds.map(|fd| {
        fd.is_some_and(|(fd, interest)| {
            // SAFETY: `fd` is within the set, as checked above.
            ret > 0 && unsafe { libc::FD_ISSET(fd, &raw const sets[interest as usize]) }
        })
    }))
}

/// A pipe that ends waits for input when woken, from any thread or from a
/// signal handler.
#[derive(Debug)]
pub(crate) struct Wake {
    read: PipeReader,
    write: PipeWriter,
    /// Set by a wake until the pipe has been read, so that repeated wakes
    /// write one byte.
    woken: AtomicBool,
}

impl Wake {
    /// Makes a nonblocking pipe, closed on exec.
    pub(crate) fn new() -> io::Result<Self> {
        let (read, write) = io::pipe()?;
        for fd in [read.as_raw_fd(), write.as_raw_fd()] {
            let nonblocking: libc::c_int = 1;
            // SAFETY: FIONBIO reads one int, and the pipe is open.
            check(unsafe { libc::ioctl(fd, libc::FIONBIO, &raw const nonblocking) })?;
        }
        let woken = AtomicBool::new(false);
        Ok(Self { read, write, woken })
    }

    /// Ends the current or next wait. Async-signal-safe: it only swaps an
    /// atomic and writes to the pipe, which then holds a byte or so at most,
    /// so the write succeeds and leaves `errno` as it was.
    pub(crate) fn wake(&self) {
        if !self.woken.swap(true, Ordering::AcqRel) {
            // SAFETY: the buffer holds one byte, and the pipe is open.
            unsafe { libc::write(self.write.as_raw_fd(), b"w".as_ptr().cast(), 1) };
        }
    }

    /// Waits up to `timeout` to be woken, and tells whether it was. A signal
    /// interrupts the wait with [`io::ErrorKind::Interrupted`].
    pub(crate) fn wait(&self, timeout: Duration) -> io::Result<bool> {
        let [ready, _] = wait_fd(self.read.as_raw_fd(), Interest::Read, None, timeout)?;
        Ok(ready && self.clear())
    }

    /// Empties the pipe after a wait found it readable, and tells whether it
    /// was woken.
    fn clear(&self) -> bool {
        // Read before clearing the flag. A wake in between finds it still set
        // and writes nothing, and the swap below reports it. Clearing first
        // could leave the flag set by a wake whose byte the read takes, and
        // later wakes would never write again. The swap also acquires what
        // the wakes it reports released, such as messages sent before them.
        while let Ok(1..) = (&self.read).read(&mut [0; 8]) {}
        self.woken.swap(false, Ordering::AcqRel)
    }
}

impl Drop for Tty {
    /// Restores the original terminal mode, discarding unread input.
    fn drop(&mut self) {
        // TCSAFLUSH would first wait for output to drain on a stalled link.
        // SAFETY: the tty is open and `saved` holds its original termios.
        unsafe { libc::tcflush(self.fd(), libc::TCIFLUSH) };
        // SAFETY: `saved` holds the termios read in `open`.
        unsafe { libc::tcsetattr(self.fd(), libc::TCSANOW, &raw const self.saved) };
    }
}

impl std::fmt::Debug for Tty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tty")
            .field("fd", &self.fd())
            .finish_non_exhaustive()
    }
}
