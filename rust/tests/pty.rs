//! Runs windows in a pseudo-terminal, with the test playing the terminal.
//!
//! Each test runs itself again as a child process, with the pseudo-terminal
//! as its controlling terminal (`/dev/tty`), and the child opens the window.
//! The test answers the startup queries and frame acknowledgements like a
//! terminal with kitty graphics, checks the frames that come, and closes the
//! window with ctrl+c.

#![cfg(unix)]

use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use kitbuf::{Event, Key, KeyEvent, KeyState, Mods, Waker, Window, WindowOptions};

/// Set for the child process, which opens the window.
const CHILD_ENV: &str = "KITBUF_TEST_CHILD";
/// The request kitbuf sends after each frame.
const FRAME_END: &[u8] = b"\x1b[5n";
/// A press of the A key in the kitty keyboard protocol.
const KEY_A: &[u8] = b"\x1b[97u";
/// Requests the fake terminal answers, besides kitty graphics commands.
type Replies = [(&'static [u8], &'static [u8]); 8];
const REPLIES: Replies = [
    // Kitty keyboard protocol flags.
    (b"\x1b[?u", b"\x1b[?0u"),
    (b"\x1b[?1016$p", b"\x1b[?1016;2$y"),
    // In-band resizes let an idle window sleep until input arrives.
    (b"\x1b[?2048$p", b"\x1b[?2048;2$y"),
    // Device attributes.
    (b"\x1b[c", b"\x1b[?62;22c"),
    // Device status: the frame has been processed.
    (FRAME_END, b"\x1b[0n"),
    // Modes that only tell how far the terminal is in a large frame.
    (b"\x1b[?1003$p", b"\x1b[?1003;1$y"),
    (b"\x1b[?1004$p", b"\x1b[?1004;1$y"),
    // A copy to the second frame of the canvas.
    (b"\x1b_Ga=c,i=1,r=1,c=2;", b"\x1b_Gi=1;OK\x1b\\"),
];

/// The start of the copy that scrolls by 8 rows.
const COPY: &[u8] = b"\x1b_Ga=c,i=1,r=2,c=1,X=0,Y=8,x=0,y=0,w=400,";

#[test]
fn animated_window_keeps_drawing() {
    if std::env::var_os(CHILD_ENV).is_some() {
        show_window(true);
        return;
    }
    let mut term = FakeTerminal::start("animated_window_keeps_drawing");

    // At the default 60 fps, a second gives about 60 frames. They stop if
    // waiting for input blocks instead of timing out, as it does when `poll`
    // wrongly reports input.
    let target = term.frames + 10;
    term.wait_for(Duration::from_secs(1), |t| t.frames >= target);
    term.close();
}

#[test]
fn legacy_keys_are_dropped_and_batched_input_dispatched_in_order() {
    if std::env::var_os(CHILD_ENV).is_some() {
        let mut window = Window::open(WindowOptions::default()).expect("open window");
        let (a, shift) = (Key::Char('a'), Key::Shift);
        // The second press of a, as from Ghostty on Linux, is a repeat. Shift is
        // held until both shift keys are up.
        for (key, state, down) in [
            (a, KeyState::Press, true),
            (a, KeyState::Repeat, true),
            (a, KeyState::Release, false),
            (shift, KeyState::Press, true),
            (shift, KeyState::Press, true),
            (shift, KeyState::Release, true),
            (shift, KeyState::Release, false),
        ] {
            assert!(
                matches!(next_input(&mut window), Some(Event::Key(k)) if (k.key, k.state) == (key, state)),
                "expected {state:?} of {key:?} after the keyboard flags"
            );
            assert_eq!(window.is_key_down(key), down, "key state at this event");
        }
        assert!(
            !window.is_key_down(Key::Right),
            "no release follows a legacy key"
        );
        // Text without a key, as from an input method.
        let key = Key::Char('é');
        let mods = Mods {
            shift: true,
            ..Mods::default()
        };
        let (state, text) = (KeyState::Press, Some("É".into()));
        assert_eq!(
            next_input(&mut window),
            Some(Event::Key(KeyEvent {
                key,
                mods,
                state,
                text
            }))
        );
        assert!(!window.is_key_down(key), "no release follows this either");
        window.dialog("Continue?");
        assert_eq!(next_input(&mut window), Some(Event::Dialog { ok: true }));
        for (width, height) in [(450, 322), (350, 322)] {
            assert_eq!(
                next_input(&mut window),
                Some(Event::Resize { width, height })
            );
            assert_eq!(window.size(), (width, height));
        }
        for position in [(0.0, 0.0, 0, 0), (-2.0, 325.0, 0, 27)] {
            let Some(Event::Mouse(mouse)) = next_input(&mut window) else {
                panic!("expected mouse event");
            };
            assert_eq!((mouse.x, mouse.y, mouse.col, mouse.row), position);
        }
        window.set_scale(4);
        assert_eq!(
            window.mouse_position(),
            Some((-1.0, 162.5)),
            "the pointer stays where it is on screen"
        );
        let (width, height) = (175, 161);
        assert_eq!(
            next_input(&mut window),
            Some(Event::Resize { width, height })
        );
        window.request_redraw();
        assert_eq!(
            window.next_event().expect("the terminal works"),
            Some(Event::Redraw)
        );
        window.present().expect("draw after answering dialog");
        while window.next_event().expect("the terminal works").is_some() {}
        return;
    }
    let mut replies = REPLIES;
    // Keys in the legacy encoding precede the reply to the keyboard flags
    // query, which the presses, their release, an 'É' without a key, a pasted
    // 'n' and 'y' share a read with. The following resizes omit pixel
    // dimensions for one axis, then both.
    replies[0].1 =
        b"n\x1b[C\x1b[?0u\x1b[97u\x1b[97u\x1b[97;1:3u\x1b[57441;2u\x1b[57447;2u\x1b[57441;2:3u\x1b[57447;1:3u\xc3\x89\x1b[200~n\x1b[201~\x1b[121u\x1b[48;28;90;644;0t\x1b[48;28;70;0;0t\x1b[<0;0;0M\x1b[<0;-4;650m";
    let mut term = FakeTerminal::start_with(
        "legacy_keys_are_dropped_and_batched_input_dispatched_in_order",
        replies,
    );
    assert!(term.wrote(0, b"\x1b[?2004h"), "ask to mark pasted text");
    term.close();
}

