//! D-Bus side: `org.freedesktop.impl.portal.FileChooser` on `/org/freedesktop/portal/desktop`
//! plus one `org.freedesktop.impl.portal.Request` per running call at its handle path.

use std::collections::HashMap;
use std::ffi::{CString, OsString};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_lite::{future, AsyncReadExt};
use tracing::{info, warn};
use zbus::interface;
use zbus::object_server::ObjectServer;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::chooser::{
    decode_file_names, decode_path_bytes, merge_choices, parse_output, resolve_current_filter,
    save_files_uris, uri_to_path, Choice, ChooserArgs, ChooserOutput, Filter, Mode,
};

/// Portal response codes.
const RESPONSE_SUCCESS: u32 = 0;
const RESPONSE_CANCELLED: u32 = 1;
const RESPONSE_OTHER: u32 = 2;

type Options = HashMap<String, OwnedValue>;
type Results = HashMap<String, OwnedValue>;

/// In-flight counter + time of the last finished request, for the idle exit in `main`.
#[derive(Debug)]
pub struct Activity {
    in_flight: AtomicUsize,
    last: Mutex<Instant>,
}

impl Activity {
    pub fn new() -> Self {
        Self {
            in_flight: AtomicUsize::new(0),
            last: Mutex::new(Instant::now()),
        }
    }

    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// Time since the last request ended; zero while one is running.
    pub fn idle_for(&self) -> Duration {
        if self.in_flight() > 0 {
            return Duration::ZERO;
        }
        self.last
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or(Duration::ZERO)
    }

    fn begin(self: &Arc<Self>) -> ActivityGuard {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        ActivityGuard(self.clone())
    }
}

struct ActivityGuard(Arc<Activity>);

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        if let Ok(mut last) = self.0.last.lock() {
            *last = Instant::now();
        }
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The picker binary: `$VEXEL_FILES_BIN`, else `vexel-files` next to us, else from `PATH`.
fn files_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("VEXEL_FILES_BIN").filter(|b| !b.is_empty()) {
        return PathBuf::from(bin);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vexel-files")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("vexel-files"))
}

/// `org.freedesktop.impl.portal.Request`: `Close` ends the picker of its call.
struct Request {
    close: async_channel::Sender<()>,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) {
        let _ = self.close.try_send(());
    }
}

enum PickerResult {
    Done(ChooserOutput),
    Cancelled,
    Failed,
}

pub struct FileChooser {
    pub activity: Arc<Activity>,
}

impl FileChooser {
    /// Keep the request cancellable until both picker and result processing finish.
    async fn pick(
        &self,
        server: &ObjectServer,
        handle: &OwnedObjectPath,
        start: impl AsyncFnOnce(&AtomicU32) -> PickerResult,
        finish: impl AsyncFnOnce(ChooserOutput, async_channel::Receiver<()>) -> Option<Results>,
    ) -> (u32, Results) {
        let (close_tx, close_rx) = async_channel::bounded(1);
        match server.at(handle, Request { close: close_tx }).await {
            Ok(true) => {}
            Ok(false) => {
                // This path belongs to a different picker. In particular, its Request
                // object must stay registered so the caller can still close it.
                warn!(handle = %handle.as_str(), "duplicate picker request");
                return (RESPONSE_OTHER, Results::new());
            }
            Err(e) => {
                warn!(handle = %handle.as_str(), error = %e, "cannot export Request object");
                return (RESPONSE_OTHER, Results::new());
            }
        }
        let pid = AtomicU32::new(0);
        let cancelled = wait_for_close(close_rx.clone(), &pid);
        let response = async {
            let result = start(&pid).await;
            // Once reaped, the process group ID may be re-used during a slow export.
            pid.store(0, Ordering::SeqCst);
            match result {
                PickerResult::Done(out) => match finish(out, close_rx).await {
                    Some(results) => (RESPONSE_SUCCESS, results),
                    None => (RESPONSE_OTHER, Results::new()),
                },
                PickerResult::Cancelled => (RESPONSE_CANCELLED, Results::new()),
                PickerResult::Failed => (RESPONSE_OTHER, Results::new()),
            }
        };
        let result = future::or(cancelled, response).await;
        let _ = server.remove::<Request, _>(handle).await;
        result
    }
}

