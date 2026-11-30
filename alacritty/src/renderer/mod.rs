use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fmt, ptr};

use ahash::RandomState;
use crossfont::Metrics;
use glutin::context::{ContextApi, GlContext, PossiblyCurrentContext};
use glutin::display::{GetGlDisplay, GlDisplay};
use log::{LevelFilter, debug, info};
use unicode_width::UnicodeWidthChar;

use alacritty_terminal::index::Point;
use alacritty_terminal::graphics::{KittyImageFrame, VisibleImagePlacement};
use alacritty_terminal::term::cell::Flags;

use crate::config::debug::RendererPreference;
use crate::display::SizeInfo;
use crate::display::color::Rgb;
use crate::display::content::RenderableCell;
use crate::gl;
use crate::renderer::images::ImageRenderer;
use crate::renderer::rects::{RectRenderer, RenderRect};
use crate::renderer::shader::ShaderError;

pub mod images;
pub mod platform;
pub mod rects;
mod shader;
mod text;

pub use text::{GlyphCache, LoaderApi};

use shader::ShaderVersion;
use text::{Gles2Renderer, Glsl3Renderer, TextRenderer};

/// Whether the OpenGL functions have been loaded.
pub static GL_FUNS_LOADED: AtomicBool = AtomicBool::new(false);

#[derive(Debug)]
pub enum Error {
    /// Shader error.
    Shader(ShaderError),

    /// Other error.
    Other(String),
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Shader(err) => err.source(),
            Error::Other(_) => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Shader(err) => {
                write!(f, "There was an error initializing the shaders: {err}")
            },
            Error::Other(err) => {
                write!(f, "{err}")
            },
        }
    }
}

impl From<ShaderError> for Error {
    fn from(val: ShaderError) -> Self {
        Error::Shader(val)
    }
}

impl From<String> for Error {
    fn from(val: String) -> Self {
        Error::Other(val)
    }
}

#[derive(Debug)]
enum TextRendererProvider {
    Gles2(Gles2Renderer),
    Glsl3(Glsl3Renderer),
}

#[derive(Debug)]
pub struct Renderer {
    text_renderer: TextRendererProvider,
    rect_renderer: RectRenderer,
    image_renderer: Option<ImageRenderer>,
    robustness: bool,

    /// Bottom-left origin of the active pane in OpenGL window coordinates.
    origin: (i32, i32),

    /// Whether rendering is currently clipped to a pane.
    scissor: bool,
}

/// Wrapper around gl::GetString with error checking and reporting.
fn gl_get_string(
    string_id: gl::types::GLenum,
    description: &str,
) -> Result<Cow<'static, str>, Error> {
    unsafe {
        let string_ptr = gl::GetString(string_id);
        match gl::GetError() {
            gl::NO_ERROR if !string_ptr.is_null() => {
                Ok(CStr::from_ptr(string_ptr as *const _).to_string_lossy())
            },
            gl::INVALID_ENUM => {
                Err(format!("OpenGL error requesting {description}: invalid enum").into())
            },
            error_id => Err(format!("OpenGL error {error_id} requesting {description}").into()),
        }
    }
}

impl Renderer {
    /// Create a new renderer.
    ///
    /// This will automatically pick between the GLES2 and GLSL3 renderer based on the GPU's
    /// supported OpenGL version.
    pub fn new(
        context: &PossiblyCurrentContext,
        renderer_preference: Option<RendererPreference>,
    ) -> Result<Self, Error> {
        // We need to load OpenGL functions once per instance, but only after we make our context
        // current due to WGL limitations.
        if !GL_FUNS_LOADED.swap(true, Ordering::Relaxed) {
            let gl_display = context.display();
            gl::load_with(|symbol| {
                let symbol = CString::new(symbol).unwrap();
                gl_display.get_proc_address(symbol.as_c_str()).cast()
            });
        }

        let shader_version = gl_get_string(gl::SHADING_LANGUAGE_VERSION, "shader version")?;
        let gl_version = gl_get_string(gl::VERSION, "OpenGL version")?;
        let renderer = gl_get_string(gl::RENDERER, "renderer version")?;

        info!("Running on {renderer}");
        info!("OpenGL version {gl_version}, shader_version {shader_version}");

        // Check if robustness is supported.
        let robustness = Self::supports_robustness();

        let is_gles_context = matches!(context.context_api(), ContextApi::Gles(_));

        // Use the config option to enforce a particular renderer configuration.
        let (use_glsl3, allow_dsb) = match renderer_preference {
            Some(RendererPreference::Glsl3) => (true, true),
            Some(RendererPreference::Gles2) => (false, true),
            Some(RendererPreference::Gles2Pure) => (false, false),
            None => (shader_version.as_ref() >= "3.3" && !is_gles_context, true),
        };

        let (text_renderer, rect_renderer, shader_version) = if use_glsl3 {
            let text_renderer = TextRendererProvider::Glsl3(Glsl3Renderer::new()?);
            let rect_renderer = RectRenderer::new(ShaderVersion::Glsl3)?;
            (text_renderer, rect_renderer, ShaderVersion::Glsl3)
        } else {
            let text_renderer =
                TextRendererProvider::Gles2(Gles2Renderer::new(allow_dsb, is_gles_context)?);
            let rect_renderer = RectRenderer::new(ShaderVersion::Gles2)?;
            (text_renderer, rect_renderer, ShaderVersion::Gles2)
        };

        // Image support is optional, failing to compile its shader must not break the terminal.
        let image_renderer = match ImageRenderer::new(shader_version) {
            Ok(image_renderer) => Some(image_renderer),
            Err(err) => {
                info!("Error compiling image shader: {err}\n  inline images are disabled");
                None
            },
        };

        // Enable debug logging for OpenGL as well.
        if log::max_level() >= LevelFilter::Debug && GlExtensions::contains("GL_KHR_debug") {
            debug!("Enabled debug logging for OpenGL");
            unsafe {
                gl::Enable(gl::DEBUG_OUTPUT);
                gl::Enable(gl::DEBUG_OUTPUT_SYNCHRONOUS);
                gl::DebugMessageCallback(Some(gl_debug_log), ptr::null_mut());
            }
        }

        Ok(Self {
            text_renderer,
            rect_renderer,
            image_renderer,
            robustness,
            origin: (0, 0),
            scissor: false,
        })
    }

