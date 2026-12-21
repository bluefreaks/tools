use std::fs::File;
use std::io::{self, BufReader, Cursor, Read};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser};
use image_webp::WebPDecoder;

const MAX_ENCODED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Parser)]
#[command(about = "Validate a still or animated WebP")]
struct Cli {
    #[command(flatten)]
    mode: Mode,

    /// WebP file, or - for standard input
    input: PathBuf,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
struct Mode {
    /// Require a non-animated WebP
    #[arg(long)]
    still: bool,

    /// Require an animation with at least this many frames
    #[arg(long)]
    min_animation_frames: Option<NonZeroU32>,
}

fn read_input(path: &Path) -> Result<Vec<u8>> {
    let reader: Box<dyn Read> = if path == Path::new("-") {
        Box::new(io::stdin().lock())
    } else {
        Box::new(BufReader::new(File::open(path)?))
    };

    let mut bytes = Vec::new();
    reader.take(MAX_ENCODED_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ENCODED_BYTES {
        bail!("WebP exceeds the {MAX_ENCODED_BYTES}-byte input limit");
    }
    Ok(bytes)
}

fn validate(bytes: &[u8], mode: &Mode) -> Result<()> {
    let riff_size = bytes
        .get(4..8)
        .and_then(|field| <[u8; 4]>::try_from(field).ok())
        .map(u32::from_le_bytes);
    if riff_size.is_none_or(|size| u64::from(size) + 8 != bytes.len() as u64) {
        bail!("WebP length does not match its RIFF header");
    }

    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).context("invalid WebP container")?;
    let animated = decoder.is_animated();
    let count = decoder.num_frames();

    if mode.still && animated {
        bail!("expected a still WebP, found an animation");
    }
    if let Some(minimum) = mode.min_animation_frames
        && (!animated || count < minimum.get())
    {
        bail!("expected at least {minimum} animation frames, found {count}");
    }

    decoder.set_memory_limit(MAX_FRAME_BYTES);
    let size = decoder
        .output_buffer_size()
        .filter(|&size| size <= MAX_FRAME_BYTES)
        .context("WebP frame exceeds the decoded size limit")?;
    let mut pixels = vec![0; size];
    if animated {
        for index in 1..=count {
            decoder
                .read_frame(&mut pixels)
                .with_context(|| format!("invalid WebP animation frame {index}"))?;
        }
    } else {
        decoder
            .read_image(&mut pixels)
            .context("invalid WebP image data")?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let args = Cli::parse();
    let bytes =
        read_input(&args.input).with_context(|| format!("reading {}", args.input.display()))?;
    validate(&bytes, &args.mode).with_context(|| format!("validating {}", args.input.display()))
}