async fn wait_for_close(close: async_channel::Receiver<()>, pid: &AtomicU32) -> (u32, Results) {
    let closed = close.recv().await.is_ok();
    // Dropping a blocking task does not interrupt an ongoing filesystem call.
    // Signal that no further filenames should be checked when that call returns.
    close.close();
    // The picker runs in its own process group. Dropping the losing future reaps
    // the picker itself (kill_on_drop).
    let pid = pid.load(Ordering::SeqCst);
    if pid != 0 {
        // SAFETY: plain kill(2) on the picker's process group.
        unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
    }
    if closed {
        (RESPONSE_CANCELLED, Results::new())
    } else {
        (RESPONSE_OTHER, Results::new())
    }
}

async fn run_picker(argv: Vec<OsString>, pid: &AtomicU32) -> PickerResult {
    let bin = files_bin();
    let mut command = std::process::Command::new(&bin);
    command.args(&argv).process_group(0);
    let mut child = match async_process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            warn!(bin = %bin.display(), error = %e, "cannot start picker");
            return PickerResult::Failed;
        }
    };
    pid.store(child.id(), Ordering::SeqCst);
    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        if let Err(e) = pipe.read_to_end(&mut stdout).await {
            warn!(error = %e, "reading picker output failed");
            return PickerResult::Failed;
        }
    }
    let status = match child.status().await {
        Ok(status) => status,
        Err(e) => {
            warn!(error = %e, "waiting for picker failed");
            return PickerResult::Failed;
        }
    };
    match status.code() {
        Some(0) => {
            let out = parse_output(&String::from_utf8_lossy(&stdout));
            if out.uris.is_empty() {
                warn!("picker exited 0 without any file:// line");
                PickerResult::Failed
            } else {
                PickerResult::Done(out)
            }
        }
        Some(1) => PickerResult::Cancelled,
        _ => {
            warn!(%status, "picker failed");
            PickerResult::Failed
        }
    }
}

fn opt_owned<T>(options: &Options, key: &str) -> Option<T>
where
    T: TryFrom<OwnedValue>,
{
    options
        .get(key)
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| T::try_from(v).ok())
}

fn opt_bool(options: &Options, key: &str) -> bool {
    options
        .get(key)
        .and_then(|v| v.downcast_ref::<bool>().ok())
        .unwrap_or(false)
}

fn opt_string(options: &Options, key: &str) -> Option<String> {
    opt_owned(options, key)
}

/// Button label without the shortcut underline that apps may put into it: `_Open` becomes
/// `Open`, and `__` stands for a real underscore.
fn opt_accept_label(options: &Options) -> Option<String> {
    let label = opt_string(options, "accept_label")?;
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars();
    while let Some(c) = chars.next() {
        if c == '_' {
            out.extend(chars.next());
        } else {
            out.push(c);
        }
    }
    // Without any text the file dialog has a better name for the button.
    (!out.trim().is_empty()).then_some(out)
}

fn opt_path(options: &Options, key: &str) -> Option<PathBuf> {
    opt_owned::<Vec<u8>>(options, key).and_then(|b| decode_path_bytes(&b))
}

fn opt_choices(options: &Options) -> Vec<Choice> {
    opt_owned(options, "choices").unwrap_or_default()
}

