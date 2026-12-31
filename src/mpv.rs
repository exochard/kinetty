//! The only module that talks to libmpv. Everything outside it sees owned,
//! typed Rust values; raw pointers and `unsafe` stay here.
//!
//! Ownership and teardown order: [`Mpv`] is shared through `Arc`. A
//! [`RenderContext`] keeps its own `Arc<Mpv>`, so the render context is always
//! freed before the core is destroyed, as libmpv requires. Only one thread may
//! call [`Mpv::wait_event`]; the event thread owns that role.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex};

mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    #[repr(C)]
    pub struct MpvHandle {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub struct MpvRenderContext {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct MpvEvent {
        pub event_id: c_int,
        pub error: c_int,
        pub reply_userdata: u64,
        pub data: *mut c_void,
    }

    #[repr(C)]
    pub struct MpvEventHook {
        pub name: *const c_char,
        pub id: u64,
    }

    #[repr(C)]
    pub struct MpvEventProperty {
        pub name: *const c_char,
        pub format: c_int,
        pub data: *mut c_void,
    }

    #[repr(C)]
    pub struct MpvEventEndFile {
        pub reason: c_int,
        pub error: c_int,
        pub playlist_entry_id: i64,
        pub playlist_insert_id: i64,
        pub playlist_insert_num_entries: c_int,
    }

    #[repr(C)]
    pub struct MpvEventLogMessage {
        pub prefix: *const c_char,
        pub level: *const c_char,
        pub text: *const c_char,
        pub log_level: c_int,
    }

    #[repr(C)]
    pub struct MpvRenderParam {
        pub kind: c_int,
        pub data: *mut c_void,
    }

    pub const FORMAT_NONE: c_int = 0;
    pub const FORMAT_STRING: c_int = 1;
    pub const FORMAT_FLAG: c_int = 3;
    pub const FORMAT_DOUBLE: c_int = 5;

    pub const EVENT_NONE: c_int = 0;
    pub const EVENT_SHUTDOWN: c_int = 1;
    pub const EVENT_LOG_MESSAGE: c_int = 2;
    pub const EVENT_COMMAND_REPLY: c_int = 5;
    pub const EVENT_START_FILE: c_int = 6;
    pub const EVENT_END_FILE: c_int = 7;
    pub const EVENT_FILE_LOADED: c_int = 8;
    pub const EVENT_VIDEO_RECONFIG: c_int = 17;
    pub const EVENT_SEEK: c_int = 20;
    pub const EVENT_PLAYBACK_RESTART: c_int = 21;
    pub const EVENT_PROPERTY_CHANGE: c_int = 22;
    pub const EVENT_HOOK: c_int = 25;
    pub const ERROR_LOADING_FAILED: c_int = -13;

    pub const RENDER_PARAM_INVALID: c_int = 0;
    pub const RENDER_PARAM_API_TYPE: c_int = 1;
    pub const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
    pub const RENDER_PARAM_OPENGL_FBO: c_int = 3;
    pub const RENDER_PARAM_NEXT_FRAME_INFO: c_int = 11;
    pub const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
    pub const RENDER_PARAM_SW_SIZE: c_int = 17;
    pub const RENDER_PARAM_SW_FORMAT: c_int = 18;
    pub const RENDER_PARAM_SW_STRIDE: c_int = 19;
    pub const RENDER_PARAM_SW_POINTER: c_int = 20;
    pub const RENDER_UPDATE_FRAME: u64 = 1;

    #[link(name = "mpv")]
    unsafe extern "C" {
        pub fn mpv_client_api_version() -> u64;
        pub fn mpv_error_string(error: c_int) -> *const c_char;
        pub fn mpv_create() -> *mut MpvHandle;
        pub fn mpv_hook_add(ctx: *mut MpvHandle, userdata: u64, name: *const c_char, priority: c_int) -> c_int;
        pub fn mpv_hook_continue(ctx: *mut MpvHandle, id: u64) -> c_int;
        pub fn mpv_get_property_string(ctx: *mut MpvHandle, name: *const c_char) -> *mut c_char;
        pub fn mpv_free(data: *mut c_void);
        pub fn mpv_initialize(ctx: *mut MpvHandle) -> c_int;
        pub fn mpv_terminate_destroy(ctx: *mut MpvHandle);
        pub fn mpv_set_option_string(ctx: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
        pub fn mpv_command(ctx: *mut MpvHandle, args: *mut *const c_char) -> c_int;
        pub fn mpv_command_async(ctx: *mut MpvHandle, reply_userdata: u64, args: *mut *const c_char) -> c_int;
        pub fn mpv_observe_property(
            mpv: *mut MpvHandle,
            reply_userdata: u64,
            name: *const c_char,
            format: c_int,
        ) -> c_int;
        pub fn mpv_request_log_messages(ctx: *mut MpvHandle, min_level: *const c_char) -> c_int;
        pub fn mpv_wait_event(ctx: *mut MpvHandle, timeout: f64) -> *mut MpvEvent;
        pub fn mpv_wakeup(ctx: *mut MpvHandle);

        pub fn mpv_render_context_create(
            res: *mut *mut MpvRenderContext,
            mpv: *mut MpvHandle,
            params: *mut MpvRenderParam,
        ) -> c_int;
        pub fn mpv_render_context_set_update_callback(
            ctx: *mut MpvRenderContext,
            callback: Option<unsafe extern "C" fn(*mut c_void)>,
            callback_ctx: *mut c_void,
        );
        pub fn mpv_render_context_get_info(ctx: *mut MpvRenderContext, param: MpvRenderParam) -> c_int;
        pub fn mpv_get_time_us(ctx: *mut MpvHandle) -> i64;
        pub fn mpv_render_context_update(ctx: *mut MpvRenderContext) -> u64;
        pub fn mpv_render_context_render(ctx: *mut MpvRenderContext, params: *mut MpvRenderParam) -> c_int;
        pub fn mpv_render_context_free(ctx: *mut MpvRenderContext);
    }
}

/// A libmpv status code turned into a message.
#[derive(Debug, Clone)]
pub struct Error {
    pub context: String,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.context, self.message)
    }
}

