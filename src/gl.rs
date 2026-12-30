//! A headless OpenGL context for libmpv's GPU renderer.
//!
//! The software renderer scales with plain filters; the GPU renderer runs the
//! same shaders as a graphical mpv (high-quality scaling, debanding,
//! dithering). Frames are drawn into an offscreen framebuffer and read back
//! into the bytes the terminal receives. Everything here lives on the render
//! thread, which owns the context.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

type EglDisplay = *mut c_void;
type EglContext = *mut c_void;
type EglConfig = *mut c_void;
type EglDevice = *mut c_void;
type EglSurface = *mut c_void;

const EGL_NONE: c_int = 0x3038;
const EGL_RENDERABLE_TYPE: c_int = 0x3040;
const EGL_OPENGL_BIT: c_int = 0x0008;
const EGL_SURFACE_TYPE: c_int = 0x3033;
const EGL_PBUFFER_BIT: c_int = 0x0001;
const EGL_OPENGL_ES3_BIT: c_int = 0x0040;
const EGL_OPENGL_API: c_uint = 0x30A2;
const EGL_OPENGL_ES_API: c_uint = 0x30A0;
const EGL_CONTEXT_MAJOR_VERSION: c_int = 0x3098;
const EGL_WIDTH: c_int = 0x3057;
const EGL_HEIGHT: c_int = 0x3056;
const EGL_PLATFORM_DEVICE_EXT: c_uint = 0x313F;
const EGL_PLATFORM_SURFACELESS_MESA: c_uint = 0x31DD;

const GL_RENDERER: c_uint = 0x1F01;
const GL_FRAMEBUFFER: c_uint = 0x8D40;
const GL_COLOR_ATTACHMENT0: c_uint = 0x8CE0;
const GL_FRAMEBUFFER_COMPLETE: c_uint = 0x8CD5;
const GL_TEXTURE_2D: c_uint = 0x0DE1;
const GL_RGBA8: c_int = 0x8058;
const GL_RGBA: c_uint = 0x1908;
const GL_UNSIGNED_BYTE: c_uint = 0x1401;
const GL_PACK_ALIGNMENT: c_uint = 0x0D05;
const GL_PACK_ROW_LENGTH: c_uint = 0x0D02;
const GL_TEXTURE_MIN_FILTER: c_uint = 0x2801;
const GL_TEXTURE_MAG_FILTER: c_uint = 0x2800;
const GL_NEAREST: c_int = 0x2600;
const GL_SCISSOR_TEST: c_uint = 0x0C11;
const GL_COLOR_BUFFER_BIT: c_uint = 0x4000;

#[link(name = "EGL")]
unsafe extern "C" {
    fn eglGetProcAddress(name: *const c_char) -> *mut c_void;
    fn eglInitialize(dpy: EglDisplay, major: *mut c_int, minor: *mut c_int) -> c_uint;
    fn eglTerminate(dpy: EglDisplay) -> c_uint;
    fn eglBindAPI(api: c_uint) -> c_uint;
    fn eglChooseConfig(
        dpy: EglDisplay,
        attribs: *const c_int,
        configs: *mut EglConfig,
        size: c_int,
        count: *mut c_int,
    ) -> c_uint;
    fn eglCreateContext(dpy: EglDisplay, config: EglConfig, share: EglContext, attribs: *const c_int) -> EglContext;
    fn eglDestroyContext(dpy: EglDisplay, ctx: EglContext) -> c_uint;
    fn eglMakeCurrent(dpy: EglDisplay, draw: EglSurface, read: EglSurface, ctx: EglContext) -> c_uint;
    fn eglCreatePbufferSurface(dpy: EglDisplay, config: EglConfig, attribs: *const c_int) -> EglSurface;
    fn eglDestroySurface(dpy: EglDisplay, surface: EglSurface) -> c_uint;
    fn eglGetError() -> c_int;
}

/// Of the extension. The core function of EGL 1.5 takes wider attributes.
type GetPlatformDisplay = unsafe extern "C" fn(c_uint, *mut c_void, *const c_int) -> EglDisplay;
type QueryDevices = unsafe extern "C" fn(c_int, *mut EglDevice, *mut c_int) -> c_uint;