/// Shared by OpenFile and SaveFile.
fn chooser_args(
    mode: Mode,
    parent_window: String,
    title: String,
    options: &Options,
) -> ChooserArgs {
    let mut filters: Vec<Filter> = opt_owned(options, "filters").unwrap_or_default();
    let current_filter =
        resolve_current_filter(&mut filters, opt_owned::<Filter>(options, "current_filter"));
    let save = mode == Mode::Save;
    ChooserArgs {
        mode,
        multiple: !save && opt_bool(options, "multiple"),
        directory: !save && opt_bool(options, "directory"),
        title,
        accept_label: opt_accept_label(options),
        current_name: opt_string(options, "current_name").filter(|_| save),
        current_folder: opt_path(options, "current_folder"),
        current_file: opt_path(options, "current_file").filter(|_| save),
        filters,
        current_filter,
        choices: opt_choices(options),
        parent_window,
    }
}

fn value<'a>(v: impl Into<Value<'a>>) -> OwnedValue {
    // Only plain strings/arrays/structs go in here, which never hold file descriptors.
    OwnedValue::try_from(v.into()).expect("value without fds")
}

fn insert_choices(results: &mut Results, requested: &[Choice], out: &ChooserOutput) {
    if !requested.is_empty() {
        results.insert(
            "choices".into(),
            value(merge_choices(requested, &out.choices)),
        );
    }
}

/// Results of OpenFile/SaveFile.
fn file_results(args: &ChooserArgs, mut out: ChooserOutput, writable: bool) -> Results {
    let mut results = Results::new();
    if args.mode == Mode::Save {
        out.uris.truncate(1);
    }
    insert_choices(&mut results, &args.choices, &out);
    if let Some(filter) = out.filter.and_then(|i| args.filters.get(i)) {
        results.insert("current_filter".into(), value(filter.clone()));
    }
    if writable {
        results.insert("writable".into(), value(true));
    }
    results.insert("uris".into(), value(out.uris));
    results
}

