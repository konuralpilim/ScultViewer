//! Just enough PNG decoding to show sculta's rendered frames: 8-bit RGB or RGBA,
//! not interlaced, any filter. Output is a top-down bitmap in the layout GDI uses: 24-bit BGR
//! for frames, 32-bit BGRA for thumbnails.

pub struct Image {
    pub width: usize,
    pub height: usize,
    /// Bytes per row, rounded up to a multiple of 4 as GDI requires.
    pub stride: usize,
    pub pixels: Vec<u8>,
}

/// Decode to `OUT` bytes per pixel: 3 for BGR, 4 for BGRA.
pub fn decode<const OUT: usize>(png: &[u8]) -> Result<Image, String> {
    const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png.get(..8) != Some(&SIGNATURE[..]) {
        return Err("renderer output is not a PNG".into());
    }
    let mut header = None;
    let mut zlib = Vec::new();
    let mut pos = 8;
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
        let start = pos + 8;
        let end = start
            .checked_add(len)
            .filter(|&e| e + 4 <= png.len())
            .ok_or("truncated PNG")?;
        let data = &png[start..end];
        match &png[pos + 4..start] {
            b"IHDR" if data.len() >= 13 => header = Some(data[..13].to_vec()),
            b"IDAT" => zlib.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos = end + 4;
    }
    let h = header.ok_or("PNG has no header")?;
    let width = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
    let height = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize;
    let channels = match (h[8], h[9], h[12]) {
        (8, 2, 0) => 3,
        (8, 6, 0) => 4,
        _ => return Err("unsupported PNG layout".into()),
    };
    if width == 0 || height == 0 || width > 1 << 14 || height > 1 << 14 {
        return Err("unsupported PNG size".into());
    }

    let row = width * channels;
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&zlib, (row + 1) * height)
        .map_err(|e| format!("PNG data: {e:?}"))?;
    if raw.len() != (row + 1) * height {
        return Err("PNG data has the wrong length".into());
    }

    let stride = (width * OUT + 3) & !3;
    let mut pixels = vec![0u8; stride * height];
    let mut prev = vec![0u8; row];
    let mut cur = vec![0u8; row];
    for (line, out) in raw
        .chunks_exact(row + 1)
        .zip(pixels.chunks_exact_mut(stride))
    {
        unfilter(line[0], &line[1..], &prev, &mut cur, channels)?;
        for (src, dst) in cur.chunks_exact(channels).zip(out.chunks_exact_mut(OUT)) {
            dst[..3].copy_from_slice(&[src[2], src[1], src[0]]);
            if OUT == 4 {
                dst[3] = src.get(3).copied().unwrap_or(255);
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    Ok(Image {
        width,
        height,
        stride,
        pixels,
    })
}

/// Undo one scanline's filter (PNG spec section 9) into `cur`.
fn unfilter(kind: u8, line: &[u8], prev: &[u8], cur: &mut [u8], bpp: usize) -> Result<(), String> {
    match kind {
        0 => cur.copy_from_slice(line),
        1 => {
            cur[..bpp].copy_from_slice(&line[..bpp]);
            for i in bpp..line.len() {
                cur[i] = line[i].wrapping_add(cur[i - bpp]);
            }
        }
        2 => {
            for ((c, &l), &p) in cur.iter_mut().zip(line).zip(prev) {
                *c = l.wrapping_add(p);
            }
        }
        3 => {
            for i in 0..line.len() {
                let left = if i >= bpp { cur[i - bpp] } else { 0 };
                cur[i] = line[i].wrapping_add(((u16::from(left) + u16::from(prev[i])) / 2) as u8);
            }
        }
        4 => {
            for i in 0..line.len() {
                let (a, c) = if i >= bpp {
                    (cur[i - bpp], prev[i - bpp])
                } else {
                    (0, 0)
                };
                cur[i] = line[i].wrapping_add(paeth(a, prev[i], c));
            }
        }
        _ => return Err(format!("unknown PNG filter {kind}")),
    }
    Ok(())
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sculta_core::render::{render_camera_png_bytes, Camera};

    /// Decode a real sculta frame: right size, background gradient in the corners,
    /// and something darker than the background where the box is.
    #[test]
    fn decodes_a_sculta_frame() {
        let mesh = sculta_core::primitives::make_box(1.0, 1.0, 1.0, 0);
        let camera = Camera {
            eye: [3.0, -3.0, 2.0],
            target: [0.0; 3],
            up: [0.0, 0.0, 1.0],
            width: 61,
            height: 40,
            ortho_height: None,
            fov_y_degrees: Some(30.0),
        };
        let image =
            decode::<3>(&render_camera_png_bytes(&mesh, &camera).expect("render")).expect("decode");
        assert_eq!((image.width, image.height, image.stride), (61, 40, 184));
        // Top-left pixel is the studio gradient's first row: RGB (246, 248, 252).
        assert_eq!(&image.pixels[..3], &[252, 248, 246]);
        let centre = 20 * image.stride + 30 * 3;
        assert!(
            image.pixels[centre..centre + 3].iter().all(|&v| v < 240),
            "box should cover the centre"
        );
    }

    #[test]
    fn paeth_matches_the_spec_tie_breaks() {
        assert_eq!(paeth(10, 10, 10), 10);
        assert_eq!(paeth(1, 200, 1), 200);
        assert_eq!(paeth(200, 1, 1), 200);
    }
}
