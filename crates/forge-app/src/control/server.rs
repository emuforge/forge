//! **Where calls come from:** a Unix socket (`--control`), or standard input and output
//! (`--core`). Threads read the calls and wake the app, which answers them at its next turn, on
//! its own thread.

use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(unix)]
use std::time::Duration;

use serde_json::Value;

use super::Event;
use crate::standalone::Waker;

/// How long an answer may wait for a program that does not read, before it is let go.
#[cfg(unix)]
const PATIENCE: Duration = Duration::from_secs(1);

/// A connection's way out.
struct Client {
    id: usize,
    out: Box<dyn Write + Send>,
}

type Clients = Arc<Mutex<Vec<Client>>>;

/// Where calls come from, and where answers and events go.
pub struct Server {
    /// The socket's file, which is removed at the end.
    path: Option<PathBuf>,
    inbox: Receiver<(usize, String)>,
    clients: Clients,
    stop: Arc<AtomicBool>,
    /// Whether standard input has ended (`--core`).
    closed: Arc<AtomicBool>,
}

/// Where the socket is when no path is given: in a folder of the user's own.
#[cfg(unix)]
fn default_path(emulator: &str) -> Result<PathBuf, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .ok_or("there is no $XDG_RUNTIME_DIR: give the socket a path, --control=PATH")?;
    let folder = PathBuf::from(runtime).join("emuforge");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .map_err(|e| format!("cannot make {}: {e}", folder.display()))?;
    Ok(folder.join(format!("{emulator}-{}.sock", std::process::id())))
}

impl Server {
    /// **Opens the socket,** at `path` or in `$XDG_RUNTIME_DIR/emuforge`, readable only by the
    /// user. A socket that is there and that nobody listens on is replaced. `waker` wakes the app
    /// when a call comes.
    ///
    /// # Errors
    /// It cannot be made, or another program has it.
    #[cfg(unix)]
    pub fn open(path: Option<&Path>, emulator: &str, waker: Waker) -> Result<Self, String> {
        let path = match path {
            Some(path) => path.to_owned(),
            None => default_path(emulator)?,
        };
        if let Ok(there) = std::fs::symlink_metadata(&path) {
            if !there.file_type().is_socket() {
                return Err(format!("{} is there and is not a socket", path.display()));
            }
            if UnixStream::connect(&path).is_ok() {
                return Err(format!("another program has the socket {}", path.display()));
            }
            let _ = std::fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)
            .map_err(|e| format!("cannot open the socket {}: {e}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("cannot make {} the user's only: {e}", path.display()))?;
        log::info!(target: "control", "programs can control the game at {}", path.display());
        let (send, inbox) = channel();
        let clients = Clients::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (all, stopping) = (clients.clone(), stop.clone());
        let ids = AtomicUsize::new(1);
        std::thread::Builder::new()
            .name("control".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let id = ids.fetch_add(1, Ordering::Relaxed);
                    let _ = stream.set_write_timeout(Some(PATIENCE));
                    let Ok(out) = stream.try_clone() else { continue };
                    lock(&all).push(Client { id, out: Box::new(out) });
                    read(id, stream, send.clone(), waker.clone(), all.clone(), None);
                }
            })
            .map_err(|e| format!("cannot start the socket's thread: {e}"))?;
        Ok(Self { path: Some(path), inbox, clients, stop, closed: Arc::default() })
    }

    /// **Standard input and output,** for `--core`: one connection, whose end ends the program
    /// ([`Server::closed`]).
    #[must_use]
    pub fn stdio(waker: Waker) -> Self {
        let (send, inbox) = channel();
        let clients: Clients =
            Arc::new(Mutex::new(vec![Client { id: 0, out: Box::new(std::io::stdout()) }]));
        let closed = Arc::new(AtomicBool::new(false));
        read(0, std::io::stdin(), send, waker, clients.clone(), Some(closed.clone()));
        Self { path: None, inbox, clients, stop: Arc::default(), closed }
    }

    /// Where the socket is, if it is one.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether standard input has ended.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// The calls that came, each with the connection that it came from.
    #[must_use]
    pub fn calls(&self) -> Vec<(usize, String)> {
        self.inbox.try_iter().collect()
    }

    /// Sends a connection a line.
    pub fn answer(&self, client: usize, line: &str) {
        let mut clients = lock(&self.clients);
        clients.retain_mut(|c| {
            c.id != client || writeln!(c.out, "{line}").and_then(|()| c.out.flush()).is_ok()
        });
    }

    /// Sends every connection a message.
    pub fn send(&self, message: &Value) {
        let line = message.to_string();
        lock(&self.clients)
            .retain_mut(|c| writeln!(c.out, "{line}").and_then(|()| c.out.flush()).is_ok());
    }

    /// Tells every connection what happened.
    pub fn tell(&self, events: &[Event]) {
        for event in events {
            self.send(&event.json());
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        #[cfg(unix)]
        if let Some(path) = &self.path {
            // The thread waits for a connection: this one lets it see that it stops.
            let _ = UnixStream::connect(path);
            let _ = std::fs::remove_file(path);
        }
    }
}

fn lock(clients: &Clients) -> std::sync::MutexGuard<'_, Vec<Client>> {
    clients.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads a connection's calls on a thread of its own, until it ends.
fn read(
    id: usize,
    from: impl std::io::Read + Send + 'static,
    send: Sender<(usize, String)>,
    waker: Waker,
    clients: Clients,
    closed: Option<Arc<AtomicBool>>,
) {
    let reader = move || {
        for line in BufReader::new(from).lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            if send.send((id, line)).is_err() {
                break;
            }
            waker.wake();
        }
        lock(&clients).retain(|c| c.id != id);
        if let Some(closed) = closed {
            closed.store(true, Ordering::Release);
            waker.wake();
        }
    };
    if let Err(e) = std::thread::Builder::new().name("control-read".into()).spawn(reader) {
        log::warn!(target: "control", "cannot read a connection: {e}");
    }
}
