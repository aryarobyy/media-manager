//! Main-thread libmpv 0.37 bindings. Only the wakeup callbacks run on mpv threads.
use std::{
    cell::Cell,
    ffi::{c_char, c_double, c_int, c_uchar, c_ulong, c_void, CStr, CString, OsStr},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc,
    },
};

use gtk::{gdk, gio, glib, glib::variant::ToVariant, prelude::*};
use libloading::Library;

macro_rules! cstr {
    ($text:literal) => {{
        const TEXT: &::std::ffi::CStr =
            match ::std::ffi::CStr::from_bytes_with_nul(concat!($text, "\0").as_bytes()) {
                Ok(text) => text,
                Err(_) => panic!("invalid C string literal"),
            };
        TEXT
    }};
}

pub(crate) use cstr;

const MPV_RENDER_PARAM_INVALID: c_int = 0;
const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
const MPV_RENDER_UPDATE_FRAME: u64 = 1;

const MPV_EVENT_NONE: c_int = 0;
const MPV_EVENT_SHUTDOWN: c_int = 1;
const MPV_EVENT_COMMAND_REPLY: c_int = 5;
const MPV_EVENT_START_FILE: c_int = 6;
const MPV_EVENT_END_FILE: c_int = 7;
const MPV_EVENT_FILE_LOADED: c_int = 8;
const MPV_EVENT_SEEK: c_int = 20;
const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;
const MPV_EVENT_QUEUE_OVERFLOW: c_int = 24;

const MPV_FORMAT_STRING: c_int = 1;
const MPV_FORMAT_FLAG: c_int = 3;
const MPV_FORMAT_DOUBLE: c_int = 5;
const MPV_END_FILE_REASON_EOF: c_int = 0;
const MPV_END_FILE_REASON_ERROR: c_int = 4;

#[repr(C)]
struct Handle {
    _opaque: [u8; 0],
}

#[repr(C)]
struct RenderContext {
    _opaque: [u8; 0],
}

#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct OpenGlInitParams {
    get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
struct OpenGlFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

#[repr(C)]
struct RawEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[repr(C)]
struct EventProperty {
    name: *const c_char,
    format: c_int,
    data: *mut c_void,
}

#[repr(C)]
struct StartFile {
    playlist_entry_id: i64,
}

#[repr(C)]
struct EndFile {
    reason: c_int,
    error: c_int,
    playlist_entry_id: i64,
    playlist_insert_id: i64,
    playlist_insert_num_entries: c_int,
}

type Callback = Option<unsafe extern "C" fn(*mut c_void)>;

#[link(name = "mpv")]
extern "C" {
    fn mpv_client_api_version() -> c_ulong;
    fn mpv_create() -> *mut Handle;
    fn mpv_initialize(handle: *mut Handle) -> c_int;
    fn mpv_terminate_destroy(handle: *mut Handle);
    fn mpv_error_string(error: c_int) -> *const c_char;
    fn mpv_set_option_string(handle: *mut Handle, name: *const c_char, value: *const c_char) -> c_int;
    fn mpv_command_async(handle: *mut Handle, id: u64, args: *mut *const c_char) -> c_int;
    fn mpv_observe_property(handle: *mut Handle, id: u64, name: *const c_char, format: c_int) -> c_int;
    fn mpv_unobserve_property(handle: *mut Handle, id: u64) -> c_int;
    fn mpv_wait_event(handle: *mut Handle, timeout: c_double) -> *mut RawEvent;
    fn mpv_set_wakeup_callback(handle: *mut Handle, callback: Callback, data: *mut c_void);
    fn mpv_render_context_create(
        out: *mut *mut RenderContext,
        handle: *mut Handle,
        params: *mut RenderParam,
    ) -> c_int;
    fn mpv_render_context_set_update_callback(
        ctx: *mut RenderContext,
        callback: Callback,
        data: *mut c_void,
    );
    fn mpv_render_context_update(ctx: *mut RenderContext) -> u64;
    fn mpv_render_context_render(ctx: *mut RenderContext, params: *mut RenderParam) -> c_int;
    fn mpv_render_context_free(ctx: *mut RenderContext);
}

extern "C" {
    fn setlocale(category: c_int, locale: *const c_char) -> *mut c_char;
}

// Call once on application startup, after GTK's locale setup and before playback.
pub fn use_numeric_c_locale() {
    const LC_NUMERIC: c_int = 1; // Linux libc ABI.
    unsafe { setlocale(LC_NUMERIC, cstr!("C").as_ptr()) };
}