impl std::error::Error for Error {}

fn error_text(code: c_int) -> String {
    // SAFETY: mpv_error_string returns a static string for every code.
    unsafe { CStr::from_ptr(ffi::mpv_error_string(code)) }
        .to_string_lossy()
        .into_owned()
}

fn check(code: c_int, context: impl FnOnce() -> String) -> Result<(), Error> {
    if code >= 0 {
        Ok(())
    } else {
        Err(Error {
            context: context(),
            message: error_text(code),
        })
    }
}

/// What a message says about a setting. A header is a key to somebody's account.
fn shown<'a>(words: impl IntoIterator<Item = &'a str>, between: &str) -> String {
    let mut words: Vec<&str> = words.into_iter().collect();
    if let Some(at) = words.iter().position(|w| w.contains("http-header-fields")) {
        words.truncate(at + 1);
    }
    words.join(between)
}

fn cstring(text: &str) -> Result<CString, Error> {
    CString::new(crate::text::to_bytes(text)).map_err(|_| Error {
        context: format!("{:?}", text.replace('\0', "\\0")),
        message: "contains a NUL byte".into(),
    })
}

/// Major version of the client API this process loaded.
pub fn client_api_version() -> (u32, u32) {
    // SAFETY: no arguments, no preconditions.
    let v = unsafe { ffi::mpv_client_api_version() };
    ((v >> 16) as u32, (v & 0xffff) as u32)
}

/// An initialized mpv core.
pub struct Mpv {
    handle: NonNull<ffi::MpvHandle>,
    options: Vec<(String, String)>,
}

