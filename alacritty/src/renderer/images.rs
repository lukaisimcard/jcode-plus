//! OpenGL renderer for Kitty graphics protocol images.
//!
//! Images are uploaded once per revision into RGBA textures and drawn as textured quads, either
//! below the text (negative z-index) or above it.

use std::collections::HashMap;
use std::mem;

use ahash::RandomState;
use log::info;

use alacritty_terminal::graphics::{KittyImageFrame, VisibleImagePlacement};

use crate::display::SizeInfo;
use crate::gl;
use crate::gl::types::*;
use crate::renderer::shader::{ShaderError, ShaderProgram, ShaderVersion};

const IMAGE_SHADER_V: &str = r#"
#if defined(GLES2_RENDERER)
attribute vec2 aPos;
attribute vec2 aUv;
varying mediump vec2 uv;
#else
layout (location = 0) in vec2 aPos;
layout (location = 1) in vec2 aUv;
out vec2 uv;
#endif

void main() {
    uv = aUv;
    gl_Position = vec4(aPos.x, aPos.y, 0.0, 1.0);
}
"#;

const IMAGE_SHADER_F: &str = r#"
#if defined(GLES2_RENDERER)
varying mediump vec2 uv;
uniform sampler2D image;
void main() {
    gl_FragColor = texture2D(image, uv);
}
#else
in vec2 uv;
out vec4 FragColor;
uniform sampler2D image;
void main() {
    FragColor = texture(image, uv);
}
#endif
"#;

/// Maximum number of textures kept alive (oldest unused are evicted).
const MAX_TEXTURES: usize = 256;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct Vertex {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
}

#[derive(Debug)]
struct Texture {
    id: GLuint,
    revision: u64,
    width: u32,
    height: u32,
    last_used: u64,
}

/// Pixel-space quad computed from a placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageQuad {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl ImageQuad {
    /// Compute the on-screen quad of a placement relative to the pane's top-left corner.
    pub fn from_placement(
        placement: &VisibleImagePlacement,
        image_width: u32,
        image_height: u32,
        size_info: &SizeInfo,
    ) -> Option<Self> {
        if image_width == 0 || image_height == 0 {
            return None;
        }

        let (cw, ch) = (size_info.cell_width(), size_info.cell_height());
        let src_x = placement.src_x.min(image_width);
        let src_y = placement.src_y.min(image_height);
        let src_w = match placement.src_w {
            0 => image_width - src_x,
            w => w.min(image_width - src_x),
        };
        let src_h = match placement.src_h {
            0 => image_height - src_y,
            h => h.min(image_height - src_y),
        };
        if src_w == 0 || src_h == 0 {
            return None;
        }

        let width = match placement.cols {
            0 => src_w as f32,
            cols => cols as f32 * cw,
        };
        let height = match placement.rows {
            0 => src_h as f32,
            rows => rows as f32 * ch,
        };

        let iw = image_width as f32;
        let ih = image_height as f32;
        Some(Self {
            x: size_info.padding_x() + placement.col as f32 * cw,
            y: size_info.padding_y() + placement.line as f32 * ch,
            width,
            height,
            u0: src_x as f32 / iw,
            v0: src_y as f32 / ih,
            u1: (src_x + src_w) as f32 / iw,
            v1: (src_y + src_h) as f32 / ih,
        })
    }

    /// Convert to two triangles in normalized device coordinates.
    fn vertices(&self, size_info: &SizeInfo) -> [Vertex; 6] {
        let half_width = size_info.width() / 2.;
        let half_height = size_info.height() / 2.;
        let x0 = self.x / half_width - 1.;
        let y0 = -self.y / half_height + 1.;
        let x1 = (self.x + self.width) / half_width - 1.;
        let y1 = -(self.y + self.height) / half_height + 1.;

        let tl = Vertex { x: x0, y: y0, u: self.u0, v: self.v0 };
        let bl = Vertex { x: x0, y: y1, u: self.u0, v: self.v1 };
        let tr = Vertex { x: x1, y: y0, u: self.u1, v: self.v0 };
        let br = Vertex { x: x1, y: y1, u: self.u1, v: self.v1 };
        [tl, bl, tr, tr, br, bl]
    }
}

