//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! Our own EGL + OpenGL ES 3 loader (D14: no crates). Finds the GPU driver the same way on every device (D15):
//! Android vendors by `ro.hardware.egl` or a scan of the vendor `egl/` folders, mainline/hosts by the standard
//! libEGL/libGLESv2. Creates a headless context; rendering goes into framebuffer objects.

#![allow(non_snake_case, clippy::missing_safety_doc, clippy::too_many_arguments)]

use lsys::Library;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;

pub type GLenum = u32;
pub type GLuint = u32;
pub type GLint = i32;
pub type GLsizei = i32;
pub type GLfloat = f32;
pub type GLbitfield = u32;
pub type GLsync = *const c_void;
type EGLDisplay = *mut c_void;
type EGLConfig = *mut c_void;
type EGLContext = *mut c_void;
type EGLSurface = *mut c_void;

pub mod c {
    pub const COLOR_BUFFER_BIT: u32 = 0x4000;
    pub const TRIANGLES: u32 = 0x0004;
    pub const TRIANGLE_STRIP: u32 = 0x0005;
    pub const FLOAT: u32 = 0x1406;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const RGBA: u32 = 0x1908;
    pub const RGBA8: u32 = 0x8058;
    pub const R8: u32 = 0x8229;
    pub const RED: u32 = 0x1903;
    pub const UNPACK_ALIGNMENT: u32 = 0x0CF5;
    pub const UNPACK_ROW_LENGTH: u32 = 0x0CF2;
    pub const BGRA_EXT: u32 = 0x80E1;
    pub const TEXTURE_2D: u32 = 0x0DE1;
    pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
    pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
    pub const NEAREST: i32 = 0x2600;
    pub const LINEAR: i32 = 0x2601;
    pub const FRAMEBUFFER: u32 = 0x8D40;
    pub const COLOR_ATTACHMENT0: u32 = 0x8CE0;
    pub const FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const PIXEL_PACK_BUFFER: u32 = 0x88EB;
    pub const STATIC_DRAW: u32 = 0x88E4;
    pub const STREAM_DRAW: u32 = 0x88E0;
    pub const STREAM_READ: u32 = 0x88E1;
    pub const DYNAMIC_DRAW: u32 = 0x88E8;
    pub const MAP_READ_BIT: u32 = 0x0001;
    pub const VERTEX_SHADER: u32 = 0x8B31;
    pub const FRAGMENT_SHADER: u32 = 0x8B30;
    pub const COMPILE_STATUS: u32 = 0x8B81;
    pub const LINK_STATUS: u32 = 0x8B82;
    pub const BLEND: u32 = 0x0BE2;
    pub const SCISSOR_TEST: u32 = 0x0C11;
    pub const TEXTURE_WRAP_S: u32 = 0x2802;
    pub const TEXTURE_WRAP_T: u32 = 0x2803;
    pub const CLAMP_TO_EDGE: i32 = 0x812F;
    pub const SRC_ALPHA: u32 = 0x0302;
    pub const ONE: u32 = 1;
    pub const ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
    pub const VENDOR: u32 = 0x1F00;
    pub const RENDERER: u32 = 0x1F01;
    pub const VERSION: u32 = 0x1F02;
    pub const EXTENSIONS: u32 = 0x1F03;
    pub const SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
    pub const SYNC_FLUSH_COMMANDS_BIT: u32 = 0x0001;
    pub const TIMEOUT_EXPIRED: u32 = 0x911B;
}

// EGL constants.
const EGL_DEFAULT_DISPLAY: *mut c_void = std::ptr::null_mut();
const EGL_NONE: i32 = 0x3038;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_ALPHA_SIZE: i32 = 0x3021;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_PBUFFER_BIT: i32 = 0x0001;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_ES3_BIT: i32 = 0x0040;
const EGL_CONTEXT_CLIENT_VERSION: i32 = 0x3098;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_OPENGL_ES_API: u32 = 0x30A0;
const EGL_VENDOR: i32 = 0x3053;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31DD;