pub fn error_string(code: c_int) -> String {
    unsafe { CStr::from_ptr(mpv_error_string(code)) }.to_string_lossy().into_owned()
}

fn check(code: c_int) -> Result<(), String> {
    if code < 0 {
        Err(error_string(code))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub enum Property {
    Pause,
    Time,
    Duration,
    Seekable,
    Volume,
    Mute,
    Speed,
    CachePaused,
    Sid,
    Chapter,
    Chapters,
}

impl Property {
    fn spec(self) -> (&'static CStr, c_int) {
        match self {
            Self::Pause => (cstr!("pause"), MPV_FORMAT_FLAG),
            Self::Time => (cstr!("time-pos"), MPV_FORMAT_DOUBLE),
            Self::Duration => (cstr!("duration"), MPV_FORMAT_DOUBLE),
            Self::Seekable => (cstr!("seekable"), MPV_FORMAT_FLAG),
            Self::Volume => (cstr!("volume"), MPV_FORMAT_DOUBLE),
            Self::Mute => (cstr!("mute"), MPV_FORMAT_FLAG),
            Self::Speed => (cstr!("speed"), MPV_FORMAT_DOUBLE),
            Self::CachePaused => (cstr!("paused-for-cache"), MPV_FORMAT_FLAG),
            Self::Sid => (cstr!("sid"), MPV_FORMAT_STRING),
            Self::Chapter => (cstr!("chapter"), MPV_FORMAT_DOUBLE),
            Self::Chapters => (cstr!("chapters"), MPV_FORMAT_DOUBLE),
        }
    }

    fn from_name(name: &CStr) -> Option<Self> {
        [Self::Pause, Self::Time, Self::Duration, Self::Seekable, Self::Volume, Self::Mute,
            Self::Speed, Self::CachePaused, Self::Sid, Self::Chapter, Self::Chapters]
            .into_iter()
            .find(|property| property.spec().0 == name)
    }
}

pub enum EndReason {
    Eof,
    Error(i32),
    Other,
}

pub enum Event {
    Ignored,
    Shutdown,
    Overflow,
    Command(u64, i32),
    Start(i64),
    Loaded,
    End(i64, EndReason),
    Seek,
    Restart,
    Property(u64, Property, Option<f64>),
}

pub const EVENTS: u32 = 1;
pub const FRAME: u32 = 2;
const CLOSED: u32 = 4;

struct Wakeup {
    // Activation on the GTK thread dispatches both notifications through a local handler.
    target: glib::SendWeakRef<gio::SimpleAction>,
    pending: AtomicU32,
}

impl Wakeup {
    fn post(self: &Arc<Self>, flag: u32) {
        if self.pending.fetch_or(flag, Ordering::AcqRel) == 0 {
            let wakeup = self.clone();
            glib::idle_add_once(move || {
                let flags = wakeup.pending.fetch_and(CLOSED, Ordering::AcqRel);
                if flags & CLOSED == 0 {
                    if let Some(target) = wakeup.target.upgrade() {
                        target.activate(Some(&flags.to_variant()));
                    }
                }
            });
        }
    }
}

unsafe extern "C" fn wake_events(data: *mut c_void) {
    (&*data.cast::<Arc<Wakeup>>()).post(EVENTS);
}

unsafe extern "C" fn wake_frame(data: *mut c_void) {
    (&*data.cast::<Arc<Wakeup>>()).post(FRAME);
}

type GlProc = unsafe extern "C" fn();
type EglGetProc = unsafe extern "C" fn(*const c_char) -> Option<GlProc>;
type GlxGetProc = unsafe extern "C" fn(*const c_uchar) -> Option<GlProc>;
type GetCurrentContext = unsafe extern "C" fn() -> *mut c_void;
type GetInteger = unsafe extern "C" fn(u32, *mut c_int);
type Finish = unsafe extern "C" fn();

#[derive(Debug)]
enum GlBackend {
    Egl,
    Glx,
}

struct GlResolver {
    egl: Option<Library>,
    gl: Option<Library>,
    core: Option<Library>,
    backend: GlBackend,
    egl_log_remaining: Cell<u8>,
}

impl GlResolver {
    fn new(context: &gdk::GLContext, debug: bool) -> Result<Self, String> {
        if gdk::GLContext::current().as_ref() != Some(context) {
            return Err("GtkGLArea context is not current".into());
        }
        unsafe {
            let egl = Library::new("libEGL.so.1").ok();
            let gl = Library::new("libGL.so.1").ok();
            let core = Library::new("libOpenGL.so.0").ok();
            let is_current = |lib: &Option<Library>, name: &[u8]| {
                lib.as_ref()
                    .and_then(|lib| lib.get::<GetCurrentContext>(name).ok())
                    .is_some_and(|get_context| !get_context().is_null())
            };
            let egl_current = is_current(&egl, b"eglGetCurrentContext\0");
            let glx_current = is_current(&gl, b"glXGetCurrentContext\0");
            let context_type = context.type_();
            let name = context_type.name();
            let backend = match name {
                "GdkX11GLContextEGL" | "GdkWaylandGLContext" if egl_current => GlBackend::Egl,
                "GdkX11GLContextGLX" if glx_current => GlBackend::Glx,
                "GdkX11GLContextEGL" | "GdkWaylandGLContext" | "GdkX11GLContextGLX" => {
                    return Err(format!("No matching native GL context is current for {name}"));
                }
                _ => match (egl_current, glx_current) {
                    (true, false) => GlBackend::Egl,
                    (false, true) => GlBackend::Glx,
                    _ => return Err(format!("Could not identify the current GL backend for {name}")),
                },
            };
            if debug {
                eprintln!("[media-manager/mpv] GTK context {name}, resolver {backend:?}");
            }
            Ok(Self {
                egl,
                gl,
                core,
                backend,
                egl_log_remaining: Cell::new(if debug { 10 } else { 0 }),
            })
        }
    }

    fn resolve(&self, name: &CStr) -> Option<GlProc> {
        unsafe {
            let lookup = |lib: &Option<Library>| {
                lib.as_ref()?.get::<GlProc>(name.to_bytes_with_nul()).ok().map(|symbol| *symbol)
            };
            match self.backend {
                GlBackend::Egl => {
                    let get_proc = self.egl.as_ref()
                        .and_then(|lib| lib.get::<EglGetProc>(b"eglGetProcAddress\0").ok());
                    let native = get_proc.as_ref().and_then(|get_proc| get_proc(name.as_ptr()));
                    // Core desktop GL exports also cover EGL implementations that
                    // return NULL for GL 1.x entry points.
                    let (proc, source) = native.map(|proc| (proc, "eglGetProcAddress"))
                        .or_else(|| lookup(&self.gl).map(|proc| (proc, "dlsym(libGL.so.1)")))
                        .or_else(|| lookup(&self.core).map(|proc| (proc, "dlsym(libOpenGL.so.0)")))?;
                    let remaining = self.egl_log_remaining.get();
                    if remaining > 0 {
                        self.egl_log_remaining.set(remaining - 1);
                        let egl_result = if native.is_some() {
                            ""
                        } else if get_proc.is_some() {
                            " (eglGetProcAddress returned NULL)"
                        } else {
                            " (eglGetProcAddress unavailable)"
                        };
                        eprintln!(
                            "[media-manager/mpv] EGL {} -> {source} {:p}{egl_result}",
                            name.to_string_lossy(), proc as *const (),
                        );
                    }
                    Some(proc)
                }
                GlBackend::Glx => self.gl.as_ref()
                    .and_then(|lib| lib.get::<GlxGetProc>(b"glXGetProcAddressARB\0").ok())
                    .and_then(|get_proc| get_proc(name.as_ptr().cast()))
                    .or_else(|| lookup(&self.core))
                    .or_else(|| lookup(&self.gl)),
            }
        }
    }
}

unsafe extern "C" fn get_gl_proc(data: *mut c_void, name: *const c_char) -> *mut c_void {
    let resolver = &*data.cast::<GlResolver>();
    resolver.resolve(CStr::from_ptr(name)).map_or(ptr::null_mut(), |proc| {
        proc as *const () as *mut c_void
    })
}

struct Renderer {
    ctx: *mut RenderContext,
    gl_context: gdk::GLContext,
    // libmpv keeps the resolver pointer until the render context is freed.
    _resolver: Box<GlResolver>,
    get_integer: GetInteger,
    finish: Finish,
    log_first_draw: Cell<bool>,
    log_first_frame: Cell<bool>,
}

impl Renderer {
    fn new(handle: *mut Handle, gl_context: gdk::GLContext, debug: bool) -> Result<Self, String> {
        let resolver = Box::new(GlResolver::new(&gl_context, debug)?);
        let get_integer = resolver.resolve(cstr!("glGetIntegerv")).ok_or("Missing glGetIntegerv")?;
        // The ABI of this named GL entry point is void(GLenum, GLint *).
        let get_integer = unsafe { std::mem::transmute::<GlProc, GetInteger>(get_integer) };
        // void glFinish(void). GSK samples the GLArea texture from another context;
        // without this the frame shows black (verified on EGL and GLX).
        let finish = resolver.resolve(cstr!("glFinish")).ok_or("Missing glFinish")?;
        let finish = unsafe { std::mem::transmute::<GlProc, Finish>(finish) };
        let mut init = OpenGlInitParams {
            get_proc_address: get_gl_proc,
            get_proc_address_ctx: (resolver.as_ref() as *const GlResolver).cast_mut().cast(),
        };
        let mut params = [
            RenderParam { kind: MPV_RENDER_PARAM_API_TYPE, data: cstr!("opengl").as_ptr().cast_mut().cast() },
            RenderParam { kind: MPV_RENDER_PARAM_OPENGL_INIT_PARAMS, data: (&mut init as *mut OpenGlInitParams).cast() },
            RenderParam { kind: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
        ];
        let mut ctx = ptr::null_mut();
        check(unsafe { mpv_render_context_create(&mut ctx, handle, params.as_mut_ptr()) })?;
        Ok(Self {
            ctx, gl_context, _resolver: resolver, get_integer, finish,
            log_first_draw: Cell::new(debug),
            log_first_frame: Cell::new(debug),
        })
    }

    fn draw(&self, width: i32, height: i32) -> Result<(), String> {
        const GL_DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
        const GL_RGBA8: c_int = 0x8058;
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        if gdk::GLContext::current().as_ref() != Some(&self.gl_context) {
            return Err("GtkGLArea render context is not current".into());
        }
        // GtkGLArea binds an RGBA8 texture to its draw framebuffer before ::render.
        let mut fbo = OpenGlFbo { fbo: 0, w: width, h: height, internal_format: GL_RGBA8 };
        unsafe { (self.get_integer)(GL_DRAW_FRAMEBUFFER_BINDING, &mut fbo.fbo) };
        if fbo.fbo == 0 {
            return Err("GtkGLArea draw framebuffer is not bound".into());
        }
        let updates = unsafe { mpv_render_context_update(self.ctx) };
        let mut flip_y: c_int = 1;
        let mut params = [
            RenderParam { kind: MPV_RENDER_PARAM_OPENGL_FBO, data: (&mut fbo as *mut OpenGlFbo).cast() },
            RenderParam { kind: MPV_RENDER_PARAM_FLIP_Y, data: (&mut flip_y as *mut c_int).cast() },
            RenderParam { kind: MPV_RENDER_PARAM_INVALID, data: ptr::null_mut() },
        ];
        check(unsafe { mpv_render_context_render(self.ctx, params.as_mut_ptr()) })?;
        unsafe { (self.finish)() };
        if self.log_first_draw.replace(false) {
            eprintln!("[media-manager/mpv] Rendered to GTK FBO {} ({width}x{height})", fbo.fbo);
        }
        if updates & MPV_RENDER_UPDATE_FRAME != 0 && self.log_first_frame.replace(false) {
            eprintln!("[media-manager/mpv] Consumed the first frame update and rendered it");
        }
        Ok(())
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Keep the same GL context current for callback removal and final GL cleanup.
        self.gl_context.make_current();
        unsafe {
            mpv_render_context_set_update_callback(self.ctx, None, ptr::null_mut());
            mpv_render_context_free(self.ctx);
        }
    }
}

pub struct Mpv {
    handle: *mut Handle,
    renderer: Option<Renderer>,
    // The address of this Arc stays fixed until both C callbacks are detached.
    wakeup: Box<Arc<Wakeup>>,
    _target: gio::SimpleAction,
}

impl Mpv {
    pub fn new(gl_context: gdk::GLContext, target: gio::SimpleAction) -> Result<Self, String> {
        let version = unsafe { mpv_client_api_version() };
        if version >> 16 != 2 || version & 0xffff < 2 {
            return Err(format!("Unsupported libmpv client API {}.{}", version >> 16, version & 0xffff));
        }
        let handle = unsafe { mpv_create() };
        if handle.is_null() {
            return Err("Could not create libmpv (check LC_NUMERIC)".into());
        }
        let mut mpv = Self {
            handle,
            renderer: None,
            wakeup: Box::new(Arc::new(Wakeup {
                target: target.downgrade().into(),
                pending: AtomicU32::new(0),
            })),
            _target: target,
        };
        let set_option = |name: &CStr, value: &CStr| {
            check(unsafe { mpv_set_option_string(handle, name.as_ptr(), value.as_ptr()) })
                .map_err(|error| format!("{}: {error}", name.to_string_lossy()))
        };
        for (name, value) in [
            (cstr!("vo"), cstr!("libmpv")),
            (cstr!("hwdec"), cstr!("auto-safe")),
            // Decoder direct rendering into GL buffers yields black frames on EGL
            // (seen with Mesa llvmpipe); the extra copy is cheap.
            (cstr!("vd-lavc-dr"), cstr!("no")),
            (cstr!("config"), cstr!("no")),
            (cstr!("osc"), cstr!("no")),
            (cstr!("input-default-bindings"), cstr!("no")),
            (cstr!("input-vo-keyboard"), cstr!("no")),
            (cstr!("resume-playback"), cstr!("no")),
            (cstr!("save-position-on-quit"), cstr!("no")),
            (cstr!("load-scripts"), cstr!("no")),
            (cstr!("ytdl"), cstr!("no")),
            (cstr!("idle"), cstr!("yes")),
            (cstr!("volume-max"), cstr!("100")),
            (cstr!("screenshot-format"), cstr!("jpg")),
            // %n picks the next free number, so an existing file is never overwritten.
            (cstr!("screenshot-template"), cstr!("%F-%n")),
            // Commands carry the `osd-msg` prefix to show the changed value on the video.
            (cstr!("osd-font-size"), cstr!("30")),
            (cstr!("osd-duration"), cstr!("2000")),
            // Keep the default distinction between a local file and a network stream.
            (cstr!("demuxer-max-bytes"), cstr!("48MiB")),
            (cstr!("demuxer-max-back-bytes"), cstr!("12MiB")),
            (cstr!("cache-secs"), cstr!("12")),
        ] {
            set_option(name, value)?;
        }
        let pictures = glib::user_special_dir(glib::UserDirectory::Pictures).unwrap_or_else(glib::home_dir);
        let pictures = CString::new(pictures.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
        set_option(cstr!("screenshot-directory"), &pictures)?;
        let debug = std::env::var_os("MM_MPV_LOG").as_deref() == Some(OsStr::new("1"));
        if debug {
            set_option(cstr!("terminal"), cstr!("yes"))?;
            set_option(cstr!("input-terminal"), cstr!("no"))?;
            set_option(cstr!("msg-level"), cstr!("all=v"))?;
        }
        // Debug knob: MM_MPV_OPTS="key=value,key=value" passes extra mpv options.
        if let Ok(extra) = std::env::var("MM_MPV_OPTS") {
            for pair in extra.split(',').filter_map(|kv| kv.split_once('=')) {
                if let (Ok(k), Ok(v)) = (std::ffi::CString::new(pair.0), std::ffi::CString::new(pair.1)) {
                    set_option(&k, &v)?;
                }
            }
        }
        check(unsafe { mpv_initialize(handle) })?;
        let renderer = Renderer::new(handle, gl_context, debug)
            .map_err(|error| format!("OpenGL renderer: {error}"))?;
        let data = (&*mpv.wakeup as *const Arc<Wakeup>).cast_mut().cast();
        unsafe {
            mpv_set_wakeup_callback(handle, Some(wake_events), data);
            mpv_render_context_set_update_callback(renderer.ctx, Some(wake_frame), data);
        }
        mpv.renderer = Some(renderer);
        Ok(mpv)
    }

    pub fn draw(&self, width: i32, height: i32) -> Result<(), String> {
        self.renderer.as_ref().map_or(Ok(()), |renderer| renderer.draw(width, height))
    }

    pub fn command(&self, id: u64, args: &[&CStr]) -> Result<(), String> {
        let mut argv: Vec<_> = args.iter().map(|arg| arg.as_ptr()).collect();
        argv.push(ptr::null());
        check(unsafe { mpv_command_async(self.handle, id, argv.as_mut_ptr()) })
    }

    pub fn load(&self, id: u64, path: &Path) -> Result<(), String> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
        self.load_media(id, &path, cstr!("pause=yes"))
    }

    pub fn load_stream(&self, id: u64, url: &str) -> Result<(), String> {
        let url = CString::new(url).map_err(|_| "Invalid stream URL".to_owned())?;
        // HLS needs nested HTTP connections and may open encrypted segments via crypto.
        // Force libavformat for streams so the per-file allowlist covers nested reads.
        let options = cstr!(
            "pause=yes,demuxer=lavf,network-timeout=15,tls-verify=yes,autoload-files=no,\
            stream-lavf-o=[protocol_whitelist=[http,https,tcp,tls,crypto,httpproxy]],\
            demuxer-lavf-o=[protocol_whitelist=[http,https,tcp,tls,crypto,httpproxy]]"
        );
        self.load_media(id, &url, options)
    }

    fn load_media(&self, id: u64, source: &CStr, options: &CStr) -> Result<(), String> {
        // mpv 0.38 added a playlist index before the per-file options argument.
        if unsafe { mpv_client_api_version() } >= ((2 << 16) | 3) {
            self.command(id, &[cstr!("loadfile"), source, cstr!("replace"), cstr!("-1"), options])
        } else {
            self.command(id, &[cstr!("loadfile"), source, cstr!("replace"), options])
        }
    }

    pub fn seek(&self, id: u64, seconds: f64) -> Result<(), String> {
        let seconds = CString::new(format!("{seconds:.3}")).map_err(|error| error.to_string())?;
        self.command(id, &[cstr!("seek"), &seconds, cstr!("absolute+exact")])
    }

    pub fn observe(&self, id: u64, property: Property) -> Result<(), String> {
        let (name, format) = property.spec();
        check(unsafe { mpv_observe_property(self.handle, id, name.as_ptr(), format) })
    }

    pub fn unobserve(&self, id: u64) {
        unsafe { mpv_unobserve_property(self.handle, id) };
    }

    pub fn next_event(&self) -> Option<Event> {
        // mpv owns this memory. Copy all payloads before the next call.
        unsafe {
            let event = &*mpv_wait_event(self.handle, 0.0);
            let value = match event.event_id {
                MPV_EVENT_NONE => return None,
                MPV_EVENT_SHUTDOWN => Event::Shutdown,
                MPV_EVENT_QUEUE_OVERFLOW => Event::Overflow,
                MPV_EVENT_COMMAND_REPLY => Event::Command(event.reply_userdata, event.error),
                MPV_EVENT_START_FILE => Event::Start((*event.data.cast::<StartFile>()).playlist_entry_id),
                MPV_EVENT_FILE_LOADED => Event::Loaded,
                MPV_EVENT_END_FILE => {
                    let end = &*event.data.cast::<EndFile>();
                    let reason = match end.reason {
                        MPV_END_FILE_REASON_EOF => EndReason::Eof,
                        MPV_END_FILE_REASON_ERROR => EndReason::Error(end.error),
                        _ => EndReason::Other,
                    };
                    Event::End(end.playlist_entry_id, reason)
                }
                MPV_EVENT_SEEK => Event::Seek,
                MPV_EVENT_PLAYBACK_RESTART => Event::Restart,
                MPV_EVENT_PROPERTY_CHANGE => {
                    let property = &*event.data.cast::<EventProperty>();
                    let Some(name) = Property::from_name(CStr::from_ptr(property.name)) else {
                        return Some(Event::Ignored);
                    };
                    let value = if property.data.is_null() {
                        None
                    } else {
                        match property.format {
                            MPV_FORMAT_STRING => {
                                // String events hold a char **. Only numeric sid values select a track.
                                let sid = *property.data.cast::<*const c_char>();
                                sid.as_ref().and_then(|_| CStr::from_ptr(sid).to_str().ok()?.parse::<u32>().ok())
                                    .map(f64::from)
                            }
                            MPV_FORMAT_FLAG => Some(f64::from(*property.data.cast::<c_int>())),
                            MPV_FORMAT_DOUBLE => Some(*property.data.cast::<c_double>()),
                            _ => None,
                        }
                    };
                    Event::Property(event.reply_userdata, name, value)
                }
                _ => Event::Ignored,
            };
            Some(value)
        }
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        self.wakeup.pending.fetch_or(CLOSED, Ordering::AcqRel);
        unsafe { mpv_set_wakeup_callback(self.handle, None, ptr::null_mut()) };
        drop(self.renderer.take());
        unsafe { mpv_terminate_destroy(self.handle) };
    }
}
