//! Page curl. The turning sheet leaves the page along a fold line, wraps
//! around a cylinder and lies back over itself. Its back shows the page's own
//! text mirrored and faded, as if seen through paper.
//!
//! Each output pixel is traced back to the sheet: the layers above it (the
//! sheet's back, then its front, then the next page) are composited with
//! coverage, so the sheet's edges stay antialiased.

use std::f32::consts::PI;

use rayon::prelude::*;

/// Where the lifted corner is and where it has been pulled to, in page pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curl {
    /// The corner being lifted (on the page's edge).
    pub corner: (f32, f32),
    /// Where that corner is now. The sheet folds along the perpendicular
    /// bisector of `corner → touch`.
    pub touch: (f32, f32),
}

/// Colours for the sheet's back.
#[derive(Clone, Copy, Debug)]
pub struct CurlStyle {
    /// The page colour (RGBA, opaque).
    pub page: [u8; 4],
    /// Dark themes lighten the back instead of shading it.
    pub dark: bool,
}

/// How far the curl's shadow reaches across the next page, in radii.
const SHADOW_REACH: f32 = 3.0;

/// How strongly the text shows through the back of the sheet.
const SHOW_THROUGH: f32 = 0.24;
const SHOW_THROUGH_256: i32 = (SHOW_THROUGH * 256.0) as i32;

/// Draw `front` turning over `under` into `out`. All three are `width ×
/// height` RGBA8 buffers of the same size.
pub fn render_curl(
    front: &[u8],
    under: &[u8],
    width: u32,
    height: u32,
    curl: Curl,
    style: CurlStyle,
    out: &mut [u8],
) {
    let n = (width * height * 4) as usize;
    assert!(front.len() >= n && under.len() >= n && out.len() >= n);
    let (cx, cy) = curl.corner;
    let (tx, ty) = curl.touch;
    let (dx, dy) = (cx - tx, cy - ty);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 0.5 {
        out[..n].copy_from_slice(&front[..n]);
        return;
    }
    let w = width as f32;
    let half = len / 2.0;
    let geo = Geometry {
        front,
        under,
        width,
        height,
        dir: (dx / len, dy / len),
        fold: ((cx + tx) / 2.0, (cy + ty) / 2.0),
        // The roll tightens near the start so the curl grows in gently.
        radius: (w * 0.085).min(half * 0.45).max(1.0),
        page: style.page.map(f32::from),
        back: back_colour(style),
        page_i: [0, 1, 2].map(|i| style.page[i] as i32),
        back_i: back_colour(style).map(|v| v.round() as i32),
        dark: style.dark,
    };

    // Rows in parallel on the shared pool; each row mostly copies pixels.
    let stride = width as usize * 4;
    out[..n]
        .par_chunks_mut(stride * ROWS_PER_JOB)
        .enumerate()
        .for_each(|(job, chunk)| {
            for (r, row) in chunk.chunks_exact_mut(stride).enumerate() {
                geo.row((job * ROWS_PER_JOB + r) as u32, row);
            }
        });
}

const ROWS_PER_JOB: usize = 16;

fn back_colour(style: CurlStyle) -> [f32; 3] {
    let p = style.page.map(f32::from);
    if style.dark {
        // A touch lighter, like the reverse of a sheet catching the light.
        [0, 1, 2].map(|i| p[i] + (255.0 - p[i]) * 0.07)
    } else {
        [0, 1, 2].map(|i| p[i] * 0.965)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Front,
    Under,
    Curl,
}

/// Narrow `[lo, hi]` to the pixels where `a·px + b` lies on the sheet
/// (`-0.5 .. limit + 0.5`), padded a pixel for antialiasing.
fn narrow(lo: &mut f32, hi: &mut f32, a: f32, b: f32, limit: f32) {
    let (min, max) = (-0.5, limit + 0.5);
    if a.abs() < 1e-6 {
        if b <= min || b >= max {
            (*lo, *hi) = (f32::INFINITY, f32::NEG_INFINITY);
        }
        return;
    }
    let (p, q) = ((min - b) / a, (max - b) / a);
    *lo = lo.max(p.min(q) - 1.0);
    *hi = hi.min(p.max(q) + 1.0);
}

#[derive(Clone, Copy)]
enum Layer {
    /// The flat back of the sheet, lying over the page.
    Back,
    /// The back on the upper half of the cylinder.
    BackRoll,
    /// The front on the lower half of the cylinder.
    FrontRoll,
}

struct Geometry<'a> {
    front: &'a [u8],
    under: &'a [u8],
    width: u32,
    height: u32,
    /// Unit vector from the fold toward the lifted corner.
    dir: (f32, f32),
    /// A point on the fold line.
    fold: (f32, f32),
    radius: f32,
    page: [f32; 4],
    back: [f32; 3],
    page_i: [i32; 3],
    back_i: [i32; 3],
    dark: bool,
}