macro_rules! fns {
    ($table:ident { $( $name:ident : fn($($a:ident : $t:ty),*) $(-> $r:ty)? ; )* }) => {
        #[derive(Clone, Copy)]
        pub struct $table { $( pub $name: unsafe extern "C" fn($($t),*) $(-> $r)?, )* }
        impl $table {
            fn load(get: &dyn Fn(&CStr) -> *mut c_void) -> Result<Self, String> {
                Ok(Self { $( $name: {
                    let n = CString::new(stringify!($name)).unwrap();
                    let p = get(&n);
                    if p.is_null() { return Err(format!("missing {}", stringify!($name))); }
                    // SAFETY: the symbol has this C signature per the EGL/GLES specification.
                    unsafe { std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($t),*) $(-> $r)?>(p) }
                }, )* })
            }
        }
    };
}

fns!(Egl {
    eglGetDisplay: fn(d: *mut c_void) -> EGLDisplay;
    eglInitialize: fn(d: EGLDisplay, ma: *mut i32, mi: *mut i32) -> u32;
    eglChooseConfig: fn(d: EGLDisplay, a: *const i32, c: *mut EGLConfig, n: i32, out: *mut i32) -> u32;
    eglBindAPI: fn(api: u32) -> u32;
    eglCreateContext: fn(d: EGLDisplay, c: EGLConfig, share: EGLContext, a: *const i32) -> EGLContext;
    eglCreatePbufferSurface: fn(d: EGLDisplay, c: EGLConfig, a: *const i32) -> EGLSurface;
    eglMakeCurrent: fn(d: EGLDisplay, draw: EGLSurface, read: EGLSurface, ctx: EGLContext) -> u32;
    eglQueryString: fn(d: EGLDisplay, name: i32) -> *const c_char;
    eglGetError: fn() -> i32;
    eglGetProcAddress: fn(name: *const c_char) -> *mut c_void;
});

fns!(Gl {
    glGetString: fn(n: GLenum) -> *const u8;
    glGetError: fn() -> GLenum;
    glViewport: fn(x: GLint, y: GLint, w: GLsizei, h: GLsizei);
    glClearColor: fn(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat);
    glClear: fn(m: GLbitfield);
    glEnable: fn(c: GLenum);
    glDisable: fn(c: GLenum);
    glBlendFunc: fn(s: GLenum, d: GLenum);
    glCreateShader: fn(t: GLenum) -> GLuint;
    glShaderSource: fn(s: GLuint, n: GLsizei, src: *const *const c_char, len: *const GLint);
    glCompileShader: fn(s: GLuint);
    glGetShaderiv: fn(s: GLuint, p: GLenum, out: *mut GLint);
    glGetShaderInfoLog: fn(s: GLuint, max: GLsizei, len: *mut GLsizei, log: *mut c_char);
    glCreateProgram: fn() -> GLuint;
    glAttachShader: fn(p: GLuint, s: GLuint);
    glBindAttribLocation: fn(p: GLuint, i: GLuint, name: *const c_char);
    glLinkProgram: fn(p: GLuint);
    glGetProgramiv: fn(p: GLuint, n: GLenum, out: *mut GLint);
    glGetProgramInfoLog: fn(p: GLuint, max: GLsizei, len: *mut GLsizei, log: *mut c_char);
    glUseProgram: fn(p: GLuint);
    glGetUniformLocation: fn(p: GLuint, name: *const c_char) -> GLint;
    glUniform2f: fn(l: GLint, a: GLfloat, b: GLfloat);
    glUniform1f: fn(l: GLint, a: GLfloat);
    glUniform3f: fn(l: GLint, a: GLfloat, b: GLfloat, c: GLfloat);
    glUniform4f: fn(l: GLint, a: GLfloat, b: GLfloat, c: GLfloat, d: GLfloat);
    glScissor: fn(x: GLint, y: GLint, w: GLsizei, h: GLsizei);
    glDeleteTextures: fn(n: GLsizei, t: *const GLuint);
    glDeleteBuffers: fn(n: GLsizei, b: *const GLuint);
    glDeleteFramebuffers: fn(n: GLsizei, f: *const GLuint);
    glGenBuffers: fn(n: GLsizei, out: *mut GLuint);
    glBindBuffer: fn(t: GLenum, b: GLuint);
    glBufferData: fn(t: GLenum, size: isize, data: *const c_void, usage: GLenum);
    glBufferSubData: fn(t: GLenum, off: isize, size: isize, data: *const c_void);
    glMapBufferRange: fn(t: GLenum, off: isize, len: isize, access: GLbitfield) -> *mut c_void;
    glUnmapBuffer: fn(t: GLenum) -> u8;
    glGenVertexArrays: fn(n: GLsizei, out: *mut GLuint);
    glBindVertexArray: fn(v: GLuint);
    glVertexAttribPointer: fn(i: GLuint, n: GLint, t: GLenum, norm: u8, stride: GLsizei, off: *const c_void);
    glVertexAttribDivisor: fn(i: GLuint, d: GLuint);
    glEnableVertexAttribArray: fn(i: GLuint);
    glDrawArrays: fn(m: GLenum, first: GLint, n: GLsizei);
    glDrawArraysInstanced: fn(m: GLenum, first: GLint, n: GLsizei, inst: GLsizei);
    glGenTextures: fn(n: GLsizei, out: *mut GLuint);
    glBindTexture: fn(t: GLenum, tex: GLuint);
    glTexStorage2D: fn(t: GLenum, levels: GLsizei, fmt: GLenum, w: GLsizei, h: GLsizei);
    glTexParameteri: fn(t: GLenum, p: GLenum, v: GLint);
    glTexSubImage2D: fn(t: GLenum, level: GLint, x: GLint, y: GLint, w: GLsizei, h: GLsizei, f: GLenum, ty: GLenum, data: *const c_void);
    glPixelStorei: fn(p: GLenum, v: GLint);
    glGenFramebuffers: fn(n: GLsizei, out: *mut GLuint);
    glBindFramebuffer: fn(t: GLenum, f: GLuint);
    glFramebufferTexture2D: fn(t: GLenum, a: GLenum, tt: GLenum, tex: GLuint, level: GLint);
    glCheckFramebufferStatus: fn(t: GLenum) -> GLenum;
    glReadPixels: fn(x: GLint, y: GLint, w: GLsizei, h: GLsizei, f: GLenum, t: GLenum, out: *mut c_void);
    glFinish: fn();
    glFlush: fn();
    glFenceSync: fn(cond: GLenum, flags: GLbitfield) -> GLsync;
    glClientWaitSync: fn(s: GLsync, flags: GLbitfield, timeout: u64) -> GLenum;
    glDeleteSync: fn(s: GLsync);
});

