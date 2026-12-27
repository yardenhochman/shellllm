//! `shellllm term`: a pass-through pty between the terminal and the shell that
//! remembers the output of recent failed commands, so a click on the error mark
//! can copy it with its context. Kept in memory only, and nothing is sent
//! anywhere. See docs/DESIGN.md §16.
//!
//! The shell brackets each command with a private OSC, removed from the stream:
//!   ESC ] 7733 ; s FS <n> FS <cwd> FS <command> BEL
//!   ESC ] 7733 ; e FS <n> FS <exit code> BEL

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::paths;

const MARK: &[u8] = b"\x1b]7733;";
const MARK_MAX: usize = 64 * 1024;
const OUT_MAX: usize = 256 * 1024;
const KEEP: usize = 20;
const COPY_LINES: usize = 200;
const COPY_CHARS: usize = 20_000;
/// Exit status for "could not start": the wrapper then runs a plain shell.
pub const NOT_STARTED: i32 = 97;
pub const SCHEME: &str = "shellllm-copy:";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub id: u64,
    pub command: String,
    pub cwd: String,
    pub code: i32,
    pub output: String,
}

#[derive(Default)]
struct Recorder {
    held: Vec<u8>,
    current: Option<Failure>,
    out: Vec<u8>,
    failures: VecDeque<Failure>,
}

impl Recorder {
    /// Takes bytes from the shell, appends what the terminal should get to
    /// `show`. True when a command ended.
    fn feed(&mut self, input: &[u8], show: &mut Vec<u8>) -> bool {
        self.held.extend_from_slice(input);
        let data = std::mem::take(&mut self.held);
        let mut rest = &data[..];
        let mut ended = false;
        while let Some(i) = find(rest, MARK) {
            self.pass(&rest[..i], show);
            let body = &rest[i + MARK.len()..];
            let Some(end) = body.iter().position(|b| *b == 7) else {
                if body.len() > MARK_MAX {
                    self.pass(&rest[i..], show); // not ours after all
                } else {
                    self.held = rest[i..].to_vec();
                }
                return ended;
            };
            ended |= self.mark(&String::from_utf8_lossy(&body[..end]));
            rest = &body[end + 1..];
        }
        // The start of a mark may be at the end of this read.
        let tail = (1..MARK.len().min(rest.len() + 1))
            .rev()
            .find(|n| rest.ends_with(&MARK[..*n]))
            .unwrap_or(0);
        let (now, later) = rest.split_at(rest.len() - tail);
        self.pass(now, show);
        self.held = later.to_vec();
        ended
    }

    fn pass(&mut self, bytes: &[u8], show: &mut Vec<u8>) {
        show.extend_from_slice(bytes);
        if self.current.is_some() {
            self.out.extend_from_slice(bytes);
            if self.out.len() > 2 * OUT_MAX {
                self.out.drain(..self.out.len() - OUT_MAX);
            }
        }
    }