// SAFETY: libmpv documents its client API as thread-safe, apart from
// mpv_wait_event, which this crate calls from a single thread only.
unsafe impl Send for Mpv {}
// SAFETY: as above.
unsafe impl Sync for Mpv {}

impl Mpv {
    /// Create a core, apply `options` before initialization and start it.
    pub fn new(options: &[(String, String)]) -> Result<Self, Error> {
        // SAFETY: mpv_create has no preconditions and returns NULL on failure.
        let raw = unsafe { ffi::mpv_create() };
        let handle = NonNull::new(raw).ok_or_else(|| Error {
            context: "mpv_create".into(),
            message: "out of memory".into(),
        })?;
        let mpv = Mpv {
            handle,
            options: options.to_vec(),
        };
        for (name, value) in options {
            let known = |e| Error {
                context: format!("option {}", name.replace('\0', "\\0")),
                ..e
            };
            let (n, v) = (cstring(name).map_err(known)?, cstring(value).map_err(known)?);
            // SAFETY: the handle is live and both strings are NUL-terminated.
            let code = unsafe { ffi::mpv_set_option_string(mpv.raw(), n.as_ptr(), v.as_ptr()) };
            // The value may be a header, or hold one.
            check(code, || format!("option {name}"))?;
        }
        // SAFETY: the handle is live and not yet initialized.
        check(unsafe { ffi::mpv_initialize(mpv.raw()) }, || "mpv_initialize".into())?;
        let level = cstring("warn")?;
        // SAFETY: live handle and NUL-terminated level.
        let code = unsafe { ffi::mpv_request_log_messages(mpv.raw(), level.as_ptr()) };
        check(code, || "request_log_messages".into())?;
        Ok(mpv)
    }

    fn raw(&self) -> *mut ffi::MpvHandle {
        self.handle.as_ptr()
    }

    /// An option as it was written when the core started, empty when it was not
    /// set.
    pub fn given(&self, name: &str) -> &str {
        let last = self.options.iter().rev().find(|(option, _)| option == name);
        last.map_or("", |(_, value)| value)
    }

    fn with_args<R>(args: &[&str], f: impl FnOnce(*mut *const c_char) -> R) -> Result<R, Error> {
        let owned = args.iter().map(|a| cstring(a)).collect::<Result<Vec<_>, _>>();
        let owned = owned.map_err(|e| Error {
            context: shown(args.iter().copied(), " ").replace('\0', "\\0"),
            ..e
        })?;
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        Ok(f(ptrs.as_mut_ptr()))
    }

    /// Ask to be told before an item opens, when it did not and when it did.
    /// The event loop continues each hook.
    pub fn hook_opening(&self) -> Result<(), Error> {
        // The yt-dlp script asks for 10, which mpv's Lua layer makes -40, and
        // must find an address already decided about.
        for (which, name, priority) in [
            (HOOK_LOAD, c"on_load", -100),
            (HOOK_FAILED, c"on_load_fail", -100),
            (HOOK_GIVEN_UP, c"on_load_fail", 100),
            (HOOK_PRELOADED, c"on_preloaded", 0),
        ] {
            // SAFETY: live handle, static hook name.
            let code = unsafe { ffi::mpv_hook_add(self.raw(), which, name.as_ptr(), priority) };
            check(code, || name.to_string_lossy().into_owned())?;
        }
        Ok(())
    }

    /// Ask to be told before an item closes, while its properties are there.
    /// The event loop continues the hook.
    pub fn hook_closing(&self) -> Result<(), Error> {
        let name = c"on_unload";
        // SAFETY: live handle, static hook name.
        let code = unsafe { ffi::mpv_hook_add(self.raw(), HOOK_UNLOAD, name.as_ptr(), 0) };
        check(code, || name.to_string_lossy().into_owned())
    }

