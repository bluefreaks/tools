use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use serde::Deserialize;

#[derive(Clone, Copy, ValueEnum)]
enum Input {
    Args,
    NulStdin,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Toml,
    Yaml,
}

#[derive(Parser)]
#[command(about = "Run a checker or formatter over selected tracked files")]
struct Cli {
    /// Git pathspecs. The caller owns the input scope.
    #[arg(long, conflicts_with = "paths")]
    pathspec: Vec<OsString>,
    /// Within this directory, accept only .sh files or files with a shell shebang.
    #[arg(long)]
    shell_under: Option<PathBuf>,
    /// Ignore paths that traverse a symlink, including symlink files.
    #[arg(long)]
    exclude_symlinks: bool,
    /// Fail before running if this file is unavailable.
    #[arg(long)]
    require_file: Option<PathBuf>,
    /// Skip when the target executable is unavailable.
    #[arg(long)]
    optional: bool,
    /// Use NUL-delimited paths or batches of path arguments.
    #[arg(long, value_enum, default_value = "args")]
    input: Input,
    #[arg(long)]
    strip_prefix: Option<PathBuf>,
    #[arg(long)]
    argument_prefix: Option<OsString>,
    #[arg(long, required_unless_present = "check")]
    run: Option<OsString>,
    #[arg(long = "arg", allow_hyphen_values = true)]
    args: Vec<OsString>,
    /// Validate configuration documents.
    #[arg(long, value_enum, conflicts_with = "run")]
    check: Option<Format>,
    /// Explicit paths, for example from a staged-file hook.
    #[arg(last = true)]
    paths: Vec<PathBuf>,
}

fn tracked_paths(pathspec: &[OsString]) -> Result<Vec<PathBuf>> {
    let result = Command::new("git")
        .args(["ls-files", "-z", "--deduplicate", "--"])
        .args(pathspec)
        .output()
        .context("start git ls-files")?;
    ensure!(
        result.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(result
        .stdout
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| PathBuf::from(OsString::from_vec(field.to_vec())))
        .collect())
}

fn selected_file(path: &Path, cli: &Cli) -> Result<bool> {
    let is_file = match fs::metadata(path) {
        Ok(metadata) => metadata.is_file(),
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(err) => return Err(err).with_context(|| format!("read {}", path.display())),
    };
    if !is_file || (cli.exclude_symlinks && contains_symlink(path)?) {
        return Ok(false);
    }
    if let Some(directory) = &cli.shell_under
        && path.starts_with(directory)
        && path.extension().is_none_or(|extension| extension != "sh")
    {
        let mut header = Vec::new();
        BufReader::new(File::open(path)?).read_until(b'\n', &mut header)?;
        return Ok(header.starts_with(b"#!") && header.windows(2).any(|pair| pair == b"sh"));
    }
    Ok(true)
}

fn contains_symlink(path: &Path) -> Result<bool> {
    for component in path
        .ancestors()
        .take_while(|component| !component.as_os_str().is_empty())
    {
        if fs::symlink_metadata(component)?.file_type().is_symlink() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn process(cli: &Cli) -> Result<Vec<PathBuf>> {
    let selected = if cli.paths.is_empty() {
        tracked_paths(&cli.pathspec)?
    } else {
        cli.paths.clone()
    };
    let mut files = Vec::new();
    for path in selected {
        if selected_file(&path, cli)? {
            files.push(path);
        }
    }
    if !files.is_empty()
        && let Some(require_file) = &cli.require_file
    {
        ensure!(
            require_file.is_file(),
            "required file is missing: {}",
            require_file.display()
        );
    }
    Ok(files)
}

fn file_arg(path: &Path, cli: &Cli) -> Result<OsString> {
    let path = match &cli.strip_prefix {
        Some(prefix) => path
            .strip_prefix(prefix)
            .with_context(|| format!("{} is outside {}", path.display(), prefix.display()))?,
        None => path,
    };
    let mut argument = cli.argument_prefix.clone().unwrap_or_default();
    argument.push(path);
    Ok(argument)
}

fn run_command(cli: &Cli) -> Result<Command> {
    let mut command = Command::new(cli.run.as_ref().context("missing executable")?);
    command.args(&cli.args);
    Ok(command)
}

fn succeeded(result: io::Result<ExitStatus>, cli: &Cli) -> Result<bool> {
    match result {
        Ok(status) => Ok(status.success()),
        Err(err) if cli.optional && err.kind() == ErrorKind::NotFound => Ok(true),
        Err(err) => Err(err).context("start checker or formatter"),
    }
}

fn path_batches(cli: &Cli, files: &[PathBuf]) -> Result<bool> {
    const BATCH_BYTES: usize = 64 * 1024;
    let mut arguments = Vec::new();
    let mut size = 0;
    let mut ok = true;
    for path in files {
        let argument = file_arg(path, cli)?;
        if !arguments.is_empty() && size + argument.len() + 1 > BATCH_BYTES {
            ok &= succeeded(run_command(cli)?.args(&arguments).status(), cli)?;
            arguments.clear();
            size = 0;
        }
        size += argument.len() + 1;
        arguments.push(argument);
    }
    if !arguments.is_empty() {
        ok &= succeeded(run_command(cli)?.args(&arguments).status(), cli)?;
    }
    Ok(ok)
}

fn nul_stdin(cli: &Cli, files: &[PathBuf]) -> Result<ExitStatus> {
    let arguments = files
        .iter()
        .map(|path| file_arg(path, cli))
        .collect::<Result<Vec<_>>>()?;
    let mut child = match run_command(cli)?.stdin(Stdio::piped()).spawn() {
        Ok(child) => child,
        Err(err) if cli.optional && err.kind() == ErrorKind::NotFound => {
            return Ok(ExitStatus::default());
        }
        Err(err) => return Err(err).context("start checker or formatter"),
    };
    let mut input = child.stdin.take().context("open checker stdin")?;
    let written = arguments.iter().try_for_each(|argument| -> io::Result<()> {
        input.write_all(argument.as_bytes())?;
        input.write_all(&[0])
    });
    drop(input);
    let status = child.wait()?;
    if status.success() {
        written.context("send paths to checker")?;
    }
    Ok(status)
}

fn check_syntax(format: Format, files: &[PathBuf]) -> Result<bool> {
    let mut ok = true;
    for path in files {
        let source =
            fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let parsed = match format {
            Format::Toml => source
                .parse::<toml::Table>()
                .map(drop)
                .map_err(anyhow::Error::from),
            Format::Yaml => yaml_serde::Deserializer::from_str(&source)
                .try_for_each(|document| yaml_serde::Value::deserialize(document).map(drop))
                .map_err(anyhow::Error::from),
        };
        if let Err(error) = parsed {
            eprintln!("{}: {error}", path.display());
            ok = false;
        }
    }
    Ok(ok)
}

fn run(cli: Cli) -> Result<ExitStatus> {
    let files = process(&cli)?;
    if files.is_empty() {
        return Ok(ExitStatus::default());
    }
    let ok = if let Some(format) = cli.check {
        check_syntax(format, &files)?
    } else {
        match cli.input {
            Input::Args => path_batches(&cli, &files)?,
            Input::NulStdin => return nul_stdin(&cli, &files),
        }
    };
    ensure!(ok, "one or more selected files failed verification");
    Ok(ExitStatus::default())
}

fn main() -> Result<()> {
    let status = run(Cli::parse())?;
    std::process::exit(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
    );
}
