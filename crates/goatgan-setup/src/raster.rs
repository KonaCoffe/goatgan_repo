//! Draws egui's triangles on the CPU, so the screens need no graphics adapter.
//!
//! Colours stay in gamma space and premultiplied, as egui hands them over.

use std::collections::HashMap;

use egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Mesh, Primitive, Vertex};
use egui::{Color32, Rect, TextureId, TexturesDelta};

struct Texture {
    width: usize,
    height: usize,
    pixels: Vec<Color32>,
}

impl Texture {
    /// Bilinear, clamped to the edge. `u` and `v` are 0..1.
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        let x = (u * self.width as f32 - 0.5).clamp(0.0, (self.width - 1) as f32);
        let y = (v * self.height as f32 - 0.5).clamp(0.0, (self.height - 1) as f32);
        let (x0, y0) = (x as usize, y as usize);
        let (x1, y1) = ((x0 + 1).min(self.width - 1), (y0 + 1).min(self.height - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |x: usize, y: usize| self.pixels[y * self.width + x].to_array();
        let (a, b, c, d) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
        std::array::from_fn(|i| {
            let top = a[i] as f32 + (b[i] as f32 - a[i] as f32) * fx;
            let bottom = c[i] as f32 + (d[i] as f32 - c[i] as f32) * fx;
            top + (bottom - top) * fy
        })
    }
}

/// A frame in softbuffer's layout: one `0x00RRGGBB` per pixel, row by row.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: usize,
    pub height: usize,
}

#[derive(Default)]
pub struct Painter {
    textures: HashMap<TextureId, Texture>,
}

impl Painter {
    /// Takes in egui's texture changes and, given a canvas, paints the frame on it.
    /// A minimized window has no canvas but still gets its textures.
    pub fn paint(
        &mut self,
        canvas: Option<&mut Canvas>,
        background: Color32,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        mut delta: TexturesDelta,
    ) {
        for (id, deltas) in delta.set.drain() {
            for image in deltas {
                self.set_texture(id, image);
            }
        }
        if let Some(canvas) = canvas {
            canvas
                .pixels
                .fill(pack(background.to_array().map(f32::from)));
            for primitive in primitives {
                let Primitive::Mesh(mesh) = &primitive.primitive else {
                    continue;
                };
                if let Some(texture) = self.textures.get(&mesh.texture_id) {
                    draw_mesh(canvas, primitive.clip_rect, pixels_per_point, mesh, texture);
                }
            }
        }
        for id in delta.free.drain() {
            self.textures.remove(&id);
        }
    }

    fn set_texture(&mut self, id: TextureId, image: ImageDelta) {
        let ImageData::Color(source) = &image.image;
        let [w, h] = source.resolution();
        let Some([x, y]) = image.pos else {
            let pixels = source.pixels().to_vec();
            self.textures.insert(
                id,
                Texture {
                    width: w,
                    height: h,
                    pixels,
                },
            );
            return;
        };
        let texture = self
            .textures
            .get_mut(&id)
            .expect("patch of a known texture");
        for row in 0..h {
            let to = (y + row) * texture.width + x;
            texture.pixels[to..to + w].copy_from_slice(&source.pixels()[row * w..(row + 1) * w]);
        }
    }
}

fn pack(c: [f32; 4]) -> u32 {
    let [r, g, b, _] = c.map(|v| v.round() as u32);
    (r << 16) | (g << 8) | b
}

fn unpack(p: u32) -> [f32; 3] {
    [(p >> 16) & 0xff, (p >> 8) & 0xff, p & 0xff].map(|v| v as f32)
}

/// The pixels a clip rectangle covers: `[x0, y0, x1, y1)`, inside the canvas.
fn clip_bounds(canvas: &Canvas, clip: Rect, pixels_per_point: f32) -> [i32; 4] {
    let x0 = (clip.min.x * pixels_per_point).round().max(0.0) as i32;
    let y0 = (clip.min.y * pixels_per_point).round().max(0.0) as i32;
    let x1 = ((clip.max.x * pixels_per_point).round() as i32).min(canvas.width as i32);
    let y1 = ((clip.max.y * pixels_per_point).round() as i32).min(canvas.height as i32);
    [x0, y0, x1, y1]
}

