use std::collections::VecDeque;
use std::env;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};

/// Native Linux PTY (`openpty` + `fork` + `setsid` + `TIOCSCTTY`) with zero external crate bloat.
pub struct Pty {
    master: OwnedFd,
    child_pid: libc::pid_t,
    /// The child is a shell waiting for commands, not a program started on its own
    /// (`vexel-term -e vim`).
    child_is_shell: bool,
    exited: AtomicBool,
    /// Readable once the child exits. The PTY alone doesn't tell: a background
    /// process (`firefox & disown; exit`) keeps the slave open, so no POLLHUP.
    pidfd: Option<OwnedFd>,
    /// Input the program has not taken yet, see [`Pty::write`].
    unsent: VecDeque<u8>,
}

/// Tells the shell that the terminal has a colour scheme of its own, and which. The colours
/// VEXEL generates for fish (`theme.fish`) match the desktop theme; with this set they use the
/// terminal's palette instead.
const OWN_SCHEME_VAR: &str = "VEXEL_TERM_SCHEME";

/// Most input kept for a program that does not read, in bytes.
const MAX_UNSENT: usize = 64 * 1024 * 1024;

impl Pty {
    pub fn spawn(
        cols: u16,
        rows: u16,
        command: Option<&[String]>,
        cwd: Option<&str>,
        own_scheme: Option<&str>,
    ) -> io::Result<Self> {
        let mut master_fd: libc::c_int = -1;
        let mut slave_fd: libc::c_int = -1;
        let ws = libc::winsize {
            ws_row: rows.max(2),
            ws_col: cols.max(10),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        let ret = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                std::ptr::null_mut(),
                std::ptr::null(),
                &ws,
            )
        };
        if ret != 0 {
            return Err(io::Error::last_os_error());
        }

        // Prevent master FD from leaking into child processes
        unsafe {
            let flags = libc::fcntl(master_fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(master_fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
            let fl = libc::fcntl(master_fd, libc::F_GETFL);
            if fl >= 0 {
                libc::fcntl(master_fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
            }
        }

        // Pre-build argv and envp BEFORE fork() so the child executes strictly async-signal-safe syscalls.
        let (prog, argv) = build_exec_args(command);
        let cwd_c = cwd.and_then(|s| CString::new(s).ok());
        let mut c_ptrs: Vec<*const libc::c_char> = argv.iter().map(|s| s.as_ptr()).collect();
        c_ptrs.push(std::ptr::null());

        let strip_display = env::var("VEXEL_SESSION_BACKEND").as_deref() == Ok("winit");
        let mut env_cstrings: Vec<CString> = Vec::new();
        for (k, v) in env::vars() {
            if matches!(
                k.as_str(),
                "TERM" | "COLORTERM" | "TERM_PROGRAM" | OWN_SCHEME_VAR
            ) {
                continue;
            }
            if strip_display && k == "DISPLAY" {
                continue;
            }
            if let Ok(entry) = CString::new(format!("{k}={v}")) {
                env_cstrings.push(entry);
            }
        }
        for pair in [
            "TERM=xterm-256color",
            "COLORTERM=truecolor",
            "TERM_PROGRAM=vexel-term",
        ] {
            if let Ok(entry) = CString::new(pair) {
                env_cstrings.push(entry);
            }
        }
        if let Some(entry) =
            own_scheme.and_then(|name| CString::new(format!("{OWN_SCHEME_VAR}={name}")).ok())
        {
            env_cstrings.push(entry);
        }
        let mut env_ptrs: Vec<*const libc::c_char> =
            env_cstrings.iter().map(|s| s.as_ptr()).collect();
        env_ptrs.push(std::ptr::null());

        let pid = unsafe { libc::fork() };
        if pid < 0 {
            unsafe {
                libc::close(master_fd);
                libc::close(slave_fd);
            }
            return Err(io::Error::last_os_error());
        }

        if pid == 0 {
            // Child process — strictly async-signal-safe libc calls only!
            unsafe {
                libc::close(master_fd);
                libc::setsid();
                libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0);
                libc::dup2(slave_fd, 0);
                libc::dup2(slave_fd, 1);
                libc::dup2(slave_fd, 2);
                if slave_fd > 2 {
                    libc::close(slave_fd);
                }

                // Reset default signal handlers
                libc::signal(libc::SIGCHLD, libc::SIG_DFL);
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);

                if let Some(ref dir) = cwd_c {
                    libc::chdir(dir.as_ptr());
                }

                libc::execvpe(prog.as_ptr(), c_ptrs.as_ptr(), env_ptrs.as_ptr());
                libc::_exit(127);
            }
        }

        // Parent process
        unsafe {
            libc::close(slave_fd);
        }

        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        let pidfd = (pidfd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(pidfd as RawFd) });