/// A current, headless GLES 3 context. Not Send: GL contexts belong to one thread.
/// A dma-buf imported as a texture (its EGL image kept, to be let go with [`Context::drop_image`]).
#[derive(Debug)]
pub struct Image {
    pub tex: GLuint,
    image: *mut c_void,
}

pub struct Context {
    pub gl: Gl,
    pub driver: String,
    /// EGL display extensions, space separated.
    pub egl_extensions: String,
    egl: Egl,
    dpy: EGLDisplay,
    _p: std::marker::PhantomData<*const ()>,
}

/// `ANativeWindowBuffer` (system/window.h + nativebase.h), as the driver reads it.
#[repr(C)]
struct Anb {
    magic: i32,
    version: i32,
    reserved: [*mut c_void; 4],
    inc_ref: unsafe extern "C" fn(*mut c_void),
    dec_ref: unsafe extern "C" fn(*mut c_void),
    width: i32,
    height: i32,
    stride: i32,
    format: i32,
    usage_deprecated: i32,
    layer_count: usize,
    reserved2: [*mut c_void; 1],
    handle: *const c_void,
    usage: u64,
    reserved_proc: [*mut c_void; 7],
}

unsafe extern "C" fn no_ref(_: *mut c_void) {}

/// A render target on a vendor buffer ([`Context::native_buffer_target`]): bind `fbo` to draw into the buffer.
pub struct NativeTarget {
    _anb: Box<Anb>,
    _image: *mut c_void,
    pub tex: GLuint,
    pub fbo: GLuint,
}

/// Where the EGL and GLES libraries are on this device, found from the system, never from a device literal.
pub fn find_driver() -> Result<(String, String), String> {
    #[cfg(target_os = "android")]
    {
        let mut tags = Vec::new();
        if let Some(t) = android_prop("ro.hardware.egl") {
            tags.push(t);
        }
        for dir in ["/vendor/lib64/egl", "/system/lib64/egl"] {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if let Some(t) = n.strip_prefix("libEGL_").and_then(|t| t.strip_suffix(".so")) {
                    tags.push(t.to_string());
                }
            }
            for t in &tags {
                let (egl, gles) = (format!("{dir}/libEGL_{t}.so"), format!("{dir}/libGLESv2_{t}.so"));
                if Path::new(&egl).exists() && Path::new(&gles).exists() {
                    return Ok((egl, gles));
                }
            }
        }
        Err("no vendor EGL driver found in /vendor/lib64/egl or /system/lib64/egl".into())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = Path::new("");
        Ok(("libEGL.so.1".into(), "libGLESv2.so.2".into()))
    }
}

