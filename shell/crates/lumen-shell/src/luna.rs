//! The TV's launcher: the apps and inputs LG's Home shows, from luna (webOS's
//! service bus) through `libluna-service2`, loaded at run time
//! (docs/specs/shell-mvp.md, "B3"). The shell runs in the app's jail, where
//! `/usr/bin/luna-send` cannot be executed.
//!
//! * `listLaunchPoints` is LG's Home bar: its apps in its order, with titles,
//!   colours and absolute icon paths. On the B9 it holds no inputs.
//! * `listApps` gives each app's folder, which its icon must stay inside.
//! * `getAllInputStatus` gives the inputs, with the names the owner gave them.
//!
//! LG's Home is not a launch point (its appinfo says `visible: false`), so the
//! shell adds it as "LG Home", last among the apps: with Lumen as the TV's
//! Home, it is the way back to LG's (takeover/README.md).
//!
//! IDs, titles, icon paths and colours come from other apps' appinfo, so they
//! are checked, cleaned and confined here before the shell sees them.
//!
//! The jail cannot read most icons where luna says they are, so lumend,
//! root's daemon, copies them into Lumen's own folder, each at its own
//! path under `ICON_COPY` (docs/specs/icons.md). An icon is confined to
//! its folder there too. The launcher asks lumend for a copy after its
//! first list, and lists again when a new one is made. The Privacy panel's
//! read is lumend's too (`lumend.rs`).

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::ScopedJoinHandle;
use std::time::{Duration, Instant};

use libloading::Library;
use lumen_core::apps::{
    App, AppId, AppKind, LG_HOME, LG_HOME_TITLE, LaunchError, Launcher, clean_title,
};
use lumen_core::privacy;
use lumend_proto::{GuardMode, Icons};
use serde_json::{Value, json};

use crate::info;
use crate::lumend::{Answer, Ask, Link, Lumend};

/// This app, which the list leaves out.
pub const SELF_ID: &str = "io.github.sunnyside007.lumen.shell";
/// Apps pinned first, in this order, ahead of LG's.
pub const PINNED: &[&str] = &["com.beb.plxnative"];
/// Where webOS keeps the input icons `getAllInputStatus` names. An input's
/// icon must stay inside it.
const INPUT_ICONS: &str = "/usr/palm/plugins/inputapps";
/// How long one call may take before it counts as failed.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// The largest reply kept. `listApps` is 170 KB on the B9.
const MAX_REPLY: usize = 4 << 20;
/// The longest app ID kept: an app's folder is named after its ID, so it is
/// no longer than a file name.
const MAX_ID_BYTES: usize = 255;
/// luna-service2 (3.21.2 on the B9), and the glib its replies arrive through.
const LIBRARY: &str = "libluna-service2.so.3";
const GLIB: &str = "libglib-2.0.so.0";
/// How long a call waiting for its reply sleeps when nothing came in.
const POLL: Duration = Duration::from_millis(1);

const LIST_LAUNCH_POINTS: &str = "luna://com.webos.applicationManager/listLaunchPoints";
const LIST_APPS: &str = "luna://com.webos.applicationManager/listApps";
const LIST_INPUTS: &str = "luna://com.webos.service.eim/getAllInputStatus";
const LAUNCH: &str = "luna://com.webos.applicationManager/launch";

/// LG's icons, copied by lumend into Lumen's folder on the TV, which the
/// jail mounts: each at its own absolute path under this folder. lumend
/// makes the first copy when its icons part is on (docs/specs/icons.md).
const ICON_COPY: &str =
    "/media/developer/apps/usr/palm/applications/io.github.sunnyside007.lumen.shell/lg-icons";

/// One call on the bus: a request and its single reply.
pub trait Bus: Sync {
    fn call(&self, uri: &str, payload: &Value) -> Result<Value, String>;
}

// libluna-service2's types, as lunaservice.h declares them. `watch.rs` (the
// subscriptions) shares them and the `Api` and `Client` below.
pub(crate) type LsHandle = c_void;
pub(crate) type LsMessage = c_void;
pub(crate) type LsMessageToken = c_ulong;
pub(crate) type GMainContext = c_void;
pub(crate) type FilterFunc =
    unsafe extern "C" fn(*mut LsHandle, *mut LsMessage, *mut c_void) -> bool;
/// `LSCall` and `LSCallOneReply` have the same prototype.
pub(crate) type CallFn = unsafe extern "C" fn(
    *mut LsHandle,
    *const c_char,
    *const c_char,
    FilterFunc,
    *mut c_void,
    *mut LsMessageToken,
    *mut LsError,
) -> bool;

/// `LSError`: initialised, filled in and freed by the library.
#[repr(C)]
pub(crate) struct LsError {
    error_code: c_int,
    message: *mut c_char,
    file: *const c_char,
    line: c_int,
    func: *const c_char,
    padding: *mut c_void,
    magic: c_ulong,
}

impl LsError {
    fn empty() -> Self {
        Self {
            error_code: 0,
            message: std::ptr::null_mut(),
            file: std::ptr::null(),
            line: 0,
            func: std::ptr::null(),
            padding: std::ptr::null_mut(),
            magic: 0,
        }
    }

    /// The library's message, on one line, and its code.
    fn text(&self) -> String {
        if self.message.is_null() {
            return format!("error {}", self.error_code);
        }
        // SAFETY: a set LSError's message is a NUL-terminated string, owned
        // by the error until LSErrorFree.
        let message = unsafe { CStr::from_ptr(self.message) }.to_string_lossy();
        let message: String = message
            .trim()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        format!("{message} (error {})", self.error_code)
    }
}

/// The functions of libluna-service2 and glib that the bus and the watch call.
pub(crate) struct Api {
    error_init: unsafe extern "C" fn(*mut LsError) -> bool,
    error_free: unsafe extern "C" fn(*mut LsError),
    register: unsafe extern "C" fn(*const c_char, *mut *mut LsHandle, *mut LsError) -> bool,
    unregister: unsafe extern "C" fn(*mut LsHandle, *mut LsError) -> bool,
    attach: unsafe extern "C" fn(*mut LsHandle, *mut GMainContext, *mut LsError) -> bool,
    /// `LSCallOneReply`: one request, one reply.
    pub(crate) call_one_reply: CallFn,
    /// `LSCall`: a subscription, answered until it is cancelled or the client
    /// unregisters.
    pub(crate) call: CallFn,
    cancel: unsafe extern "C" fn(*mut LsHandle, LsMessageToken, *mut LsError) -> bool,
    pub(crate) payload: unsafe extern "C" fn(*mut LsMessage) -> *const c_char,
    context_new: unsafe extern "C" fn() -> *mut GMainContext,
    pub(crate) context_iteration: unsafe extern "C" fn(*mut GMainContext, c_int) -> c_int,
    context_unref: unsafe extern "C" fn(*mut GMainContext),
    /// `g_main_context_wakeup`: makes a blocking iteration return. Safe from
    /// any thread.
    pub(crate) context_wakeup: unsafe extern "C" fn(*mut GMainContext),
    /// Held so every function above stays valid; none in tests.
    _libs: Vec<Library>,
}

/// Copies a symbol out of `lib`, which is `file`, as a function pointer.
///
/// # Safety
/// `T` must be the exact `extern "C"` function-pointer type of `name`.
unsafe fn sym<T: Copy>(lib: &Library, file: &str, name: &[u8]) -> Result<T, String> {
    // SAFETY: forwarded from the caller: T matches the symbol's real type.
    unsafe { lib.get::<T>(name) }.map(|s| *s).map_err(|e| {
        let shown = String::from_utf8_lossy(name.strip_suffix(b"\0").unwrap_or(name));
        format!("{file} has no {shown}: {e}")
    })
}

impl Api {
    pub(crate) fn load() -> Result<Self, String> {
        let open = |file: &str| {
            // SAFETY: loading either library runs only its own initialisers,
            // which have no preconditions. glib is luna's own dependency, so
            // it is already loaded by then.
            unsafe { Library::new(file) }.map_err(|e| format!("{file}: {e}"))
        };
        let luna = open(LIBRARY)?;
        let glib = open(GLIB)?;
        let (l, g) = (LIBRARY, GLIB);
        // SAFETY: each type below is the C prototype of the named function,
        // from luna-service2 3.21's lunaservice.h and glib's gmain.h.
        unsafe {
            Ok(Self {
                error_init: sym(&luna, l, b"LSErrorInit\0")?,
                error_free: sym(&luna, l, b"LSErrorFree\0")?,
                register: sym(&luna, l, b"LSRegister\0")?,
                unregister: sym(&luna, l, b"LSUnregister\0")?,
                attach: sym(&luna, l, b"LSGmainContextAttach\0")?,
                call_one_reply: sym(&luna, l, b"LSCallOneReply\0")?,
                call: sym(&luna, l, b"LSCall\0")?,
                cancel: sym(&luna, l, b"LSCallCancel\0")?,
                payload: sym(&luna, l, b"LSMessageGetPayload\0")?,
                context_new: sym(&glib, g, b"g_main_context_new\0")?,
                context_iteration: sym(&glib, g, b"g_main_context_iteration\0")?,
                context_unref: sym(&glib, g, b"g_main_context_unref\0")?,
                context_wakeup: sym(&glib, g, b"g_main_context_wakeup\0")?,
                _libs: vec![luna, glib],
            })
        }
    }

    /// Runs one library function with a fresh `LSError`, turning a failure
    /// into the library's message.
    pub(crate) fn checked(
        &self,
        what: &str,
        op: impl FnOnce(*mut LsError) -> bool,
    ) -> Result<(), String> {
        let mut error = LsError::empty();
        // SAFETY: `error` is an LSError for the library to initialise.
        unsafe { (self.error_init)(&mut error) };
        let result = if op(&mut error) {
            Ok(())
        } else {
            Err(format!("{what} failed: {}", error.text()))
        };
        // SAFETY: initialised above; this frees its message, if it has one.
        unsafe { (self.error_free)(&mut error) };
        result
    }
}

/// An anonymous client on the bus, dispatched on a glib context of its own,
/// and unregistered on drop. Anonymous is the registration the hub takes
/// from an app's jail on webOS 4.10 (plx-native measured it; see the spec).
pub(crate) struct Client<'a> {
    api: &'a Api,
    pub(crate) handle: *mut LsHandle,
    pub(crate) context: *mut GMainContext,
}

impl<'a> Client<'a> {
    pub(crate) fn register(api: &'a Api) -> Result<Self, String> {
        Self::register_as(api, None)
    }

