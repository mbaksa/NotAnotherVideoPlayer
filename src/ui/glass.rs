//! Frosted glass under the fullscreen controls: a small, blurred copy of
//! the picture, which the GPU stretches back over it (stretching a picture
//! that small smooths it further), drawn only where the controls are.

/// A made glass, and what it was made for: the picture, and where its fade
/// starts and ends (thousandths of the picture's height).
pub type Made = (std::sync::Arc<gpui::RenderImage>, (gpui::ImageId, i32, i32));

/// The copy is about this many times smaller than the picture.
const SHRINK: u32 = 16;
/// Its width is kept within these.
const MIN_W: u32 = 16;
const MAX_W: u32 = 240;
/// Samples taken across each of its pixels' blocks, each way: enough for an
/// even average, far fewer than every pixel (a 4K picture is 8 million).
const SAMPLES: u32 = 4;
/// Box blur passes over the copy.
const PASSES: usize = 2;
/// A border of the copy's edge pixels, repeated, around it: stretched, its
/// edges would otherwise be mixed with what is beyond them (dark, and
/// flickering as the picture changes). It is drawn that much larger,
/// clipped to the picture, as the frames are.
pub const PAD: u32 = 2;

/// The blurred copy of a `w`×`h` picture in `pixels` (4 bytes a pixel, in
/// any channel order, kept), which has a border of `pad` repeated pixels
/// around it. `fade`: where, as fractions of the picture's height from its
/// top, the glass starts to show and where it is whole; above, the copy is
/// transparent, and between it fades in, so the glass has no hard edge.
/// The copy has a border of [`PAD`] repeated pixels; the size returned
/// includes it. `None` for an empty picture.
pub fn blurred(pixels: &[u8], w: u32, h: u32, pad: u32, fade: (f32, f32)) -> Option<(Vec<u8>, u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    let stride = (w + 2 * pad) as usize * 4;
    if pixels.len() < stride * (h + 2 * pad) as usize {
        return None;
    }
    let tw = (w / SHRINK).clamp(MIN_W.min(w), MAX_W.min(w));
    let th = ((h as u64 * tw as u64 / w as u64) as u32).max(1);
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for ty in 0..th {
        for tx in 0..tw {
            let mut sum = [0u32; 3];
            for sy in 0..SAMPLES {
                let y = ((ty * SAMPLES + sy) as u64 * h as u64 / (th * SAMPLES) as u64) as u32 + pad;
                let row = y as usize * stride;
                for sx in 0..SAMPLES {
                    let x = ((tx * SAMPLES + sx) as u64 * w as u64 / (tw * SAMPLES) as u64) as u32 + pad;
                    let i = row + x as usize * 4;
                    for c in 0..3 {
                        sum[c] += pixels[i + c] as u32;
                    }
                }
            }
            let o = ((ty * tw + tx) * 4) as usize;
            for c in 0..3 {
                out[o + c] = (sum[c] / (SAMPLES * SAMPLES)) as u8;
            }
            out[o + 3] = 255;
        }
    }
    for _ in 0..PASSES {
        out = box3(&out, tw, th);
    }
    let (from, to) = fade;
    for ty in 0..th {
        let y = (ty as f32 + 0.5) / th as f32;
        let t = if to > from {
            ((y - from) / (to - from)).clamp(0., 1.)
        } else if y >= from {
            1.
        } else {
            0.
        };
        // Eased, so the edge melts in.
        let alpha = (t * t * (3. - 2. * t) * 255.).round() as u8;
        for tx in 0..tw {
            out[((ty * tw + tx) * 4 + 3) as usize] = alpha;
        }
    }
    let (pw, ph) = (tw + 2 * PAD, th + 2 * PAD);
    let mut padded = vec![0u8; (pw * ph * 4) as usize];
    for y in 0..ph {
        let sy = y.saturating_sub(PAD).min(th - 1);
        for x in 0..pw {
            let sx = x.saturating_sub(PAD).min(tw - 1);
            let (o, i) = (((y * pw + x) * 4) as usize, ((sy * tw + sx) * 4) as usize);
            padded[o..o + 4].copy_from_slice(&out[i..i + 4]);
        }
    }
    Some((padded, pw, ph))
}

/// A 3×3 box blur, edges repeated.
fn box3(src: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut out = src.to_vec();
    let (w, h) = (w as i32, h as i32);
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 3];
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (sx, sy) = ((x + dx).clamp(0, w - 1), (y + dy).clamp(0, h - 1));
                    let i = ((sy * w + sx) * 4) as usize;
                    for c in 0..3 {
                        sum[c] += src[i + c] as u32;
                    }
                }
            }
            let o = ((y * w + x) * 4) as usize;
            for c in 0..3 {
                out[o + c] = (sum[c] / 9) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copy_is_small_and_keeps_the_pictures_colours_where_they_were() {
        // Left half white, right half black, with a border of 2.
        let (w, h, pad) = (640u32, 360u32, 2u32);
        let stride = (w + 2 * pad) as usize;
        let mut pixels = vec![0u8; stride * (h + 2 * pad) as usize * 4];
        for y in 0..(h + 2 * pad) as usize {
            for x in 0..stride {
                let v = if x < stride / 2 { 255 } else { 0 };
                pixels[(y * stride + x) * 4..][..4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let (out, pw, ph) = blurred(&pixels, w, h, pad, (0.5, 0.75)).unwrap();
        let (tw, th) = (pw - 2 * PAD, ph - 2 * PAD);
        assert_eq!((tw, th), (40, 22));
        let at = |x: u32, y: u32| out[(((y + PAD) * pw + x + PAD) * 4) as usize];
        assert_eq!(at(2, 10), 255, "white stays white away from the edge");
        assert_eq!(at(37, 10), 0, "black stays black");
        let edge = at(20, 10);
        assert!(edge > 20 && edge < 235, "the edge between them is soft: {edge}");
        // Clear above the fade, whole below it, between in between.
        let alpha = |y: u32| out[(((y + PAD) * pw + PAD) * 4 + 3) as usize];
        // The border repeats the edge: the same as the pixel inside it.
        assert_eq!(out[((PAD * pw) * 4) as usize], at(0, 0));
        assert_eq!((alpha(0), alpha(th - 1)), (0, 255));
        assert!((1..255).contains(&alpha(th * 5 / 8)));
        assert!(blurred(&pixels, 0, h, pad, (0., 0.)).is_none());
    }
}