#[cfg(target_os = "android")]
fn android_prop(name: &str) -> Option<String> {
    unsafe extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> i32;
    }
    let n = CString::new(name).ok()?;
    let mut v = [0 as c_char; 92]; // PROP_VALUE_MAX
    // SAFETY: bionic writes at most PROP_VALUE_MAX bytes including the terminator.
    let len = unsafe { __system_property_get(n.as_ptr(), v.as_mut_ptr()) };
    // SAFETY: NUL-terminated by bionic.
    (len > 0).then(|| unsafe { CStr::from_ptr(v.as_ptr()) }.to_string_lossy().into_owned())
}

impl Context {
    /// Loads the device's driver and makes a GLES 3 context current on this thread.
    pub fn headless() -> Result<Self, String> {
        let (egl_path, gles_path) = find_driver()?;
        let egl_lib = Library::open(&egl_path)?;
        let gles_lib = Library::open(&gles_path)?;
        let egl = Egl::load(&|n| egl_lib.sym(n))?;
        // GLES entry points: exported by the GLES library; eglGetProcAddress for drivers that only hand them out.
        let gl = Gl::load(&|n| {
            let p = gles_lib.sym(n);
            // SAFETY: valid C string.
            if p.is_null() { unsafe { (egl.eglGetProcAddress)(n.as_ptr()) } } else { p }
        })?;
        // SAFETY: EGL calls per the spec; every handle is checked before use.
        unsafe {
            let mut dpy = (egl.eglGetDisplay)(EGL_DEFAULT_DISPLAY);
            let (mut ma, mut mi) = (0, 0);
            if dpy.is_null() || (egl.eglInitialize)(dpy, &mut ma, &mut mi) == 0 {
                // Hosts without a window system (CI, a TTY): Mesa's surfaceless platform.
                let gpd = egl_lib.sym(c"eglGetPlatformDisplay");
                if gpd.is_null() {
                    return Err("eglInitialize failed".into());
                }
                let gpd: unsafe extern "C" fn(u32, *mut c_void, *const isize) -> EGLDisplay = std::mem::transmute(gpd);
                dpy = gpd(EGL_PLATFORM_SURFACELESS_MESA, std::ptr::null_mut(), std::ptr::null());
                if dpy.is_null() || (egl.eglInitialize)(dpy, &mut ma, &mut mi) == 0 {
                    return Err(format!("eglInitialize failed: 0x{:x}", (egl.eglGetError)()));
                }
            }
            (egl.eglBindAPI)(EGL_OPENGL_ES_API);
            let attrs = [
                EGL_RED_SIZE,
                8,
                EGL_GREEN_SIZE,
                8,
                EGL_BLUE_SIZE,
                8,
                EGL_ALPHA_SIZE,
                8,
                EGL_SURFACE_TYPE,
                EGL_PBUFFER_BIT,
                EGL_RENDERABLE_TYPE,
                EGL_OPENGL_ES3_BIT,
                EGL_NONE,
            ];
            let (mut cfg, mut n) = (std::ptr::null_mut(), 0);
            if (egl.eglChooseConfig)(dpy, attrs.as_ptr(), &mut cfg, 1, &mut n) == 0 || n < 1 {
                return Err("no RGBA8888 GLES3 pbuffer config".into());
            }
            let ctx = (egl.eglCreateContext)(
                dpy,
                cfg,
                std::ptr::null_mut(),
                [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE].as_ptr(),
            );
            let surf = (egl.eglCreatePbufferSurface)(dpy, cfg, [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE].as_ptr());
            if ctx.is_null() || surf.is_null() || (egl.eglMakeCurrent)(dpy, surf, surf, ctx) == 0 {
                return Err(format!("context: egl error 0x{:x}", (egl.eglGetError)()));
            }
            let s = |n| {
                let p = (gl.glGetString)(n);
                if p.is_null() { String::new() } else { CStr::from_ptr(p.cast()).to_string_lossy().into_owned() }
            };
            let vendor = CStr::from_ptr((egl.eglQueryString)(dpy, EGL_VENDOR)).to_string_lossy().into_owned();
            let driver = format!(
                "{} | {} | {} | EGL {ma}.{mi} {vendor} | {egl_path}",
                s(c::RENDERER),
                s(c::VERSION),
                s(c::VENDOR)
            );
            let ext = (egl.eglQueryString)(dpy, EGL_EXTENSIONS);
            let egl_extensions =
                if ext.is_null() { String::new() } else { CStr::from_ptr(ext).to_string_lossy().into_owned() };
            Ok(Self { gl, driver, egl_extensions, egl, dpy, _p: std::marker::PhantomData })
        }
    }

