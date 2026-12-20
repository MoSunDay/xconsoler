//! Premultiplied `Argb8888` → `softbuffer` `0x00RRGGBB` software blitter.
//!
//! Composites translucent scene pixels cleanly over the active theme's solid
//! surface backing so platforms whose `softbuffer` surface uses opaque RGB
//! (`kCGImageAlphaNoneSkipFirst` on macOS / non-alpha X11 visuals) display
//! crisp rounded borders with zero black corner artifacts.

use xconsoler_cui::Rgba;

/// Convert a premultiplied `Argb8888` byte buffer (`[b, g, r, a]` per pixel)
/// into `softbuffer`'s `0x00RRGGBB` `u32` slice, alpha-compositing over `bg`.
pub fn blit_argb8888_to_rgb32(src: &[u8], dst: &mut [u32], bg: Rgba) {
    let br = u32::from(bg.r);
    let bg_c = u32::from(bg.g);
    let bb = u32::from(bg.b);

    for (px, out) in src.as_chunks::<4>().0.iter().zip(dst.iter_mut()) {
        let b = u32::from(px[0]);
        let g = u32::from(px[1]);
        let r = u32::from(px[2]);
        let a = u32::from(px[3]);
        if a == 255 {
            *out = (r << 16) | (g << 8) | b;
        } else if a == 0 {
            *out = (br << 16) | (bg_c << 8) | bb;
        } else {
            let inv = 255 - a;
            let or = (r + (br * inv + 127) / 255).min(255);
            let og = (g + (bg_c * inv + 127) / 255).min(255);
            let ob = (b + (bb * inv + 127) / 255).min(255);
            *out = (or << 16) | (og << 8) | ob;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blitter_handles_opaque_transparent_and_semi_transparent_pixels() {
        let bg = Rgba {
            r: 24,
            g: 28,
            b: 38,
            a: 255,
        };
        // Pixel 0: opaque red [b=0, g=0, r=255, a=255]
        // Pixel 1: fully transparent [0, 0, 0, 0] -> bg
        // Pixel 2: ~50% white premultiplied [128, 128, 128, 128]
        let src = [0, 0, 255, 255, 0, 0, 0, 0, 128, 128, 128, 128];
        let mut dst = [0u32; 3];
        blit_argb8888_to_rgb32(&src, &mut dst, bg);
        assert_eq!(dst[0], 0x00FF_0000);
        assert_eq!(dst[1], (24 << 16) | (28 << 8) | 38);
        let r2 = (dst[2] >> 16) & 0xff;
        assert!(r2 > 130 && r2 < 150, "expected blended red ~140, got {r2}");
    }
}
