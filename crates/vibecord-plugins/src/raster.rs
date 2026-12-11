use std::io::Cursor;

use gif::{ColorOutput, DecodeOptions, DisposalMethod, Encoder, Repeat};
use png::{ColorType, Transformations};

const CHANNELS: usize = 4;
const OPAQUE_FROM: u8 = 128;
const QUANTIZE_SPEED: i32 = 10;
const MAX_SIDE: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Rgba {
    pub fn transparent(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width * height * CHANNELS],
        }
    }

    fn pixel(&self, x: usize, y: usize) -> [f32; 4] {
        let at = (y * self.width + x) * CHANNELS;

        [0, 1, 2, 3].map(|channel| f32::from(self.pixels[at + channel]))
    }

    pub fn resized(&self, width: usize, height: usize) -> Self {
        let mut out = Self::transparent(width, height);

        if self.width == 0 || self.height == 0 {
            return out;
        }

        let scale_x = self.width as f32 / width.max(1) as f32;
        let scale_y = self.height as f32 / height.max(1) as f32;

        for y in 0..height {
            let source_y = ((y as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (self.height - 1) as f32);
            let top = source_y.floor() as usize;
            let bottom = (top + 1).min(self.height - 1);

            let down = source_y - top as f32;

            for x in 0..width {
                let source_x =
                    ((x as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (self.width - 1) as f32);
                let left = source_x.floor() as usize;
                let right = (left + 1).min(self.width - 1);

                let across = source_x - left as f32;

                let corners = [
                    (self.pixel(left, top), (1.0 - across) * (1.0 - down)),
                    (self.pixel(right, top), across * (1.0 - down)),
                    (self.pixel(left, bottom), (1.0 - across) * down),
                    (self.pixel(right, bottom), across * down),
                ];
                let at = (y * width + x) * CHANNELS;

                for channel in 0..CHANNELS {
                    let value: f32 = corners
                        .iter()
                        .map(|(pixel, weight)| pixel[channel] * weight)
                        .sum();

                    out.pixels[at + channel] = value.round().clamp(0.0, 255.0) as u8;
                }
            }
        }

        out
    }

    pub fn draw(&mut self, image: &Self, left: isize, top: isize) {
        for y in 0..image.height {
            for x in 0..image.width {
                let (Some(target_x), Some(target_y)) = (
                    left.checked_add_unsigned(x)
                        .and_then(|value| usize::try_from(value).ok()),
                    top.checked_add_unsigned(y)
                        .and_then(|value| usize::try_from(value).ok()),
                ) else {
                    continue;
                };

                if target_x >= self.width || target_y >= self.height {
                    continue;
                }

                let source = image.pixel(x, y);
                let alpha = source[3] / 255.0;

                if alpha == 0.0 {
                    continue;
                }

                let at = (target_y * self.width + target_x) * CHANNELS;
                let below = self.pixel(target_x, target_y);
                let below_alpha = below[3] / 255.0;
                let out_alpha = alpha + below_alpha * (1.0 - alpha);

                for channel in 0..3 {
                    let blended = (source[channel] * alpha
                        + below[channel] * below_alpha * (1.0 - alpha))
                        / out_alpha;

                    self.pixels[at + channel] = blended.round().clamp(0.0, 255.0) as u8;
                }

                self.pixels[at + 3] = (out_alpha * 255.0).round() as u8;
            }
        }
    }
}

fn within_limits(width: usize, height: usize) -> bool {
    width <= MAX_SIDE && height <= MAX_SIDE
}

pub fn decode_png(bytes: &[u8]) -> Option<Rgba> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));

    decoder.set_transformations(Transformations::normalize_to_color8());

    let mut reader = decoder.read_info().ok()?;

    let header = reader.info();

    if !within_limits(header.width as usize, header.height as usize) {
        return None;
    }

    let mut buffer = vec![0; reader.output_buffer_size()?];

    let info = reader.next_frame(&mut buffer).ok()?;
    let (width, height) = (info.width as usize, info.height as usize);
    let data = &buffer[..info.buffer_size()];

    let pixels: Vec<u8> = match info.color_type {
        ColorType::Rgba => data.to_vec(),
        ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|[red, green, blue]| [*red, *green, *blue, u8::MAX])
            .collect(),
        ColorType::GrayscaleAlpha => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|[gray, alpha]| [*gray, *gray, *gray, *alpha])
            .collect(),
        ColorType::Grayscale => data
            .iter()
            .flat_map(|gray| [*gray, *gray, *gray, u8::MAX])
            .collect(),
        ColorType::Indexed => return None,
    };

    (pixels.len() == width * height * CHANNELS).then_some(Rgba {
        width,
        height,
        pixels,
    })
}