    pub fn has_egl_extension(&self, name: &str) -> bool {
        self.egl_extensions.split(' ').any(|e| e == name)
    }

    /// The driver's EGL display and entry point lookup (for extension calls made outside this crate).
    pub fn proc_address(&self, name: &CStr) -> *mut c_void {
        // SAFETY: valid C string; the driver returns null for unknown names.
        unsafe { (self.egl.eglGetProcAddress)(name.as_ptr()) }
    }

    /// A texture and framebuffer drawing into a buffer of the vendor's own allocator (gralloc handle), through
    /// EGL_ANDROID_image_native_buffer: the driver reads its own handle, so every vendor's layout (tiling,
    /// compression, offsets) is right without us knowing it. `stride` in pixels, `format` HAL_PIXEL_FORMAT_*.
    pub fn native_buffer_target(
        &self,
        handle: *const c_void,
        size: (u32, u32),
        stride: u32,
        format: i32,
        usage: u64,
    ) -> Result<NativeTarget, String> {
        for e in ["EGL_KHR_image_base", "EGL_ANDROID_image_native_buffer"] {
            if !self.has_egl_extension(e) {
                return Err(format!("driver lacks {e}"));
            }
        }
        let mut anb = Box::new(Anb {
            magic: u32::from_be_bytes(*b"_bfr") as i32,
            version: size_of::<Anb>() as i32,
            reserved: [std::ptr::null_mut(); 4],
            inc_ref: no_ref,
            dec_ref: no_ref,
            width: size.0 as i32,
            height: size.1 as i32,
            stride: stride as i32,
            format,
            usage_deprecated: usage as i32,
            layer_count: 1,
            reserved2: [std::ptr::null_mut(); 1],
            handle,
            usage,
            reserved_proc: [std::ptr::null_mut(); 7],
        });
        // SAFETY: entry points by name with the extension specs' signatures; `anb` outlives the image (kept in the
        // returned target); GL calls on the current context.
        unsafe {
            let create = self.proc_address(c"eglCreateImageKHR");
            let target = self.proc_address(c"glEGLImageTargetTexture2DOES");
            if create.is_null() || target.is_null() {
                return Err("no eglCreateImageKHR / glEGLImageTargetTexture2DOES".into());
            }
            let create: unsafe extern "C" fn(EGLDisplay, EGLContext, u32, *mut c_void, *const i32) -> *mut c_void =
                std::mem::transmute(create);
            let target: unsafe extern "C" fn(GLenum, *mut c_void) = std::mem::transmute(target);
            const EGL_NATIVE_BUFFER_ANDROID: u32 = 0x3140;
            const EGL_IMAGE_PRESERVED_KHR: i32 = 0x30D2;
            let attrs = [EGL_IMAGE_PRESERVED_KHR, 1, EGL_NONE];
            let image = create(
                self.dpy,
                std::ptr::null_mut(),
                EGL_NATIVE_BUFFER_ANDROID,
                (&raw mut *anb).cast(),
                attrs.as_ptr(),
            );
            if image.is_null() {
                return Err("eglCreateImageKHR(native buffer) failed".into());
            }
            let gl = &self.gl;
            let (mut tex, mut fbo) = (0, 0);
            (gl.glGenTextures)(1, &mut tex);
            (gl.glBindTexture)(c::TEXTURE_2D, tex);
            target(c::TEXTURE_2D, image);
            (gl.glGenFramebuffers)(1, &mut fbo);
            (gl.glBindFramebuffer)(c::FRAMEBUFFER, fbo);
            (gl.glFramebufferTexture2D)(c::FRAMEBUFFER, c::COLOR_ATTACHMENT0, c::TEXTURE_2D, tex, 0);
            let st = (gl.glCheckFramebufferStatus)(c::FRAMEBUFFER);
            (gl.glBindFramebuffer)(c::FRAMEBUFFER, 0);
            if st != c::FRAMEBUFFER_COMPLETE {
                return Err(format!("native buffer framebuffer incomplete ({st:#x})"));
            }
            Ok(NativeTarget { _anb: anb, _image: image, tex, fbo })
        }
    }