    pub fn continue_hook(&self, id: u64) {
        // SAFETY: id came from this handle and is consumed once.
        unsafe { ffi::mpv_hook_continue(self.raw(), id) };
    }

    pub fn property(&self, name: &str) -> Option<String> {
        let name = CString::new(name).ok()?;
        // SAFETY: mpv returns an owned NUL-terminated string or NULL.
        unsafe {
            let ptr = NonNull::new(ffi::mpv_get_property_string(self.raw(), name.as_ptr()))?;
            let value = crate::text::from_bytes(CStr::from_ptr(ptr.as_ptr()).to_bytes());
            ffi::mpv_free(ptr.as_ptr().cast());
            Some(value)
        }
    }

    /// Run a command and wait for mpv to accept it.
    pub fn command(&self, args: &[&str]) -> Result<(), Error> {
        // SAFETY: the array is NULL-terminated and outlives the call.
        let code = Self::with_args(args, |p| unsafe { ffi::mpv_command(self.raw(), p) })?;
        check(code, || shown(args.iter().copied(), " "))
    }

    /// Queue a command; the reply arrives as [`Event::CommandReply`].
    pub fn command_async(&self, id: u64, args: &[&str]) -> Result<(), Error> {
        // SAFETY: mpv copies the arguments before returning.
        let code = Self::with_args(args, |p| unsafe { ffi::mpv_command_async(self.raw(), id, p) })?;
        check(code, || shown(args.iter().copied(), " "))
    }

    /// Ask for change events on a property, delivered with the given kind.
    pub fn observe(&self, id: u64, name: &str, kind: PropKind) -> Result<(), Error> {
        let n = cstring(name)?;
        let format = match kind {
            PropKind::Flag => ffi::FORMAT_FLAG,
            PropKind::Double => ffi::FORMAT_DOUBLE,
            PropKind::Text => ffi::FORMAT_STRING,
        };
        // SAFETY: live handle and NUL-terminated name.
        let code = unsafe { ffi::mpv_observe_property(self.raw(), id, n.as_ptr(), format) };
        check(code, || format!("observe {name}"))
    }

    /// Wake a thread blocked in [`Mpv::wait_event`].
    pub fn wakeup(&self) {
        // SAFETY: live handle; mpv_wakeup is safe from any thread.
        unsafe { ffi::mpv_wakeup(self.raw()) }
    }