#[test]
fn idle_window_waits_for_input() {
    if std::env::var_os(CHILD_ENV).is_some() {
        show_window(false);
        return;
    }
    let mut replies = REPLIES;
    replies[1].1 = b""; // Mouse coordinates in cells.
    let mut term = FakeTerminal::start_with("idle_window_waits_for_input", replies);
    assert!(
        !term.wrote(0, b"\x1b[?1016h"),
        "keep the negotiated mouse format"
    );
    assert!(
        term.wrote(0, b"\x1b[0m\x1b[2J"),
        "clear without the background color a shell left"
    );

    // Without input, the first frame is the only one.
    term.run_for(Duration::from_secs(1));
    assert_eq!(term.frames, 1, "frames without input:\n{}", term.tail());

    // A key press asks for one more. The child checks that it used no CPU
    // time to speak of while it waited.
    let start = term.written.len();
    term.pty.write_all(KEY_A).expect("a key press is written");
    term.run_for(Duration::from_secs(1));
    assert_eq!(term.frames, 2, "frames after a key press:\n{}", term.tail());
    assert_eq!(
        str::from_utf8(&term.written[start..]),
        Ok("\x1b_Ga=f,i=1,r=1,x=0,y=0,q=2,f=24,s=1,v=1;AAAA\x1b\\\x1b[5n"),
        "one pixel turns black, without a synchronized update"
    );
    term.close();
}

#[test]
fn resizing_back_and_forth_clears_the_screen() {
    if std::env::var_os(CHILD_ENV).is_some() {
        let mut window = Window::open(WindowOptions::default()).expect("open window");
        window.text(0, 0, "old");
        window.present().expect("a frame with text");
        for width in [405, 400] {
            assert_eq!(
                next_input(&mut window),
                Some(Event::Resize { width, height: 240 })
            );
        }
        window.present().expect("a frame without text");
        while window.next_event().expect("the terminal works").is_some() {}
        return;
    }
    let mut term = FakeTerminal::start("resizing_back_and_forth_clears_the_screen");
    let start = term.written.len();
    term.pty
        .write_all(b"\x1b[48;24;81;480;810t\x1b[48;24;80;480;800t")
        .expect("resizes are written");
    term.wait_for(Duration::from_secs(1), |t| t.frames == 2);
    assert!(
        term.wrote(start, b"\x1b[2J"),
        "the old text stays:\n{}",
        term.tail()
    );
    term.close();
}