    fn mark(&mut self, body: &str) -> bool {
        let f: Vec<&str> = body.splitn(4, '\x1f').collect();
        match f.as_slice() {
            ["s", n, cwd, command] => {
                self.out = Vec::new();
                self.current = Some(Failure {
                    id: n.parse().unwrap_or(0),
                    command: command.replace('\x1e', "\n"),
                    cwd: cwd.to_string(),
                    ..Default::default()
                });
                false
            }
            ["e", n, code] => {
                if let Some(mut c) = self.current.take()
                    && Ok(c.id) == n.parse()
                {
                    c.code = code.parse().unwrap_or(0);
                    if c.code != 0 {
                        c.output = printed(&String::from_utf8_lossy(&self.out));
                        self.failures.push_back(c);
                        if self.failures.len() > KEEP {
                            self.failures.pop_front();
                        }
                    }
                }
                self.out = Vec::new();
                true
            }
            _ => false,
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The output of a command, as the text that a person saw.
fn printed(raw: &str) -> String {
    // zsh ends an unfinished last line itself: its mark, spaces to the edge, and
    // `\r \r`, which would clear the line below.
    if let Some((before, after)) = raw.rsplit_once(" \r \r")
        && plain(after).is_empty()
    {
        return without_eol_mark(&plain(before)).to_string();
    }
    plain(raw)
}

/// Without what zsh prints after an unfinished line (`%`, for root `#`).
pub(crate) fn without_eol_mark(s: &str) -> &str {
    let s = s.trim_end();
    s.strip_suffix(['%', '#']).unwrap_or(s).trim_end()
}

/// What a person saw: no escape sequences, progress bars in their last state,
/// full-screen programs left out.
fn plain(raw: &str) -> String {
    let mut s = String::new();
    let mut rest = raw;
    while let Some(i) = rest.find("\x1b[?1049h") {
        s.push_str(&rest[..i]);
        rest = rest[i..].split_once("\x1b[?1049l").map_or("", |(_, r)| r);
    }
    s.push_str(rest);

    let (mut done, mut line, mut restart) = (String::new(), String::new(), false);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.next() {
                Some('[') => while it.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                Some(']' | 'P' | '_' | '^') => {
                    while let Some(c) = it.next() {
                        if c == '\x07' || c == '\x1b' && it.next_if_eq(&'\\').is_some() {
                            break;
                        }
                    }
                }
                Some('(' | ')') => {
                    it.next();
                }
                _ => {}
            },
            '\r' => restart = true,
            '\n' => {
                done.push_str(line.trim_end());
                done.push('\n');
                line.clear();
                restart = false;
            }
            '\x08' => {
                line.pop();
            }
            c if c.is_control() && c != '\t' => {}
            c => {
                if std::mem::take(&mut restart) {
                    line.clear();
                }
                line.push(c);
            }
        }
    }
    done.push_str(line.trim_end());
    done.trim_matches('\n').to_string()
}

/// The end of the output, where errors are.
fn tail(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let mut from = lines.len().saturating_sub(COPY_LINES);
    let mut size: usize = lines[from..].iter().map(|l| l.len() + 1).sum();
    while size > COPY_CHARS && from + 1 < lines.len() {
        size -= lines[from].len() + 1;
        from += 1;
    }
    let text = lines[from..].join("\n");
    match from {
        0 => text,
        n => format!("[{n} earlier lines left out]\n{text}"),
    }
}

/// The text for the clipboard. Secrets are masked like in any prompt.
pub fn context(f: &Failure, system: &str, branch: Option<&str>) -> String {
    let output = tail(&f.output);
    // A fence longer than any in the text.
    let mut fence = "```".to_string();
    while output.contains(&fence) || f.command.contains(&fence) {
        fence.push('`');
    }
    let mut s = format!(
        "This command failed in my terminal. Find the cause and tell me how to fix it.\n\n\
         {fence}sh\n{}\n{fence}\n\n- Exit code: {}\n- Directory: {}\n",
        f.command, f.code, f.cwd
    );
    if let Some(b) = branch {
        s.push_str(&format!("- Git branch: {b}\n"));
    }
    s.push_str(&format!("- System: {system}\n\n"));
    if output.is_empty() {
        s.push_str("It printed nothing.\n");
    } else {
        s.push_str(&format!("Output:\n\n{fence}\n{output}\n{fence}\n"));
    }
    crate::daemon::redact::redact(&s)
}

fn socket(pid: u32) -> PathBuf {
    paths::runtime_dir().join(format!("term-{pid}.sock"))
}

/// The failure a `shellllm-copy:<pid>/<n>` link points to, or one to a pane.
pub fn fetch(link: &str) -> io::Result<Failure> {
    if let Some(found) = link.strip_prefix(SCHEME).and_then(crate::pane::fetch) {
        return found;
    }
    let bad = || io::Error::other("not a shellllm-copy link");
    let (pid, id) = link
        .strip_prefix(SCHEME)
        .and_then(|l| l.split_once('/'))
        .ok_or_else(bad)?;
    let (pid, id): (u32, u64) = (
        pid.parse().map_err(|_| bad())?,
        id.parse().map_err(|_| bad())?,
    );
    let mut s = UnixStream::connect(socket(pid))
        .map_err(|_| io::Error::other("that terminal is closed"))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(s, "{id}")?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    serde_json::from_str(&line)
        .map_err(|_| io::Error::other("that error is no longer kept (the last 20 are)"))
}

fn serve(listener: UnixListener, rec: Arc<Mutex<Recorder>>) {
    for mut s in listener.incoming().flatten() {
        let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
        let mut line = String::new();
        if BufReader::new(&s).read_line(&mut line).is_err() {
            continue;
        }
        let found = line.trim().parse::<u64>().ok().and_then(|id| {
            let r = rec.lock().unwrap();
            r.failures.iter().rev().find(|f| f.id == id).cloned()
        });
        if let Some(json) = found.and_then(|f| serde_json::to_string(&f).ok()) {
            let _ = writeln!(s, "{json}");
        }
    }
}

static MASTER: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_resize(_: libc::c_int) {
    // Two ioctls: safe in a handler, and no read has to be interrupted.
    copy_size(0, MASTER.load(Ordering::Relaxed));
}

fn check(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn copy_size(from: i32, to: i32) {
    // SAFETY: plain ioctls on open descriptors with a valid winsize.
    unsafe {
        let mut w: libc::winsize = std::mem::zeroed();
        if libc::ioctl(from, libc::TIOCGWINSZ, &mut w) == 0 {
            libc::ioctl(to, libc::TIOCSWINSZ, &w);
        }
    }
}

/// Runs `argv` on a new pty. Returns its exit code. An error means that nothing
/// was started and the terminal is as it was.
pub fn run(argv: &[String]) -> io::Result<i32> {
    // SAFETY: zeroed termios is only read after tcgetattr filled it.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    check(unsafe { libc::tcgetattr(0, &mut saved) })?;
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty fills both descriptors; they are owned right after.
    let (master, slave) = unsafe {
        check(libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            &raw mut saved, // macOS wants these two mutable
            std::ptr::null_mut(),
        ))?;
        libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
        libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    };
    copy_size(0, master.as_raw_fd());

    let pid = std::process::id();
    let sock = socket(pid);
    paths::ensure_private_dir(sock.parent().expect("socket has a directory"))?;
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    let rec = Arc::new(Mutex::new(Recorder::default()));

    let mut cmd = Command::new(argv.first().ok_or(io::ErrorKind::InvalidInput)?);
    cmd.args(&argv[1..])
        .env("SHELLLLM_TERM_PID", pid.to_string())
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            // The wrapper starts us with these ignored; Ctrl-C must work in the shell.
            for s in [libc::SIGINT, libc::SIGQUIT, libc::SIGPIPE] {
                libc::signal(s, libc::SIG_DFL);
            }
            check(libc::setsid())?;
            check(libc::ioctl(0, libc::TIOCSCTTY as _, 0))?;
            Ok(())
        });
    }
    let started = cmd.spawn();
    drop(cmd); // our copies of the slave
    let mut child = match started {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_file(&sock);
            return Err(e);
        }
    };

    // SAFETY: the handler only makes ioctls; termios was filled above.
    unsafe {
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = on_resize as *const () as usize;
        act.sa_flags = libc::SA_RESTART;
        MASTER.store(master.as_raw_fd(), Ordering::Relaxed);
        libc::sigaction(libc::SIGWINCH, &act, std::ptr::null_mut());
        let mut raw = saved;
        libc::cfmakeraw(&mut raw);
        libc::tcsetattr(0, libc::TCSANOW, &raw);
    }

    let (r, shell) = (rec.clone(), child.id());
    std::thread::spawn(move || serve(listener, r));
    let mut keys = File::from(master.try_clone()?);
    let hangup = sock.clone();
    std::thread::spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut keys);
        // The terminal is gone: leaving closes the pty, which hangs up the shell.
        let _ = std::fs::remove_file(&hangup);
        std::process::exit(129);
    });

    let mut from = File::from(master);
    let mut out = io::stdout().lock();
    let (mut buf, mut show) = (vec![0u8; 64 * 1024], Vec::new());
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break, // EIO: the last process on the pty is gone
        };
        show.clear();
        let ended = rec.lock().unwrap().feed(&buf[..n], &mut show);
        if out.write_all(&show).and_then(|_| out.flush()).is_err() {
            break;
        }
        if ended {
            follow(shell);
        }
    }
    drop(from);
    let status = child.wait();
    // SAFETY: restores the settings read at the start.
    unsafe { libc::tcsetattr(0, libc::TCSANOW, &saved) };
    let _ = std::fs::remove_file(&sock);
    Ok(status.ok().and_then(|s| s.code()).unwrap_or(1))
}