    /// Block for the next event. Call from the event thread only.
    pub fn wait_event(&self, timeout: f64) -> Event {
        // SAFETY: only one thread calls this. The returned event and its data
        // stay valid until the next wait_event call, and are copied out here.
        let Some(ev) = (unsafe { ffi::mpv_wait_event(self.raw(), timeout).as_ref() }) else {
            return Event::Nothing;
        };
        match ev.event_id {
            ffi::EVENT_HOOK => {
                // SAFETY: MPV_EVENT_HOOK carries an mpv_event_hook.
                let Some(id) = (unsafe { ev.data.cast::<ffi::MpvEventHook>().as_ref() }).map(|hook| hook.id) else {
                    return Event::Other;
                };
                match ev.reply_userdata {
                    HOOK_LOAD => Event::Loading(id),
                    HOOK_FAILED => Event::NotOpened(id),
                    HOOK_GIVEN_UP => Event::GivenUp(id),
                    HOOK_UNLOAD => Event::Closing(id),
                    _ => Event::Preloaded(id),
                }
            }
            ffi::EVENT_NONE => Event::Nothing,
            ffi::EVENT_SHUTDOWN => Event::Shutdown,
            ffi::EVENT_START_FILE => Event::StartFile,
            ffi::EVENT_FILE_LOADED => Event::FileLoaded,
            ffi::EVENT_VIDEO_RECONFIG => Event::VideoReconfig,
            ffi::EVENT_SEEK => Event::Seek,
            ffi::EVENT_PLAYBACK_RESTART => Event::PlaybackRestart,
            ffi::EVENT_COMMAND_REPLY => Event::CommandReply {
                id: ev.reply_userdata,
                error: (ev.error < 0).then(|| error_text(ev.error)),
            },
            ffi::EVENT_END_FILE => {
                // SAFETY: END_FILE carries an mpv_event_end_file.
                let Some(data) = (unsafe { ev.data.cast::<ffi::MpvEventEndFile>().as_ref() }) else {
                    return Event::Other;
                };
                let reason = match data.reason {
                    0 => EndReason::Eof,
                    2 => EndReason::Stop,
                    3 => EndReason::Quit,
                    4 if data.error == ffi::ERROR_LOADING_FAILED => EndReason::NotOpened(error_text(data.error)),
                    4 => EndReason::Error(error_text(data.error)),
                    _ => EndReason::Redirect,
                };
                Event::EndFile(reason, data.playlist_entry_id)
            }
            ffi::EVENT_LOG_MESSAGE => {
                // SAFETY: LOG_MESSAGE carries an mpv_event_log_message whose
                // strings are NUL-terminated.
                let Some(msg) = (unsafe { ev.data.cast::<ffi::MpvEventLogMessage>().as_ref() }) else {
                    return Event::Other;
                };
                let text = |p: *const c_char| match p.is_null() {
                    true => String::new(),
                    false => unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned(),
                };
                Event::Log {
                    prefix: text(msg.prefix),
                    level: text(msg.level),
                    text: text(msg.text),
                }
            }
            ffi::EVENT_PROPERTY_CHANGE => {
                // SAFETY: PROPERTY_CHANGE carries an mpv_event_property.
                let Some(prop) = (unsafe { ev.data.cast::<ffi::MpvEventProperty>().as_ref() }) else {
                    return Event::Other;
                };
                let value = match prop.format {
                    ffi::FORMAT_NONE => PropValue::Unavailable,
                    _ if prop.data.is_null() => PropValue::Unavailable,
                    // SAFETY: the data pointer matches the declared format.
                    ffi::FORMAT_FLAG => PropValue::Flag(unsafe { *(prop.data as *const c_int) } != 0),
                    ffi::FORMAT_DOUBLE => PropValue::Double(unsafe { *(prop.data as *const f64) }),
                    ffi::FORMAT_STRING => {
                        // SAFETY: for strings, data points to a char*.
                        let s = unsafe { *(prop.data as *const *const c_char) };
                        if s.is_null() {
                            PropValue::Unavailable
                        } else {
                            PropValue::Text(crate::text::from_bytes(unsafe { CStr::from_ptr(s) }.to_bytes()))
                        }
                    }
                    _ => PropValue::Unavailable,
                };
                Event::Property {
                    id: ev.reply_userdata,
                    value,
                }
            }
            _ => Event::Other,
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: the last owner destroys the handle exactly once; render
        // contexts hold an Arc<Mpv> and are therefore already freed.
        unsafe { ffi::mpv_terminate_destroy(self.raw()) }
    }
}

const HOOK_LOAD: u64 = 1;
const HOOK_FAILED: u64 = 2;
const HOOK_GIVEN_UP: u64 = 3;
const HOOK_PRELOADED: u64 = 0;
const HOOK_UNLOAD: u64 = 4;

#[derive(Clone, Copy, Debug)]
pub enum PropKind {
    Flag,
    Double,
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PropValue {
    Unavailable,
    Flag(bool),
    Double(f64),
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum EndReason {
    Eof,
    Stop,
    Quit,
    Error(String),
    /// mpv says no more than that; the reason is in its log.
    NotOpened(String),
    Redirect,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// An item is about to open.
    Loading(u64),
    /// It did not open, and may be given another address.
    NotOpened(u64),
    /// Nothing more is tried, and the log tells why.
    GivenUp(u64),
    Preloaded(u64),
    /// It ends, and all that is known of it can still be read.
    Closing(u64),
    Shutdown,
    StartFile,
    FileLoaded,
    /// With the id of the item in mpv's playlist.
    EndFile(EndReason, i64),
    VideoReconfig,
    Seek,
    PlaybackRestart,
    CommandReply {
        id: u64,
        error: Option<String>,
    },
    Property {
        id: u64,
        value: PropValue,
    },
    Log {
        prefix: String,
        level: String,
        text: String,
    },
    /// The queue is empty, and so is the log.
    Nothing,
    Other,
}

/// Signalled by mpv's render update callback; waited on by the render thread.
#[derive(Default)]
pub struct UpdateSignal {
    pending: Mutex<bool>,
    cond: Condvar,
}

impl UpdateSignal {
    pub fn notify(&self) {
        let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        *p = true;
        self.cond.notify_one();
    }

    /// Wait up to `timeout`; true when an update was signalled.
    pub fn wait(&self, timeout: std::time::Duration) -> bool {
        let guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let (mut guard, _) = self
            .cond
            .wait_timeout_while(guard, timeout, |p| !*p)
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    }
}

unsafe extern "C" fn on_update(data: *mut c_void) {
    // A panic must not unwind into libmpv's thread.
    let result = std::panic::catch_unwind(|| {
        // SAFETY: data is the UpdateSignal kept alive by RenderContext until
        // the callback is cleared.
        let signal = unsafe { &*(data as *const UpdateSignal) };
        signal.notify();
    });
    if result.is_err() {
        std::process::abort();
    }
}

#[repr(C)]
struct OpenGlInit {
    get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ctx: *mut c_void,
}

#[repr(C)]
struct OpenGlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

/// libmpv's renderer: the GPU one when an OpenGL context exists, else the
/// software one. Lives on the render thread only.
pub struct RenderContext {
    ctx: NonNull<ffi::MpvRenderContext>,
    /// mpv holds a bare pointer to it for its callback.
    _signal: Arc<UpdateSignal>,
    /// Declared after `ctx` and dropped after it: the context must be freed
    /// while its GL context is still current.
    gl: Option<crate::gl::Surface>,
    pub readback: std::time::Duration,
    _mpv: Arc<Mpv>,
}

impl RenderContext {
    pub fn new_sw(mpv: Arc<Mpv>, signal: Arc<UpdateSignal>) -> Result<Self, Error> {
        let api = cstring("sw")?;
        let mut params = [
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_API_TYPE,
                data: api.as_ptr() as *mut c_void,
            },
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        Self::create(mpv, &mut params, None, signal)
    }

    /// The GPU renderer on a headless OpenGL context, current on this thread.
    pub fn new_gl(mpv: Arc<Mpv>, surface: crate::gl::Surface, signal: Arc<UpdateSignal>) -> Result<Self, Error> {
        let api = cstring("opengl")?;
        let mut init = OpenGlInit {
            get_proc_address: crate::gl::get_proc_address,
            ctx: std::ptr::null_mut(),
        };
        let mut params = [
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_API_TYPE,
                data: api.as_ptr() as *mut c_void,
            },
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&mut init as *mut OpenGlInit).cast(),
            },
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        Self::create(mpv, &mut params, Some(surface), signal)
    }