#[test]
fn overdue_frames_wait_for_terminal_progress() {
    if std::env::var_os(CHILD_ENV).is_some() {
        show_window(true);
        return;
    }
    let mut term = FakeTerminal::start("overdue_frames_wait_for_terminal_progress");
    term.ack_frames = false;
    let before = term.frames;
    let tag = term.next_probe();
    assert_eq!(term.frames - before, 2, "a timeout must not admit frames");

    // A delayed frame acknowledgement admits one frame. A reply to a probe
    // sent before that frame cannot acknowledge it.
    term.pty.write_all(b"\x1b[0n").expect("delayed status");
    term.wait_for(Duration::from_secs(1), |t| t.frames == before + 3);
    write!(term.pty, "\x1b_Gi={tag};OK\x1b\\").expect("late probe reply");
    let tag = term.next_probe();
    assert_eq!(term.frames, before + 3, "the stale reply admitted a frame");

    write!(term.pty, "\x1b_Gi={tag};OK\x1b\\").expect("current probe reply");
    term.wait_for(Duration::from_secs(1), |t| t.frames >= before + 5);
    assert_eq!(term.frames, before + 5, "lost acknowledgements recovered");
    term.close();
}

#[test]
fn quit_with_a_full_output_queue() {
    if std::env::var_os(CHILD_ENV).is_some() {
        let flags = || {
            let mut attrs = MaybeUninit::uninit();
            // SAFETY: tcgetattr initializes attrs on success. stdin is the tty.
            assert_eq!(unsafe { libc::tcgetattr(0, attrs.as_mut_ptr()) }, 0);
            // SAFETY: tcgetattr succeeded.
            let flags = unsafe { attrs.assume_init() }.c_lflag;
            // Darwin sets PENDIN when restoring canonical input with TCSANOW.
            #[cfg(target_os = "macos")]
            let flags = flags & !libc::PENDIN;
            flags
        };
        let saved = flags();
        let mut window = Window::open(WindowOptions {
            max_fps: 0,
            ..Default::default()
        })
        .expect("open window");
        window.present().expect("initial frame");
        fill_noise(&mut window);
        window.present().expect("noisy frame");
        window.present().expect("second outstanding frame");
        // Both credits are in use. An application quit key interrupts present.
        window.present().expect("out-of-turn frame");
        assert!(
            matches!(window.next_event().expect("the terminal works"), Some(Event::Key(k)) if k.key == Key::Char('q')),
            "quit was dispatched"
        );
        drop(window);
        assert_eq!(flags(), saved, "restored local tty modes");
        // This child owns the tty session. On macOS the kernel drains its
        // output on process exit, even after kitbuf has finished closing.
        // SAFETY: stdin is the test tty and kitbuf has released it.
        assert_eq!(unsafe { libc::tcflush(0, libc::TCOFLUSH) }, 0);
        // Exit without adding test-runner output to the tty.
        std::process::exit(0);
    }
    let mut term = FakeTerminal::start("quit_with_a_full_output_queue");
    let start = term.written.len();
    term.wait_for(Duration::from_secs(5), |t| t.wrote(start, b"\x1b_Ga=f,q=2"));
    // Stop reading in the middle of the upload, including during teardown.
    term.pty.write_all(b"\x1b").expect("start of quit key");
    thread::sleep(Duration::from_millis(100));
    term.pty.write_all(b"[113u").expect("rest of quit key");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = term.child.try_wait().expect("child status") {
            assert!(status.success(), "exit from a stalled frame: {status}");
            break;
        }
        assert!(Instant::now() < deadline, "quit waited for output to drain");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The next event other than a redraw, which can come between inputs that
/// reads split up.
fn next_input(window: &mut Window) -> Option<Event> {
    loop {
        match window.next_event().expect("the terminal works") {
            Some(Event::Redraw) => {}
            event => return event,
        }
    }
}

/// A frame larger than both a kernel tty queue and the library's upload bursts.
fn fill_noise(window: &mut Window) {
    let mut noise = 1u32;
    for p in window.pixels() {
        noise ^= noise << 13;
        noise ^= noise >> 17;
        noise ^= noise << 5;
        *p = noise & 0xff_ffff;
    }
}

#[test]
fn large_upload_waits_for_the_remote_terminal() {
    if std::env::var_os(CHILD_ENV).is_some() {
        let mut window = Window::open(WindowOptions::default()).expect("open window");
        while let Some(event) = window.next_event().expect("the terminal works") {
            match event {
                Event::Redraw => window.present().expect("present frame"),
                Event::Key(_) => {
                    fill_noise(&mut window);
                    window.request_redraw();
                }
                _ => {}
            }
        }
        return;
    }
    let mut term = FakeTerminal::start("large_upload_waits_for_the_remote_terminal");
    let start = term.written.len();
    term.held_modes = Some(Vec::new());
    term.pty.write_all(KEY_A).expect("request a large frame");
    // Simulate ssh accepting all writes locally while the remote terminal stalls.
    term.wait_for(Duration::from_secs(5), |t| {
        t.held_modes.as_ref().is_some_and(|held| held.len() >= 3)
    });
    let held = term.held_modes.as_ref().expect("holding mode replies");
    assert_ne!(held[0], held[1], "each burst is checked as it is sent");
    assert_eq!(held[0], held[2], "the retry checks the first burst");
    let reply = held[0];
    let sent = term.written.len() - start;
    assert!(
        (128 * 1024..144 * 1024).contains(&sent),
        "sent {sent} bytes without a reply"
    );
    assert_eq!(term.frames, 1, "the large frame is still in progress");

    term.pty.write_all(reply).expect("acknowledge a burst");
    term.wait_for(Duration::from_secs(2), |t| {
        t.written.len() - start >= sent + 64 * 1024
    });
    term.pty.write_all(reply).expect("duplicate reply");
    term.run_for(Duration::from_millis(100));
    let resumed = term.written.len() - start - sent;
    assert!(
        (64 * 1024..72 * 1024).contains(&resumed),
        "sent {resumed} more bytes after one acknowledgement"
    );
    let stopping = term.written.len();
    term.close();
    assert_eq!(term.frames, 1, "quit discarded the rest of the upload");
    assert!(
        term.wrote(stopping, b"\x1b[?2026l"),
        "quit ended the interrupted synchronized update"
    );
}

#[test]
fn moved_content_is_copied_if_the_terminal_confirms() {
    if std::env::var_os(CHILD_ENV).is_some() {
        scroll_noise();
        return;
    }
    // A terminal can lack the memory for a second frame.
    let refusal: &[u8] = b"\x1b_Gi=1;ENOSPC:full\x1b\\";
    for (reply, copied) in [(REPLIES[7].1, true), (refusal, false)] {
        let mut replies = REPLIES;
        replies[7].1 = reply;
        let mut term =
            FakeTerminal::start_with("moved_content_is_copied_if_the_terminal_confirms", replies);
        for frame in 2..=3 {
            term.pty.write_all(KEY_A).expect("a key press is written");
            term.wait_for(Duration::from_secs(5), |t| t.frames == frame);
        }
        assert!(term.wrote(0, REPLIES[7].0), "the first move asks");
        assert_eq!(term.wrote(0, COPY), copied, "copied after the reply");
        term.close();
    }
}

#[test]
fn late_reply_about_copies_is_for_the_old_canvas() {
    if std::env::var_os(CHILD_ENV).is_some() {
        scroll_noise();
        return;
    }
    let mut replies = REPLIES;
    let ok = std::mem::take(&mut replies[7].1);
    let mut term =
        FakeTerminal::start_with("late_reply_about_copies_is_for_the_old_canvas", replies);
    term.ack_frames = false;
    let ack = b"\x1b[0n";
    // The first move asks. The reply to it only comes once a new canvas is
    // placed, and the next move asks again. The last reply is for that.
    for (frame, input, copied) in [
        (2, KEY_A.to_vec(), false),
        (3, b"\x1b[48;24;80;460;800t".to_vec(), false),
        (4, [ok, ack, KEY_A].concat(), false),
        (5, [ack, KEY_A].concat(), false),
        (6, [ok, ack, KEY_A].concat(), true),
    ] {
        term.pty.write_all(&input).expect("input is written");
        term.wait_for(Duration::from_secs(5), |t| t.frames == frame);
        assert_eq!(term.wrote(0, COPY), copied, "copied in frame {frame}");
    }
    term.close();
}

/// Shows noise that scrolls by 8 rows at each input, and anew at a new size.
fn scroll_noise() {
    let mut window = Window::open(WindowOptions::default()).expect("open window");
    fill_noise(&mut window);
    loop {
        window.present().expect("the frame is presented");
        match next_input(&mut window) {
            None => return,
            Some(Event::Resize { .. }) => fill_noise(&mut window),
            Some(_) => {
                let (width, _) = window.size();
                window.pixels().rotate_left(8 * width);
            }
        }
    }
}

#[test]
fn signals_end_only_the_waits_of_try_methods() {
    if std::env::var_os(CHILD_ENV).is_some() {
        handle_signals();
        return;
    }
    let mut term = FakeTerminal::start("signals_end_only_the_waits_of_try_methods");
    let start = term.written.len();
    let pid = term.child.id() as libc::pid_t;
    let signal = || {
        // SAFETY: kill only sends a signal, to a child not yet reaped.
        let ret = unsafe { libc::kill(pid, libc::SIGUSR1) };
        assert_eq!(ret, 0, "kill failed: {}", io::Error::last_os_error());
    };
    // Signal the child until its second frame, which waits for the frame
    // rate limit of one per second.
    term.wait_for(Duration::from_secs(5), |t| {
        signal();
        t.frames == 2
    });
    assert!(
        term.wrote(start, b"resumed"),
        "the interrupted frame lost its text:\n{}",
        term.tail()
    );

    // The child now waits for input with `next_event`.
    let until = Instant::now() + Duration::from_millis(100);
    term.wait_for(Duration::from_secs(1), |_| {
        signal();
        Instant::now() >= until
    });
    term.pty.write_all(KEY_A).expect("a key press is written");
    term.close();
}

/// The child process: signals end the waits of `try_next_event` and
/// `try_present`, but not those of `next_event` and `present`.
fn handle_signals() {
    const extern "C" fn ignore(_: libc::c_int) {}
    // SAFETY: all zeros is a valid sigaction: no flags (no SA_RESTART) and
    // an empty mask.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = ignore as *const () as libc::sighandler_t;
    // SAFETY: the action is valid, and the old action may be null.
    let ret = unsafe { libc::sigaction(libc::SIGUSR1, &raw const action, std::ptr::null_mut()) };
    assert_eq!(ret, 0, "sigaction failed: {}", io::Error::last_os_error());
    // The test runs on a thread of its own. The signals reach it, as the
    // window's threads block them.
    mask_sigusr1(libc::SIG_UNBLOCK).expect("SIGUSR1 is unblocked");

    let mut window = Window::open(WindowOptions {
        max_fps: 1,
        ..Default::default()
    })
    .expect("open window");
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Redraw),
        "the first frame"
    );
    window.present().expect("the first frame is presented");
    let kind = window.try_next_event().err().map(|e| e.kind());
    assert_eq!(kind, Some(io::ErrorKind::Interrupted), "waiting for input");
    window.text(0, 0, "resumed");
    let kind = window.try_present(true).err().map(|e| e.kind());
    assert_eq!(kind, Some(io::ErrorKind::Interrupted), "waiting to present");
    window
        .present()
        .expect("the interrupted frame is presented");
    assert!(
        matches!(window.next_event().expect("the terminal works"), Some(Event::Key(k)) if k.key == Key::Char('a')),
        "a signal ended the wait for input"
    );
    while window.next_event().expect("the terminal works").is_some() {}
}