impl Geometry<'_> {
    /// One output row. Pixels fall into runs: plain front, plain next page,
    /// or near the curl. Plain runs are bulk copies; only the rest is maths.
    fn row(&self, py: u32, row: &mut [u8]) {
        let r = self.radius;
        let reach = r * SHADOW_REACH;
        let y = py as f32 + 0.5;
        let line = (py * self.width) as usize * 4;
        let (d0, d1) = self.dir;
        // s (distance past the fold) is linear along the row.
        let s0 = (0.5 - self.fold.0) * d0 + (y - self.fold.1) * d1;
        // So is the sheet point the turned-back sheet shows on a flat pixel:
        // sx = ax·px + bx, sy = ay·px + by. It can only cover [lo, hi].
        let k = PI * r - 2.0 * s0;
        let (w, h) = (self.width as f32, self.height as f32);
        let (mut lo, mut hi) = (f32::NEG_INFINITY, f32::INFINITY);
        narrow(&mut lo, &mut hi, 1.0 - 2.0 * d0 * d0, 0.5 + d0 * k, w);
        narrow(&mut lo, &mut hi, -2.0 * d0 * d1, y + d1 * k, h);

        let class = |px: usize| {
            let s = s0 + px as f32 * d0;
            if s >= reach {
                Run::Under
            } else if s <= 0.0 && !(lo..=hi).contains(&(px as f32)) {
                Run::Front
            } else {
                Run::Curl
            }
        };
        let width = self.width as usize;
        let mut px = 0;
        while px < width {
            let run = class(px);
            let mut end = px + 1;
            while end < width && class(end) == run {
                end += 1;
            }
            let span = px * 4..end * 4;
            let src = line + px * 4..line + end * 4;
            match run {
                Run::Front => row[span].copy_from_slice(&self.front[src]),
                Run::Under => row[span].copy_from_slice(&self.under[src]),
                Run::Curl => {
                    for p in px..end {
                        let s = s0 + p as f32 * d0;
                        self.curl_pixel(p as u32, py, s, &mut row[p * 4..p * 4 + 4]);
                    }
                }
            }
            px = end;
        }
    }

    /// A pixel near the curl: in its shadow, on the roll, or possibly under
    /// the turned-back sheet.
    fn curl_pixel(&self, px: u32, py: u32, s: f32, out: &mut [u8]) {
        let r = self.radius;
        let i = ((py * self.width + px) * 4) as usize;
        if s >= r {
            // Next page in the curl's shadow: one multiply per channel.
            let k = (self.shadow(s) * 256.0).round() as u32;
            for c in 0..3 {
                out[c] = ((self.under[i + c] as u32 * k + 128) >> 8).min(255) as u8;
            }
            out[3] = 255;
            return;
        }
        if s > 0.0 {
            store(out, self.pixel(px, py));
            return;
        }
        // Flat page, possibly under the turned-back sheet.
        let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
        let shift = PI * r - 2.0 * s;
        let (sx, sy) = (x + self.dir.0 * shift, y + self.dir.1 * shift);
        let cover = self.coverage(sx, sy);
        if cover <= 0.0 {
            out.copy_from_slice(&self.front[i..i + 4]);
        } else if cover >= 1.0 {
            self.back_fixed(sx, sy, out);
        } else {
            // The sheet's edge: blend (rare, so the float path is fine).
            let back = self.shade(
                Layer::Back,
                sample(self.front, self.width, self.height, sx, sy),
                s,
            );
            store(out, mix(exact(self.front, self.width, px, py), back, cover));
        }
    }

    /// The output pixel at (px, py). Layers are tried top-down and the first
    /// one that fully covers the pixel ends the search; only the warped
    /// layers need bilinear sampling.
    fn pixel(&self, px: u32, py: u32) -> [f32; 3] {
        let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
        let r = self.radius;
        let s = (x - self.fold.0) * self.dir.0 + (y - self.fold.1) * self.dir.1;
        if s <= 0.0 {
            // The flat back may lie over the still-flat front.
            let back = self.layer(Layer::Back, x, y, s, PI * r - s);
            return match back {
                Some((c, cover)) if cover >= 1.0 => c,
                Some((c, cover)) => mix(exact(self.front, self.width, px, py), c, cover),
                None => exact(self.front, self.width, px, py),
            };
        }
        let mut stack: [([f32; 3], f32); 2] = [([0.0; 3], 0.0); 2];
        let mut depth = 0;
        if s < r {
            let a = (s / r).asin() * r;
            for (layer, u) in [(Layer::BackRoll, PI * r - a), (Layer::FrontRoll, a)] {
                if let Some((c, cover)) = self.layer(layer, x, y, s, u) {
                    if cover >= 1.0 && depth == 0 {
                        return c;
                    }
                    stack[depth] = (c, cover);
                    depth += 1;
                    if cover >= 1.0 {
                        break;
                    }
                }
            }
        }
        // Whatever shows through: the next page, in the curl's shadow.
        let mut colour = if depth > 0 && stack[depth - 1].1 >= 1.0 {
            depth -= 1;
            stack[depth].0
        } else {
            self.under_at(px, py, s)
        };
        while depth > 0 {
            depth -= 1;
            let (c, cover) = stack[depth];
            colour = mix(colour, c, cover);
        }
        colour
    }

    /// The sheet layer whose point at distance `u` along the sheet lands on
    /// (x, y), with its coverage; `None` when that point is off the sheet.
    fn layer(&self, layer: Layer, x: f32, y: f32, s: f32, u: f32) -> Option<([f32; 3], f32)> {
        let shift = u - s;
        let sx = x + self.dir.0 * shift;
        let sy = y + self.dir.1 * shift;
        let cover = self.coverage(sx, sy);
        if cover <= 0.0 {
            return None;
        }
        let c = sample(self.front, self.width, self.height, sx, sy);
        Some((self.shade(layer, c, s), cover))
    }

    /// How much of a pixel at sheet point (x, y) lies on the sheet.
    fn coverage(&self, x: f32, y: f32) -> f32 {
        let (w, h) = (self.width as f32, self.height as f32);
        let inside = x.min(w - x).min(y).min(h - y) + 0.5;
        inside.clamp(0.0, 1.0)
    }

    fn shade(&self, layer: Layer, c: [f32; 3], s: f32) -> [f32; 3] {
        let r = self.radius;
        match layer {
            Layer::FrontRoll => {
                // Rolling away from the light.
                let t = (s / r).clamp(0.0, 1.0);
                let k = 1.0 - (if self.dark { 0.35 } else { 0.22 }) * t * t;
                c.map(|v| v * k)
            }
            Layer::Back | Layer::BackRoll => {
                // The back: paper colour with the text showing through.
                let mut b = [0.0; 3];
                for i in 0..3 {
                    b[i] = self.back[i] + (c[i] - self.page[i]) * SHOW_THROUGH;
                }
                if let Layer::BackRoll = layer {
                    // Brightest at the top of the roll, darker where it turns under.
                    let t = (s / r).clamp(0.0, 1.0);
                    let k = 0.86 + 0.14 * t;
                    b = b.map(|v| v * k);
                }
                b
            }
        }
    }

    /// Brightness of the next page at distance `s` past the fold.
    fn shadow(&self, s: f32) -> f32 {
        let reach = self.radius * SHADOW_REACH;
        let t = 1.0 - (s.max(0.0) / reach).min(1.0);
        1.0 - (if self.dark { 0.55 } else { 0.28 }) * t * t
    }

    /// The next page, with the curl's shadow falling across it.
    fn under_at(&self, px: u32, py: u32, s: f32) -> [f32; 3] {
        let k = self.shadow(s);
        exact(self.under, self.width, px, py).map(|v| v * k)
    }

    /// The flat back of the sheet at sheet point (x, y), fully covering the
    /// pixel: integer bilinear sampling, text faded into the paper colour.
    fn back_fixed(&self, x: f32, y: f32, out: &mut [u8]) {
        let (w, h) = (self.width as i32, self.height as i32);
        let fx = (((x - 0.5) * 256.0) as i32).clamp(0, (w - 1) * 256);
        let fy = (((y - 0.5) * 256.0) as i32).clamp(0, (h - 1) * 256);
        let (x0, y0) = (fx >> 8, fy >> 8);
        let (ax, ay) = (fx & 255, fy & 255);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let at = |x: i32, y: i32| ((y * w + x) * 4) as usize;
        let (i00, i10, i01, i11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
        let f = self.front;
        for c in 0..3 {
            let top = f[i00 + c] as i32 * (256 - ax) + f[i10 + c] as i32 * ax;
            let bottom = f[i01 + c] as i32 * (256 - ax) + f[i11 + c] as i32 * ax;
            let v = (top * (256 - ay) + bottom * ay) >> 16;
            let shown = self.back_i[c] + (((v - self.page_i[c]) * SHOW_THROUGH_256) >> 8);
            out[c] = shown.clamp(0, 255) as u8;
        }
        out[3] = 255;
    }
}

