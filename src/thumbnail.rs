//! Still pictures of models, for Explorer's icons and Details pane.

use crate::model;
use crate::png::{self, Image};
use sculta_core::render::{render_view_png_with_options, PreviewOptions};

/// Explorer asks for up to 2560 px but scales smaller pictures itself.
const MAX_SIZE: usize = 1024;
/// Pictures are drawn at least this large, then averaged down: sculta's own edges are not
/// smoothed, and at icon sizes its outlines would drown the model.
const DRAW_SIZE: usize = 1024;

/// A square picture: 32-bit BGRA with premultiplied alpha, top row first.
pub struct Picture {
    pub size: usize,
    pub bgra: Vec<u8>,
}

/// Draw the model in `file` on a transparent square of about `size` pixels.
pub fn draw(file: &[u8], size: usize) -> Result<Picture, String> {
    let model = model::load_mesh_bytes(file)?;
    let size = size.clamp(16, MAX_SIZE);
    let factor = DRAW_SIZE.div_ceil(size).max(2);
    let options = PreviewOptions {
        transparent: true,
        hide_labels: true,
        ..Default::default()
    };
    let png = render_view_png_with_options(&model.mesh, size * factor, "iso", options)?;
    Ok(Picture {
        size,
        bgra: shrink(&png::decode::<4>(&png)?, factor),
    })
}

/// Average each `factor` x `factor` block of a BGRA image into one premultiplied pixel.
fn shrink(image: &Image, factor: usize) -> Vec<u8> {
    let (width, height) = (image.width / factor, image.height / factor);
    let count = (factor * factor) as u32;
    let mut out = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let mut color = [0u32; 3];
            let mut alpha = 0u32;
            for row in y * factor..(y + 1) * factor {
                let start = row * image.stride + x * factor * 4;
                for px in image.pixels[start..start + factor * 4].chunks_exact(4) {
                    let a = u32::from(px[3]);
                    alpha += a;
                    for (sum, &value) in color.iter_mut().zip(px) {
                        *sum += u32::from(value) * a;
                    }
                }
            }
            out.extend(color.map(|sum| ((sum + 255 * count / 2) / (255 * count)) as u8));
            out.push(((alpha + count / 2) / count) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::box_file;
    use sculta_core::convert::Format;

    #[test]
    fn draws_the_model_on_a_transparent_square() {
        for size in [32, 96, 256] {
            let picture = draw(&box_file(Format::Glb), size).expect("draw");
            assert_eq!(picture.size, size);
            assert_eq!(picture.bgra.len(), size * size * 4);
            let pixel = |x: usize, y: usize| &picture.bgra[(y * size + x) * 4..][..4];
            assert_eq!(pixel(0, 0), [0; 4], "corners stay clear");
            assert_eq!(
                pixel(size / 2, size / 2)[3],
                255,
                "the box covers the centre"
            );
            assert!(picture
                .bgra
                .chunks_exact(4)
                .all(|p| p[..3].iter().all(|&c| c <= p[3])));
        }
    }

    #[test]
    fn averages_blocks_with_premultiplied_alpha() {
        // One opaque white pixel and three clear ones: a quarter covered, a quarter as bright.
        let mut pixels = vec![0u8; 16];
        pixels[..4].fill(255);
        let image = Image {
            width: 2,
            height: 2,
            stride: 8,
            pixels,
        };
        assert_eq!(shrink(&image, 2), [64, 64, 64, 64]);
    }

    #[test]
    fn a_file_that_is_no_model_is_an_error() {
        assert!(draw(b"", 96).is_err());
        assert!(draw(b"just some text", 96).is_err());
    }
}