/// Changes the calling thread's mask for SIGUSR1, which the tests send to
/// child processes.
fn mask_sigusr1(how: libc::c_int) -> io::Result<()> {
    let mut set = MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes the set.
    unsafe { libc::sigemptyset(set.as_mut_ptr()) };
    // SAFETY: the set is initialized.
    unsafe { libc::sigaddset(set.as_mut_ptr(), libc::SIGUSR1) };
    // SAFETY: the set is initialized, and the old mask may be null.
    match unsafe { libc::pthread_sigmask(how, set.as_ptr(), std::ptr::null_mut()) } {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

#[test]
fn wakes_come_from_other_threads() {
    if std::env::var_os(CHILD_ENV).is_some() {
        wake_from_threads();
        return;
    }
    let mut term = FakeTerminal::start("wakes_come_from_other_threads");
    term.wait_for(Duration::from_secs(10), |t| t.wrote(0, b"all-woken"));
    // The child checks that it used no CPU time to speak of while it waited.
    term.run_for(Duration::from_millis(300));
    term.pty.write_all(KEY_A).expect("a key press is written");
    term.wait_for(Duration::from_secs(5), |t| {
        t.wrote(0, b"woken-while-drawing")
    });
    term.close();
}

/// The child process: wakes from other threads end waits for input with
/// `Event::Wake`, which coalesce and are never lost.
fn wake_from_threads() {
    let mut window = Window::open(WindowOptions::default()).expect("open window");
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Redraw),
        "the first frame"
    );
    window.present().expect("the first frame is presented");

    let waker = window.waker();
    let start = Instant::now();
    let delay = Duration::from_millis(100);
    let thread = wake_after(waker.clone(), delay);
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Wake),
        "woken while idle"
    );
    assert!(start.elapsed() >= delay, "the wait ended before the wake");
    thread.join().expect("the waking thread ends");

    // Each thread sends messages, waking the window after each. A lost wake
    // leaves messages behind and the window waiting until the test times out.
    let (sender, receiver) = mpsc::channel();
    let wake_with_messages = |messages: usize| {
        let (sender, waker) = (sender.clone(), waker.clone());
        thread::spawn(move || {
            for i in 0..messages {
                sender.send(i).expect("the window receives");
                waker.wake();
                if i % 50 == 0 {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        })
    };
    let threads: Vec<_> = (0..4).map(|_| wake_with_messages(250)).collect();
    let mut messages = 0;
    while messages < 1000 {
        assert_eq!(
            window.next_event().expect("the terminal works"),
            Some(Event::Wake),
            "woken with messages"
        );
        messages += receiver.try_iter().count();
    }
    for thread in threads {
        thread.join().expect("the waking thread ends");
    }

    // Wakes that come before the window waits arrive as one.
    let threads: Vec<_> = (0..4).map(|_| wake_with_messages(100)).collect();
    for thread in threads {
        thread.join().expect("the waking thread ends");
    }
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Wake),
        "one wake for many"
    );
    window.request_redraw();
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Redraw),
        "no second wake"
    );
    window.text(0, 0, "all-woken");
    window.present().expect("the frame is presented");

    let idle_since = cpu_time();
    assert!(
        matches!(window.next_event().expect("the terminal works"), Some(Event::Key(k)) if k.key == Key::Char('a')),
        "the key press ends the wait"
    );
    let cpu = cpu_time().saturating_sub(idle_since);
    assert!(
        cpu < Duration::from_millis(100),
        "{cpu:?} of CPU time used while waiting for input"
    );

    // Wakes also come while animating.
    window.request_redraw();
    let thread = wake_after(waker, delay);
    loop {
        match window.next_event().expect("the terminal works") {
            Some(Event::Redraw) => {
                window.present().expect("the frame is presented");
                window.request_redraw();
            }
            Some(Event::Wake) => break,
            event => panic!("expected a frame or a wake, got {event:?}"),
        }
    }
    thread.join().expect("the waking thread ends");
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Redraw),
        "drawing goes on"
    );
    window.text(0, 1, "woken-while-drawing");
    window.present().expect("the frame is presented");
    while window.next_event().expect("the terminal works").is_some() {}
}