/// The handful of GL calls this module makes itself.
/// Declares the GL entry points this module calls and their loader, so each
/// signature is written once.
macro_rules! gl_api {
    ($($field:ident: $sym:ident = $ty:ty,)*) => {
        struct Gl {
            $($field: $ty,)*
        }

        impl Gl {
            fn load() -> Result<Self, String> {
                Ok(Gl {
                    $($field: {
                        let p = proc(&std::ffi::CString::new(stringify!($sym)).expect("no NUL"))?;
                        // SAFETY: the driver returned this exact entry point,
                        // whose C signature is the declared field type.
                        unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
                    },)*
                })
            }
        }
    };
}

gl_api! {
    get_string: glGetString = unsafe extern "C" fn(c_uint) -> *const c_char,
    gen_framebuffers: glGenFramebuffers = unsafe extern "C" fn(c_int, *mut c_uint),
    delete_framebuffers: glDeleteFramebuffers = unsafe extern "C" fn(c_int, *const c_uint),
    bind_framebuffer: glBindFramebuffer = unsafe extern "C" fn(c_uint, c_uint),
    framebuffer_texture_2d: glFramebufferTexture2D = unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint, c_int),
    check_framebuffer_status: glCheckFramebufferStatus = unsafe extern "C" fn(c_uint) -> c_uint,
    gen_textures: glGenTextures = unsafe extern "C" fn(c_int, *mut c_uint),
    delete_textures: glDeleteTextures = unsafe extern "C" fn(c_int, *const c_uint),
    bind_texture: glBindTexture = unsafe extern "C" fn(c_uint, c_uint),
    tex_image_2d: glTexImage2D = unsafe extern "C" fn(c_uint, c_int, c_int, c_int, c_int, c_int, c_uint, c_uint, *const c_void),
    tex_parameteri: glTexParameteri = unsafe extern "C" fn(c_uint, c_uint, c_int),
    pixel_storei: glPixelStorei = unsafe extern "C" fn(c_uint, c_int),
    disable: glDisable = unsafe extern "C" fn(c_uint),
    color_mask: glColorMask = unsafe extern "C" fn(u8, u8, u8, u8),
    clear_color: glClearColor = unsafe extern "C" fn(f32, f32, f32, f32),
    clear: glClear = unsafe extern "C" fn(c_uint),
    read_pixels: glReadPixels = unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_uint, c_uint, *mut c_void),
}

fn proc(name: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: name is NUL-terminated; eglGetProcAddress has no other preconditions.
    let p = unsafe { eglGetProcAddress(name.as_ptr()) };
    if p.is_null() {
        Err(format!("OpenGL has no {}", name.to_string_lossy()))
    } else {
        Ok(p)
    }
}

/// The resolver libmpv uses for every GL function it needs.
pub unsafe extern "C" fn get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: libmpv passes a NUL-terminated name.
    unsafe { eglGetProcAddress(name) }
}

/// The kinds of OpenGL mpv draws with, best first. Drivers of small machines
/// often have only the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Api {
    Desktop,
    Es3,
}

/// What a context is made current with. Pictures go to a framebuffer of their
/// own, so it needs no surface, but not every driver allows that. The other is
/// a small one nobody draws on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ground {
    None,
    Pbuffer,
}

/// A current OpenGL context with an offscreen framebuffer sized to the video.
pub struct Surface {
    display: EglDisplay,
    context: EglContext,
    /// Null, or what the context had to be made current with.
    ground: EglSurface,
    gl: Gl,
    fbo: c_uint,
    texture: c_uint,
    size: (u32, u32),
}