    /// Upload pending image data to the GPU.
    pub fn sync_images(&mut self, images: &[KittyImageFrame]) {
        if let Some(image_renderer) = &mut self.image_renderer {
            image_renderer.sync(images);
        }
    }

    /// Draw image placements for one layer. Returns `true` if anything was drawn.
    pub fn draw_images(
        &mut self,
        size_info: &SizeInfo,
        placements: &[VisibleImagePlacement],
        below_text: bool,
    ) -> bool {
        if self.image_renderer.is_none() || placements.is_empty() {
            return false;
        }

        unsafe {
            self.set_full_viewport(size_info);
            gl::BlendFuncSeparate(
                gl::SRC_ALPHA,
                gl::ONE_MINUS_SRC_ALPHA,
                gl::ONE,
                gl::ONE_MINUS_SRC_ALPHA,
            );
        }

        let drawn = self
            .image_renderer
            .as_mut()
            .is_some_and(|renderer| renderer.draw(size_info, placements, below_text));

        // The image pass rebinds `TEXTURE_2D`, so the text renderer must rebind its atlas.
        match &mut self.text_renderer {
            TextRendererProvider::Gles2(renderer) => renderer.invalidate_texture_cache(),
            TextRendererProvider::Glsl3(renderer) => renderer.invalidate_texture_cache(),
        }

        unsafe {
            gl::BlendFunc(gl::SRC1_COLOR, gl::ONE_MINUS_SRC1_COLOR);
        }
        self.set_viewport(size_info);

        drawn
    }

    /// Restrict rendering to a pane.
    ///
    /// `x`/`y` are the pane's top-left position in window pixels, `window_height` is the total
    /// window height. Rendering calls afterwards use the pane's [`SizeInfo`].
    pub fn begin_pane(&mut self, x: f32, y: f32, size_info: &SizeInfo, window_height: f32) {
        let px = x.round();
        let py = y.round();
        let pw = size_info.width().round();
        let ph = size_info.height().round();
        let gl_y = (window_height - (py + ph)).round();
        self.origin = (px as i32, gl_y as i32);
        self.scissor = true;
        unsafe {
            gl::Enable(gl::SCISSOR_TEST);
            gl::Scissor(self.origin.0, self.origin.1, pw as i32, ph as i32);
        }
        self.resize(size_info);
    }

    /// Stop clipping rendering to a pane and restore the window-wide state.
    pub fn end_pane(&mut self, window_size_info: &SizeInfo) {
        self.origin = (0, 0);
        if self.scissor {
            unsafe { gl::Disable(gl::SCISSOR_TEST) };
            self.scissor = false;
        }
        self.resize(window_size_info);
    }

    /// Fill a pane area with a color (scissored clear).
    pub fn clear_pane(&self, color: Rgb, alpha: f32) {
        self.clear(color, alpha);
    }

    /// Set the viewport covering the whole pane, including padding.
    fn set_full_viewport(&self, size_info: &SizeInfo) {
        unsafe {
            gl::Viewport(
                self.origin.0,
                self.origin.1,
                size_info.width() as i32,
                size_info.height() as i32,
            );
        }
    }