#[test]
fn wakes_get_through_to_a_stalled_terminal() {
    if std::env::var_os(CHILD_ENV).is_some() {
        wake_stalled();
        return;
    }
    let mut replies = REPLIES;
    replies[4].1 = KEY_A; // Answer frames, but do not acknowledge them.
    let mut term = FakeTerminal::start_with("wakes_get_through_to_a_stalled_terminal", replies);
    // The child closes the window itself.
    term.wait_exit(0);
    assert_eq!(term.frames, 2, "frames sent:\n{}", term.tail());
    assert!(
        !term.wrote(0, b"skipped-frame"),
        "a wake did not skip the frame"
    );
}

/// The child process: wakes are not held back by a terminal that has no room
/// for more frames, and skip a frame that waits for room.
fn wake_stalled() {
    let mut window = Window::open(WindowOptions::default()).expect("open window");
    // Go on once the terminal has both frames, as closing drops unsent ones.
    let (mut frames, mut answers) = (0, 0);
    while frames < 2 || answers < 2 {
        match window.next_event().expect("the terminal works") {
            Some(Event::Redraw) => {
                window.present().expect("the frame is presented");
                window.request_redraw();
                frames += 1;
            }
            Some(Event::Key(_)) => answers += 1,
            other => panic!("unexpected {other:?}"),
        }
    }

    // The redraw waits for room, which never comes.
    let waker = window.waker();
    let start = Instant::now();
    let delay = Duration::from_millis(100);
    let thread = wake_after(waker.clone(), delay);
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Wake),
        "woken without room"
    );
    assert!(start.elapsed() >= delay, "the wait ended before the wake");
    thread.join().expect("the waking thread ends");

    waker.wake();
    window.text(0, 0, "skipped-frame");
    window.present().expect("the wake skips the frame");
    assert_eq!(
        window.next_event().expect("the terminal works"),
        Some(Event::Wake),
        "the wake comes after"
    );
    drop(window);
    // Harmless once the window is gone.
    waker.wake();
}