fn store(px: &mut [u8], c: [f32; 3]) {
    px[0] = c[0].round().clamp(0.0, 255.0) as u8;
    px[1] = c[1].round().clamp(0.0, 255.0) as u8;
    px[2] = c[2].round().clamp(0.0, 255.0) as u8;
    px[3] = 255;
}

fn mix(below: [f32; 3], above: [f32; 3], cover: f32) -> [f32; 3] {
    [0, 1, 2].map(|i| below[i] + (above[i] - below[i]) * cover)
}

/// One pixel, unwarped.
fn exact(buf: &[u8], width: u32, x: u32, y: u32) -> [f32; 3] {
    let i = ((y * width + x) * 4) as usize;
    [buf[i] as f32, buf[i + 1] as f32, buf[i + 2] as f32]
}

/// Bilinear sample at a point in pixel coordinates (pixel centres at +0.5).
fn sample(buf: &[u8], width: u32, height: u32, x: f32, y: f32) -> [f32; 3] {
    let fx = (x - 0.5).clamp(0.0, (width - 1) as f32);
    let fy = (y - 0.5).clamp(0.0, (height - 1) as f32);
    let (x0, y0) = (fx.floor() as u32, fy.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(width - 1), (y0 + 1).min(height - 1));
    let (ax, ay) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: u32, y: u32| {
        let i = ((y * width + x) * 4) as usize;
        [buf[i] as f32, buf[i + 1] as f32, buf[i + 2] as f32]
    };
    let (p00, p10, p01, p11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    let mut c = [0.0; 3];
    for i in 0..3 {
        let top = p00[i] + (p10[i] - p00[i]) * ax;
        let bottom = p01[i] + (p11[i] - p01[i]) * ax;
        c[i] = top + (bottom - top) * ay;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 40;
    const H: u32 = 50;

    fn solid(c: u8) -> Vec<u8> {
        (0..W * H).flat_map(|_| [c, c, c, 255]).collect()
    }

    fn px(buf: &[u8], x: u32, y: u32) -> u8 {
        buf[((y * W + x) * 4) as usize]
    }

    fn style() -> CurlStyle {
        CurlStyle {
            page: [200, 200, 200, 255],
            dark: false,
        }
    }

    #[test]
    fn untouched_corner_shows_the_front() {
        let (front, under) = (solid(200), solid(10));
        let mut out = solid(0);
        let c = (W as f32, H as f32);
        render_curl(
            &front,
            &under,
            W,
            H,
            Curl {
                corner: c,
                touch: c,
            },
            style(),
            &mut out,
        );
        assert_eq!(out, front);
    }

    #[test]
    fn a_finished_turn_shows_the_next_page() {
        let (front, under) = (solid(200), solid(10));
        let mut out = solid(0);
        let curl = Curl {
            corner: (W as f32, H as f32),
            touch: (-1.4 * W as f32, H as f32),
        };
        render_curl(&front, &under, W, H, curl, style(), &mut out);
        assert!(
            out.chunks(4).all(|p| p[0] == 10),
            "the whole sheet has left the page"
        );
    }

    #[test]
    fn half_turn_shows_front_back_and_next_page() {
        // A front page with a black stroke near its right edge.
        let mut front = solid(200);
        for y in 0..H {
            let i = ((y * W + 36) * 4) as usize;
            front[i..i + 3].copy_from_slice(&[0, 0, 0]);
        }
        let under = solid(10);
        let mut out = solid(0);
        let curl = Curl {
            corner: (W as f32, H as f32 / 2.0),
            touch: (0.0, H as f32 / 2.0),
        };
        render_curl(&front, &under, W, H, curl, style(), &mut out);
        // Fold at x = 20: the left edge is still the front...
        assert_eq!(px(&out, 1, 25), 200);
        // ...the far right is the next page...
        assert_eq!(px(&out, 39, 25), 10);
        // ...and the sheet's back lies left of the fold, a paper colour a bit
        // darker than the page, with the stroke showing through mirrored.
        let back = px(&out, 12, 25);
        assert!((185..200).contains(&back), "back {back}");
        let r = (W as f32 * 0.085).min(20.0 * 0.45);
        let mirrored = (20.0 - (36.5 - 20.0) + PI * r).round() as u32;
        let ghost = (mirrored.saturating_sub(1)..=mirrored + 1)
            .map(|x| px(&out, x, 25))
            .min()
            .unwrap();
        assert!(ghost < back - 20, "stroke shows through: {ghost} vs {back}");
    }
}