/// Headless displays to try, best first: each GPU device, then Mesa's
/// surfaceless platform.
fn displays() -> Vec<EglDisplay> {
    let get_platform: Option<GetPlatformDisplay> = proc(c"eglGetPlatformDisplayEXT")
        .ok()
        // SAFETY: the extension entry point has this signature.
        .map(|p| unsafe { std::mem::transmute::<*mut c_void, GetPlatformDisplay>(p) });
    let query: Option<QueryDevices> = proc(c"eglQueryDevicesEXT")
        .ok()
        // SAFETY: as above.
        .map(|p| unsafe { std::mem::transmute::<*mut c_void, QueryDevices>(p) });
    let mut candidates = Vec::new();
    if let (Some(gpd), Some(q)) = (get_platform, query) {
        let mut devices = [std::ptr::null_mut(); 8];
        let mut n = 0;
        // SAFETY: the array holds 8 entries and n receives the count.
        if unsafe { q(devices.len() as c_int, devices.as_mut_ptr(), &mut n) } != 0 {
            for d in devices.iter().take(n.max(0) as usize) {
                // SAFETY: d is a device the driver returned.
                candidates.push(unsafe { gpd(EGL_PLATFORM_DEVICE_EXT, *d, std::ptr::null()) });
            }
        }
    }
    if let Some(gpd) = get_platform {
        // SAFETY: Mesa's surfaceless platform takes no native display.
        candidates.push(unsafe { gpd(EGL_PLATFORM_SURFACELESS_MESA, std::ptr::null_mut(), std::ptr::null()) });
    }
    candidates.into_iter().filter(|d| !d.is_null()).collect()
}

fn without_gpu(renderer: &str) -> bool {
    let name = renderer.to_ascii_lowercase();
    let known = ["llvmpipe", "softpipe", "swrast", "swiftshader", "software rasterizer"];
    known.iter().any(|software| name.contains(software))
}

/// Let go of a context and what it was current with; either may be null.
///
/// # Safety
/// Both belong to `display`, which is initialized, and nobody uses them after.
unsafe fn release_egl(display: EglDisplay, context: EglContext, ground: EglSurface) {
    let none = std::ptr::null_mut();
    // SAFETY: as the caller promises.
    unsafe {
        eglMakeCurrent(display, none, none, none);
        if !context.is_null() {
            eglDestroyContext(display, context);
        }
        if !ground.is_null() {
            eglDestroySurface(display, ground);
        }
    }
}

/// The failure message for `what`, from the last EGL error.
fn egl_failure(what: &str) -> String {
    // SAFETY: plain query of the last EGL error.
    let code = unsafe { eglGetError() };
    format!("{what} failed (EGL error {code:#x})")
}

