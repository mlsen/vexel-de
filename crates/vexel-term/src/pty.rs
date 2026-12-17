use std::env;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};

/// Native Linux PTY (`openpty` + `fork` + `setsid` + `TIOCSCTTY`) with zero external crate bloat.
pub struct Pty {
    master: OwnedFd,
    child_pid: libc::pid_t,
    exited: AtomicBool,
    /// Readable once the child exits. The PTY alone doesn't tell: a background
    /// process (`firefox & disown; exit`) keeps the slave open, so no POLLHUP.
    pidfd: Option<OwnedFd>,
}

impl Pty {
    pub fn spawn(
        cols: u16,
        rows: u16,
        command: Option<&[String]>,
        cwd: Option<&str>,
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
            if matches!(k.as_str(), "TERM" | "COLORTERM" | "TERM_PROGRAM") {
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
            exited: AtomicBool::new(false),
            pidfd,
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

    pub fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        let mut waited_ms = 0u32;
        while !data.is_empty() {
            let n = unsafe {
                libc::write(
                    self.master.as_raw_fd(),
                    data.as_ptr() as *const libc::c_void,
                    data.len(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    if waited_ms >= 500 {
                        return Err(err);
                    }
                    let mut pfd = libc::pollfd {
                        fd: self.master.as_raw_fd(),
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    let ret = unsafe { libc::poll(&mut pfd, 1, 25) };
                    if ret < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "PTY closed"));
                    }
                    waited_ms += 25;
                    continue;
                }
                return Err(err);
            }
            waited_ms = 0;
            data = &data[n as usize..];
        }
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

    /// Returns `true` if a foreground process other than the initial shell is currently active on this PTY.
    pub fn has_foreground_process(&self) -> bool {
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