fn export_results(
    out: ChooserOutput,
    choices: &[Choice],
    names: &[OsString],
    closed: &async_channel::Receiver<()>,
) -> Option<Results> {
    if closed.is_closed() {
        return None;
    }
    let folder = uri_to_path(out.uris.first()?)?;
    let mut results = Results::new();
    insert_choices(&mut results, choices, &out);
    let dir = CString::new(folder.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: dir is a NUL-terminated directory path.
    let max = usize::try_from(unsafe { libc::pathconf(dir.as_ptr(), libc::_PC_NAME_MAX) })
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(255);
    let uris = save_files_uris(&folder, names, max, |p| {
        if closed.is_closed() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        match p.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    })
    .map_err(|e| {
        if !closed.is_closed() {
            warn!(error = %e, "cannot check export names");
        }
    })
    .ok()?;
    results.insert("uris".into(), value(uris));
    Some(results)
}

#[interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl FileChooser {
    async fn open_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let _guard = self.activity.begin();
        info!(app_id, "OpenFile");
        let args = chooser_args(Mode::Open, parent_window, title, &options);
        self.pick(
            server,
            &handle,
            async |pid| run_picker(args.to_argv(), pid).await,
            async |out, _| Some(file_results(&args, out, true)),
        )
        .await
    }

    async fn save_file(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let _guard = self.activity.begin();
        info!(app_id, "SaveFile");
        let args = chooser_args(Mode::Save, parent_window, title, &options);
        self.pick(
            server,
            &handle,
            async |pid| run_picker(args.to_argv(), pid).await,
            async |out, _| Some(file_results(&args, out, false)),
        )
        .await
    }

    /// The user picks a folder; the result is `folder/<name>` for every proposed name.
    async fn save_files(
        &self,
        #[zbus(object_server)] server: &ObjectServer,
        handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        title: String,
        options: Options,
    ) -> (u32, Results) {
        let _guard = self.activity.begin();
        info!(app_id, "SaveFiles");
        let names =
            decode_file_names(&opt_owned::<Vec<Vec<u8>>>(&options, "files").unwrap_or_default());
        let args = ChooserArgs {
            mode: Mode::Open,
            directory: true,
            title,
            accept_label: opt_accept_label(&options),
            current_folder: opt_path(&options, "current_folder"),
            choices: opt_choices(&options),
            parent_window,
            ..Default::default()
        };
        let argv = args.to_argv();
        self.pick(
            server,
            &handle,
            async move |pid| run_picker(argv, pid).await,
            // Checking thousands of names on a network mount must not stop D-Bus
            // dispatch for other dialogs.
            async move |out, closed| {
                blocking::unblock(move || export_results(out, &args.choices, &names, &closed)).await
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duplicate_handle_leaves_the_original_dialog_reachable() {
        future::block_on(async {
            let (end, _peer) = zbus::connection::socket::Channel::pair();
            let conn = zbus::connection::Builder::authenticated_socket(end, zbus::Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .await
                .unwrap();
            let server = conn.object_server();
            let handle = OwnedObjectPath::try_from("/desktop/request/1").unwrap();
            let (close, waiting) = async_channel::bounded(1);
            assert!(server.at(&handle, Request { close }).await.unwrap());
            let chooser = FileChooser {
                activity: Arc::new(Activity::new()),
            };
            let result = chooser
                .pick(
                    server,
                    &handle,
                    async |_| unreachable!(),
                    async |_, _| unreachable!(),
                )
                .await;
            assert_eq!(result.0, RESPONSE_OTHER);
            let original = server.interface::<_, Request>(&handle).await.unwrap();
            original.get().await.close();
            let closed = wait_for_close(waiting, &AtomicU32::new(0)).await;
            assert_eq!(closed.0, RESPONSE_CANCELLED);
        });
    }

    #[test]
    fn save_files_remains_cancellable_while_checking_output_names() {
        future::block_on(async {
            let (end, _peer) = zbus::connection::socket::Channel::pair();
            let conn = zbus::connection::Builder::authenticated_socket(end, zbus::Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .await
                .unwrap();
            let server = conn.object_server();
            let handle = OwnedObjectPath::try_from("/desktop/request/2").unwrap();
            let chooser = FileChooser {
                activity: Arc::new(Activity::new()),
            };
            let (response, results) = chooser
                .pick(
                    server,
                    &handle,
                    async |_| PickerResult::Done(parse_output("file:///tmp")),
                    async |_, _| {
                        let request = server.interface::<_, Request>(&handle).await.unwrap();
                        request.get().await.close();
                        future::yield_now().await;
                        Some(Results::new())
                    },
                )
                .await;
            assert_eq!(response, RESPONSE_CANCELLED);
            assert!(results.is_empty());
            assert!(server.interface::<_, Request>(&handle).await.is_err());

            let (response, results) = chooser
                .pick(
                    server,
                    &handle,
                    async |_| PickerResult::Done(parse_output("file:///tmp")),
                    async |out, closed| export_results(out, &[], &["report".into()], &closed),
                )
                .await;
            assert_eq!(response, RESPONSE_SUCCESS);
            assert!(results.contains_key("uris"));
        });
    }

    #[test]
    fn the_portal_stays_alive_until_the_last_response_is_ready() {
        let activity = Arc::new(Activity::new());
        let first = activity.begin();
        let second = activity.begin();
        assert_eq!(activity.in_flight(), 2);
        drop(first);
        assert_eq!(activity.idle_for(), Duration::ZERO);
        drop(second);
        assert_eq!(activity.in_flight(), 0);
    }

    #[test]
    fn the_accept_label_loses_its_shortcut_underline() {
        let label = |raw: &str| {
            let options = Options::from([("accept_label".to_string(), value(raw))]);
            chooser_args(Mode::Open, String::new(), String::new(), &options).accept_label
        };
        assert_eq!(label("_Öffnen").as_deref(), Some("Öffnen"));
        assert_eq!(
            label("Speichern _unter").as_deref(),
            Some("Speichern unter")
        );
        assert_eq!(label("a__b").as_deref(), Some("a_b"));
        assert_eq!(label("Öffnen_").as_deref(), Some("Öffnen"));
        assert_eq!(label("Importieren").as_deref(), Some("Importieren"));
        assert_eq!(label(""), None);
        assert_eq!(label("_"), None);
    }
}
