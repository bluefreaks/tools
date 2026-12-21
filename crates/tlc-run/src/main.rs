use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(about = "Run TLC models or a generated trace in isolated directories")]
struct Cli {
    #[arg(long)]
    jar: PathBuf,
    #[arg(long = "jvm-arg", allow_hyphen_values = true)]
    jvm_args: Vec<OsString>,
    #[arg(long = "tlc-arg", allow_hyphen_values = true)]
    tlc_args: Vec<OsString>,
    #[command(subcommand)]
    mode: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Run each .tla with the configuration of the same name.
    Models {
        directory: PathBuf,
        #[arg(long)]
        exclude_suffix: Option<OsString>,
    },
    /// Run a generator, then check the model against its output.
    Trace {
        #[arg(long)]
        model: PathBuf,
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        trace_file: PathBuf,
        /// Command and arguments. The argument {trace} is the generated file's path.
        #[arg(last = true, num_args = 1.., required = true)]
        generator: Vec<OsString>,
    },
}

fn check_file(path: &Path) -> Result<PathBuf> {
    ensure!(path.is_file(), "file is missing: {}", path.display());
    path.canonicalize()
        .with_context(|| format!("resolve {}", path.display()))
}

fn run_model(
    jar: &Path,
    jvm_args: &[OsString],
    tlc_args: &[OsString],
    model: &Path,
    config: &Path,
    directory: &Path,
) -> Result<ExitStatus> {
    let model = check_file(model)?;
    let config = check_file(config)?;
    let log = File::create(directory.join("tlc.log"))?;
    Command::new("java")
        .args(jvm_args)
        .arg("-cp")
        .arg(jar)
        .arg("tlc2.TLC")
        .args(tlc_args)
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

fn run(cli: Cli) -> Result<()> {
    let jar = check_file(&cli.jar)?;
    let scratch = tempfile::tempdir()?;
    let work = scratch.path().canonicalize()?;
    let ok = match cli.mode {
        Mode::Models {
            directory,
            exclude_suffix,
        } => {
            let mut models = Vec::new();
            for entry in fs::read_dir(&directory)? {
                let path = entry?.path();
                if path.extension().is_some_and(|extension| extension == "tla")
                    && !exclude_suffix.as_ref().is_some_and(|suffix| {
                        path.file_stem().is_some_and(|name| {
                            name.as_encoded_bytes().ends_with(suffix.as_encoded_bytes())
                        })
                    })
                {
                    models.push(path);
                }
            }
            ensure!(
                !models.is_empty(),
                "no TLC models found in {}",
                directory.display()
            );
            models.sort_unstable();
            std::thread::scope(|scope| -> Result<bool> {
                let mut checks = Vec::new();
                let (jvm_args, tlc_args) = (&cli.jvm_args, &cli.tlc_args);
                for (index, model) in models.iter().enumerate() {
                    let directory = work.join(index.to_string());
                    fs::create_dir(&directory)?;
                    let task_dir = directory.clone();
                    let jar = &jar;
                    checks.push((
                        directory,
                        scope.spawn(move || {
                            run_model(
                                jar,
                                jvm_args,
                                tlc_args,
                                model,
                                &model.with_extension("cfg"),
                                &task_dir,
                            )
                        }),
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
            })?
        }
        Mode::Trace {
            model,
            config,
            trace_file,
            generator,
        } => {
            ensure!(
                trace_file
                    .file_name()
                    .is_some_and(|name| trace_file == Path::new(name)),
                "trace file must be a filename"
            );
            let trace = work.join(trace_file);
            let [program, args @ ..] = &generator[..] else {
                bail!("missing trace generator")
            };
            ensure!(
                args.iter().any(|arg| arg == "{trace}"),
                "trace generator requires a {{trace}} argument"
            );
            let status = Command::new(program)
                .args(args.iter().map(|arg| {
                    if arg == "{trace}" {
                        trace.as_os_str()
                    } else {
                        arg.as_os_str()
                    }
                }))
                .status()
                .context("run trace generator")?;
            ensure!(status.success(), "trace generator failed: {status}");
            check_file(&trace)?;
            report(
                run_model(&jar, &cli.jvm_args, &cli.tlc_args, &model, &config, &work),
                &work,
            )?
        }
    };
    ensure!(ok, "one or more TLC checks failed");
    Ok(())
}

fn main() -> Result<()> {
    run(Cli::parse())
}