#[test]
fn input_that_arrives_with_a_wake_comes_after_it() {
    if std::env::var_os(CHILD_ENV).is_some() {
        let mut window = Window::open(WindowOptions::default()).expect("open window");
        assert!(
            matches!(next_input(&mut window), Some(Event::Key(_))),
            "expected the first key"
        );
        window.present().expect("the frame is presented");
        // The key sent with the frame's acknowledgement is there by the wake.
        thread::sleep(Duration::from_millis(100));
        window.waker().wake();
        assert_eq!(next_input(&mut window), Some(Event::Wake));
        window.dialog("Continue?");
        assert_eq!(
            next_input(&mut window),
            Some(Event::Dialog { ok: true }),
            "the dialog opened on the wake takes the key"
        );
        while next_input(&mut window).is_some() {}
        return;
    }
    let mut replies = REPLIES;
    replies[0].1 = b"\x1b[?0u\x1b[97u";
    replies[4].1 = b"\x1b[0n\x1b[121u"; // The 'y' key.
    let mut term =
        FakeTerminal::start_with("input_that_arrives_with_a_wake_comes_after_it", replies);
    term.close();
}

#[test]
fn dialog_redraws_only_if_it_changes() {
    if std::env::var_os(CHILD_ENV).is_some() {
        let mut window = Window::open(WindowOptions::default()).expect("open window");
        window.dialog("Continue?");
        // The mouse moves outside the buttons before a key closes the dialog.
        for expected in [Event::Redraw, Event::Dialog { ok: true }, Event::Redraw] {
            let event = window.next_event().expect("the terminal works");
            assert_eq!(event, Some(expected));
            if event == Some(Event::Redraw) {
                window.present().expect("the frame is presented");
            }
        }
        while next_input(&mut window).is_some() {}
        return;
    }
    let mut term = FakeTerminal::start("dialog_redraws_only_if_it_changes");
    term.pty
        .write_all(b"\x1b[<35;1;1M")
        .expect("a mouse move is written");
    term.run_for(Duration::from_millis(200));
    term.pty
        .write_all(b"\x1b[121u")
        .expect("a key press is written");
    term.wait_for(Duration::from_secs(5), |t| t.frames == 2);
    term.close();
}