    /// Flush, and a sync-file fd that signals when everything issued so far is done (EGL_ANDROID_native_fence_sync),
    /// ours to hand on; -1 where the driver has none (then the caller finishes on the CPU).
    pub fn fence_fd(&self) -> i32 {
        const EGL_SYNC_NATIVE_FENCE_ANDROID: u32 = 0x3144;
        if !self.has_egl_extension("EGL_ANDROID_native_fence_sync") {
            return -1;
        }
        // SAFETY: entry points by name with the extension specs' signatures.
        unsafe {
            let (cs, dup, ds) = (
                self.proc_address(c"eglCreateSyncKHR"),
                self.proc_address(c"eglDupNativeFenceFDANDROID"),
                self.proc_address(c"eglDestroySyncKHR"),
            );
            if cs.is_null() || dup.is_null() || ds.is_null() {
                return -1;
            }
            let cs: unsafe extern "C" fn(EGLDisplay, u32, *const i32) -> *mut c_void = std::mem::transmute(cs);
            let dup: unsafe extern "C" fn(EGLDisplay, *mut c_void) -> i32 = std::mem::transmute(dup);
            let ds: unsafe extern "C" fn(EGLDisplay, *mut c_void) -> u32 = std::mem::transmute(ds);
            let s = cs(self.dpy, EGL_SYNC_NATIVE_FENCE_ANDROID, std::ptr::null());
            (self.gl.glFlush)();
            if s.is_null() {
                return -1;
            }
            let fd = dup(self.dpy, s);
            ds(self.dpy, s);
            fd
        }
    }

    /// A texture backed by a dma-buf (EGL_EXT_image_dma_buf_import + GL_OES_EGL_image), for rendering into memory
    /// the CPU or a display engine reads. `fourcc` is a DRM format code; `pitch` is in bytes. The driver says
    /// whether it accepts this buffer: an error here means "use another path", never a device exception.
    pub fn dmabuf_texture(&self, fd: i32, width: u32, height: u32, pitch: u32, fourcc: u32) -> Result<GLuint, String> {
        self.dmabuf_image(fd, width, height, pitch, fourcc).map(|i| i.tex)
    }