#[derive(Debug)]
pub struct ImageRenderer {
    vao: GLuint,
    vbo: GLuint,
    program: ShaderProgram,
    u_image: GLint,
    textures: HashMap<u32, Texture, RandomState>,
    frame: u64,
}

impl ImageRenderer {
    pub fn new(shader_version: ShaderVersion) -> Result<Self, ShaderError> {
        let program = ShaderProgram::new(shader_version, None, IMAGE_SHADER_V, IMAGE_SHADER_F)?;
        let u_image = program.get_uniform_location(c"image")?;

        let mut vao: GLuint = 0;
        let mut vbo: GLuint = 0;
        unsafe {
            gl::GenVertexArrays(1, &mut vao);
            gl::GenBuffers(1, &mut vbo);
            gl::BindVertexArray(vao);
            gl::BindBuffer(gl::ARRAY_BUFFER, vbo);

            let stride = mem::size_of::<Vertex>() as i32;
            gl::VertexAttribPointer(0, 2, gl::FLOAT, gl::FALSE, stride, std::ptr::null());
            gl::EnableVertexAttribArray(0);
            let uv_offset = 2 * mem::size_of::<f32>();
            gl::VertexAttribPointer(1, 2, gl::FLOAT, gl::FALSE, stride, uv_offset as *const _);
            gl::EnableVertexAttribArray(1);

            gl::BindVertexArray(0);
            gl::BindBuffer(gl::ARRAY_BUFFER, 0);
        }

        Ok(Self { vao, vbo, program, u_image, textures: Default::default(), frame: 0 })
    }

    /// Upload new or changed images. Images no longer referenced are released.
    pub fn sync(&mut self, images: &[KittyImageFrame]) {
        self.frame += 1;

        // Release textures of deleted images.
        let before = self.textures.len();
        self.textures.retain(|id, texture| {
            let keep = images.iter().any(|image| image.id == *id);
            if !keep {
                unsafe { gl::DeleteTextures(1, &texture.id) };
            }
            keep
        });
        if before != self.textures.len() {
            info!("Released {} image textures", before - self.textures.len());
        }

        for image in images {
            let expected = image.width as usize * image.height as usize * 4;
            if image.width == 0 || image.height == 0 || image.rgba.len() < expected {
                continue;
            }

            if let Some(texture) = self.textures.get(&image.id) {
                if texture.revision == image.revision {
                    continue;
                }
            }

            self.upload(image);
        }

        self.evict();
    }

    fn upload(&mut self, image: &KittyImageFrame) {
        let frame = self.frame;
        let texture = self.textures.entry(image.id).or_insert_with(|| {
            let mut id: GLuint = 0;
            unsafe { gl::GenTextures(1, &mut id) };
            Texture { id, revision: u64::MAX, width: 0, height: 0, last_used: frame }
        });

        unsafe {
            gl::ActiveTexture(gl::TEXTURE0);
            gl::BindTexture(gl::TEXTURE_2D, texture.id);
            gl::PixelStorei(gl::UNPACK_ALIGNMENT, 1);
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE as i32);
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE as i32);
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::LINEAR as i32);
            gl::TexParameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::LINEAR as i32);
            gl::TexImage2D(
                gl::TEXTURE_2D,
                0,
                gl::RGBA as i32,
                image.width as i32,
                image.height as i32,
                0,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                image.rgba.as_ptr() as *const _,
            );
            gl::BindTexture(gl::TEXTURE_2D, 0);
        }

        texture.revision = image.revision;
        texture.width = image.width;
        texture.height = image.height;
        texture.last_used = frame;
    }

    /// Keep the GPU memory bounded by evicting least recently used textures.
    fn evict(&mut self) {
        while self.textures.len() > MAX_TEXTURES {
            let Some((&id, _)) = self.textures.iter().min_by_key(|(_, t)| t.last_used) else {
                break;
            };
            if let Some(texture) = self.textures.remove(&id) {
                unsafe { gl::DeleteTextures(1, &texture.id) };
            }
        }
    }

    /// Draw placements matching the layer (`below_text` selects `z_index < 0`).
    ///
    /// The caller must set the viewport to cover the whole pane (including padding).
    pub fn draw(
        &mut self,
        size_info: &SizeInfo,
        placements: &[VisibleImagePlacement],
        below_text: bool,
    ) -> bool {
        let mut layer: Vec<&VisibleImagePlacement> =
            placements.iter().filter(|p| (p.z_index < 0) == below_text).collect();
        if layer.is_empty() {
            return false;
        }
        layer.sort_by_key(|p| p.z_index);

        let mut drawn = false;
        unsafe {
            gl::UseProgram(self.program.id());
            gl::Uniform1i(self.u_image, 0);
            gl::ActiveTexture(gl::TEXTURE0);
            gl::BindVertexArray(self.vao);
            gl::BindBuffer(gl::ARRAY_BUFFER, self.vbo);
        }

        for placement in layer {
            let Some(texture) = self.textures.get_mut(&placement.image_id) else { continue };
            let Some(quad) =
                ImageQuad::from_placement(placement, texture.width, texture.height, size_info)
            else {
                continue;
            };
            texture.last_used = self.frame;

            let vertices = quad.vertices(size_info);
            unsafe {
                gl::BindTexture(gl::TEXTURE_2D, texture.id);
                gl::BufferData(
                    gl::ARRAY_BUFFER,
                    mem::size_of_val(&vertices) as isize,
                    vertices.as_ptr() as *const _,
                    gl::STREAM_DRAW,
                );
                gl::DrawArrays(gl::TRIANGLES, 0, vertices.len() as i32);
            }
            drawn = true;
        }

        unsafe {
            gl::BindTexture(gl::TEXTURE_2D, 0);
            gl::BindBuffer(gl::ARRAY_BUFFER, 0);
            gl::BindVertexArray(0);
            gl::UseProgram(0);
        }

        drawn
    }

    /// Number of textures currently resident on the GPU.
    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }
}