/// Desktops open a new terminal in the directory of the current one, which they
/// read from the terminal's own child: tell the wrapper to move along.
fn follow(shell: u32) {
    if cwd_of(shell).is_some_and(|d| std::env::set_current_dir(d).is_ok())
        && std::env::var_os("SHELLLLM_FOLLOW").is_some()
    {
        // SAFETY: signals our own parent, which asked for it.
        unsafe { libc::kill(libc::getppid(), libc::SIGUSR1) };
    }
}

#[cfg(not(target_os = "macos"))]
fn cwd_of(pid: u32) -> Option<PathBuf> {
    Some(format!("/proc/{pid}/cwd").into())
}

#[cfg(target_os = "macos")]
fn cwd_of(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: the kernel fills at most `size` bytes of a zeroed plain struct, and
    // the path in it is NUL-terminated.
    let path = unsafe {
        let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
        let size = std::mem::size_of_val(&info) as libc::c_int;
        let got = libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            (&raw mut info).cast(),
            size,
        );
        if got != size {
            return None;
        }
        std::ffi::CStr::from_ptr((&raw const info.pvi_cdir.vip_path).cast()).to_owned()
    };
    Some(std::ffi::OsStr::from_bytes(path.to_bytes()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(chunk: usize) -> (Recorder, String) {
        let raw = "$ \x1b]7733;s\x1f1\x1f/tmp\x1fmake\x1ex\x07\x1b[31mbad\x1b[m\r\n10%\r90%\r\n\
            \x1b]7733;e\x1f1\x1f2\x07[exit 2] \x1b]7733;s\x1f2\x1f/\x1ftrue\x07fine\x1b]7733;e\x1f2\x1f0\x07$ \x1b[0m";
        let (mut r, mut show) = (Recorder::default(), Vec::new());
        for c in raw.as_bytes().chunks(chunk) {
            r.feed(c, &mut show);
        }
        (r, String::from_utf8(show).unwrap())
    }

    #[test]
    fn keeps_failures_and_hides_marks_however_reads_are_split() {
        for chunk in 1..90 {
            let (r, show) = session(chunk);
            assert_eq!(
                show, "$ \x1b[31mbad\x1b[m\r\n10%\r90%\r\n[exit 2] fine$ \x1b[0m",
                "chunk {chunk}"
            );
            assert_eq!(
                Vec::from(r.failures),
                [Failure {
                    id: 1,
                    command: "make\nx".into(),
                    cwd: "/tmp".into(),
                    code: 2,
                    output: "bad\n90%".into(),
                }]
            );
        }
    }

    #[test]
    fn an_unfinished_mark_does_not_swallow_the_terminal() {
        let (mut r, mut show) = (Recorder::default(), Vec::new());
        r.feed(MARK, &mut show);
        assert!(show.is_empty());
        r.feed(&vec![b'x'; MARK_MAX + 1], &mut show);
        assert_eq!(show.len(), MARK.len() + MARK_MAX + 1);
    }

    #[test]
    fn finds_the_directory_of_a_process() {
        let here = std::env::current_dir().unwrap().canonicalize().unwrap();
        let found = cwd_of(std::process::id()).unwrap();
        assert_eq!(found.canonicalize().unwrap(), here);
        assert!(!cwd_of(u32::MAX >> 1).is_some_and(|d| d.exists()));
    }

    #[test]
    fn plain_text() {
        assert_eq!(
            plain("\x1b]8;;http://x\x1b\\link\x1b]8;;\x07 a\x08b\x1b(B"),
            "link b"
        );
        assert_eq!(plain("a\n\x1b[?1049hvim stuff\x1b[?1049lb\n"), "a\nb");
    }

    #[test]
    fn context_is_complete_and_masked() {
        let f = Failure {
            id: 1,
            command: "deploy".into(),
            cwd: "/srv".into(),
            code: 3,
            output: (0..500)
                .map(|i| format!("line {i}\n"))
                .chain(["```\nAuthorization: Bearer abcdefghijklmnopqrstuvwxyz123456\n".into()])
                .collect(),
        };
        let c = context(&f, "linux", Some("main"));
        for want in [
            "deploy",
            "code: 3",
            "/srv",
            "branch: main",
            "line 499",
            "earlier lines",
            "\n````\n",
        ] {
            assert!(c.contains(want), "{want}\n{c}");
        }
        assert!(
            !c.contains("line 1\n") && !c.contains("abcdefghijklmnop"),
            "{c}"
        );
    }
}