    /// Like [`Context::dmabuf_texture`], keeping the EGL image so [`Context::drop_image`] can let both go (a buffer
    /// that does not live as long as the context: an app's surface).
    pub fn dmabuf_image(&self, fd: i32, width: u32, height: u32, pitch: u32, fourcc: u32) -> Result<Image, String> {
        for e in ["EGL_KHR_image_base", "EGL_EXT_image_dma_buf_import"] {
            if !self.has_egl_extension(e) {
                return Err(format!("driver lacks {e}"));
            }
        }
        if !self.has_extension("GL_OES_EGL_image") {
            return Err("driver lacks GL_OES_EGL_image".into());
        }
        // SAFETY: entry points come from the driver by name and have these signatures per the extension specs.
        unsafe {
            let create = (self.egl.eglGetProcAddress)(c"eglCreateImageKHR".as_ptr());
            let target = (self.egl.eglGetProcAddress)(c"glEGLImageTargetTexture2DOES".as_ptr());
            if create.is_null() || target.is_null() {
                return Err("no eglCreateImageKHR / glEGLImageTargetTexture2DOES".into());
            }
            let create: unsafe extern "C" fn(EGLDisplay, EGLContext, u32, *mut c_void, *const i32) -> *mut c_void =
                std::mem::transmute(create);
            let target: unsafe extern "C" fn(GLenum, *mut c_void) = std::mem::transmute(target);
            const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
            const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
            const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
            const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
            const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
            let attrs = [
                EGL_WIDTH,
                width as i32,
                EGL_HEIGHT,
                height as i32,
                EGL_LINUX_DRM_FOURCC_EXT,
                fourcc as i32,
                EGL_DMA_BUF_PLANE0_FD_EXT,
                fd,
                EGL_DMA_BUF_PLANE0_OFFSET_EXT,
                0,
                EGL_DMA_BUF_PLANE0_PITCH_EXT,
                pitch as i32,
                EGL_NONE,
            ];
            let img =
                create(self.dpy, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), attrs.as_ptr());
            if img.is_null() {
                return Err(format!("eglCreateImageKHR: egl error 0x{:x}", (self.egl.eglGetError)()));
            }
            let gl = &self.gl;
            let mut tex = 0;
            (gl.glGenTextures)(1, &mut tex);
            (gl.glBindTexture)(c::TEXTURE_2D, tex);
            target(c::TEXTURE_2D, img);
            // Sampled one texel per pixel; the default filter wants mipmaps an image never has.
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MIN_FILTER, c::LINEAR);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_MAG_FILTER, c::LINEAR);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_WRAP_S, c::CLAMP_TO_EDGE);
            (gl.glTexParameteri)(c::TEXTURE_2D, c::TEXTURE_WRAP_T, c::CLAMP_TO_EDGE);
            let err = (gl.glGetError)();
            if err != 0 {
                (gl.glDeleteTextures)(1, &tex);
                self.destroy_image(img);
                return Err(format!("glEGLImageTargetTexture2DOES: gl error 0x{err:x}"));
            }
            Ok(Image { tex, image: img })
        }
    }

    /// Deletes an imported buffer's texture and its EGL image (the driver keeps what in-flight GPU work still reads).
    pub fn drop_image(&self, i: Image) {
        // SAFETY: a texture of this context; GL call on the current context.
        unsafe { (self.gl.glDeleteTextures)(1, &i.tex) };
        self.destroy_image(i.image);
    }

    fn destroy_image(&self, image: *mut c_void) {
        // SAFETY: the entry point by name with the extension spec's signature; `image` was made on `dpy`.
        unsafe {
            let d = (self.egl.eglGetProcAddress)(c"eglDestroyImageKHR".as_ptr());
            if !d.is_null() {
                let d: unsafe extern "C" fn(EGLDisplay, *mut c_void) -> u32 = std::mem::transmute(d);
                d(self.dpy, image);
            }
        }
    }

    pub fn has_extension(&self, name: &str) -> bool {
        // SAFETY: context is current; the string is static driver data.
        let p = unsafe { (self.gl.glGetString)(c::EXTENSIONS) };
        // SAFETY: non-null: the driver's NUL-terminated extension string, which lives as long as the context.
        !p.is_null() && unsafe { CStr::from_ptr(p.cast()) }.to_string_lossy().split(' ').any(|e| e == name)
    }

    /// Compiles and links a program; attribute `i` of `attribs` is bound to location `i`.
    pub fn program(&self, vs: &str, fs: &str, attribs: &[&str]) -> Result<GLuint, String> {
        let gl = &self.gl;
        // SAFETY: context current; all pointers are valid for the calls.
        unsafe {
            let shader = |kind, src: &str| -> Result<GLuint, String> {
                let s = (gl.glCreateShader)(kind);
                let c = CString::new(src).unwrap();
                (gl.glShaderSource)(s, 1, &c.as_ptr(), std::ptr::null());
                (gl.glCompileShader)(s);
                let mut ok = 0;
                (gl.glGetShaderiv)(s, c::COMPILE_STATUS, &mut ok);
                if ok == 0 {
                    let mut log = [0 as c_char; 2048];
                    (gl.glGetShaderInfoLog)(s, 2048, std::ptr::null_mut(), log.as_mut_ptr());
                    return Err(CStr::from_ptr(log.as_ptr()).to_string_lossy().into_owned());
                }
                Ok(s)
            };
            let p = (gl.glCreateProgram)();
            (gl.glAttachShader)(p, shader(c::VERTEX_SHADER, vs)?);
            (gl.glAttachShader)(p, shader(c::FRAGMENT_SHADER, fs)?);
            for (i, a) in attribs.iter().enumerate() {
                let c = CString::new(*a).unwrap();
                (gl.glBindAttribLocation)(p, i as u32, c.as_ptr());
            }
            (gl.glLinkProgram)(p);
            let mut ok = 0;
            (gl.glGetProgramiv)(p, c::LINK_STATUS, &mut ok);
            if ok == 0 {
                let mut log = [0 as c_char; 2048];
                (gl.glGetProgramInfoLog)(p, 2048, std::ptr::null_mut(), log.as_mut_ptr());
                return Err(CStr::from_ptr(log.as_ptr()).to_string_lossy().into_owned());
            }
            Ok(p)
        }
    }
}