impl Surface {
    /// An OpenGL context, current on this thread, on the first display that
    /// offers one. OpenGL drawn by the processor is slower than mpv's own
    /// software renderer, and taken only when `any` will do. The `apis` are tried
    /// in their order.
    pub fn new(any: bool, apis: &[Api]) -> Result<Self, String> {
        let mut why = "no headless EGL display".to_string();
        for display in displays() {
            let (mut major, mut minor) = (0, 0);
            // SAFETY: display came from the driver.
            if unsafe { eglInitialize(display, &mut major, &mut minor) } == 0 {
                // SAFETY: plain query of the last EGL error.
                why = format!("no headless EGL display (EGL error {:#x})", unsafe { eglGetError() });
                continue;
            }
            match Self::on(display, apis) {
                Ok(surface) => match surface.software().filter(|_| !any) {
                    Some(name) => why = format!("{name} draws without a GPU"),
                    None => return Ok(surface),
                },
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    /// The name of the renderer, if the processor does its work.
    fn software(&self) -> Option<String> {
        // SAFETY: the context is current, and GL hands out a constant string.
        let name = unsafe { (self.gl.get_string)(GL_RENDERER) };
        // SAFETY: as above, NUL-terminated.
        let name = (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned())?;
        without_gpu(&name).then_some(name)
    }

    /// A context on an initialized display; the display is terminated on failure.
    fn on(display: EglDisplay, apis: &[Api]) -> Result<Self, String> {
        let mut first = None;
        for &api in apis {
            for ground in [Ground::None, Ground::Pbuffer] {
                match Self::with(display, api, ground) {
                    Ok(surface) => return Ok(surface),
                    Err(e) => {
                        crate::text::trace(&format!("{api:?} on {ground:?}: {e}"));
                        // The rest are makeshifts, and fail for their own reasons.
                        first.get_or_insert(e);
                    }
                }
            }
        }
        // SAFETY: display is initialized, and no context is left on it.
        unsafe { eglTerminate(display) };
        Err(first.unwrap_or_default())
    }

    /// One way to a context. A failure leaves the display as it was.
    fn with(display: EglDisplay, api: Api, ground: Ground) -> Result<Self, String> {
        let (name, bit, version): (_, _, &[c_int]) = match api {
            Api::Desktop => (EGL_OPENGL_API, EGL_OPENGL_BIT, &[EGL_NONE]),
            Api::Es3 => (
                EGL_OPENGL_ES_API,
                EGL_OPENGL_ES3_BIT,
                &[EGL_CONTEXT_MAJOR_VERSION, 3, EGL_NONE],
            ),
        };
        // SAFETY: display is initialized; attribute lists end with EGL_NONE.
        // What was made goes again on every way out that fails.
        unsafe {
            if eglBindAPI(name) == 0 {
                return Err(egl_failure("selecting OpenGL"));
            }
            // Left out, it would ask for windows, which a headless display has not.
            let surfaces = match ground {
                Ground::None => 0,
                Ground::Pbuffer => EGL_PBUFFER_BIT,
            };
            let attribs = [EGL_RENDERABLE_TYPE, bit, EGL_SURFACE_TYPE, surfaces, EGL_NONE];
            let mut config = std::ptr::null_mut();
            let mut count = 0;
            if eglChooseConfig(display, attribs.as_ptr(), &mut config, 1, &mut count) == 0 || count < 1 {
                return Err(egl_failure("choosing a GL config"));
            }
            let mut under = std::ptr::null_mut();
            if ground == Ground::Pbuffer {
                let size = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
                under = eglCreatePbufferSurface(display, config, size.as_ptr());
                if under.is_null() {
                    return Err(egl_failure("creating an offscreen surface"));
                }
            }
            let context = eglCreateContext(display, config, std::ptr::null_mut(), version.as_ptr());
            // The error is read before anything goes, which would reset it.
            if context.is_null() {
                let why = egl_failure("creating a GL context");
                release_egl(display, context, under);
                return Err(why);
            }
            if eglMakeCurrent(display, under, under, context) == 0 {
                let why = egl_failure("activating the GL context");
                release_egl(display, context, under);
                return Err(why);
            }
            let gl = match Gl::load() {
                Ok(gl) => gl,
                Err(e) => {
                    release_egl(display, context, under);
                    return Err(e);
                }
            };
            Ok(Surface {
                display,
                context,
                ground: under,
                gl,
                fbo: 0,
                texture: 0,
                size: (0, 0),
            })
        }
    }

    /// The framebuffer to draw a `width`×`height` frame into, made on demand.
    pub fn framebuffer(&mut self, width: u32, height: u32) -> Result<c_uint, String> {
        if self.size == (width, height) && self.fbo != 0 {
            return Ok(self.fbo);
        }
        self.release();
        let g = &self.gl;
        // SAFETY: the context is current on this thread; the ids are written
        // by GL and used only with this context.
        unsafe {
            (g.gen_textures)(1, &mut self.texture);
            (g.bind_texture)(GL_TEXTURE_2D, self.texture);
            (g.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (g.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (g.tex_image_2d)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA8,
                width as c_int,
                height as c_int,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                std::ptr::null(),
            );
            (g.gen_framebuffers)(1, &mut self.fbo);
            (g.bind_framebuffer)(GL_FRAMEBUFFER, self.fbo);
            (g.framebuffer_texture_2d)(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, self.texture, 0);
            if (g.check_framebuffer_status)(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE {
                self.release();
                return Err("the offscreen framebuffer is incomplete".into());
            }
        }
        self.size = (width, height);
        Ok(self.fbo)
    }

    /// Copy the framebuffer into `target` as opaque RGBA rows of `stride` bytes.
    pub fn read(&mut self, stride: usize, target: &mut [u8]) -> Result<(), String> {
        let (w, h) = self.size;
        if self.fbo == 0 || !crate::mpv::holds(w, h, stride, target.len()) || !stride.is_multiple_of(4) {
            return Err("the readback target does not fit the frame".into());
        }
        let g = &self.gl;
        // SAFETY: target holds stride*h bytes, checked above; the context is current.
        unsafe {
            (g.bind_framebuffer)(GL_FRAMEBUFFER, self.fbo);
            // Only alpha is written: the terminal would blend anything less.
            (g.disable)(GL_SCISSOR_TEST);
            (g.color_mask)(0, 0, 0, 1);
            (g.clear_color)(0.0, 0.0, 0.0, 1.0);
            (g.clear)(GL_COLOR_BUFFER_BIT);
            (g.color_mask)(1, 1, 1, 1);
            (g.pixel_storei)(GL_PACK_ALIGNMENT, 4);
            (g.pixel_storei)(GL_PACK_ROW_LENGTH, (stride / 4) as c_int);
            (g.read_pixels)(
                0,
                0,
                w as c_int,
                h as c_int,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                target.as_mut_ptr().cast(),
            );
            (g.pixel_storei)(GL_PACK_ROW_LENGTH, 0);
        }
        Ok(())
    }

    fn release(&mut self) {
        let g = &self.gl;
        // SAFETY: deleting ids made by this context (0 is ignored by GL).
        unsafe {
            if self.fbo != 0 {
                (g.delete_framebuffers)(1, &self.fbo);
            }
            if self.texture != 0 {
                (g.delete_textures)(1, &self.texture);
            }
        }
        self.fbo = 0;
        self.texture = 0;
        self.size = (0, 0);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.release();
        // SAFETY: all three were made together and go together.
        unsafe {
            release_egl(self.display, self.context, self.ground);
            eglTerminate(self.display);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renderer_without_a_gpu_is_known_by_its_name() {
        assert!(without_gpu("llvmpipe (LLVM 19.1.0, 256 bits)") && without_gpu("softpipe"));
        assert!(without_gpu(
            "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (LLVM 10.0.0)))"
        ));
        assert!(
            !without_gpu("NVIDIA GeForce RTX 4070/PCIe/SSE2")
                && !without_gpu("Mesa Intel(R) UHD Graphics 620 (KBL GT2)")
        );
    }

    /// Every way to a context draws and reads back, wherever the driver has it.
    #[test]
    fn a_picture_comes_back_from_every_kind_of_context() {
        let mut drawn = Vec::new();
        for display in displays() {
            for api in [Api::Desktop, Api::Es3] {
                for ground in [Ground::None, Ground::Pbuffer] {
                    let (mut major, mut minor) = (0, 0);
                    // SAFETY: display came from the driver.
                    if unsafe { eglInitialize(display, &mut major, &mut minor) } == 0 {
                        continue;
                    }
                    let Ok(mut surface) = Surface::with(display, api, ground) else {
                        // SAFETY: initialized above, and nothing is left on it.
                        unsafe { eglTerminate(display) };
                        continue;
                    };
                    assert_eq!(surface.ground.is_null(), ground == Ground::None);
                    let fbo = surface.framebuffer(6, 4).unwrap();
                    // SAFETY: the context is current on this thread.
                    unsafe {
                        (surface.gl.bind_framebuffer)(GL_FRAMEBUFFER, fbo);
                        (surface.gl.clear_color)(1.0, 0.0, 1.0, 0.0);
                        (surface.gl.clear)(GL_COLOR_BUFFER_BIT);
                    }
                    let mut pixels = vec![7; 32 * 4];
                    surface.read(32, &mut pixels).unwrap();
                    for row in pixels.chunks(32) {
                        assert_eq!(row[..24], [255, 0, 255, 255].repeat(6), "{api:?} on {ground:?}");
                        assert_eq!(row[24..], [7; 8], "beside the picture");
                    }
                    drawn.push((api, ground));
                }
            }
        }
        // CI has the drivers of Mesa, which can do all four.
        if std::env::var_os("CI").is_some() {
            for way in [
                (Api::Desktop, Ground::None),
                (Api::Desktop, Ground::Pbuffer),
                (Api::Es3, Ground::None),
                (Api::Es3, Ground::Pbuffer),
            ] {
                assert!(drawn.contains(&way), "{way:?} drew nothing: {drawn:?}");
            }
        }
    }
}
