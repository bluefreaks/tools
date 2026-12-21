use std::ffi::OsStr;
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use image::{ImageFormat, ImageReader, RgbaImage};
use tempfile::NamedTempFile;

mod render;

const SHEET: &str = "contact_sheet.png";

#[derive(Parser)]
#[command(about, version)]
struct Args {
    /// Directory containing one subdirectory per screenshot target.
    #[arg(long)]
    root: PathBuf,
    /// Build a sheet only for this subdirectory, then refresh the index.
    target: Option<String>,
    /// Directory containing reference shots, with optional target subdirectories.
    #[arg(long)]
    reference_dir: Option<PathBuf>,
    /// Title of the HTML report.
    #[arg(long, default_value = "Screenshot review")]
    title: String,
}

struct Shot {
    name: String,
    width: u32,
    height: u32,
}

struct Target {
    name: String,
    shots: Vec<Shot>,
    has_sheet: bool,
}

struct Tile {
    image: RgbaImage,
    label: String,
    dark: bool,
    reference: bool,
}

fn dark(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("dark") || name.contains("night")
}

fn file_name(path: &Path) -> Result<String> {
    path.file_name()
        .and_then(OsStr::to_str)
        .map(str::to_owned)
        .with_context(|| format!("expected a UTF-8 name: {}", path.display()))
}

fn png(path: &Path) -> Result<ImageReader<BufReader<fs::File>>> {
    Ok(ImageReader::with_format(
        BufReader::new(fs::File::open(path).with_context(|| format!("open {}", path.display()))?),
        ImageFormat::Png,
    ))
}

fn stage(path: &Path, write: impl FnOnce(&mut fs::File) -> Result<()>) -> Result<NamedTempFile> {
    let mut temporary = NamedTempFile::new_in(path.parent().context("output has no parent")?)?;
    write(temporary.as_file_mut())?;
    temporary.as_file_mut().flush()?;
    Ok(temporary)
}

fn run(args: Args) -> Result<()> {
    ensure!(
        args.root.is_dir(),
        "missing screenshot directory: {}",
        args.root.display()
    );
    let root = fs::File::open(&args.root)?;
    root.lock()?;
    if let Some(name) = &args.target {
        let mut components = Path::new(name).components();
        ensure!(
            matches!(components.next(), Some(Component::Normal(_)))
                && components.next().is_none()
                && !name.contains(['/', '\\']),
            "target must be a directory name: {name}",
        );
        ensure!(args.root.join(name).is_dir(), "missing target: {name}");
    }
    if let Some(dir) = &args.reference_dir {
        ensure!(
            dir.is_dir(),
            "missing reference directory: {}",
            dir.display()
        );
    }

    let mut directories = entries(&args.root, |path| path.is_dir())?;
    directories.sort();
    let mut index = Vec::new();
    let mut sheets = Vec::new();
    for directory in directories {
        let name = file_name(&directory)?;
        let mut files: Vec<_> = entries(&directory, |path| {
            path.is_file() && path.extension() == Some(OsStr::new("png"))
        })?
        .into_iter()
        .map(|path| Ok((file_name(&path)?, path)))
        .collect::<Result<_>>()?;
        files.retain(|(file, _)| file != SHEET && !file.starts_with("diff_"));
        files.sort_by(|(left, _), (right, _)| (!dark(left), left).cmp(&(!dark(right), right)));
        if files.is_empty() {
            continue;
        }
        let sheet_path = directory.join(SHEET);
        let selected = args.target.as_ref().is_none_or(|target| target == &name);
        let mut shots = Vec::with_capacity(files.len());
        let mut tiles = Vec::new();
        for (file, path) in files {
            let label = file
                .strip_suffix(".png")
                .context("expected PNG extension")?;
            let (width, height) = if selected {
                if let Some(reference) = &args.reference_dir {
                    let nested = reference.join(&name).join(&file);
                    let flat = reference.join(&file);
                    if let Some(path) = [nested, flat].into_iter().find(|path| path.is_file()) {
                        tiles.push(tile(&path, format!("REF {label}"), true)?.0);
                    }
                }
                let (tile, dimensions) = tile(&path, label.to_owned(), false)?;
                tiles.push(tile);
                dimensions
            } else {
                png(&path)?
                    .into_dimensions()
                    .with_context(|| format!("decode {}", path.display()))?
            };
            shots.push(Shot {
                name: label.to_owned(),
                width,
                height,
            });
        }
        index.push(Target {
            name,
            shots,
            has_sheet: selected || sheet_path.is_file(),
        });
        if selected {
            let image = render::compose(&tiles)?;
            let staged = stage(&sheet_path, |file| {
                image.write_to(file, ImageFormat::Png)?;
                Ok(())
            })?;
            sheets.push((sheet_path, staged));
        }
    }

    let output = args.root.join("index.html");
    let index_file = stage(&output, |file| {
        file.write_all(render::index(&args.title, &index).as_bytes())?;
        Ok(())
    })?;
    for (path, staged) in sheets {
        staged.persist(&path)?;
        println!("{}", path.display());
    }
    index_file.persist(&output)?;
    println!("{}", output.display());
    Ok(())
}

fn entries(root: &Path, include: impl Fn(&Path) -> bool) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root).with_context(|| format!("list {}", root.display()))? {
        let path = entry?.path();
        if include(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn tile(path: &Path, label: String, reference: bool) -> Result<(Tile, (u32, u32))> {
    let image = png(path)?
        .decode()
        .with_context(|| format!("decode {}", path.display()))?
        .into_rgba8();
    let dimensions = image.dimensions();
    let tile = Tile {
        image: render::fit_image(image),
        dark: dark(&label),
        label,
        reference,
    };
    Ok((tile, dimensions))
}

fn main() -> Result<()> {
    run(Args::parse())
}