    pub fn draw_cells<I: Iterator<Item = RenderableCell>>(
        &mut self,
        size_info: &SizeInfo,
        glyph_cache: &mut GlyphCache,
        cells: I,
    ) {
        match &mut self.text_renderer {
            TextRendererProvider::Gles2(renderer) => {
                renderer.draw_cells(size_info, glyph_cache, cells)
            },
            TextRendererProvider::Glsl3(renderer) => {
                renderer.draw_cells(size_info, glyph_cache, cells)
            },
        }
    }

    /// Draw a string in a variable location. Used for printing the render timer, warnings and
    /// errors.
    pub fn draw_string(
        &mut self,
        point: Point<usize>,
        fg: Rgb,
        bg: Rgb,
        string_chars: impl Iterator<Item = char>,
        size_info: &SizeInfo,
        glyph_cache: &mut GlyphCache,
    ) {
        self.draw_string_bg_alpha(point, fg, bg, 1.0, string_chars, size_info, glyph_cache);
    }

    /// [`Self::draw_string`] with a custom cell background alpha (0 skips the background).
    #[allow(clippy::too_many_arguments)]
    fn draw_string_bg_alpha(
        &mut self,
        point: Point<usize>,
        fg: Rgb,
        bg: Rgb,
        bg_alpha: f32,
        string_chars: impl Iterator<Item = char>,
        size_info: &SizeInfo,
        glyph_cache: &mut GlyphCache,
    ) {
        let mut col = point.column;
        let cells = string_chars.map(|character| {
            let width = character.width().unwrap_or(1);
            let flags = if width == 2 { Flags::WIDE_CHAR } else { Flags::empty() };
            let cell_col = col;
            col += width.max(1);

            RenderableCell {
                point: Point::new(point.line, cell_col),
                character,
                extra: None,
                flags,
                bg_alpha,
                fg,
                bg,
                underline: fg,
            }
        });

        self.draw_cells(size_info, glyph_cache, cells);
    }