        Ok(Self {
            master: unsafe { OwnedFd::from_raw_fd(master_fd) },
            child_pid: pid,
            child_is_shell: command.is_none_or(is_interactive_shell),
            exited: AtomicBool::new(false),
            pidfd,
            unsent: VecDeque::new(),
        })
    }

    pub fn raw_fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    /// pidfd of the child (pidfd_open, Linux 5.3+), for the poll set.
    pub fn pidfd(&self) -> Option<RawFd> {
        self.pidfd.as_ref().map(AsRawFd::as_raw_fd)
    }

    pub fn read_nonblocking(&self, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe {
            libc::read(
                self.master.as_raw_fd(),
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
            )
        };
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }

    /// Sends input to the program without ever waiting for it: what the kernel does not take
    /// now is kept and goes out with [`Pty::flush_unsent`] once the program reads on. A
    /// long paste must neither stop the window nor lose its end.
    ///
    /// All of `data` or, if far too much is waiting already, nothing.
    pub fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if self.unsent.len() + data.len() > MAX_UNSENT {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "the program does not read its input",
            ));
        }
        self.unsent.extend(data);
        self.flush_unsent()
    }

    /// Is there input left that waits for the program (poll for `POLLOUT`)?
    pub fn has_unsent(&self) -> bool {
        !self.unsent.is_empty()
    }

    /// Hands over as much of the waiting input as the kernel takes.
    pub fn flush_unsent(&mut self) -> io::Result<()> {
        while !self.unsent.is_empty() {
            let (data, _) = self.unsent.as_slices();
            let n = unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    data.as_ptr() as *const libc::c_void,
                    data.len(),
                )
            };
            if n >= 0 {
                self.unsent.drain(..n as usize);
                continue;
            }
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => {}
                io::ErrorKind::WouldBlock => return Ok(()),
                _ => {
                    // The program is gone, nobody will read the rest.
                    self.unsent.clear();
                    return Err(err);
                }
            }
        }
        // Give the memory of a big paste back.
        self.unsent.shrink_to(4096);
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let ws = libc::winsize {
            ws_row: rows.max(2),
            ws_col: cols.max(10),
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        unsafe {
            libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws);
        }
    }

    pub fn try_wait_exited(&self) -> bool {
        if self.exited.load(Ordering::Acquire) {
            return true;
        }
        let mut status: libc::c_int = 0;
        let res = unsafe { libc::waitpid(self.child_pid, &mut status, libc::WNOHANG) };
        if res > 0 || (res < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)) {
            self.exited.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Is something running that closing the terminal would end: a program in the foreground
    /// of the shell, or the program the terminal was started with?
    pub fn has_foreground_process(&self) -> bool {
        if !self.child_is_shell {
            return !self.exited.load(Ordering::Acquire);
        }
        let fg_pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        fg_pgrp > 0 && fg_pgrp != self.child_pid
    }

    /// Resolve the current working directory of the foreground process (or shell child) via `/proc`.
    pub fn cwd(&self) -> Option<String> {
        let fg_pid = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if fg_pid > 0 {
            if let Ok(path) = std::fs::read_link(format!("/proc/{fg_pid}/cwd")) {
                if let Some(s) = path.to_str() {
                    return Some(s.to_string());
                }
            }
        }
        std::fs::read_link(format!("/proc/{}/cwd", self.child_pid))
            .ok()
            .and_then(|p| p.to_str().map(str::to_string))
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        if self.exited.swap(true, Ordering::AcqRel) {
            return;
        }
        let pid = self.child_pid;
        unsafe {
            libc::kill(pid, libc::SIGHUP);
            let mut status: libc::c_int = 0;
            if libc::waitpid(pid, &mut status, libc::WNOHANG) > 0 {
                return;
            }
        }
        // Reap cleanly off the UI thread so closing a tab never blocks or leaves a <defunct> zombie.
        let _ = std::thread::Builder::new()
            .name("vexel-pty-reap".into())
            .spawn(move || {
                let mut status: libc::c_int = 0;
                for _ in 0..20 {
                    let rc = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
                    if rc != 0 {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, &mut status, 0);
                }
            });
    }
}