pub fn decode_gif_first_frame(bytes: &[u8]) -> Option<Rgba> {
    let mut options = DecodeOptions::new();

    options.set_color_output(ColorOutput::RGBA);

    let mut decoder = options.read_info(bytes).ok()?;

    if !within_limits(usize::from(decoder.width()), usize::from(decoder.height())) {
        return None;
    }

    let mut canvas = Rgba::transparent(usize::from(decoder.width()), usize::from(decoder.height()));
    let frame = decoder.read_next_frame().ok()??;
    let piece = Rgba {
        width: usize::from(frame.width),
        height: usize::from(frame.height),
        pixels: frame.buffer.to_vec(),
    };

    (piece.pixels.len() == piece.width * piece.height * CHANNELS).then_some(())?;
    canvas.draw(
        &piece,
        isize::from(i16::try_from(frame.left).ok()?),
        isize::from(i16::try_from(frame.top).ok()?),
    );

    Some(canvas)
}

pub fn encode_gif(frames: &[Rgba], delay_centiseconds: u16) -> Option<Vec<u8>> {
    let first = frames.first()?;
    let width = u16::try_from(first.width).ok()?;
    let height = u16::try_from(first.height).ok()?;
    let mut out = Vec::new();

    {
        let mut encoder = Encoder::new(&mut out, width, height, &[]).ok()?;

        encoder.set_repeat(Repeat::Infinite).ok()?;

        for frame in frames {
            let mut pixels = frame.pixels.clone();

            for alpha in pixels.iter_mut().skip(3).step_by(CHANNELS) {
                *alpha = if *alpha >= OPAQUE_FROM { u8::MAX } else { 0 };
            }

            let mut encoded =
                gif::Frame::from_rgba_speed(width, height, &mut pixels, QUANTIZE_SPEED);

            encoded.delay = delay_centiseconds;
            encoded.dispose = DisposalMethod::Background;
            encoder.write_frame(&encoded).ok()?;
        }
    }

    Some(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn solid(width: usize, height: usize, rgba: [u8; 4]) -> Rgba {
        Rgba {
            width,
            height,
            pixels: rgba.repeat(width * height),
        }
    }

    pub fn png_of(image: &Rgba) -> Vec<u8> {
        let mut out = Vec::new();

        {
            let mut encoder = png::Encoder::new(&mut out, image.width as u32, image.height as u32);

            encoder.set_color(ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);

            let mut writer = encoder.write_header().unwrap();

            writer.write_image_data(&image.pixels).unwrap();
        }

        out
    }

    #[test]
    fn resizing_a_solid_image_keeps_its_colour() {
        let red = solid(4, 4, [200, 10, 10, 255]);

        assert_eq!(red.resized(9, 3), solid(9, 3, [200, 10, 10, 255]));
    }

    #[test]
    fn drawing_blends_over_what_is_below() {
        let mut canvas = solid(2, 1, [0, 0, 255, 255]);

        canvas.draw(&solid(1, 1, [255, 0, 0, 255]), 1, 0);
        canvas.draw(&solid(1, 1, [255, 0, 0, 0]), 0, 0);
        canvas.draw(&solid(3, 3, [0, 255, 0, 255]), 5, 5);

        assert_eq!(canvas.pixels, vec![0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn pngs_and_gifs_round_trip() {
        let image = solid(3, 2, [10, 20, 30, 255]);

        assert_eq!(decode_png(&png_of(&image)), Some(image.clone()));

        let gif = encode_gif(&[image.clone(), image], 4).unwrap();
        let decoded = decode_gif_first_frame(&gif).unwrap();

        assert_eq!((decoded.width, decoded.height), (3, 2));
        assert_eq!(decoded.pixels[3], 255);
        assert!(gif.starts_with(b"GIF89a"));
    }

    #[test]
    fn huge_screens_are_refused_before_allocating() {
        let mut gif = b"GIF89a".to_vec();

        gif.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0, 0, 0]);
        gif.extend_from_slice(&[0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 0x01, 0, 0x3b]);

        let wide = solid(MAX_SIDE + 1, 1, [0, 0, 0, 255]);

        assert_eq!(decode_gif_first_frame(&gif), None);
        assert_eq!(decode_png(&png_of(&wide)), None);
    }
}