    /// A client under `name`, or anonymous with `None`. Only the shell's
    /// own lifecycle registration takes a name, its app id, which its role
    /// allows (b9.md, "Platform"): the app manager finds the caller by it.
    pub(crate) fn register_as(api: &'a Api, name: Option<&str>) -> Result<Self, String> {
        let name = name
            .map(CString::new)
            .transpose()
            .map_err(|_| "a bus name with a NUL byte".to_owned())?;
        // SAFETY: no arguments; the new context is owned here.
        let context = unsafe { (api.context_new)() };
        if context.is_null() {
            return Err("no glib context".to_owned());
        }
        let mut handle = std::ptr::null_mut();
        let registered = api.checked("registering on the bus", |error| {
            let name = name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
            // SAFETY: `name` is null (an anonymous client) or a C string that
            // outlives the call, which copies it; `handle` and `error` are
            // valid for the library to write.
            unsafe { (api.register)(name, &mut handle, error) }
        });
        if let Err(e) = registered {
            // SAFETY: the context is ours, and nothing is attached to it.
            unsafe { (api.context_unref)(context) };
            return Err(e);
        }
        let client = Self {
            api,
            handle,
            context,
        };
        api.checked("attaching to glib", |error| {
            // SAFETY: the handle and the context are live, and both this
            // client's.
            unsafe { (api.attach)(handle, context, error) }
        })?;
        Ok(client)
    }
}

impl Drop for Client<'_> {
    fn drop(&mut self) {
        let api = self.api;
        let unregistered = api.checked("unregistering", |error| {
            // SAFETY: the handle is live, and used from this thread only.
            unsafe { (api.unregister)(self.handle, error) }
        });
        match unregistered {
            Ok(()) => {
                // SAFETY: unregistering detached the handle, so nothing uses
                // the context any more.
                unsafe { (api.context_unref)(self.context) };
            }
            // The handle may still be attached to it: the context is leaked.
            Err(e) => info!("luna: {e}; leaking its glib context"),
        }
    }
}

/// Where `on_reply` leaves a call's reply, through the call's `ctx`.
struct Slot {
    payload: unsafe extern "C" fn(*mut LsMessage) -> *const c_char,
    reply: Option<Result<Vec<u8>, String>>,
}

/// The `LSFilterFunc` of a one-reply call: copies the reply into its slot.
///
/// # Safety
/// `ctx` is a live `Slot` that nothing else touches during the call, and
/// `message` a live message.
unsafe extern "C" fn on_reply(_: *mut LsHandle, message: *mut LsMessage, ctx: *mut c_void) -> bool {
    // SAFETY: forwarded from the caller.
    let slot = unsafe { &mut *ctx.cast::<Slot>() };
    // SAFETY: forwarded from the caller.
    let payload = unsafe { (slot.payload)(message) };
    let reply = if payload.is_null() {
        Err("a reply without a payload".to_owned())
    } else {
        // SAFETY: a message's payload is a NUL-terminated string that lives
        // as long as the message.
        let bytes = unsafe { CStr::from_ptr(payload) }.to_bytes();
        if bytes.len() > MAX_REPLY {
            Err(format!("a reply over {MAX_REPLY} bytes"))
        } else {
            Ok(bytes.to_vec())
        }
    };
    if slot.reply.is_none() {
        slot.reply = Some(reply);
    }
    true
}

/// The bus through libluna-service2: one anonymous client a call, like the
/// one process a call `luna-send` would have been.
pub struct Ls2 {
    /// The library, or why it could not be loaded.
    api: Result<Api, String>,
    timeout: Duration,
}

impl Ls2 {
    /// The TV's library, loaded once. Without it, every call fails with the
    /// reason.
    pub fn system() -> Self {
        let api = Api::load();
        match &api {
            Ok(_) => info!("luna through {LIBRARY}"),
            Err(e) => info!("no luna: {e}"),
        }
        Self {
            api,
            timeout: CALL_TIMEOUT,
        }
    }
}

impl Bus for Ls2 {
    fn call(&self, uri: &str, payload: &Value) -> Result<Value, String> {
        self.call_for(uri, payload, self.timeout)
    }
}

impl Ls2 {
    /// One call, waiting up to `timeout` for its reply.
    fn call_for(&self, uri: &str, payload: &Value, timeout: Duration) -> Result<Value, String> {
        let api = self.api.as_ref().map_err(String::clone)?;
        let uri = CString::new(uri).map_err(|_| "a URI with a NUL byte".to_owned())?;
        // serde_json writes a NUL inside a string as \u0000, so this holds.
        let payload = CString::new(payload.to_string())
            .map_err(|_| "a payload with a NUL byte".to_owned())?;
        let client = Client::register(api)?;
        let slot = Box::into_raw(Box::new(Slot {
            payload: api.payload,
            reply: None,
        }));
        let mut token: LsMessageToken = 0;
        let sent = api.checked("calling", |error| {
            // SAFETY: the handle is live; the library copies the URI and the
            // payload; `on_reply` is an LSFilterFunc, and its `ctx`, the
            // slot, stays valid until the reply is in or the call cancelled.
            unsafe {
                (api.call_one_reply)(
                    client.handle,
                    uri.as_ptr(),
                    payload.as_ptr(),
                    on_reply,
                    slot.cast(),
                    &mut token,
                    error,
                )
            }
        });
        if let Err(e) = sent {
            // SAFETY: no call was made, so nothing else holds the slot.
            drop(unsafe { Box::from_raw(slot) });
            return Err(e);
        }
        // SAFETY: the slot is valid until it is taken back below, and only
        // `on_reply` writes to it, on this thread, inside `context_iteration`.
        let answered = || unsafe { (*slot).reply.is_some() };
        let deadline = Instant::now() + timeout;
        while !answered() && Instant::now() < deadline {
            // SAFETY: the client's own context, dispatched from this thread
            // only; 0 asks it not to block.
            if unsafe { (api.context_iteration)(client.context, 0) } == 0 {
                std::thread::sleep(POLL);
            }
        }
        let no_reply = || format!("no reply in {} ms", timeout.as_millis());
        if !answered() {
            let cancelled = api.checked("cancelling", |error| {
                // SAFETY: the handle is live, and the token its open call's.
                unsafe { (api.cancel)(client.handle, token, error) }
            });
            if let Err(e) = cancelled {
                // The call is still open and could yet write to the slot,
                // through the client: both are leaked rather than freed
                // under it.
                info!("luna: {e}; leaking the call");
                std::mem::forget(client);
                return Err(no_reply());
            }
        }
        drop(client);
        // SAFETY: the call was answered or cancelled, so the library no
        // longer holds the slot.
        let slot = unsafe { Box::from_raw(slot) };
        let reply = slot.reply.unwrap_or_else(|| Err(no_reply()))?;
        serde_json::from_slice(&reply).map_err(|e| format!("unreadable reply: {e}"))
    }
}

/// A reply's error, unless it says it succeeded.
fn check(reply: &Value) -> Result<(), String> {
    if reply.get("returnValue").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let text =
        str_field(reply, "errorText").map_or_else(|| "no reason given".to_owned(), clean_title);
    Err(text)
}

fn list<'a>(reply: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    reply
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// A string field, if present and not empty.
fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// An app ID as webOS makes them: printable ASCII without spaces, and no
/// longer than `MAX_ID_BYTES`. IDs reach the log and `launch` as they are.
fn plausible_id(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES && id.bytes().all(|b| b.is_ascii_graphic())
}

/// `#rrggbb`, in either case, as RGB.
fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    Some([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8])
}

/// `path` (absolute, or relative to `folder`) with its links and `..`
/// resolved, if it is still inside `folder`.
pub fn confine(path: &Path, folder: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(folder.join(path)).ok()?;
    let folder = std::fs::canonicalize(folder).ok()?;
    real.starts_with(&folder).then_some(real)
}

/// Where `path` sits in the copy: an absolute path under `copy`, a relative
/// one as it is (it is then resolved against a folder in the copy).
fn in_copy(path: &Path, copy: &Path) -> PathBuf {
    match path.strip_prefix("/") {
        Ok(rest) => copy.join(rest),
        Err(_) => path.to_owned(),
    }
}

/// `confine`, then, if `copy` is given, `confine` of the same icon and
/// folder in the copy: the icon where it is, else LG's icon copied. The
/// folder in the copy must itself stay inside the copy, so a `folderPath`
/// with `..` in it cannot lead out.
fn confine_or_copied(copy: Option<&Path>) -> impl Fn(&Path, &Path) -> Option<PathBuf> + '_ {
    move |path, folder| {
        confine(path, folder).or_else(|| {
            let copy = copy?;
            let folder = confine(&in_copy(folder, copy), copy)?;
            confine(&in_copy(path, copy), &folder)
        })
    }
}

/// What `listApps` says about one app.
struct AppInfo {
    folder: Option<PathBuf>,
    color: Option<[u8; 3]>,
}

fn app_infos(reply: &Value) -> HashMap<&str, AppInfo> {
    list(reply, "apps")
        .filter_map(|app| {
            let info = AppInfo {
                folder: str_field(app, "folderPath")
                    .filter(|p| p.starts_with('/'))
                    .map(PathBuf::from),
                color: str_field(app, "iconColor").and_then(parse_color),
            };
            Some((str_field(app, "id")?, info))
        })
        .collect()
}

/// A tile, and the parameters launching it sends.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    app: App,
    params: Value,
}

/// What `entries` left out, for the log.
#[derive(Debug, Default, PartialEq)]
struct Skipped {
    /// Launch points without a plausible ID, others than an app's own
    /// (bookmarks, channels), and repeats of an app already listed.
    launch_points: usize,
    /// Inputs with nothing connected.
    inputs: usize,
}