    fn create(
        mpv: Arc<Mpv>,
        params: &mut [ffi::MpvRenderParam],
        gl: Option<crate::gl::Surface>,
        signal: Arc<UpdateSignal>,
    ) -> Result<Self, Error> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: params is terminated and outlives the call; mpv is live; for
        // OpenGL the context is current on this thread.
        let code = unsafe { ffi::mpv_render_context_create(&mut raw, mpv.raw(), params.as_mut_ptr()) };
        check(code, || "render context".into())?;
        let ctx = NonNull::new(raw).ok_or_else(|| Error {
            context: "render context".into(),
            message: "null context".into(),
        })?;
        // SAFETY: the pointer stays valid until Drop clears the callback.
        unsafe {
            ffi::mpv_render_context_set_update_callback(
                ctx.as_ptr(),
                Some(on_update),
                Arc::as_ptr(&signal) as *mut c_void,
            )
        };
        Ok(RenderContext {
            ctx,
            _signal: signal,
            gl,
            readback: std::time::Duration::ZERO,
            _mpv: mpv,
        })
    }

    /// Whether frames are drawn by OpenGL rather than in software.
    pub fn is_gpu(&self) -> bool {
        self.gl.is_some()
    }

    /// The player this context draws for.
    pub fn mpv(&self) -> Arc<Mpv> {
        self._mpv.clone()
    }

