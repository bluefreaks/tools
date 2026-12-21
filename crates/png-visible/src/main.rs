use std::{
    fs::File,
    io::{self, BufReader, Cursor, Read},
    path::PathBuf,
};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use png::{BitDepth, ColorType, Decoder, Transformations};

const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = 128 * 1024 * 1024;

#[derive(Parser)]
#[command(about = "Report whether a PNG image contains any nontransparent pixels")]
struct Args {
    /// PNG file. Reads PNG bytes from standard input when omitted.
    input: Option<PathBuf>,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut bytes = Vec::new();
    if let Some(path) = args.input {
        BufReader::new(File::open(&path).with_context(|| format!("Opening {}", path.display()))?)
            .take((MAX_INPUT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
    } else {
        io::stdin()
            .lock()
            .take((MAX_INPUT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
    }
    ensure!(bytes.len() <= MAX_INPUT_BYTES, "PNG exceeds 16 MiB");
    println!("{}", visible(&bytes).context("Decoding PNG")?);
    Ok(())
}

fn visible(bytes: &[u8]) -> Result<bool> {
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(Transformations::EXPAND);
    let mut reader = decoder.read_info()?;
    let size = reader
        .output_buffer_size()
        .context("PNG frame is too large")?;
    ensure!(size <= MAX_FRAME_BYTES, "PNG frame exceeds 128 MiB");

    let mut pixels = vec![0; size];
    let info = reader.next_frame(&mut pixels)?;
    reader.finish()?;
    let channels = match info.color_type {
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgba => 4,
        ColorType::Grayscale | ColorType::Rgb => return Ok(true),
        ColorType::Indexed => anyhow::bail!("PNG palette was not expanded"),
    };
    let sample_bytes = if info.bit_depth == BitDepth::Sixteen {
        2
    } else {
        1
    };
    Ok(pixels[..info.buffer_size()]
        .chunks_exact(channels * sample_bytes)
        .any(|pixel| {
            pixel[(channels - 1) * sample_bytes..]
                .iter()
                .any(|byte| *byte != 0)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_bit_alpha_is_not_truncated() -> Result<()> {
        for alpha in [0, 1] {
            let mut png = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut png, 1, 1);
                encoder.set_color(ColorType::GrayscaleAlpha);
                encoder.set_depth(BitDepth::Sixteen);
                encoder
                    .write_header()?
                    .write_image_data(&[0, 0, 0, alpha])?;
            }
            assert_eq!(visible(&png)?, alpha != 0);
        }
        Ok(())
    }
}