/// The icon an app's entry names, confined to `folder`: the 130 px one, which
/// a tile draws at up to 138 px, else the 80.
fn icon_of(
    entry: &Value,
    folder: &Path,
    confine: &dyn Fn(&Path, &Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    ["largeIcon", "icon"]
        .iter()
        .filter_map(|key| str_field(entry, key))
        .find_map(|path| confine(Path::new(path), folder))
}

/// LG's Home as a tile. It is there whatever `listApps` said: it is the way
/// back to LG's Home, and LG's system image always has it. Its icon and
/// colour come from its `listApps` entry, if there is one; the jail cannot
/// read its folder, so the icon comes from the icon copy, which lumend
/// gives it.
fn lg_home(apps: &Value, confine: &dyn Fn(&Path, &Path) -> Option<PathBuf>) -> Entry {
    let entry = list(apps, "apps").find(|app| str_field(app, "id") == Some(LG_HOME));
    let icon = entry.and_then(|entry| {
        let folder = str_field(entry, "folderPath").filter(|p| p.starts_with('/'))?;
        icon_of(entry, Path::new(folder), confine)
    });
    Entry {
        app: App {
            id: AppId::new(LG_HOME),
            title: LG_HOME_TITLE.to_owned(),
            kind: AppKind::App,
            icon,
            color: entry
                .and_then(|entry| str_field(entry, "iconColor"))
                .and_then(parse_color),
        },
        params: json!({}),
    }
}

/// Turns the three replies into tiles: the pinned apps, then the rest of
/// LG's launch points in its order, then LG's Home unless a launch point is
/// it, then the connected inputs. `confine` returns an icon's path only if it
/// stays inside the given folder.
fn entries(
    points: &Value,
    apps: &Value,
    inputs: &Value,
    confine: &dyn Fn(&Path, &Path) -> Option<PathBuf>,
) -> (Vec<Entry>, Skipped) {
    let infos = app_infos(apps);
    let mut seen = HashSet::new();
    let mut skipped = Skipped::default();
    let mut out = Vec::new();
    for point in list(points, "launchPoints") {
        let Some(id) = str_field(point, "id").filter(|id| plausible_id(id)) else {
            skipped.launch_points += 1;
            continue;
        };
        let lptype = str_field(point, "lptype").unwrap_or("default");
        if id == SELF_ID {
            continue;
        }
        if lptype != "default" || !seen.insert(id.to_owned()) {
            skipped.launch_points += 1;
            continue;
        }
        let info = infos.get(id);
        let folder = info.and_then(|i| i.folder.as_deref());
        let icon = folder.and_then(|folder| icon_of(point, folder, confine));
        let color = str_field(point, "iconColor")
            .and_then(parse_color)
            .or_else(|| info.and_then(|i| i.color));
        let params = point
            .get("params")
            .filter(|p| p.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        out.push(Entry {
            app: App {
                id: AppId::new(id),
                title: title_or_id(str_field(point, "title"), id),
                kind: AppKind::App,
                icon,
                color,
            },
            params,
        });
    }
    // Stable, so the rest keep LG's order.
    out.sort_by_key(|e| {
        PINNED
            .iter()
            .position(|&p| p == e.app.id.as_str())
            .unwrap_or(PINNED.len())
    });
    if seen.insert(LG_HOME.to_owned()) {
        out.push(lg_home(apps, confine));
    }

    for device in list(inputs, "devices") {
        let Some(id) = str_field(device, "appId").filter(|id| plausible_id(id)) else {
            continue;
        };
        if device.get("connected").and_then(Value::as_bool) != Some(true) {
            skipped.inputs += 1;
            continue;
        }
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let icon = str_field(device, "iconPrefix")
            .zip(str_field(device, "icon"))
            .and_then(|(prefix, name)| {
                confine(&Path::new(prefix).join(name), Path::new(INPUT_ICONS))
            });
        out.push(Entry {
            app: App {
                id: AppId::new(id),
                title: title_or_id(str_field(device, "label"), id),
                kind: AppKind::Input,
                icon,
                color: infos.get(id).and_then(|i| i.color),
            },
            params: json!({}),
        });
    }
    (out, skipped)
}

/// A call made on a thread of its own, or an error if the thread could not
/// start or panicked.
fn joined<T>(spawned: io::Result<ScopedJoinHandle<'_, Result<T, String>>>) -> Result<T, String> {
    match spawned {
        Ok(handle) => handle
            .join()
            .unwrap_or_else(|_| Err("the call's thread panicked".to_owned())),
        Err(e) => {
            info!("no thread for a luna call: {e}");
            Err(e.to_string())
        }
    }
}

fn title_or_id(title: Option<&str>, id: &str) -> String {
    let title = title.map(clean_title).unwrap_or_default();
    if title.is_empty() {
        clean_title(id)
    } else {
        title
    }
}

/// One call, checked and timed for the log.
fn timed_call(bus: &dyn Bus, uri: &str, payload: &Value) -> Result<Value, String> {
    timed(uri, || bus.call(uri, payload))
}

/// `call`'s reply to `uri`, checked and timed for the log.
fn timed(uri: &str, call: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    let started = Instant::now();
    let reply = call().and_then(|reply| {
        check(&reply)?;
        Ok(reply)
    });
    let method = uri.rsplit('/').next().unwrap_or(uri);
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    match &reply {
        Ok(_) => info!("luna {method}: {ms:.0} ms"),
        Err(e) => info!("luna {method} failed after {ms:.0} ms: {e}"),
    }
    reply
}

/// One list: the tiles, what was left out, and whether the icon copy was
/// there to take icons from.
struct Listed {
    entries: Vec<Entry>,
    skipped: Skipped,
    copy: bool,
}

/// Asks for the three lists at once. Without launch points there is
/// nothing to show; without `listApps` no icon can be confined, so the
/// tiles show letters; without the inputs there are only apps. Icons the
/// jail cannot read come from the icon copy, if there is one.
fn list_all(bus: &dyn Bus, icon_copy: &Path) -> Result<Listed, String> {
    let ask = &json!({});
    let (points, apps, inputs) = std::thread::scope(|s| {
        let spawn = move |uri: &'static str| {
            std::thread::Builder::new().spawn_scoped(s, move || timed_call(bus, uri, ask))
        };
        let apps = spawn(LIST_APPS);
        let inputs = spawn(LIST_INPUTS);
        let points = timed_call(bus, LIST_LAUNCH_POINTS, ask);
        (points, joined(apps), joined(inputs))
    });
    let points = points?;
    let apps = apps.unwrap_or_else(|_| json!({}));
    let inputs = inputs.unwrap_or_else(|_| json!({}));
    let copy = icon_copy.is_dir().then_some(icon_copy);
    let (entries, skipped) = entries(&points, &apps, &inputs, &confine_or_copied(copy));
    Ok(Listed {
        entries,
        skipped,
        copy: copy.is_some(),
    })
}

/// The panel's state from lumend's answer.
fn privacy_state(p: lumend_proto::Privacy) -> privacy::State {
    privacy::State {
        guard: p.guard.map(|g| privacy::Guard {
            mode: match g.mode {
                GuardMode::Log => privacy::Mode::Log,
                GuardMode::Block => privacy::Mode::Block,
                GuardMode::Other => privacy::Mode::Other,
            },
            lookups_today: u64::from(g.lookups_today),
            blocked_today: u64::from(g.blocked_today),
            would_block_today: u64::from(g.would_block_today),
            running: g.running,
        }),
        port_closed: p.port_closed,
        jobs_running: p.jobs_running.map(usize::from),
    }
}

/// lumend's answer to `icons`, for the log: the bench waits for this line
/// after an install (`tools/bench.sh`).
fn describe_icons(answer: &Result<Icons, String>) -> String {
    match answer {
        Ok(Icons::Changed { copied, refused }) => {
            format!("changed, {copied} copied, {refused} refused")
        }
        Ok(Icons::Unchanged) => "unchanged".to_owned(),
        Ok(Icons::Busy) => "busy (another copy runs)".to_owned(),
        Ok(Icons::Recent) => "made moments ago".to_owned(),
        Ok(Icons::Failed(fault)) => format!("FAILED ({fault:?})"),
        Ok(Icons::Off) => "off in lumend.conf".to_owned(),
        // Sent, and nothing came back in time.
        Err(why) if why == "no answer" => "asked, no answer in time".to_owned(),
        Err(why) => format!("no answer: {why}"),
    }
}

/// Whether lumend's answer to `icons` means the jail may read icons the
/// list did not have: a copy made now or moments ago, or one found
/// unchanged when the list found none.
fn wants_relist(answer: &Result<Icons, String>, listed_with_copy: bool) -> bool {
    match answer {
        Ok(Icons::Changed { .. } | Icons::Recent) => true,
        Ok(Icons::Unchanged) => !listed_with_copy,
        _ => false,
    }
}

/// How long after each answer that says nothing of a copy the launcher
/// asks again: lumend missing or refusing (a socket made again as the
/// shell starts), silent, or another copy under way. Then it stops; lumend
/// still says unasked when a copy changes Lumen's folder.
const ASK_AGAIN: [Duration; 3] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(90),
];

/// Whether an answer to `icons` is worth asking again: one that said
/// nothing of the copy. A copy that failed, or `icons` off, is lumend's to
/// try again, and it says when one works.
fn wants_ask_again(answer: &Result<Icons, String>) -> bool {
    matches!(answer, Err(_) | Ok(Icons::Busy))
}

/// After the kept connection ends (lumend stopped or started again), how
/// often the launcher asks for the copy, which connects again, and how
/// many times while no lumend answers: once one does, it hears lumend's
/// unasked word again, and the answer may bring a new list.
const REDIAL: Duration = Duration::from_secs(30);
const REDIALS: usize = 10;

/// Lists and launches through luna, and asks lumend for the icon copy and
/// the Privacy panel's read.
pub struct LunaLauncher<B: Bus = Ls2> {
    /// Shared with the thread that lists again.
    bus: Arc<B>,
    /// Each tile's launch parameters, from the last list.
    params: HashMap<AppId, Value>,
    /// The icon copy's folder: `ICON_COPY`, but for tests.
    icon_copy: PathBuf,
    lumend: Box<dyn Link>,
    /// Whether the copy was asked for: after the first list, and again
    /// (`ASK_AGAIN`) after an answer that said nothing of it.
    icons_asked: bool,
    /// The copy's answer is still to come.
    icons_waiting: bool,
    /// When to ask for the copy again, and how many times it was.
    ask_again_at: Option<Instant>,
    asked_again: usize,
    /// Since the kept connection ended: the asks made to connect again
    /// (`REDIAL`), until lumend answers one.
    redials: Option<usize>,
    /// Whether the last list took icons from a copy.
    listed_with_copy: bool,
    /// The list made again once the copy changed, on its way.
    relist: Option<Receiver<Result<Listed, String>>>,
    /// Word of a copy came while that list was on its way: another after.
    relist_again: bool,
    /// A Privacy read is under way.
    privacy_asked: bool,
    /// Its answer, until taken.
    privacy: Option<Result<privacy::State, String>>,
}

impl<B: Bus> LunaLauncher<B> {
    /// The launcher on `bus`, with lumend over its socket in the jail.
    pub fn new(bus: B) -> Self {
        Self::with_link(bus, Box::new(Lumend::system()))
    }

    pub fn with_link(bus: B, lumend: Box<dyn Link>) -> Self {
        Self {
            bus: Arc::new(bus),
            params: HashMap::new(),
            icon_copy: PathBuf::from(ICON_COPY),
            lumend,
            icons_asked: false,
            icons_waiting: false,
            ask_again_at: None,
            asked_again: 0,
            redials: None,
            listed_with_copy: false,
            relist: None,
            relist_again: false,
            privacy_asked: false,
            privacy: None,
        }
    }

    /// One call, checked and timed for the log.
    fn call(&self, uri: &str, payload: &Value) -> Result<Value, String> {
        timed_call(&*self.bus, uri, payload)
    }