    /// True when a new video frame is ready to render.
    pub fn frame_ready(&mut self) -> bool {
        // SAFETY: live context, used from its own thread.
        unsafe { ffi::mpv_render_context_update(self.ctx.as_ptr()) & ffi::RENDER_UPDATE_FRAME != 0 }
    }

    /// How long until the waiting frame is meant to be seen. None when it has
    /// no time of its own, as after a seek or for a redraw.
    pub fn frame_due(&mut self) -> Option<std::time::Duration> {
        #[repr(C)]
        #[derive(Default)]
        struct Info {
            flags: u64,
            target: i64,
        }
        let mut info = Info::default();
        let param = ffi::MpvRenderParam {
            kind: ffi::RENDER_PARAM_NEXT_FRAME_INFO,
            data: (&mut info as *mut Info).cast(),
        };
        // SAFETY: live context and handle; info outlives the call.
        let (code, now) = unsafe {
            (
                ffi::mpv_render_context_get_info(self.ctx.as_ptr(), param),
                ffi::mpv_get_time_us(self._mpv.raw()),
            )
        };
        // Without a picture there is no time, and one drawn again is late already.
        const PRESENT: u64 = 1;
        const REDRAW: u64 = 2;
        if code < 0 || info.flags & (PRESENT | REDRAW) != PRESENT {
            return None;
        }
        until_target(info.target, now)
    }

    /// Render the current frame as opaque RGBA into `target`.
    /// `target` must hold `stride * height` bytes and `stride >= width * 4`.
    pub fn render(&mut self, width: u32, height: u32, stride: usize, target: &mut [u8]) -> Result<(), Error> {
        let fits = holds(width, height, stride, target.len());
        if !fits || width == 0 || height == 0 {
            return Err(Error {
                context: "render".into(),
                message: format!(
                    "surface {width}x{height} stride {stride} does not fit {} bytes",
                    target.len()
                ),
            });
        }
        if let Some(surface) = self.gl.as_mut() {
            let fail = |message: String| Error {
                context: "render".into(),
                message,
            };
            let fbo = surface.framebuffer(width, height).map_err(fail)?;
            let mut target_fbo = OpenGlFbo {
                fbo: fbo as c_int,
                w: width as c_int,
                h: height as c_int,
                internal_format: 0x8058,
            };
            // The render thread paces frames itself, as in software; by default
            // libmpv would sleep here until the frame's display time.
            let mut block: c_int = 0;
            // Unflipped, mpv leaves the top row first in the FBO's memory, which
            // is the order glReadPixels returns and the terminal expects.
            let mut params = [
                ffi::MpvRenderParam {
                    kind: ffi::RENDER_PARAM_OPENGL_FBO,
                    data: (&mut target_fbo as *mut OpenGlFbo).cast(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                    data: (&mut block as *mut c_int).cast(),
                },
                ffi::MpvRenderParam {
                    kind: ffi::RENDER_PARAM_INVALID,
                    data: std::ptr::null_mut(),
                },
            ];
            // SAFETY: the FBO belongs to the current context; params outlive the call.
            let code = unsafe { ffi::mpv_render_context_render(self.ctx.as_ptr(), params.as_mut_ptr()) };
            check(code, || "render".into())?;
            let start = std::time::Instant::now();
            let result = surface.read(stride, target).map_err(fail);
            self.readback = start.elapsed();
            return result;
        }
        let mut size = [width as c_int, height as c_int];
        let mut stride_v = stride;
        let format = c"rgb0";
        let mut params = [
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_SW_SIZE,
                data: size.as_mut_ptr().cast(),
            },
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_SW_FORMAT,
                data: format.as_ptr() as *mut c_void,
            },
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_SW_STRIDE,
                data: (&mut stride_v as *mut usize).cast(),
            },
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_SW_POINTER,
                data: target.as_mut_ptr().cast(),
            },
            ffi::MpvRenderParam {
                kind: ffi::RENDER_PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        // SAFETY: every pointer refers to a local that outlives the call and
        // the target size was checked above.
        let code = unsafe { ffi::mpv_render_context_render(self.ctx.as_ptr(), params.as_mut_ptr()) };
        check(code, || "render".into())?;
        crate::kitty::make_opaque(&mut target[..stride * height as usize]);
        Ok(())
    }
}

