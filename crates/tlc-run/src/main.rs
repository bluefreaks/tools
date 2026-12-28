use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use anyhow::{Context, Result, ensure};
use clap::Parser;

#[derive(Parser)]
#[command(about = "Run every TLC model of a directory in isolated directories")]
struct Cli {
    #[arg(long)]
    jar: PathBuf,
    #[arg(long = "jvm-arg", allow_hyphen_values = true)]
    jvm_args: Vec<OsString>,
    #[arg(long = "tlc-arg", allow_hyphen_values = true)]
    tlc_args: Vec<OsString>,
    /// Directory whose .tla files each have a .cfg of the same name.
    directory: PathBuf,
}

fn check_file(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_file(), "file is missing: {}", path.display());
    path.canonicalize()
        .with_context(|| format!("resolve {}", path.display()))
}

fn run_model(cli: &Cli, jar: &Path, model: &Path, directory: &Path) -> Result<ExitStatus> {
    let config = check_file(&model.with_extension("cfg"))?;
    let model = check_file(model)?;
    let log = File::create(directory.join("tlc.log"))?;
    Command::new("java")
        .args(&cli.jvm_args)
        .arg("-cp")
        .arg(jar)
        .arg("tlc2.TLC")
        .args(&cli.tlc_args)
        .arg("-metadir")
        .arg(directory.join("meta"))
        .arg("-config")
        .arg(config)
        .arg(&model)
        .current_dir(directory)
        .stdout(log.try_clone()?)
        .stderr(log)
        .status()
        .with_context(|| format!("run TLC for {}", model.display()))
}

fn report(status: Result<ExitStatus>, directory: &Path) -> Result<bool> {
    let status = status?;
    io::copy(
        &mut File::open(directory.join("tlc.log"))?,
        &mut io::stdout(),
    )?;
    Ok(status.success())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let jar = check_file(&cli.jar)?;
    let scratch = tempfile::tempdir()?;
    let work = scratch.path().canonicalize()?;
    let mut models = Vec::new();
    for entry in fs::read_dir(&cli.directory)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "tla") {
            models.push(path);
        }
    }
    ensure!(
        !models.is_empty(),
        "no TLC models found in {}",
        cli.directory.display()
    );
    models.sort_unstable();
    let ok = std::thread::scope(|scope| -> Result<bool> {
        let mut checks = Vec::new();
        for (index, model) in models.iter().enumerate() {
            let directory = work.join(index.to_string());
            fs::create_dir(&directory)?;
            let (cli, jar, scratch) = (&cli, &jar, directory.clone());
            checks.push((
                directory,
                scope.spawn(move || run_model(cli, jar, model, &scratch)),
            ));
        }
        let mut ok = true;
        for (directory, check) in checks {
            let status = check
                .join()
                .map_err(|_| anyhow::anyhow!("TLC worker panicked"))?;
            match report(status, &directory) {
                Ok(passed) => ok &= passed,
                Err(error) => {
                    eprintln!("{error:#}");
                    ok = false;
                }
            }
        }
        Ok(ok)
    })?;
    ensure!(ok, "one or more TLC checks failed");
    Ok(())
}