/// Does `command` start a shell that waits for commands (`fish`, `bash -l`), rather than one
/// that runs a script (`sh -c …`)?
fn is_interactive_shell(command: &[String]) -> bool {
    let Some((prog, args)) = command.split_first() else {
        return true;
    };
    let name = prog.rsplit('/').next().unwrap_or(prog);
    matches!(
        name,
        "sh" | "bash"
            | "dash"
            | "fish"
            | "zsh"
            | "ksh"
            | "mksh"
            | "tcsh"
            | "csh"
            | "nu"
            | "elvish"
            | "xonsh"
    ) && args.iter().all(|a| {
        matches!(
            a.as_str(),
            "-i" | "-l" | "-il" | "-li" | "--login" | "--interactive"
        )
    })
}

fn build_exec_args(command: Option<&[String]>) -> (CString, Vec<CString>) {
    if let Some(cmd) = command {
        if !cmd.is_empty() {
            let prog =
                CString::new(cmd[0].as_str()).unwrap_or_else(|_| CString::new("/bin/sh").unwrap());
            let argv = cmd
                .iter()
                .map(|s| CString::new(s.as_str()).unwrap_or_else(|_| CString::new("").unwrap()))
                .collect();
            return (prog, argv);
        }
    }

    let shell = env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_string());
    let prog = CString::new(shell.as_str()).unwrap_or_else(|_| CString::new("/bin/sh").unwrap());
    let argv = vec![prog.clone()];
    (prog, argv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sh(script: &str) -> Pty {
        let cmd = ["sh", "-c", script].map(String::from);
        Pty::spawn(80, 24, Some(&cmd), None, None).expect("spawn sh")
    }

    /// Runs `pty` like the main loop until its output contains `until`.
    fn run_until(pty: &mut Pty, until: &str) -> String {
        let mut out = Vec::new();
        let mut buf = [0u8; 16384];
        let start = Instant::now();
        loop {
            let text = String::from_utf8_lossy(&out).into_owned();
            if text.contains(until) {
                return text;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "no {until:?}, {} bytes unsent",
                pty.unsent.len()
            );
            let mut pfd = libc::pollfd {
                fd: pty.raw_fd(),
                events: libc::POLLIN | if pty.has_unsent() { libc::POLLOUT } else { 0 },
                revents: 0,
            };
            // A long timeout: the poll itself has to wake up when there is room.
            unsafe { libc::poll(&mut pfd, 1, 20_000) };
            while let Ok(n @ 1..) = pty.read_nonblocking(&mut buf) {
                out.extend_from_slice(&buf[..n]);
            }
            let _ = pty.flush_unsent();
        }
    }

    #[test]
    fn a_program_started_directly_counts_as_running() {
        // `vexel-term -e sleep 60`, like `-e vim`: the program is the terminal's child.
        let cmd = ["sleep", "60"].map(String::from);
        let pty = Pty::spawn(80, 24, Some(&cmd), None, None).unwrap();
        assert!(pty.has_foreground_process());
        assert!(sh("sleep 60").has_foreground_process());

        let ended = Pty::spawn(80, 24, Some(&["true".to_string()]), None, None).unwrap();
        while !ended.try_wait_exited() {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!ended.has_foreground_process());

        // A shell at its prompt is idle, a program started in it is not.
        let mut shell = Pty::spawn(80, 24, Some(&["sh".to_string()]), None, None).unwrap();
        shell.write(b"echo up$((1))\n").unwrap();
        run_until(&mut shell, "up1");
        assert!(!shell.has_foreground_process());
        shell.write(b"sh -c 'echo in$((1)); sleep 60'\n").unwrap();
        run_until(&mut shell, "in1");
        assert!(shell.has_foreground_process());
    }

    #[test]
    fn programs_learn_of_the_terminals_own_scheme() {
        let cmd = ["sh", "-c", "echo \"[$VEXEL_TERM_SCHEME]\""].map(String::from);
        let mut pty = Pty::spawn(80, 24, Some(&cmd), None, Some("nord")).unwrap();
        assert!(run_until(&mut pty, "]").contains("[nord]"));
        let mut pty = Pty::spawn(80, 24, Some(&cmd), None, None).unwrap();
        assert!(run_until(&mut pty, "]").contains("[]"));
    }

    #[test]
    fn tells_shells_from_scripts() {
        let shell =
            |cmd: &str| is_interactive_shell(&cmd.split(' ').map(String::from).collect::<Vec<_>>());
        assert!(shell("fish"));
        assert!(shell("/run/current-system/sw/bin/bash -l"));
        assert!(!shell("sh -c vim"));
        assert!(!shell("bash backup.sh"));
        assert!(!shell("htop"));
    }

    #[test]
    fn long_input_waits_for_the_program_and_arrives_whole() {
        // Longer without reading than the terminal used to wait for it (half a second).
        let mut pty = sh("stty raw -echo; echo ready; sleep 1; head -c 1000000 | cksum; echo done");
        run_until(&mut pty, "ready");
        let data: Vec<u8> = (0..999_997u32).map(|i| b'a' + (i % 23) as u8).collect();
        let start = Instant::now();
        pty.write(&data).unwrap();
        assert!(pty.has_unsent());
        // What is typed meanwhile stays behind it.
        pty.write(b"end").unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(400),
            "the window would hang"
        );
        let out = run_until(&mut pty, "done");
        assert!(!pty.has_unsent());

        let mut want = data;
        want.extend(b"end");
        let mut cksum = std::process::Command::new("cksum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        io::Write::write_all(&mut cksum.stdin.take().unwrap(), &want).unwrap();
        let want = String::from_utf8(cksum.wait_with_output().unwrap().stdout).unwrap();
        assert!(out.contains(want.trim()), "{out:?} != {want:?}");
    }

    #[test]
    fn output_and_long_input_do_not_block_each_other() {
        // Every byte comes back, so both directions are full at once.
        let mut pty = sh("stty raw -echo; echo ready; head -c 300000; echo done");
        run_until(&mut pty, "ready");
        pty.write(&[b'x'; 300_000]).unwrap();
        let out = run_until(&mut pty, "done");
        assert_eq!(out.matches('x').count(), 300_000);
    }

    #[test]
    fn input_for_a_program_that_never_reads_is_limited() {
        let mut pty = sh("stty raw -echo; echo ready; sleep 60");
        run_until(&mut pty, "ready");
        pty.write(&vec![b'x'; MAX_UNSENT / 2]).unwrap();
        assert!(pty.write(&vec![b'x'; MAX_UNSENT]).is_err());
        assert!(pty.unsent.len() <= MAX_UNSENT / 2, "all or nothing");
    }
}
