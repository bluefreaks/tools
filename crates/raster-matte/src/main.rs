use std::collections::HashSet;
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use image::{DynamicImage, ImageFormat, ImageReader, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};

mod contact;
mod matte;
mod raster;

#[derive(Parser)]
#[command(about, version)]
struct Args {
    /// Base directory for all paths in the manifest.
    #[arg(long)]
    root: PathBuf,
    /// JSON image processing and verification manifest.
    #[arg(long)]
    manifest: PathBuf,
    /// Jinja template for the derived metadata.
    #[arg(long)]
    template: PathBuf,
    /// Output path to render or verify.
    #[arg(long)]
    metadata: PathBuf,
    /// Validate existing outputs without writing or invoking cwebp.
    #[arg(long)]
    check: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    settings: matte::Settings,
    encodings: Encodings,
    mattes: Vec<Matte>,
    pictures: Vec<Picture>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Matte {
    dark: PathBuf,
    light: PathBuf,
    color: PathBuf,
    controls: PathBuf,
    profile: PathBuf,
    options: matte::Options,
    context: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Picture {
    input: PathBuf,
    output: PathBuf,
    points: Vec<Point>,
    context: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Point {
    x: f64,
    y: f64,
    context: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Encodings {
    color: Encoding,
    controls: Encoding,
    profile: Encoding,
    picture: Encoding,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Encoding {
    max_bytes: u64,
    cwebp: Vec<String>,
}

#[derive(Clone, Copy)]
enum Format {
    AlphaLossy,
    OpaqueLossless,
    OpaqueLossy,
}

struct Artifacts {
    scratch: Option<TempDir>,
    pending: Vec<(PathBuf, PathBuf)>,
    outputs: HashSet<PathBuf>,
}

impl Artifacts {
    fn output(&mut self, path: &Path) -> Result<()> {
        ensure!(
            self.outputs.insert(path.to_owned()),
            "duplicate output: {}",
            path.display()
        );
        Ok(())
    }

    fn image(
        &mut self,
        path: &Path,
        spec: &Encoding,
        format: Format,
        source: DynamicImage,
    ) -> Result<RgbaImage> {
        self.output(path)?;
        let actual = if let Some(scratch) = &self.scratch {
            let input = scratch.path().join("input.png");
            let output = scratch.path().join(format!("{}.webp", self.pending.len()));
            source.save_with_format(&input, ImageFormat::Png)?;
            let result = Command::new("cwebp")
                .args(["-quiet", "-metadata", "none"])
                .args(&spec.cwebp)
                .arg(&input)
                .arg("-o")
                .arg(&output)
                .output()
                .context("starting cwebp (required for generation)")?;
            ensure!(
                result.status.success(),
                "cwebp for {}: {}",
                path.display(),
                String::from_utf8_lossy(&result.stderr)
            );
            self.pending.push((output.clone(), path.to_owned()));
            output
        } else {
            path.to_owned()
        };
        validate_webp(&actual, spec.max_bytes, format)
            .with_context(|| format!("verify {}", path.display()))
    }

    fn metadata(&mut self, path: &Path, expected: &str) -> Result<()> {
        self.output(path)?;
        if let Some(scratch) = &self.scratch {
            let output = scratch.path().join("metadata");
            fs::write(&output, expected)?;
            self.pending.push((output, path.to_owned()));
        } else {
            let actual = fs::read_to_string(path)?;
            ensure!(
                actual
                    .split_ascii_whitespace()
                    .eq(expected.split_ascii_whitespace()),
                "outdated metadata: {}",
                path.display()
            );
        }
        Ok(())
    }

    fn publish(self) -> Result<()> {
        let mut ready = Vec::with_capacity(self.pending.len());
        for (source, destination) in &self.pending {
            ensure!(
                !destination.is_dir(),
                "output is a directory: {}",
                destination.display()
            );
            let dir = destination
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            fs::create_dir_all(dir)?;
            let mut temp = NamedTempFile::new_in(dir)?;
            let mut contents = BufReader::new(fs::File::open(source)?);
            std::io::copy(&mut contents, temp.as_file_mut())?;
            temp.as_file_mut().flush()?;
            ready.push((temp, destination));
        }
        for (temp, destination) in ready {
            temp.persist(destination)?;
        }
        Ok(())
    }
}

fn validate_webp(path: &Path, max_bytes: u64, format: Format) -> Result<RgbaImage> {
    let len = fs::metadata(path)?.len();
    ensure!(len <= max_bytes, "{len} bytes exceeds {max_bytes}");
    let bytes = fs::read(path)?;
    let Some(header) = bytes.get(..12) else {
        bail!("truncated WebP");
    };
    ensure!(
        &header[..4] == b"RIFF" && &header[8..] == b"WEBP",
        "expected a WebP RIFF container"
    );
    let length = u32::from_le_bytes(header[4..8].try_into()?) as usize;
    ensure!(length == bytes.len() - 8, "invalid WebP RIFF length");
    let mut rest = &bytes[12..];
    let mut chunks = HashSet::new();
    while !rest.is_empty() {
        let chunk = rest.get(..8).context("truncated WebP chunk header")?;
        let payload = u32::from_le_bytes(chunk[4..8].try_into()?) as usize;
        chunks.insert(&chunk[..4]);
        let padded = payload
            .checked_add(payload % 2)
            .context("invalid WebP chunk size")?;
        let next = padded.checked_add(8).context("invalid WebP chunk size")?;
        rest = rest.get(next..).context("truncated WebP chunk payload")?;
    }
    ensure!(
        !chunks.contains(b"ANIM".as_slice()) && !chunks.contains(b"ANMF".as_slice()),
        "animated WebP is unsupported"
    );
    let alpha = chunks.contains(b"ALPH".as_slice());
    let lossy = chunks.contains(b"VP8 ".as_slice());
    let lossless = chunks.contains(b"VP8L".as_slice());
    ensure!(
        match format {
            Format::AlphaLossy => alpha && lossy && !lossless,
            Format::OpaqueLossless => lossless && !lossy && !alpha,
            Format::OpaqueLossy => lossy && !alpha && !lossless,
        },
        "unexpected WebP codec or alpha chunk"
    );
    let decoded = image::load_from_memory_with_format(&bytes, ImageFormat::WebP)?.into_rgba8();
    match format {
        Format::AlphaLossy => ensure!(
            decoded.pixels().any(|p| p[3] == 0) && decoded.pixels().any(|p| p[3] == 255),
            "expected fully transparent and fully opaque pixels"
        ),
        _ => ensure!(
            decoded.pixels().all(|p| p[3] == 255),
            "expected opaque pixels"
        ),
    }
    Ok(decoded)
}

fn load(path: &Path) -> Result<DynamicImage> {
    ImageReader::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .with_guessed_format()?
        .decode()
        .with_context(|| format!("decode {}", path.display()))
}

fn decimal(value: f64) -> String {
    let mut output = format!("{value:.6}");
    while output.ends_with('0') && !output.ends_with(".0") {
        output.pop();
    }
    output
}

fn run(args: Args) -> Result<()> {
    ensure!(
        args.root.is_dir(),
        "missing image root: {}",
        args.root.display()
    );
    let root = fs::File::open(&args.root)?;
    if args.check {
        root.lock_shared()?;
    } else {
        root.lock()?;
    }
    let manifest: Manifest =
        serde_json::from_reader(BufReader::new(fs::File::open(&args.manifest)?))
            .with_context(|| format!("parse {}", args.manifest.display()))?;
    ensure!(
        !manifest.mattes.is_empty() || !manifest.pictures.is_empty(),
        "manifest has no image inputs"
    );
    manifest.settings.validate()?;
    let template = fs::read_to_string(&args.template)
        .with_context(|| format!("read {}", args.template.display()))?;
    let mut environment = minijinja::Environment::new();
    environment.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
    environment.set_keep_trailing_newline(true);
    environment.set_trim_blocks(true);
    environment.add_filter("decimal", decimal);
    environment.add_function("require", |condition: bool, message: String| {
        if condition {
            Ok("")
        } else {
            Err(minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                message,
            ))
        }
    });
    environment.add_template("metadata", &template)?;
    let template = environment.get_template("metadata")?;
    let mut artifacts = Artifacts {
        scratch: if args.check {
            None
        } else {
            Some(tempfile::tempdir()?)
        },
        pending: Vec::new(),
        outputs: HashSet::new(),
    };

    let mut mattes = Vec::new();
    for spec in manifest.mattes {
        let dark = load(&args.root.join(&spec.dark))?.into_rgb8();
        let light = load(&args.root.join(&spec.light))?.into_rgb8();
        let built = matte::make(&dark, &light, &manifest.settings, &spec.options)
            .with_context(|| format!("matte {}", spec.dark.display()))?;
        let color = artifacts.image(
            &args.root.join(&spec.color),
            &manifest.encodings.color,
            Format::AlphaLossy,
            built.color.into(),
        )?;
        let controls = artifacts.image(
            &args.root.join(&spec.controls),
            &manifest.encodings.controls,
            Format::OpaqueLossless,
            built.controls.into(),
        )?;
        let profile = artifacts.image(
            &args.root.join(&spec.profile),
            &manifest.encodings.profile,
            Format::OpaqueLossless,
            built.profile.into(),
        )?;
        let aspect_height =
            f64::from(controls.width()) * f64::from(color.height()) / f64::from(color.width());
        ensure!(
            (aspect_height - f64::from(controls.height())).abs() <= 1.0,
            "{}: controls aspect ratio differs from the color texture",
            spec.controls.display()
        );
        ensure!(
            profile.width() == color.width() && profile.height() == 1,
            "{}: profile must be one row as wide as the color texture",
            spec.profile.display()
        );
        mattes.push(json!({
            "context": spec.context,
            "geometry": built.geometry,
            "width": color.width(),
            "height": color.height(),
            "color_path": spec.color,
            "controls_path": spec.controls,
            "profile_path": spec.profile,
            "options": spec.options
        }));
    }

    let mut pictures = Vec::new();
    for spec in manifest.pictures {
        let source = load(&args.root.join(&spec.input))?;
        let width = source.width();
        let height = source.height();
        for &Point { x, y, .. } in &spec.points {
            ensure!(
                x >= 0.0 && y >= 0.0 && x < f64::from(width) && y < f64::from(height),
                "{}: ({x}, {y}) is outside the source image",
                spec.input.display()
            );
        }
        let picture = artifacts.image(
            &args.root.join(&spec.output),
            &manifest.encodings.picture,
            Format::OpaqueLossy,
            source,
        )?;
        ensure!(
            picture.dimensions() == (width, height),
            "{}: size differs from {}",
            spec.output.display(),
            spec.input.display()
        );
        pictures.push(json!({"context": spec.context, "width": width, "height": height, "path": spec.output, "points": spec.points}));
    }
    let render = template.render(json!({"mattes": mattes, "pictures": pictures}))?;
    artifacts.metadata(&args.metadata, &render)?;
    artifacts.publish()?;
    println!(
        "{} matte sets and {} images {}",
        mattes.len(),
        pictures.len(),
        if args.check { "verified" } else { "generated" }
    );
    Ok(())
}

fn main() -> Result<()> {
    run(Args::parse())
}