    /// Draw a single line of text with its top-left corner at window pixel `(x, y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_string_at(
        &mut self,
        x: f32,
        y: f32,
        fg: Rgb,
        bg: Rgb,
        text: &str,
        window_size_info: &SizeInfo,
        glyph_cache: &mut GlyphCache,
    ) {
        self.draw_string_at_alpha(x, y, fg, bg, 1.0, text, window_size_info, glyph_cache);
    }

    /// [`Self::draw_string_at`] with a custom background alpha; `0.0` draws glyphs only, so
    /// text sits directly on gradients/glass drawn underneath.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_string_at_alpha(
        &mut self,
        x: f32,
        y: f32,
        fg: Rgb,
        bg: Rgb,
        bg_alpha: f32,
        text: &str,
        window_size_info: &SizeInfo,
        glyph_cache: &mut GlyphCache,
    ) {
        let cell_width = window_size_info.cell_width();
        let cell_height = window_size_info.cell_height();
        let px = x.round();
        let py = y.round();
        let width = (window_size_info.width() - px).max(cell_width);
        let line_size = SizeInfo::new(width, cell_height, cell_width, cell_height, 0., 0., false);

        let saved_origin = self.origin;
        let gl_y = (window_size_info.height() - (py + cell_height)).round();
        self.origin = (saved_origin.0 + px as i32, saved_origin.1 + gl_y as i32);
        self.resize(&line_size);

        let max_chars = ((width / cell_width).floor() as usize).max(1);
        self.draw_string_bg_alpha(
            Point::new(0, alacritty_terminal::index::Column(0)),
            fg,
            bg,
            bg_alpha,
            text.chars().take(max_chars),
            &line_size,
            glyph_cache,
        );

        self.origin = saved_origin;
        self.resize(window_size_info);
    }

    pub fn with_loader<F, T>(&mut self, func: F) -> T
    where
        F: FnOnce(LoaderApi<'_>) -> T,
    {
        match &mut self.text_renderer {
            TextRendererProvider::Gles2(renderer) => renderer.with_loader(func),
            TextRendererProvider::Glsl3(renderer) => renderer.with_loader(func),
        }
    }

    /// Draw all rectangles simultaneously to prevent excessive program swaps.
    pub fn draw_rects(&mut self, size_info: &SizeInfo, metrics: &Metrics, rects: Vec<RenderRect>) {
        if rects.is_empty() {
            return;
        }

        // Prepare rect rendering state.
        unsafe {
            // Remove padding from viewport.
            self.set_full_viewport(size_info);
            // Alpha uses standard "over" compositing so translucent chrome keeps the window
            // translucent (glass themes); opaque frames are unaffected (result stays 1).
            gl::BlendFuncSeparate(
                gl::SRC_ALPHA,
                gl::ONE_MINUS_SRC_ALPHA,
                gl::ONE,
                gl::ONE_MINUS_SRC_ALPHA,
            );
        }

        self.rect_renderer.draw(size_info, metrics, rects);

        // Activate regular state again.
        unsafe {
            // Reset blending strategy.
            gl::BlendFunc(gl::SRC1_COLOR, gl::ONE_MINUS_SRC1_COLOR);

            // Restore viewport with padding.
            self.set_viewport(size_info);
        }
    }

    /// Fill the window with `color` and `alpha`.
    pub fn clear(&self, color: Rgb, alpha: f32) {
        unsafe {
            gl::ClearColor(
                (f32::from(color.r) / 255.0).min(1.0) * alpha,
                (f32::from(color.g) / 255.0).min(1.0) * alpha,
                (f32::from(color.b) / 255.0).min(1.0) * alpha,
                alpha,
            );
            gl::Clear(gl::COLOR_BUFFER_BIT);
        }
    }

    /// Get the context reset status.
    pub fn was_context_reset(&self) -> bool {
        // If robustness is not supported, don't use its functions.
        if !self.robustness {
            return false;
        }

        let status = unsafe { gl::GetGraphicsResetStatus() };
        if status == gl::NO_ERROR {
            false
        } else {
            let reason = match status {
                gl::GUILTY_CONTEXT_RESET_KHR => "guilty",
                gl::INNOCENT_CONTEXT_RESET_KHR => "innocent",
                gl::UNKNOWN_CONTEXT_RESET_KHR => "unknown",
                _ => "invalid",
            };

            info!("GPU reset ({reason})");

            true
        }
    }

    fn supports_robustness() -> bool {
        let mut notification_strategy = 0;
        if GlExtensions::contains("GL_KHR_robustness") {
            unsafe {
                gl::GetIntegerv(gl::RESET_NOTIFICATION_STRATEGY_KHR, &mut notification_strategy);
            }
        } else {
            notification_strategy = gl::NO_RESET_NOTIFICATION_KHR as gl::types::GLint;
        }

        if notification_strategy == gl::LOSE_CONTEXT_ON_RESET_KHR as gl::types::GLint {
            info!("GPU reset notifications are enabled");
            true
        } else {
            info!("GPU reset notifications are disabled");
            false
        }
    }

    pub fn finish(&self) {
        unsafe {
            gl::Finish();
        }
    }

    /// Set the viewport for cell rendering.
    #[inline]
    pub fn set_viewport(&self, size: &SizeInfo) {
        unsafe {
            gl::Viewport(
                self.origin.0 + size.padding_x() as i32,
                self.origin.1 + size.padding_y() as i32,
                size.width() as i32 - 2 * size.padding_x() as i32,
                size.height() as i32 - 2 * size.padding_y() as i32,
            );
        }
    }

    /// Resize the renderer.
    pub fn resize(&self, size_info: &SizeInfo) {
        self.set_viewport(size_info);
        match &self.text_renderer {
            TextRendererProvider::Gles2(renderer) => renderer.resize(size_info),
            TextRendererProvider::Glsl3(renderer) => renderer.resize(size_info),
        }
    }
}

struct GlExtensions;

impl GlExtensions {
    /// Check if the given `extension` is supported.
    ///
    /// This function will lazily load OpenGL extensions.
    fn contains(extension: &str) -> bool {
        static OPENGL_EXTENSIONS: OnceLock<HashSet<&'static str, RandomState>> = OnceLock::new();

        OPENGL_EXTENSIONS.get_or_init(Self::load_extensions).contains(extension)
    }

    /// Load available OpenGL extensions.
    fn load_extensions() -> HashSet<&'static str, RandomState> {
        unsafe {
            let extensions = gl::GetString(gl::EXTENSIONS);

            if extensions.is_null() {
                let mut extensions_number = 0;
                gl::GetIntegerv(gl::NUM_EXTENSIONS, &mut extensions_number);

                (0..extensions_number as gl::types::GLuint)
                    .flat_map(|i| {
                        let extension = CStr::from_ptr(gl::GetStringi(gl::EXTENSIONS, i) as *mut _);
                        extension.to_str()
                    })
                    .collect()
            } else {
                match CStr::from_ptr(extensions as *mut _).to_str() {
                    Ok(ext) => ext.split_whitespace().collect(),
                    Err(_) => Default::default(),
                }
            }
        }
    }
}

extern "system" fn gl_debug_log(
    _: gl::types::GLenum,
    _: gl::types::GLenum,
    _: gl::types::GLuint,
    _: gl::types::GLenum,
    _: gl::types::GLsizei,
    msg: *const gl::types::GLchar,
    _: *mut std::os::raw::c_void,
) {
    let msg = unsafe { CStr::from_ptr(msg).to_string_lossy() };
    debug!("[gl_render] {msg}");
}