/// Wakes the window from a new thread after `delay`.
fn wake_after(waker: Waker, delay: Duration) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        thread::sleep(delay);
        waker.wake();
    })
}

/// The child process: shows frames until closed, asking for the next one
/// right away when animating, and otherwise on each key press.
fn show_window(animate: bool) {
    let mut window = Window::open(WindowOptions::default()).expect("the window opens");
    let mut idle_since = None;
    while let Some(event) = window.next_event().expect("the terminal works") {
        match event {
            Event::Redraw => {
                window.pixels()[0] ^= 0xff_ffff;
                let pixel = window.pixels()[0];
                window.present().expect("the frame is presented");
                assert_eq!(window.pixels()[0], pixel, "the canvas is kept");
                if animate {
                    window.request_redraw();
                } else {
                    idle_since = Some(cpu_time());
                }
            }
            Event::Key(_) => {
                if let Some(since) = idle_since {
                    let cpu = cpu_time().saturating_sub(since);
                    assert!(
                        cpu < Duration::from_millis(100),
                        "{cpu:?} of CPU time used while waiting for input"
                    );
                }
                window.request_redraw();
            }
            _ => {}
        }
    }
}

/// CPU time this process has used.
fn cpu_time() -> Duration {
    let mut usage = MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: the pointer is valid for the call.
    let ret = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    assert_eq!(ret, 0, "getrusage failed: {}", io::Error::last_os_error());
    // SAFETY: initialized by the successful getrusage above.
    let usage = unsafe { usage.assume_init() };
    let time = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    time(usage.ru_utime) + time(usage.ru_stime)
}

/// The terminal side of a pseudo-terminal, with the child process on the other side.
struct FakeTerminal {
    child: Child,
    pty: File,
    replies: Replies,
    ack_frames: bool,
    held_modes: Option<Vec<&'static [u8]>>,
    /// A recovery query held back by the test.
    probe: Option<u32>,
    /// Everything the child wrote so far.
    written: Vec<u8>,
    /// Start of the current escape sequence, even across reads.
    escape_start: usize,
    /// Frames the child sent.
    frames: usize,
}

impl FakeTerminal {
    /// Starts the child process, which runs the test with this name.
    fn start(test: &str) -> Self {
        Self::start_with(test, REPLIES)
    }