    /// Logs a list and keeps its launch parameters; the tiles.
    fn take_list(&mut self, listed: Listed, what: &str) -> Vec<App> {
        let icons = listed
            .entries
            .iter()
            .filter(|e| e.app.icon.is_some())
            .count();
        info!(
            "{what}{} tiles, {icons} with icons; left out {} launch points and {} unconnected inputs",
            listed.entries.len(),
            listed.skipped.launch_points,
            listed.skipped.inputs
        );
        self.listed_with_copy = listed.copy;
        // A tile a later list lacks stays on the home (`Home::set_icons`
        // takes nothing away), so it keeps the parameters it had.
        self.params.extend(
            listed
                .entries
                .iter()
                .map(|e| (e.app.id.clone(), e.params.clone())),
        );
        listed.entries.into_iter().map(|e| e.app).collect()
    }

    /// Asks for the copy, its answer to come through `hear_lumend`.
    fn ask_icons(&mut self) {
        self.icons_asked = true;
        self.icons_waiting = true;
        self.lumend.ask(Ask::Icons);
    }

    /// Asks again once `ASK_AGAIN` or `REDIAL` says, if it says so still.
    fn ask_again_if_due(&mut self, now: Instant) {
        if self.ask_again_at.is_some_and(|at| at <= now) && !self.icons_waiting {
            self.ask_again_at = None;
            self.ask_icons();
        }
    }

    /// The next ask at `when`, unless one is due sooner.
    fn ask_again_by(&mut self, when: Instant) {
        self.ask_again_at = Some(self.ask_again_at.map_or(when, |at| at.min(when)));
    }

    /// What comes of an answer to `icons` that brings no new list: another
    /// ask later, or none.
    fn after_icons(&mut self, icons: &Result<Icons, String>, now: Instant) {
        match self.redials {
            // Lumend reached, or another answer in the meantime: the
            // connection is back.
            Some(_) if icons.is_ok() => self.redials = None,
            Some(n) if n < REDIALS => {
                self.redials = Some(n + 1);
                self.ask_again_by(now + REDIAL);
                return;
            }
            Some(_) => {
                self.redials = None;
                info!("lumend icons: no lumend since the connection ended; asked enough");
                return;
            }
            None => {}
        }
        if wants_ask_again(icons) {
            match ASK_AGAIN.get(self.asked_again) {
                Some(wait) => {
                    self.asked_again += 1;
                    self.ask_again_by(now + *wait);
                }
                None => info!("lumend icons: asked enough; lumend says when it copies"),
            }
        }
    }
}

impl<B: Bus + Send + 'static> LunaLauncher<B> {
    /// What lumend said since the last look: the Privacy read's answer,
    /// kept for `take_privacy`, and the copy's, which may start a new list.
    fn hear_lumend(&mut self) {
        for answer in self.lumend.answers() {
            match answer {
                Answer::Status(status) => {
                    self.privacy = Some(status.map(|s| privacy_state(s.privacy)));
                }
                Answer::Icons(icons) => {
                    self.icons_waiting = false;
                    info!("lumend icons: {}", describe_icons(&icons));
                    if wants_relist(&icons, self.listed_with_copy) {
                        self.redials = None;
                        self.start_relist();
                    } else {
                        self.after_icons(&icons, Instant::now());
                    }
                }
                Answer::NewCopy(made) => {
                    info!("lumend icons: {}, unasked", describe_icons(&Ok(made)));
                    self.start_relist();
                }
                // Nothing comes unasked until a connection is made again:
                // an ask in a while makes one.
                Answer::Lost => {
                    if self.redials.is_none() {
                        self.redials = Some(1);
                        self.asked_again = 0;
                        self.ask_again_by(Instant::now() + REDIAL);
                    }
                }
            }
        }
    }

    /// Lists again on a thread of its own, which nothing waits for; one
    /// asked for while a list is on its way follows it.
    fn start_relist(&mut self) {
        if self.relist.is_some() {
            self.relist_again = true;
            return;
        }
        let (send, listed) = mpsc::channel();
        let bus = Arc::clone(&self.bus);
        let copy = self.icon_copy.clone();
        let spawned = std::thread::Builder::new()
            .name("relist".to_owned())
            .spawn(move || {
                // The loop may have gone; then nobody wants it.
                let _ = send.send(list_all(&*bus, &copy));
            });
        match spawned {
            Ok(_) => self.relist = Some(listed),
            Err(e) => info!("no thread for the new list: {e}"),
        }
    }
}