impl Drop for ImageRenderer {
    fn drop(&mut self) {
        unsafe {
            for texture in self.textures.values() {
                gl::DeleteTextures(1, &texture.id);
            }
            gl::DeleteBuffers(1, &self.vbo);
            gl::DeleteVertexArrays(1, &self.vao);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement(cols: usize, rows: usize, src: (u32, u32, u32, u32)) -> VisibleImagePlacement {
        VisibleImagePlacement {
            image_id: 1,
            placement_id: 0,
            col: 2,
            line: 3,
            cols,
            rows,
            src_x: src.0,
            src_y: src.1,
            src_w: src.2,
            src_h: src.3,
            z_index: 0,
        }
    }

    fn size() -> SizeInfo {
        SizeInfo::new(800., 600., 10., 20., 5., 5., false)
    }

    #[test]
    fn quad_uses_cell_grid() {
        let quad = ImageQuad::from_placement(&placement(4, 2, (0, 0, 0, 0)), 100, 50, &size());
        let quad = quad.unwrap();
        assert_eq!((quad.x, quad.y, quad.width, quad.height), (25., 65., 40., 40.));
        assert_eq!((quad.u0, quad.v0, quad.u1, quad.v1), (0., 0., 1., 1.));
    }

    #[test]
    fn quad_source_rect_and_native_size() {
        let quad = ImageQuad::from_placement(&placement(0, 0, (50, 0, 50, 25)), 100, 50, &size());
        let quad = quad.unwrap();
        assert_eq!((quad.width, quad.height), (50., 25.));
        assert_eq!((quad.u0, quad.v0, quad.u1, quad.v1), (0.5, 0., 1., 0.5));
    }

    #[test]
    fn quad_rejects_empty() {
        assert!(ImageQuad::from_placement(&placement(1, 1, (0, 0, 0, 0)), 0, 5, &size()).is_none());
        let out_of_bounds = placement(1, 1, (100, 0, 0, 0));
        assert!(ImageQuad::from_placement(&out_of_bounds, 100, 5, &size()).is_none());
    }

    #[test]
    fn ndc_vertices() {
        let quad = ImageQuad {
            x: 0.,
            y: 0.,
            width: 800.,
            height: 600.,
            u0: 0.,
            v0: 0.,
            u1: 1.,
            v1: 1.,
        };
        let v = quad.vertices(&size());
        assert_eq!((v[0].x, v[0].y), (-1., 1.));
        assert_eq!((v[4].x, v[4].y), (1., -1.));
    }
}