fn draw_mesh(canvas: &mut Canvas, clip: Rect, ppp: f32, mesh: &Mesh, texture: &Texture) {
    let bounds = clip_bounds(canvas, clip, ppp);
    if bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
        return;
    }
    for tri in mesh.indices.as_chunks::<3>().0 {
        let v = tri.map(|i| &mesh.vertices[i as usize]);
        draw_triangle(canvas, bounds, ppp, v, texture);
    }
}

/// Signed doubled area of `a b p`: positive when `p` lies on one side of `a → b`.
fn edge(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

/// A pixel centre exactly on an edge belongs to only one of the two triangles
/// that share it, which walk that edge in opposite directions.
fn owns_edge(a: [f32; 2], b: [f32; 2]) -> bool {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    dy > 0.0 || (dy == 0.0 && dx < 0.0)
}

fn draw_triangle(
    canvas: &mut Canvas,
    [cx0, cy0, cx1, cy1]: [i32; 4],
    ppp: f32,
    mut v: [&Vertex; 3],
    texture: &Texture,
) {
    let pos = |v: &Vertex| [v.pos.x * ppp, v.pos.y * ppp];
    let mut p = v.map(pos);
    let mut area = edge(p[0], p[1], p[2]);
    if area == 0.0 {
        return;
    }
    if area < 0.0 {
        v.swap(1, 2);
        p.swap(1, 2);
        area = -area;
    }

    let x0 = (p.iter().map(|p| p[0]).fold(f32::MAX, f32::min).floor() as i32).max(cx0);
    let y0 = (p.iter().map(|p| p[1]).fold(f32::MAX, f32::min).floor() as i32).max(cy0);
    let x1 = (p.iter().map(|p| p[0]).fold(f32::MIN, f32::max).ceil() as i32).min(cx1);
    let y1 = (p.iter().map(|p| p[1]).fold(f32::MIN, f32::max).ceil() as i32).min(cy1);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let colors = v.map(|v| v.color.to_array().map(f32::from));
    let flat_color = colors[0] == colors[1] && colors[1] == colors[2];
    // Filled shapes point all three corners at the same texel.
    let flat_uv = v[0].uv == v[1].uv && v[1].uv == v[2].uv;
    let flat_texel = flat_uv.then(|| texture.sample(v[0].uv.x, v[0].uv.y));

    let edges = [(p[1], p[2]), (p[2], p[0]), (p[0], p[1])];
    let owned = edges.map(|(a, b)| owns_edge(a, b));
    for y in y0..y1 {
        let row = y as usize * canvas.width;
        for x in x0..x1 {
            let centre = [x as f32 + 0.5, y as f32 + 0.5];
            let w = edges.map(|(a, b)| edge(a, b, centre));
            if (0..3).any(|i| w[i] < 0.0 || (w[i] == 0.0 && !owned[i])) {
                continue;
            }
            let l = w.map(|w| w / area);
            let color = if flat_color {
                colors[0]
            } else {
                std::array::from_fn(|i| {
                    l[0] * colors[0][i] + l[1] * colors[1][i] + l[2] * colors[2][i]
                })
            };
            let texel = flat_texel.unwrap_or_else(|| {
                let u = l[0] * v[0].uv.x + l[1] * v[1].uv.x + l[2] * v[2].uv.x;
                let t = l[0] * v[0].uv.y + l[1] * v[1].uv.y + l[2] * v[2].uv.y;
                texture.sample(u, t)
            });
            let src: [f32; 4] = std::array::from_fn(|i| color[i] * texel[i] / 255.0);
            let dst = &mut canvas.pixels[row + x as usize];
            *dst = blend(src, *dst);
        }
    }
}

/// Premultiplied "over".
fn blend(src: [f32; 4], dst: u32) -> u32 {
    if src[3] >= 254.5 {
        return pack(src);
    }
    if src.iter().all(|&c| c < 0.5) {
        return dst;
    }
    let keep = 1.0 - src[3] / 255.0;
    let d = unpack(dst);
    pack([
        src[0] + d[0] * keep,
        src[1] + d[1] * keep,
        src[2] + d[2] * keep,
        255.0,
    ])
}

/// The canvas as an image, for a screenshot.
pub fn image(canvas: &Canvas) -> egui::ColorImage {
    let pixels = canvas
        .pixels
        .iter()
        .map(|&p| {
            let [r, g, b] = unpack(p).map(|c| c as u8);
            Color32::from_rgb(r, g, b)
        })
        .collect();
    egui::ColorImage::new([canvas.width, canvas.height], pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::Mesh;
    use egui::{pos2, Pos2};

    fn white_texture() -> TexturesDelta {
        let mut delta = TexturesDelta::default();
        let image = egui::ColorImage::new([1, 1], vec![Color32::WHITE]);
        delta.set.insert(
            TextureId::default(),
            vec![egui::epaint::ImageDelta::full(image, Default::default())].into(),
        );
        delta
    }

    fn rect_mesh(min: Pos2, max: Pos2, color: Color32) -> Mesh {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(Rect::from_min_max(min, max), color);
        mesh
    }

    fn render(meshes: Vec<Mesh>, size: usize) -> Vec<u32> {
        let mut pixels = vec![0; size * size];
        let mut canvas = Canvas {
            pixels: &mut pixels,
            width: size,
            height: size,
        };
        let primitives: Vec<_> = meshes
            .into_iter()
            .map(|m| ClippedPrimitive {
                clip_rect: Rect::EVERYTHING,
                primitive: Primitive::Mesh(m),
            })
            .collect();
        Painter::default().paint(
            Some(&mut canvas),
            Color32::BLACK,
            1.0,
            &primitives,
            white_texture(),
        );
        pixels
    }

    #[test]
    fn a_rectangle_covers_exactly_its_pixels() {
        let pixels = render(
            vec![rect_mesh(pos2(2.0, 2.0), pos2(6.0, 5.0), Color32::RED)],
            8,
        );
        for y in 0..8 {
            for x in 0..8 {
                let inside = (2..6).contains(&x) && (2..5).contains(&y);
                let want = if inside { 0xff0000 } else { 0 };
                assert_eq!(pixels[y * 8 + x], want, "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn half_transparent_blends_over_what_is_below() {
        let half = Color32::from_rgba_premultiplied(0, 0, 128, 128);
        let pixels = render(
            vec![
                rect_mesh(pos2(0.0, 0.0), pos2(4.0, 4.0), Color32::WHITE),
                rect_mesh(pos2(0.0, 0.0), pos2(4.0, 4.0), half),
            ],
            4,
        );
        // 255 * (1 - 128/255) = 127 kept from white, plus the blue itself.
        assert_eq!(pixels[0], 0x7f7fff);
        // The shared diagonal of the two triangles is drawn once, not twice.
        assert!(pixels.iter().all(|&p| p == 0x7f7fff));
    }

    #[test]
    fn the_clip_rectangle_limits_drawing() {
        let mut pixels = vec![0; 16];
        let mut canvas = Canvas {
            pixels: &mut pixels,
            width: 4,
            height: 4,
        };
        let primitive = ClippedPrimitive {
            clip_rect: Rect::from_min_max(pos2(0.0, 0.0), pos2(2.0, 4.0)),
            primitive: Primitive::Mesh(rect_mesh(pos2(0.0, 0.0), pos2(4.0, 4.0), Color32::RED)),
        };
        Painter::default().paint(
            Some(&mut canvas),
            Color32::BLACK,
            1.0,
            &[primitive],
            white_texture(),
        );
        assert_eq!(pixels[1], 0xff0000);
        assert_eq!(pixels[2], 0);
    }
}
