//! Nonblocking, newline-delimited control messages for the shell and settings.
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{peer_uid_matches, ControlSocket, MAX_IPC_REQUEST_BYTES};

const MAX_CLIENTS: usize = 16;
const CLIENT_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Lines {
    pending: Vec<u8>,
    received: usize,
}

impl Lines {
    /// Keep a client only if it may send more bytes. Process each completed
    /// command once, even if a UTF-8 character is split across reads.
    fn read_available(
        &mut self,
        mut reader: impl Read,
        mut handle: impl FnMut(&str) -> bool,
    ) -> bool {
        let mut buf = [0; 4096];
        while self.received < MAX_IPC_REQUEST_BYTES {
            let limit = buf.len().min(MAX_IPC_REQUEST_BYTES - self.received);
            let n = match reader.read(&mut buf[..limit]) {
                Ok(0) => return false,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return false,
            };
            self.received += n;
            for piece in buf[..n].split_inclusive(|&byte| byte == b'\n') {
                self.pending.extend_from_slice(piece);
                if let Some(line) = self.pending.strip_suffix(b"\n") {
                    let Ok(text) = std::str::from_utf8(line) else {
                        return false;
                    };
                    if !handle(text) {
                        return false;
                    }
                    self.pending.clear();
                }
            }
        }
        false
    }
}

struct Client {
    stream: UnixStream,
    lines: Lines,
    deadline: Instant,
}

/// Integrates the listening descriptor and any incomplete commands into a
/// window's existing poll loop. Idle clients cost no worker threads or timers.
pub struct ControlInbox {
    listener: ControlSocket,
    clients: Vec<Client>,
}

impl ControlInbox {
    pub fn bind(path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            listener: ControlSocket::bind(path)?,
            clients: Vec::new(),
        })
    }

    /// Return false from the callback for a single-request connection.
    pub fn drain(&mut self, mut handle: impl FnMut(&UnixStream, &str) -> bool) {
        for _ in self.clients.len()..MAX_CLIENTS {
            let Ok((stream, _)) = self.listener.accept() else {
                break;
            };
            if peer_uid_matches(&stream) && stream.set_nonblocking(true).is_ok() {
                self.clients.push(Client {
                    stream,
                    lines: Lines::default(),
                    deadline: Instant::now() + CLIENT_TIMEOUT,
                });
            }
        }
        self.clients.retain_mut(|client| {
            Instant::now() < client.deadline
                && client
                    .lines
                    .read_available(&client.stream, |line| handle(&client.stream, line))
        });
    }

    /// Add descriptors and cap the poll timeout at the first client deadline.
    pub fn prepare_poll(&self, fds: &mut Vec<libc::pollfd>, mut timeout_ms: i32) -> i32 {
        let mut watch = |fd| {
            fds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
        };
        if self.clients.len() < MAX_CLIENTS {
            watch(self.listener.as_raw_fd());
        }
        let now = Instant::now();
        for client in &self.clients {
            watch(client.stream.as_raw_fd());
            let left = client.deadline.saturating_duration_since(now);
            let remaining = left.as_nanos().div_ceil(1_000_000) as i32;
            if timeout_ms < 0 || remaining < timeout_ms {
                timeout_ms = remaining;
            }
        }
        timeout_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Write};

    #[test]
    fn incomplete_commands_yield_without_blocking_or_losing_utf8() {
        let (reader, mut writer) = io::pipe().unwrap();
        // SAFETY: reader owns this live pipe descriptor.
        assert_eq!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
            0
        );
        let mut lines = Lines::default();
        let mut received = Vec::new();
        let mut take = |text: &str| {
            received.push(text.to_string());
            true
        };
        writer.write_all(b"first\nGr\xc3").unwrap();
        assert!(lines.read_available(&reader, &mut take));
        writer.write_all(b"\xbc\xc3\x9f").unwrap();
        assert!(lines.read_available(&reader, &mut take));
        writer.write_all(b"e\nlast\npartial").unwrap();
        drop(writer);
        assert!(!lines.read_available(&reader, &mut take));
        assert_eq!(received, ["first", "Grüße", "last"]);
    }

    #[test]
    fn a_single_request_stops_after_one_command_and_oversized_input_is_discarded() {
        let mut calls = Vec::new();
        assert!(
            !Lines::default().read_available(&b"focus\npage devices\n"[..], |line| {
                calls.push(line.to_string());
                false
            })
        );
        assert_eq!(calls, ["focus"]);
        let mut too_long = vec![b'x'; MAX_IPC_REQUEST_BYTES];
        too_long.push(b'\n');
        assert!(!Lines::default().read_available(&too_long[..], |_| panic!("over limit")));
        too_long.remove(0);
        let mut size = 0;
        assert!(!Lines::default().read_available(&too_long[..], |line| {
            size = line.len();
            true
        }));
        assert_eq!(size, MAX_IPC_REQUEST_BYTES - 1);
    }
}