/// Whether `len` bytes hold a picture of RGBA with rows that far apart.
pub fn holds(width: u32, height: u32, stride: usize, len: usize) -> bool {
    let row = (width as usize).checked_mul(4);
    let all = stride.checked_mul(height as usize);
    row.is_some_and(|row| row <= stride) && all.is_some_and(|all| all <= len)
}

/// libmpv documents the target in microseconds and hands out nanoseconds
/// since 0.37. The reading closest to the present is the right one.
fn until_target(target: i64, now_us: i64) -> Option<std::time::Duration> {
    if target == 0 {
        return None;
    }
    let now = now_us.checked_mul(1000)?;
    let left = [target, target.saturating_mul(1000)]
        .map(|t| t.saturating_sub(now))
        .into_iter()
        .min_by_key(|left| left.unsigned_abs())?;
    u64::try_from(left).ok().map(std::time::Duration::from_nanos)
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        // SAFETY: clear the callback first so mpv stops using the signal, then
        // free the context exactly once while the core is still alive.
        unsafe {
            ffi::mpv_render_context_set_update_callback(self.ctx.as_ptr(), None, std::ptr::null_mut());
            ffi::mpv_render_context_free(self.ctx.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_too_large_to_count_fits_nowhere() {
        assert!(holds(4, 2, 16, 32) && !holds(4, 2, 15, 32) && !holds(4, 3, 16, 32));
        assert!(!holds(1, u32::MAX, usize::MAX / 2, usize::MAX));
    }

    #[test]
    fn a_frames_time_reads_the_same_in_either_unit() {
        let left = |target| until_target(target, 5_000_000).map(|d| d.as_millis());
        assert_eq!(left(5_040_000), Some(40));
        assert_eq!(left(5_040_000_000), Some(40));
        // Late frames and frames without a time are drawn at once.
        assert_eq!(left(4_990_000_000), None);
        assert_eq!(left(0), None);
    }

    #[test]
    fn an_error_never_holds_a_header() {
        let header = "Authorization: Bearer SECRET";
        for (what, extra) in [("nonsense", header), ("append", "Cookie: SECRET\0")] {
            let mpv = Mpv::new(&[]).unwrap();
            let error = mpv
                .command(&["change-list", "http-header-fields", what, extra])
                .unwrap_err();
            assert_eq!(error.context, "change-list http-header-fields");
        }
        for (name, value) in [
            ("http-header-fields-nonsense", "SECRET"),
            ("volume", "SECRET\0"),
            ("demuxer-lavf-o", "headers=Cookie: SECRET,Cookie: x"),
        ] {
            let error = Mpv::new(&[(name.into(), value.into())]).err().unwrap().to_string();
            assert!(!error.contains("SECRET"), "{error}");
        }
    }
}