    fn start_with(test: &str, replies: Replies) -> Self {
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
        let pty = unsafe { File::from_raw_fd(pty) };
        // SAFETY: as above.
        let tty = unsafe { OwnedFd::from_raw_fd(tty) };

        let tty_fd = tty.as_raw_fd();
        let child_setup = move || {
            // SAFETY: `tty` stays open until the child has started.
            if unsafe { libc::login_tty(tty_fd) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // Only threads that unblock SIGUSR1 receive it, and not the test
            // harness's main thread.
            mask_sigusr1(libc::SIG_BLOCK)
        };
        let mut command = Command::new(std::env::current_exe().expect("the test has a path"));
        command
            .args([test, "--exact", "--nocapture"])
            .env(CHILD_ENV, "1");
        // SAFETY: login_tty makes the pseudo-terminal the child's controlling
        // terminal and standard streams with system calls only (setsid, ioctl,
        // dup2 and close), and the signal mask functions are async-signal-safe,
        // which is fine between fork and exec.
        unsafe { command.pre_exec(child_setup) };
        let child = command.spawn().expect("the child starts");
        // Closed here too, so that reads of `pty` fail once the child exits.
        drop(tty);

        let nonblocking: libc::c_int = 1;
        // SAFETY: FIONBIO reads one int, and pty is an open descriptor.
        let ret = unsafe { libc::ioctl(pty.as_raw_fd(), libc::FIONBIO, &raw const nonblocking) };
        assert_eq!(ret, 0, "could not make the pty nonblocking");
        let mut term = Self {
            child,
            pty,
            replies,
            ack_frames: true,
            held_modes: None,
            probe: None,
            written: Vec::new(),
            escape_start: 0,
            frames: 0,
        };
        term.wait_for(Duration::from_secs(10), |t| t.frames > 0);
        term
    }

    fn wrote(&self, start: usize, bytes: &[u8]) -> bool {
        self.written[start..]
            .windows(bytes.len())
            .any(|w| w == bytes)
    }

    fn next_probe(&mut self) -> u32 {
        self.wait_for(Duration::from_secs(5), |t| t.probe.is_some());
        self.probe.take().expect("recovery probe")
    }

    fn run_for(&mut self, timeout: Duration) {
        self.run_until(timeout, |_| false);
    }

    #[track_caller]
    fn wait_for(&mut self, timeout: Duration, done: impl Fn(&mut Self) -> bool) {
        assert!(
            self.run_until(timeout, done),
            "timed out after {timeout:?}:\n{}",
            self.tail()
        );
    }

    /// Answers the child until `done` or the timeout, whichever comes first.
    fn run_until(&mut self, timeout: Duration, done: impl Fn(&mut Self) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let mut buf = [0; 4096];
            match self.pty.read(&mut buf) {
                Ok(n @ 1..) => self.answer(&buf[..n]),
                // An idle or closed pty has nothing more to answer yet.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e)
                    if e.kind() != io::ErrorKind::WouldBlock
                        && e.raw_os_error() != Some(libc::EIO) =>
                {
                    panic!("pty read: {e}")
                }
                Ok(0) | Err(_) => thread::sleep(left.min(Duration::from_millis(5))),
            }
        }
        true
    }

    /// Each request starts with escape. Answer as soon as its last byte arrives.
    fn answer(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == 0x1b {
                self.escape_start = self.written.len();
            }
            self.written.push(byte);
            let seq = &self.written[self.escape_start..];
            if let Some(&(request, answer)) = self.replies.iter().find(|(r, _)| *r == seq) {
                self.frames += usize::from(request == FRAME_END);
                if request.ends_with(b"$p")
                    && let Some(held) = &mut self.held_modes
                {
                    held.push(answer);
                } else if request != FRAME_END || self.ack_frames {
                    self.pty.write_all(answer).expect("the answer is written");
                }
            } else if byte == b';'
                && let Some(header) = seq.strip_circumfix(b"\x1b_G", b";")
            {
                // Graphics commands with an image id and no quiet flag expect a reply.
                let keys = str::from_utf8(header).expect("ASCII header");
                let mut keys = keys.split(',');
                if !keys.clone().any(|k| k.starts_with("q="))
                    && let Some(id) = keys.find_map(|k| k.strip_prefix("i="))
                {
                    if header.starts_with(b"a=q,") {
                        self.probe = Some(id.parse().expect("query id"));
                    } else {
                        write!(self.pty, "\x1b_Gi={id};OK\x1b\\")
                            .expect("graphics reply is written");
                    }
                }
            }
        }
    }

    /// Closes the window with ctrl+c, and checks that the child exits and
    /// restores the terminal.
    fn close(&mut self) {
        let start = self.written.len();
        // Ctrl+c in the kitty keyboard protocol, typed on a Russian layout. The
        // place of the key on a US keyboard only comes when asked for.
        assert!(self.wrote(0, b"\x1b[>31u"), "missing keyboard flags");
        self.pty
            .write_all(b"\x1b[1089::99;5u")
            .expect("ctrl+c is written");
        self.wait_exit(start);
    }

    /// Checks that the child exits, and that it restored the terminal after
    /// writing `start` bytes.
    fn wait_exit(&mut self, start: usize) {
        self.wait_for(Duration::from_secs(10), |t| {
            t.child.try_wait().expect("child status").is_some()
        });
        let status = self.child.wait().expect("child exit status");
        assert!(
            status.success(),
            "the child failed ({status}):\n{}",
            self.tail()
        );
        assert!(
            self.wrote(start, b"a=d,d=I") && self.wrote(start, b"\x1b[?1049l"),
            "the image was not deleted or the alternate screen not left:\n{}",
            self.tail()
        );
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
        // A killed macOS session leader can wait for unread output on exit.
        let mut buf = [0; 4096];
        while let Ok(1..) = self.pty.read(&mut buf) {}
        self.child.wait().ok();
    }
}