impl<B: Bus + Send + 'static> Launcher for LunaLauncher<B> {
    /// The tiles (`list_all`). After the first list it asks lumend for the
    /// icon copy; a new one makes a new list (`take_relisted`).
    fn list(&mut self) -> Result<Vec<App>, LaunchError> {
        let listed = list_all(&*self.bus, &self.icon_copy).map_err(LaunchError)?;
        let apps = self.take_list(listed, "");
        if !self.icons_asked {
            self.ask_icons();
        }
        Ok(apps)
    }

    /// Asks lumend's `status`; one read at a time.
    fn read_privacy(&mut self) {
        if self.privacy_asked {
            return;
        }
        self.privacy_asked = true;
        self.privacy = None;
        self.lumend.ask(Ask::Status);
    }

    fn take_privacy(&mut self) -> Option<Result<privacy::State, String>> {
        self.hear_lumend();
        if !self.privacy_asked {
            return None;
        }
        let answer = self.privacy.take()?;
        self.privacy_asked = false;
        Some(answer)
    }

    fn relist_pending(&self) -> bool {
        self.icons_waiting || self.relist.is_some()
    }

    fn ask_again_in(&self) -> Option<Duration> {
        self.ask_again_at
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// Also hears lumend (a copy it made unasked) and asks again when due,
    /// at each pass of the home loop.
    fn take_relisted(&mut self) -> Option<Vec<App>> {
        self.hear_lumend();
        self.ask_again_if_due(Instant::now());
        let listed = match self.relist.as_ref()?.try_recv() {
            Ok(listed) => listed,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("the list's thread stopped".to_owned()),
        };
        self.relist = None;
        // Word of a newer copy came while it was on its way.
        if std::mem::take(&mut self.relist_again) {
            self.start_relist();
        }
        match listed {
            Ok(listed) => Some(self.take_list(listed, "listed again: ")),
            Err(e) => {
                info!("listed again: failed: {e}");
                None
            }
        }
    }

    fn launch(&mut self, id: &AppId) -> Result<(), LaunchError> {
        let params = self.params.get(id).cloned().unwrap_or_else(|| json!({}));
        self.call(LAUNCH, &json!({ "id": id.as_str(), "params": params }))
            .map(drop)
            .map_err(LaunchError)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::sync::Mutex;

    const POINTS: &str = include_str!("../fixtures/luna/b9-launch-points.json");
    const APPS: &str = include_str!("../fixtures/luna/b9-apps.json");
    const INPUTS: &str = include_str!("../fixtures/luna/b9-inputs.json");

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).expect("fixture parses")
    }

    /// A bus that answers from the B9's fixtures and records launches.
    struct FakeBus {
        replies: HashMap<&'static str, Result<Value, String>>,
        sent: Mutex<Vec<(String, Value)>>,
    }

    impl FakeBus {
        fn b9() -> Self {
            let replies = [
                (LIST_LAUNCH_POINTS, Ok(parse(POINTS))),
                (LIST_APPS, Ok(parse(APPS))),
                (LIST_INPUTS, Ok(parse(INPUTS))),
                (
                    LAUNCH,
                    Ok(json!({ "returnValue": true, "processId": "1001" })),
                ),
            ];
            Self {
                replies: replies.into_iter().collect(),
                sent: Mutex::new(Vec::new()),
            }
        }

        fn answering(mut self, uri: &'static str, reply: Result<Value, String>) -> Self {
            self.replies.insert(uri, reply);
            self
        }
    }

    impl Bus for FakeBus {
        fn call(&self, uri: &str, payload: &Value) -> Result<Value, String> {
            self.sent
                .lock()
                .unwrap()
                .push((uri.to_owned(), payload.clone()));
            self.replies
                .get(uri)
                .cloned()
                .unwrap_or_else(|| Err(format!("no fake reply for {uri}")))
        }
    }

    /// Confinement without the file system: the joined path, if it starts
    /// with the folder. The real `confine` has tests of its own below.
    fn lexical(path: &Path, folder: &Path) -> Option<PathBuf> {
        let path = folder.join(path);
        path.starts_with(folder).then_some(path)
    }

    fn b9_entries() -> Vec<Entry> {
        entries(&parse(POINTS), &parse(APPS), &parse(INPUTS), &lexical).0
    }

    fn ids(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.app.id.as_str()).collect()
    }

    #[test]
    fn plx_native_first_then_lgs_order_then_lg_home_then_connected_inputs() {
        let entries = b9_entries();
        assert_eq!(
            ids(&entries),
            [
                "com.beb.plxnative",
                "com.webos.app.photovideo",
                "netflix",
                "cdp-30",
                "com.webos.app.discovery",
                "com.open.hidden.menu",
                LG_HOME,
                "com.webos.app.hdmi1",
                "com.webos.app.hdmi2",
                "com.webos.app.hdmi3",
                "com.webos.app.hdmi4",
            ]
        );
        let (_, skipped) = entries_with(&lexical);
        assert_eq!(
            skipped,
            Skipped {
                launch_points: 0,
                inputs: 1
            },
            "Lumen itself is not counted; AV has nothing connected"
        );
    }

    fn entries_with(confine: &dyn Fn(&Path, &Path) -> Option<PathBuf>) -> (Vec<Entry>, Skipped) {
        entries(&parse(POINTS), &parse(APPS), &parse(INPUTS), confine)
    }

    #[test]
    fn the_b9s_tiles_get_their_heroes() {
        use lumen_core::art::{Hero, hero_for};
        let owner = std::collections::HashSet::new();
        let entries = b9_entries();
        let heroes: Vec<(&str, Hero)> = entries
            .iter()
            .map(|e| (e.app.id.as_str(), hero_for(&e.app, &owner)))
            .collect();
        let named = |name| Hero::Named(name);
        assert_eq!(
            heroes,
            [
                ("com.beb.plxnative", named("hero-plex")),
                // #7c20d5, violet.
                ("com.webos.app.photovideo", Hero::Palette(6)),
                // #ffffff: no hue.
                ("netflix", Hero::Ambient),
                ("cdp-30", named("hero-plex")),
                // #d7156d, pink.
                ("com.webos.app.discovery", Hero::Palette(7)),
                // No colour.
                ("com.open.hidden.menu", Hero::Ambient),
                // listApps' #1ec15f, green.
                (LG_HOME, Hero::Palette(3)),
                ("com.webos.app.hdmi1", named("hero-hdmi1")),
                ("com.webos.app.hdmi2", named("hero-hdmi2")),
                ("com.webos.app.hdmi3", named("hero-hdmi3")),
                ("com.webos.app.hdmi4", named("hero-hdmi4")),
            ]
        );
    }

    #[test]
    fn tiles_get_titles_colours_and_kinds() {
        let entries = b9_entries();
        let get = |id: &str| {
            &entries
                .iter()
                .find(|e| e.app.id.as_str() == id)
                .unwrap()
                .app
        };
        assert_eq!(get("netflix").title, "Netflix");
        assert_eq!(get("netflix").color, Some([255, 255, 255]));
        assert_eq!(get("netflix").kind, AppKind::App);
        assert_eq!(
            get("com.open.hidden.menu").color,
            None,
            "an empty iconColor"
        );
        // Inputs take the names the owner gave them, trimmed, and the HDMI
        // apps' colour from listApps.
        assert_eq!(get("com.webos.app.hdmi1").title, "Game console");
        assert_eq!(get("com.webos.app.hdmi3").title, "Streamer");
        assert_eq!(get("com.webos.app.hdmi3").kind, AppKind::Input);
        assert_eq!(get("com.webos.app.hdmi3").color, Some([0x4b, 0x4b, 0x4b]));
        // LG's Home, named so beside Lumen's, with its colour from listApps.
        assert_eq!(get(LG_HOME).title, "LG Home");
        assert_eq!(get(LG_HOME).kind, AppKind::App);
        assert_eq!(get(LG_HOME).color, Some([0x1e, 0xc1, 0x5f]));
    }

    #[test]
    fn icons_prefer_the_large_one_and_stay_in_their_folder() {
        let entries = b9_entries();
        let icon = |id: &str| {
            entries
                .iter()
                .find(|e| e.app.id.as_str() == id)
                .and_then(|e| e.app.icon.clone())
        };
        assert_eq!(
            icon("netflix"),
            Some(PathBuf::from(
                "/media/cryptofs/apps/usr/palm/applications/netflix/LARGE_APP_ICON.png"
            ))
        );
        // Its largeIcon is empty, so the 80 px one.
        assert_eq!(
            icon("com.open.hidden.menu"),
            Some(PathBuf::from(
                "/media/developer/apps/usr/palm/applications/com.open.hidden.menu/icon.png"
            ))
        );
        assert_eq!(
            icon("com.webos.app.hdmi2"),
            Some(PathBuf::from(
                "/usr/palm/plugins/inputapps/assets/small/hometheater.png"
            ))
        );
        // No launch point names it: listApps' path, relative to its folder.
        assert_eq!(
            icon(LG_HOME),
            Some(PathBuf::from(
                "/usr/palm/applications/com.webos.app.home/assets/icon.png"
            ))
        );
    }

    #[test]
    fn lg_homes_icon_stays_in_its_folder_and_its_tile_needs_no_list() {
        let listed = |entry: Value| json!({ "returnValue": true, "apps": [entry] });
        for entry in [
            json!({ "id": LG_HOME, "folderPath": "/usr/palm/applications/com.webos.app.home",
                    "largeIcon": "/etc/shadow", "icon": "/var/x.png", "iconColor": "#1ec15f" }),
            json!({ "id": LG_HOME, "folderPath": "relative/path", "icon": "assets/icon.png",
                    "iconColor": "#1ec15f" }),
        ] {
            let home = lg_home(&listed(entry), &lexical);
            assert_eq!(home.app.icon, None, "{home:?}");
            assert_eq!(home.app.color, Some([0x1e, 0xc1, 0x5f]));
        }
        // Without listApps, or without its entry in it, the tile is still
        // there: the way back to LG's Home must not hang on that list.
        for apps in [
            json!({}),
            listed(json!({ "id": "netflix", "folderPath": "/x" })),
        ] {
            let home = lg_home(&apps, &lexical);
            assert_eq!(home.app, App::new(LG_HOME, LG_HOME_TITLE, AppKind::App));
            assert_eq!(home.params, json!({}));
        }
    }

    #[test]
    fn a_launch_point_that_is_lg_home_keeps_its_place() {
        let points = json!({ "returnValue": true, "launchPoints": [
            { "id": LG_HOME, "title": "Home" },
            { "id": "netflix", "title": "Netflix" },
        ]});
        let (listed, _) = entries(&points, &parse(APPS), &json!({}), &lexical);
        assert_eq!(ids(&listed), [LG_HOME, "netflix"]);
        assert_eq!(
            listed[0].app.title, "Home",
            "LG's own entry, as it lists it"
        );
        // A bookmark with its ID is no tile of it, so the tile is added.
        let points = json!({ "returnValue": true, "launchPoints": [
            { "id": LG_HOME, "title": "A bookmark", "lptype": "bookmark" },
        ]});
        let (added, _) = entries(&points, &json!({}), &json!({}), &lexical);
        assert_eq!(ids(&added), [LG_HOME]);
        assert_eq!(added[0].app.title, LG_HOME_TITLE);
    }

    #[test]
    fn an_icon_outside_its_folder_is_dropped() {
        let points = json!({ "returnValue": true, "launchPoints": [
            { "id": "evil", "title": "Evil", "largeIcon": "/etc/shadow", "icon": "/var/x.png" },
            { "id": "nofolder", "title": "No folder", "icon": "/usr/palm/applications/nofolder/i.png" },
        ]});
        let apps = json!({ "returnValue": true, "apps": [
            { "id": "evil", "folderPath": "/usr/palm/applications/evil" },
            { "id": "nofolder", "folderPath": "relative/path" },
        ]});
        let inputs = json!({ "returnValue": true, "devices": [
            { "appId": "com.webos.app.hdmi1", "connected": true, "label": "X",
              "iconPrefix": "/usr/palm/plugins/inputapps/assets/", "icon": "/etc/passwd" },
        ]});
        let (entries, _) = entries(&points, &apps, &inputs, &lexical);
        assert_eq!(
            ids(&entries),
            ["evil", "nofolder", LG_HOME, "com.webos.app.hdmi1"]
        );
        assert!(entries.iter().all(|e| e.app.icon.is_none()), "{entries:?}");
    }

    #[test]
    fn other_launch_points_repeats_and_lumen_are_left_out() {
        let points = json!({ "returnValue": true, "launchPoints": [
            { "id": "netflix", "title": "Netflix", "lptype": "default" },
            { "id": "com.webos.app.browser", "title": "A bookmark", "lptype": "bookmark",
              "params": { "target": "https://example.com" } },
            { "id": "netflix", "title": "Netflix again" },
            { "id": SELF_ID, "title": "Lumen" },
            { "title": "No ID" },
            { "id": "two\nlines", "title": "A forged log line" },
            { "id": "with space" },
            { "id": "x".repeat(MAX_ID_BYTES + 1) },
        ]});
        let inputs = json!({ "returnValue": true, "devices": [
            { "appId": "hdmi\u{1b}[2J", "connected": true, "label": "X" },
        ]});
        let (entries, skipped) = entries(&points, &json!({}), &inputs, &lexical);
        assert_eq!(ids(&entries), ["netflix", LG_HOME]);
        assert_eq!(skipped.launch_points, 6);
        assert!(plausible_id(&"x".repeat(MAX_ID_BYTES)));
    }

    #[test]
    fn titles_fall_back_to_the_id_and_are_capped() {
        let long = "A".repeat(1000);
        let points = json!({ "returnValue": true, "launchPoints": [
            { "id": "a", "title": long },
            { "id": "b", "title": "  " },
            { "id": "c" },
        ]});
        let (entries, _) = entries(&points, &json!({}), &json!({}), &lexical);
        assert_eq!(
            entries[0].app.title.len(),
            lumen_core::apps::MAX_TITLE_CHARS
        );
        assert_eq!(entries[1].app.title, "b");
        assert_eq!(entries[2].app.title, "c");
    }

    #[test]
    fn colours_must_be_six_hex_digits() {
        assert_eq!(parse_color("#FFFFFF"), Some([255, 255, 255]));
        assert_eq!(parse_color("#0b0f1c"), Some([0x0b, 0x0f, 0x1c]));
        for bad in [
            "",
            "#fff",
            "0b0f1c",
            "#+12345",
            "#12345g",
            "#0b0f1c00",
            "#é1234",
        ] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_launcher_lists_and_launches_with_each_tiles_params() {
        let points = json!({ "returnValue": true, "launchPoints": [
            { "id": "netflix", "title": "Netflix", "params": { "contentTarget": "x" } },
        ]});
        let bus = FakeBus::b9().answering(LIST_LAUNCH_POINTS, Ok(points));
        let mut launcher = on_fake(bus);
        let apps = launcher.list().unwrap();
        assert_eq!(apps[0].id.as_str(), "netflix");
        assert_eq!(apps[1].id.as_str(), LG_HOME, "last among the apps");
        launcher.launch(&AppId::new("netflix")).unwrap();
        launcher.launch(&AppId::new("com.webos.app.hdmi2")).unwrap();
        launcher.launch(&AppId::new(LG_HOME)).unwrap();
        let sent = launcher.bus.sent.lock().unwrap();
        let launches: Vec<&Value> = sent
            .iter()
            .filter(|(uri, _)| uri == LAUNCH)
            .map(|(_, payload)| payload)
            .collect();
        assert_eq!(
            launches,
            [
                &json!({ "id": "netflix", "params": { "contentTarget": "x" } }),
                &json!({ "id": "com.webos.app.hdmi2", "params": {} }),
                &json!({ "id": LG_HOME, "params": {} }),
            ]
        );
    }

    #[test]
    fn a_refused_launch_reports_lunas_reason() {
        let refused = json!({ "returnValue": false, "errorText": "app not found\n" });
        let mut launcher = on_fake(FakeBus::b9().answering(LAUNCH, Ok(refused)));
        let err = launcher.launch(&AppId::new("nope")).unwrap_err();
        assert_eq!(err.to_string(), "app not found");
        let mut launcher = on_fake(FakeBus::b9().answering(LAUNCH, Ok(json!({}))));
        assert_eq!(
            launcher.launch(&AppId::new("x")).unwrap_err().to_string(),
            "no reason given"
        );
    }

    #[test]
    fn listing_needs_the_launch_points_and_nothing_else() {
        let failing = FakeBus::b9().answering(LIST_LAUNCH_POINTS, Err("bus down".to_owned()));
        let err = on_fake(failing).list().unwrap_err();
        assert_eq!(err.to_string(), "bus down");

        // Without listApps nothing can be confined: no icons, but every tile.
        let bus = FakeBus::b9()
            .answering(LIST_APPS, Err("denied".to_owned()))
            .answering(LIST_INPUTS, Ok(json!({ "returnValue": false })));
        let apps = on_fake(bus).list().unwrap();
        assert_eq!(
            apps.len(),
            7,
            "the launch points and LG Home, without inputs"
        );
        assert!(apps.iter().all(|a| a.icon.is_none()));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lumen-luna-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn confine_keeps_paths_inside_the_folder() {
        let root = temp_dir("confine");
        let app = root.join("app");
        std::fs::create_dir_all(app.join("assets")).unwrap();
        std::fs::write(app.join("assets/icon.png"), b"x").unwrap();
        std::fs::write(root.join("secret"), b"x").unwrap();
        let inside = confine(Path::new("assets/icon.png"), &app).expect("inside");
        assert!(inside.ends_with("assets/icon.png"));
        assert!(
            confine(&app.join("assets/icon.png"), &app).is_some(),
            "absolute"
        );
        assert_eq!(confine(Path::new("../secret"), &app), None);
        assert_eq!(confine(&root.join("secret"), &app), None);
        assert_eq!(confine(Path::new("missing.png"), &app), None);
        // A sibling whose name starts the same is not inside.
        std::fs::create_dir_all(root.join("app2")).unwrap();
        std::fs::write(root.join("app2/i.png"), b"x").unwrap();
        assert_eq!(confine(Path::new("../app2/i.png"), &app), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn confine_follows_links_out_and_refuses_them() {
        let root = temp_dir("links");
        let app = root.join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(root.join("secret"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("secret"), app.join("icon.png")).unwrap();
        assert_eq!(confine(Path::new("icon.png"), &app), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_icon_copy_is_in_lumens_own_folder() {
        // Where the IPK installs Lumen, and lumend's icons.rs copies.
        const APP_DIR: &str =
            "/media/developer/apps/usr/palm/applications/io.github.sunnyside007.lumen.shell";
        assert!(APP_DIR.ends_with(&format!("/{SELF_ID}")));
        assert_eq!(ICON_COPY, format!("{APP_DIR}/lg-icons"));
    }

    /// Writes an empty file at `path` under `root`, making its folders.
    fn touch(root: &Path, path: &str) -> PathBuf {
        let file = in_copy(Path::new(path), root);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"x").unwrap();
        file.canonicalize().unwrap()
    }

    #[test]
    fn icons_the_jail_cannot_read_come_from_the_copy() {
        let copy = temp_dir("copy");
        let netflix = touch(
            &copy,
            "/media/cryptofs/apps/usr/palm/applications/netflix/LARGE_APP_ICON.png",
        );
        // Only the 80 px icon was copied, so that one.
        let photos = touch(
            &copy,
            "/usr/palm/applications/com.webos.app.photovideo/icon.png",
        );
        let hdmi2 = touch(
            &copy,
            "/usr/palm/plugins/inputapps/assets/small/hometheater.png",
        );
        // Where lumend puts LG Home's icon, which no launch point names.
        let lg_home = touch(
            &copy,
            "/usr/palm/applications/com.webos.app.home/assets/icon.png",
        );
        let (entries, _) = entries_with(&confine_or_copied(Some(&copy)));
        let icon = |id: &str| {
            entries
                .iter()
                .find(|e| e.app.id.as_str() == id)
                .and_then(|e| e.app.icon.clone())
        };
        assert_eq!(icon("netflix"), Some(netflix));
        assert_eq!(icon("com.webos.app.photovideo"), Some(photos));
        assert_eq!(icon("com.webos.app.hdmi2"), Some(hdmi2));
        assert_eq!(icon(LG_HOME), Some(lg_home));
        assert_eq!(icon("cdp-30"), None, "not copied");
        // Without the copy, none of them: the build container has none of
        // the TV's folders.
        let (entries, _) = entries_with(&confine_or_copied(None));
        assert!(entries.iter().all(|e| e.app.icon.is_none()), "{entries:?}");
        let _ = std::fs::remove_dir_all(&copy);
    }

    #[test]
    fn the_copy_is_confined_like_the_original() {
        let copy = temp_dir("copy-confined");
        let netflix = "/media/cryptofs/apps/usr/palm/applications/netflix";
        let inside = touch(&copy, &format!("{netflix}/assets/i.png"));
        touch(
            &copy,
            "/media/cryptofs/apps/usr/palm/applications/cdp-30/Plex.png",
        );
        touch(&copy, "/etc/secret.png");
        let confined = confine_or_copied(Some(&copy));
        let folder = Path::new(netflix);
        for path in [
            "/media/cryptofs/apps/usr/palm/applications/cdp-30/Plex.png",
            "/media/cryptofs/apps/usr/palm/applications/netflix/../cdp-30/Plex.png",
            "../cdp-30/Plex.png",
            "/etc/secret.png",
        ] {
            assert_eq!(confined(Path::new(path), folder), None, "{path}");
        }
        assert_eq!(confined(Path::new("assets/i.png"), folder), Some(inside));
        // A folderPath that climbs out of the copy finds nothing beside it.
        let beside = copy.with_file_name(format!(
            "{}-beside.png",
            copy.file_name().unwrap().to_string_lossy()
        ));
        std::fs::write(&beside, b"x").unwrap();
        let name = beside.file_name().unwrap().to_string_lossy().into_owned();
        // Without the check, `copy/..` would be the folder and this inside it.
        assert_eq!(confined(Path::new(&name), Path::new("/..")), None);
        let _ = std::fs::remove_file(&beside);
        let _ = std::fs::remove_dir_all(&copy);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_copy_leads_nowhere() {
        let copy = temp_dir("copy-links");
        let folder = "/usr/palm/applications/a";
        let secret = touch(&copy, "/etc/secret.png");
        let outside = temp_dir("copy-links-outside");
        std::fs::write(outside.join("secret.png"), b"x").unwrap();
        let mirrored = in_copy(Path::new(folder), &copy);
        std::fs::create_dir_all(&mirrored).unwrap();
        // Out of the folder, out of the copy, and a folder that is a link out.
        std::os::unix::fs::symlink(&secret, mirrored.join("i.png")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.png"), mirrored.join("j.png")).unwrap();
        std::os::unix::fs::symlink(
            &outside,
            in_copy(Path::new("/usr/palm/applications/b"), &copy),
        )
        .unwrap();
        let confined = confine_or_copied(Some(&copy));
        for (path, folder) in [
            ("/usr/palm/applications/a/i.png", folder),
            ("/usr/palm/applications/a/j.png", folder),
            (
                "/usr/palm/applications/b/secret.png",
                "/usr/palm/applications/b",
            ),
        ] {
            assert_eq!(confined(Path::new(path), Path::new(folder)), None, "{path}");
        }
        let _ = std::fs::remove_dir_all(&copy);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// lumend as the launcher sees it: what it was asked, and the answers
    /// a test gives it, shared with the test.
    #[derive(Clone, Default)]
    struct FakeLink {
        asked: Arc<Mutex<Vec<Ask>>>,
        answers: Arc<Mutex<Vec<Answer>>>,
    }

    impl FakeLink {
        fn asked(&self) -> Vec<Ask> {
            self.asked.lock().unwrap().clone()
        }

        fn answer(&self, answer: Answer) {
            self.answers.lock().unwrap().push(answer);
        }
    }

    impl Link for FakeLink {
        fn ask(&mut self, ask: Ask) {
            self.asked.lock().unwrap().push(ask);
        }

        fn answers(&mut self) -> Vec<Answer> {
            std::mem::take(&mut *self.answers.lock().unwrap())
        }
    }

    /// The launcher on `bus`, its lumend the fake, its copy at `copy`.
    fn launcher_at(bus: FakeBus, copy: &Path) -> (LunaLauncher<FakeBus>, FakeLink) {
        let link = FakeLink::default();
        let launcher = LunaLauncher {
            icon_copy: copy.to_owned(),
            ..LunaLauncher::with_link(bus, Box::new(link.clone()))
        };
        (launcher, link)
    }

    /// The launcher on `bus`, with no copy.
    fn on_fake(bus: FakeBus) -> LunaLauncher<FakeBus> {
        launcher_at(bus, Path::new("/nonexistent/lg-icons")).0
    }

    /// The new list, waited for.
    fn relisted(launcher: &mut LunaLauncher<FakeBus>) -> Vec<App> {
        let started = Instant::now();
        loop {
            if let Some(apps) = launcher.take_relisted() {
                return apps;
            }
            assert!(launcher.relist_pending(), "no new list coming");
            assert!(started.elapsed() < Duration::from_secs(10), "no new list");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn icon_of(apps: &[App], id: &str) -> Option<PathBuf> {
        apps.iter()
            .find(|a| a.id.as_str() == id)
            .and_then(|a| a.icon.clone())
    }

    #[test]
    fn the_first_list_asks_lumend_for_the_copy_and_a_new_one_brings_its_icons() {
        let copy = temp_dir("relist").join("lg-icons");
        let (mut launcher, link) = launcher_at(FakeBus::b9(), &copy);
        let apps = launcher.list().unwrap();
        assert_eq!(icon_of(&apps, "netflix"), None, "no copy yet");
        assert_eq!(link.asked(), [Ask::Icons]);
        launcher.list().unwrap();
        assert_eq!(link.asked(), [Ask::Icons], "once a run");
        assert!(launcher.relist_pending(), "the copy's answer is to come");
        assert_eq!(launcher.take_relisted(), None);
        // lumend makes the copy, and says so.
        let netflix = touch(
            &copy,
            "/media/cryptofs/apps/usr/palm/applications/netflix/LARGE_APP_ICON.png",
        );
        link.answer(Answer::Icons(Ok(Icons::Changed {
            copied: 1,
            refused: 0,
        })));
        let apps = relisted(&mut launcher);
        assert_eq!(apps.len(), 11);
        assert_eq!(icon_of(&apps, "netflix"), Some(netflix));
        assert!(!launcher.relist_pending());
        assert_eq!(launcher.take_relisted(), None, "once");
        let _ = std::fs::remove_dir_all(copy.parent().unwrap());
    }

    #[test]
    fn only_a_copy_the_list_lacked_makes_a_new_list() {
        let changed = Ok(Icons::Changed {
            copied: 30,
            refused: 0,
        });
        for (answer, listed_with_copy, again) in [
            (changed.clone(), true, true),
            (Ok(Icons::Recent), true, true),
            (Ok(Icons::Unchanged), false, true),
            (Ok(Icons::Unchanged), true, false),
            (Ok(Icons::Busy), false, false),
            (Ok(Icons::Off), false, false),
            (
                Ok(Icons::Failed(lumend_proto::IconsFault::Luna)),
                false,
                false,
            ),
            (Err("no lumend".to_owned()), false, false),
        ] {
            assert_eq!(
                wants_relist(&answer, listed_with_copy),
                again,
                "{answer:?} {listed_with_copy}"
            );
        }
        // Without lumend the list stands as it was, until an ask again.
        let (mut launcher, link) = launcher_at(FakeBus::b9(), Path::new("/nonexistent"));
        assert_eq!(launcher.list().unwrap().len(), 11);
        link.answer(Answer::Icons(Err("no lumend".to_owned())));
        assert_eq!(launcher.take_relisted(), None);
        assert!(!launcher.relist_pending());
        assert_eq!(launcher.bus.sent.lock().unwrap().len(), 3, "one list");
    }

    #[test]
    fn the_copys_answer_is_logged_in_words_the_bench_reads() {
        assert_eq!(
            describe_icons(&Ok(Icons::Changed {
                copied: 30,
                refused: 2
            })),
            "changed, 30 copied, 2 refused"
        );
        assert_eq!(describe_icons(&Ok(Icons::Unchanged)), "unchanged");
        assert_eq!(
            describe_icons(&Ok(Icons::Failed(lumend_proto::IconsFault::Folders))),
            "FAILED (Folders)"
        );
        assert_eq!(
            describe_icons(&Err("no lumend".to_owned())),
            "no answer: no lumend"
        );
        assert_eq!(
            describe_icons(&Err("no answer".to_owned())),
            "asked, no answer in time"
        );
    }

    #[test]
    fn an_answer_that_says_nothing_of_the_copy_is_asked_again_a_few_times() {
        let (mut launcher, link) = launcher_at(FakeBus::b9(), Path::new("/nonexistent"));
        launcher.list().unwrap();
        // No lumend, busy, silent, refused: asked again after 10, 30 and
        // 90 s, then no more.
        for (n, (answer, wait)) in [
            (Err("no lumend".to_owned()), 10),
            (Ok(Icons::Busy), 30),
            (Err("no answer".to_owned()), 90),
        ]
        .into_iter()
        .enumerate()
        {
            link.answer(Answer::Icons(answer));
            assert_eq!(launcher.take_relisted(), None);
            assert!(!launcher.relist_pending());
            let due = launcher.ask_again_in().expect("asked again");
            assert!(due <= Duration::from_secs(wait), "{due:?}");
            assert!(due > Duration::from_secs(wait - 1), "{due:?}");
            assert_eq!(link.asked().len(), n + 1, "not before it is due");
            launcher.ask_again_at = Some(Instant::now());
            assert_eq!(launcher.take_relisted(), None);
            assert_eq!(link.asked().len(), n + 2);
            assert!(launcher.relist_pending(), "its answer is to come");
            assert_eq!(launcher.ask_again_in(), None);
        }
        link.answer(Answer::Icons(Err("lumend refused".to_owned())));
        assert_eq!(launcher.take_relisted(), None);
        assert_eq!(launcher.ask_again_in(), None, "asked enough");
        assert_eq!(link.asked().len(), 4);
        // A copy that failed, or icons off, is lumend's to try again.
        for answer in [Icons::Failed(lumend_proto::IconsFault::Folders), Icons::Off] {
            let (mut launcher, link) = launcher_at(FakeBus::b9(), Path::new("/nonexistent"));
            launcher.list().unwrap();
            link.answer(Answer::Icons(Ok(answer)));
            assert_eq!(launcher.take_relisted(), None);
            assert_eq!(launcher.ask_again_in(), None, "{answer:?}");
            assert!(!launcher.relist_pending());
        }
        // An ask again that finds the copy made moments ago lists again.
        let (mut launcher, link) = launcher_at(FakeBus::b9(), Path::new("/nonexistent"));
        launcher.list().unwrap();
        link.answer(Answer::Icons(Ok(Icons::Busy)));
        launcher.take_relisted();
        launcher.ask_again_at = Some(Instant::now());
        launcher.take_relisted();
        link.answer(Answer::Icons(Ok(Icons::Recent)));
        assert_eq!(relisted(&mut launcher).len(), 11);
    }

    #[test]
    fn lumends_word_of_a_copy_made_unasked_brings_a_new_list() {
        let copy = temp_dir("unasked").join("lg-icons");
        let (mut launcher, link) = launcher_at(FakeBus::b9(), &copy);
        launcher.list().unwrap();
        link.answer(Answer::Icons(Ok(Icons::Failed(
            lumend_proto::IconsFault::Luna,
        ))));
        assert_eq!(launcher.take_relisted(), None);
        assert!(!launcher.relist_pending(), "nothing more to wait for");
        // Later the walk makes the copy, and lumend says so.
        let netflix = touch(
            &copy,
            "/media/cryptofs/apps/usr/palm/applications/netflix/LARGE_APP_ICON.png",
        );
        link.answer(Answer::NewCopy(Icons::Changed {
            copied: 1,
            refused: 0,
        }));
        let apps = relisted(&mut launcher);
        assert_eq!(icon_of(&apps, "netflix"), Some(netflix));
        assert_eq!(link.asked(), [Ask::Icons], "nothing asked for it");
        let _ = std::fs::remove_dir_all(copy.parent().unwrap());
    }

    #[test]
    fn a_lost_connection_is_made_again_by_an_ask_in_a_while() {
        let (mut launcher, link) = launcher_at(FakeBus::b9(), Path::new("/nonexistent"));
        launcher.list().unwrap();
        link.answer(Answer::Icons(Ok(Icons::Failed(
            lumend_proto::IconsFault::Luna,
        ))));
        assert_eq!(launcher.take_relisted(), None);
        assert_eq!(launcher.ask_again_in(), None, "a failure is lumend's");
        // lumend stops, or starts again: the kept connection ends.
        let lost = |launcher: &mut LunaLauncher<FakeBus>| {
            link.answer(Answer::Lost);
            assert_eq!(launcher.take_relisted(), None);
            let due = launcher.ask_again_in().expect("an ask to connect again");
            assert!(
                due <= REDIAL && due > REDIAL - Duration::from_secs(1),
                "{due:?}"
            );
        };
        lost(&mut launcher);
        // While no lumend answers: every REDIAL, REDIALS asks, then none.
        let before = link.asked().len();
        while launcher.ask_again_in().is_some() {
            launcher.ask_again_at = Some(Instant::now());
            assert_eq!(launcher.take_relisted(), None);
            link.answer(Answer::Icons(Err("no lumend".to_owned())));
            assert_eq!(launcher.take_relisted(), None);
            assert!(link.asked().len() - before <= REDIALS, "bounded");
        }
        assert_eq!(link.asked().len() - before, REDIALS);
        assert!(!launcher.relist_pending());
        // Lost again, and lumend back: its copy, there now, brings a new
        // list, and nothing more is asked.
        lost(&mut launcher);
        launcher.ask_again_at = Some(Instant::now());
        launcher.take_relisted();
        link.answer(Answer::Icons(Ok(Icons::Recent)));
        assert_eq!(relisted(&mut launcher).len(), 11);
        assert_eq!(launcher.ask_again_in(), None);
        assert_eq!(launcher.redials, None);
    }

    #[test]
    fn word_of_a_copy_while_a_new_list_is_on_its_way_brings_another_after() {
        let (mut launcher, link) = launcher_at(FakeBus::b9(), Path::new("/nonexistent"));
        launcher.list().unwrap();
        link.answer(Answer::Icons(Ok(Icons::Failed(
            lumend_proto::IconsFault::Luna,
        ))));
        link.answer(Answer::NewCopy(Icons::Recent));
        link.answer(Answer::NewCopy(Icons::Changed {
            copied: 1,
            refused: 0,
        }));
        relisted(&mut launcher);
        assert!(launcher.relist_pending(), "another follows");
        relisted(&mut launcher);
        assert!(!launcher.relist_pending());
        assert_eq!(launcher.bus.sent.lock().unwrap().len(), 9, "three lists");
    }

    #[test]
    fn a_tile_a_later_list_lacks_keeps_its_launch_parameters() {
        let points = |list: Value| {
            FakeBus::b9().answering(
                LIST_LAUNCH_POINTS,
                Ok(json!({ "returnValue": true, "launchPoints": list })),
            )
        };
        let mut launcher = on_fake(points(json!([
            { "id": "netflix", "title": "Netflix", "params": { "contentTarget": "x" } },
        ])));
        launcher.list().unwrap();
        let later = list_all(&points(json!([])), Path::new("/nonexistent")).unwrap();
        launcher.take_list(later, "listed again: ");
        launcher.launch(&AppId::new("netflix")).unwrap();
        let sent = launcher.bus.sent.lock().unwrap();
        assert_eq!(
            sent.last(),
            Some(&(
                LAUNCH.to_owned(),
                json!({ "id": "netflix", "params": { "contentTarget": "x" } })
            ))
        );
    }

    #[test]
    fn the_privacy_read_asks_lumend_and_hands_back_the_panels_state() {
        let (mut launcher, link) = launcher_at(FakeBus::b9(), Path::new("/nonexistent"));
        assert_eq!(launcher.take_privacy(), None, "none asked for");
        launcher.read_privacy();
        launcher.read_privacy();
        assert_eq!(link.asked(), [Ask::Status], "one read at a time");
        assert_eq!(launcher.take_privacy(), None, "not yet");
        let status = lumend_proto::Status {
            privacy: lumend_proto::Privacy {
                guard: Some(lumend_proto::Guard {
                    mode: GuardMode::Block,
                    running: true,
                    lookups_today: 6789,
                    blocked_today: 512,
                    would_block_today: 0,
                }),
                port_closed: Some(true),
                jobs_running: Some(0),
            },
            ..Default::default()
        };
        link.answer(Answer::Status(Ok(status)));
        assert_eq!(launcher.take_privacy(), Some(Ok(privacy::b9())));
        assert_eq!(launcher.take_privacy(), None, "once");
        // A second read is a new ask, and a failed one says why.
        launcher.read_privacy();
        link.answer(Answer::Status(Err("no lumend".to_owned())));
        assert_eq!(launcher.take_privacy(), Some(Err("no lumend".to_owned())));
        assert_eq!(link.asked(), [Ask::Status, Ask::Status]);
        // An unknown mode and every field unknown read as such.
        let odd = privacy_state(lumend_proto::Privacy {
            guard: Some(lumend_proto::Guard {
                mode: GuardMode::Other,
                running: false,
                lookups_today: 999_999_999,
                blocked_today: 0,
                would_block_today: 0,
            }),
            port_closed: None,
            jobs_running: None,
        });
        let guard = odd.guard.unwrap();
        assert_eq!(guard.mode, privacy::Mode::Other);
        assert_eq!(guard.lookups_today, 999_999_999);
        assert_eq!((odd.port_closed, odd.jobs_running), (None, None));
    }

    #[test]
    fn ls2_waits_as_long_as_a_call_asks() {
        let bus = fake_bus(5000);
        let started = Instant::now();
        let err = bus
            .call_for(LAUNCH, &json!({}), Duration::from_millis(30))
            .unwrap_err();
        assert_eq!(err, "no reply in 30 ms");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    /// What the fake libluna-service2 below does and saw, one per test
    /// thread. The service answers `reply` once `reply_after` iterations have
    /// found nothing, or never if there is no reply.
    #[derive(Default)]
    struct FakeLs2 {
        /// The step the library refuses: register, attach, call, cancel or
        /// unregister.
        refuse: Option<&'static str>,
        reply: Option<CString>,
        reply_after: u32,
        /// The open call's callback and its `ctx`.
        open: Option<(FilterFunc, *mut c_void)>,
        anonymous: bool,
        sent: Vec<(String, String)>,
        steps: Vec<&'static str>,
        /// LSErrors initialised and not yet freed.
        live_errors: i32,
    }

    thread_local! {
        static FAKE: RefCell<FakeLs2> = RefCell::default();
    }

    fn fake<R>(f: impl FnOnce(&mut FakeLs2) -> R) -> R {
        FAKE.with(|state| f(&mut state.borrow_mut()))
    }

    /// The bus over the fake library, with its state reset.
    fn fake_bus(timeout_ms: u64) -> Ls2 {
        fake(|s| *s = FakeLs2::default());
        Ls2 {
            api: Ok(Api {
                error_init: fake_error_init,
                error_free: fake_error_free,
                register: fake_register,
                unregister: fake_unregister,
                attach: fake_attach,
                call_one_reply: fake_call_one_reply,
                call: fake_call_one_reply,
                cancel: fake_cancel,
                payload: fake_payload,
                context_new: fake_context_new,
                context_iteration: fake_context_iteration,
                context_unref: fake_context_unref,
                context_wakeup: fake_context_wakeup,
                _libs: Vec::new(),
            }),
            timeout: Duration::from_millis(timeout_ms),
        }
    }

    fn reply(text: &str) -> Option<CString> {
        Some(CString::new(text).unwrap())
    }

    /// Records `step`, and fails it, as the library would, if the test said
    /// to: false, with a message in the error.
    fn refused(step: &'static str, error: *mut LsError) -> bool {
        let refuse = fake(|s| {
            s.steps.push(step);
            s.refuse == Some(step)
        });
        if refuse {
            let message = CString::new(format!("{step} refused\nby the hub")).unwrap();
            // SAFETY: every library function gets a live, initialised LSError.
            unsafe {
                (*error).error_code = -1027;
                (*error).message = message.into_raw();
            }
        }
        refuse
    }

    unsafe extern "C" fn fake_error_init(error: *mut LsError) -> bool {
        fake(|s| s.live_errors += 1);
        // SAFETY: callers pass a valid LSError.
        unsafe { *error = LsError::empty() };
        true
    }

    unsafe extern "C" fn fake_error_free(error: *mut LsError) {
        fake(|s| s.live_errors -= 1);
        // SAFETY: callers pass an LSError from `fake_error_init`, whose
        // message, if any, `refused` made with `CString::into_raw`.
        unsafe {
            if !(*error).message.is_null() {
                drop(CString::from_raw((*error).message));
            }
            *error = LsError::empty();
        }
    }

    unsafe extern "C" fn fake_register(
        name: *const c_char,
        handle: *mut *mut LsHandle,
        error: *mut LsError,
    ) -> bool {
        fake(|s| s.anonymous = name.is_null());
        if refused("register", error) {
            return false;
        }
        // SAFETY: callers pass a valid place for the handle.
        unsafe { *handle = NonNull::<u8>::dangling().as_ptr().cast() };
        true
    }

    unsafe extern "C" fn fake_unregister(_: *mut LsHandle, error: *mut LsError) -> bool {
        !refused("unregister", error)
    }

    unsafe extern "C" fn fake_attach(
        _: *mut LsHandle,
        _: *mut GMainContext,
        error: *mut LsError,
    ) -> bool {
        !refused("attach", error)
    }

    unsafe extern "C" fn fake_call_one_reply(
        _: *mut LsHandle,
        uri: *const c_char,
        payload: *const c_char,
        callback: FilterFunc,
        ctx: *mut c_void,
        token: *mut LsMessageToken,
        error: *mut LsError,
    ) -> bool {
        // SAFETY: callers pass two C strings.
        let (uri, payload) = unsafe { (CStr::from_ptr(uri), CStr::from_ptr(payload)) };
        let sent = (
            uri.to_string_lossy().into_owned(),
            payload.to_string_lossy().into_owned(),
        );
        fake(|s| s.sent.push(sent));
        if refused("call", error) {
            return false;
        }
        fake(|s| s.open = Some((callback, ctx)));
        // SAFETY: callers pass a valid place for the token.
        unsafe { *token = 7 };
        true
    }

    unsafe extern "C" fn fake_cancel(
        _: *mut LsHandle,
        token: LsMessageToken,
        error: *mut LsError,
    ) -> bool {
        assert_eq!(token, 7);
        if refused("cancel", error) {
            return false;
        }
        fake(|s| s.open = None);
        true
    }

    /// A fake message is its payload.
    unsafe extern "C" fn fake_payload(message: *mut LsMessage) -> *const c_char {
        message.cast_const().cast()
    }

    unsafe extern "C" fn fake_context_new() -> *mut GMainContext {
        fake(|s| s.steps.push("context"));
        NonNull::<u8>::dangling().as_ptr().cast()
    }

    unsafe extern "C" fn fake_context_unref(_: *mut GMainContext) {
        fake(|s| s.steps.push("unref"));
    }

    unsafe extern "C" fn fake_context_wakeup(_: *mut GMainContext) {
        fake(|s| s.steps.push("wakeup"));
    }

    /// Delivers the reply to the open call once it is due.
    unsafe extern "C" fn fake_context_iteration(_: *mut GMainContext, may_block: c_int) -> c_int {
        assert_eq!(may_block, 0, "a call never blocks in glib");
        let due = fake(|s| {
            let message = s.reply.as_ref()?.as_ptr();
            let (callback, ctx) = s.open?;
            if s.reply_after > 0 {
                s.reply_after -= 1;
                return None;
            }
            s.open = None;
            Some((callback, ctx, message))
        });
        let Some((callback, ctx, message)) = due else {
            return 0;
        };
        // SAFETY: what the library does with an open call: its callback, its
        // ctx, and a message, here the reply, which FAKE keeps alive.
        unsafe { callback(std::ptr::null_mut(), message.cast_mut().cast(), ctx) };
        1
    }

    #[test]
    fn ls2_calls_as_an_anonymous_client_and_reads_the_reply() {
        let bus = fake_bus(5000);
        fake(|s| {
            s.reply = reply(r#"{"returnValue":true,"processId":"1001"}"#);
            s.reply_after = 3;
        });
        let answer = bus.call(LAUNCH, &json!({ "id": "a'b\"c" })).unwrap();
        assert_eq!(answer["processId"], "1001");
        fake(|s| {
            assert!(s.anonymous);
            assert_eq!(
                s.sent,
                [(LAUNCH.to_owned(), r#"{"id":"a'b\"c"}"#.to_owned())]
            );
            assert_eq!(
                s.steps,
                [
                    "context",
                    "register",
                    "attach",
                    "call",
                    "unregister",
                    "unref"
                ]
            );
            assert_eq!(s.live_errors, 0, "every LSError freed");
        });
    }

    #[test]
    fn ls2_cancels_a_call_without_a_reply_and_cleans_up() {
        let bus = fake_bus(30);
        let started = Instant::now();
        assert_eq!(
            bus.call(LAUNCH, &json!({})).unwrap_err(),
            "no reply in 30 ms"
        );
        assert!(started.elapsed() < Duration::from_secs(4));
        fake(|s| {
            assert_eq!(
                s.steps,
                [
                    "context",
                    "register",
                    "attach",
                    "call",
                    "cancel",
                    "unregister",
                    "unref"
                ]
            );
            assert!(s.open.is_none());
            assert_eq!(s.live_errors, 0);
        });
    }

    #[test]
    fn ls2_reports_the_librarys_refusals_and_cleans_up() {
        let cases: [(&str, &[&str]); 3] = [
            ("register", &["context", "register", "unref"]),
            (
                "attach",
                &["context", "register", "attach", "unregister", "unref"],
            ),
            (
                "call",
                &[
                    "context",
                    "register",
                    "attach",
                    "call",
                    "unregister",
                    "unref",
                ],
            ),
        ];
        for (step, steps) in cases {
            let bus = fake_bus(5000);
            fake(|s| s.refuse = Some(step));
            let err = bus.call(LAUNCH, &json!({})).unwrap_err();
            assert!(err.ends_with(" refused by the hub (error -1027)"), "{err}");
            fake(|s| {
                assert_eq!(s.steps, steps, "{step}");
                assert_eq!(s.live_errors, 0, "{step}");
            });
        }
        assert_eq!(LsError::empty().text(), "error 0");
    }

    #[test]
    fn ls2_leaks_a_call_it_could_not_cancel() {
        let bus = fake_bus(20);
        fake(|s| {
            s.refuse = Some("cancel");
            s.reply = reply(r#"{"late":true}"#);
            s.reply_after = u32::MAX;
        });
        assert_eq!(
            bus.call(LAUNCH, &json!({})).unwrap_err(),
            "no reply in 20 ms"
        );
        fake(|s| {
            assert!(!s.steps.contains(&"unregister"), "{:?}", s.steps);
            assert!(!s.steps.contains(&"unref"), "{:?}", s.steps);
            s.reply_after = 0;
        });
        // The late reply still finds its slot, which was leaked, not freed.
        // SAFETY: the fake context ignores its argument.
        let delivered = unsafe { fake_context_iteration(std::ptr::null_mut(), 0) };
        assert_eq!(delivered, 1);
    }

    #[test]
    fn ls2_refuses_bad_replies_and_arguments() {
        let bus = fake_bus(5000);
        fake(|s| s.reply = reply("not json"));
        let err = bus.call(LAUNCH, &json!({})).unwrap_err();
        assert!(err.starts_with("unreadable reply"), "{err}");

        let bus = fake_bus(5000);
        fake(|s| s.reply = reply(&"x".repeat(MAX_REPLY + 1)));
        let err = bus.call(LAUNCH, &json!({})).unwrap_err();
        assert_eq!(err, format!("a reply over {MAX_REPLY} bytes"));

        let bus = fake_bus(5000);
        let err = bus.call("luna://a\0b", &json!({})).unwrap_err();
        assert_eq!(err, "a URI with a NUL byte");
        fake(|s| assert!(s.steps.is_empty(), "nothing registered"));

        let missing = Ls2 {
            api: Err("libluna-service2.so.3: no such file".to_owned()),
            timeout: CALL_TIMEOUT,
        };
        assert_eq!(
            missing.call(LAUNCH, &json!({})).unwrap_err(),
            "libluna-service2.so.3: no such file"
        );
    }
}
