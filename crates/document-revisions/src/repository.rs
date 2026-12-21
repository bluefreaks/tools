use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;

pub fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

pub fn git(arguments: &[&str], input: Option<&str>) -> Result<String> {
    let mut process = Command::new("git")
        .args(arguments)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting Git")?;
    if let Some(input) = input {
        process
            .stdin
            .take()
            .context("opening Git stdin")?
            .write_all(input.as_bytes())?;
    }
    let output = process.wait_with_output()?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        arguments[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}

pub fn tree(base: &str) -> Result<String> {
    Ok(git(
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{base}^{{tree}}"),
        ],
        None,
    )?
    .trim()
    .to_owned())
}

pub fn at(tree: &str, path: &Path) -> Result<Option<String>> {
    let path = path.to_str().context("non-UTF-8 repository path")?;
    if git(&["--literal-pathspecs", "ls-tree", tree, "--", path], None)?.is_empty() {
        return Ok(None);
    }
    Ok(Some(git(&["show", &format!("{tree}:{path}")], None)?))
}

pub fn restored(base: &str, path: &Path, text: &str) -> Result<bool> {
    let path = path.to_str().context("non-UTF-8 repository path")?;
    let blob = git(&["hash-object", "--stdin"], Some(text))?;
    Ok(git(
        &[
            "--literal-pathspecs",
            "log",
            "--format=",
            "--raw",
            "--no-abbrev",
            base,
            "--",
            path,
        ],
        None,
    )?
    .lines()
    .any(|line| line.starts_with(':') && line.split_ascii_whitespace().nth(3) == Some(blob.trim())))
}

pub fn field(self_path: &Path, text: &str, key: &str) -> Result<Range<usize>> {
    let Some(rest) = text.strip_prefix("---\n") else {
        bail!("{}: expected Markdown frontmatter", self_path.display());
    };
    let Some((frontmatter, _)) = rest.split_once("\n---\n") else {
        bail!("{}: unterminated Markdown frontmatter", self_path.display());
    };
    let prefix = format!("{key}: \"");
    let mut start = 4;
    let mut value = None;
    for line in frontmatter.split('\n') {
        if let Some(inner) = line.strip_prefix(&prefix).and_then(|v| v.strip_suffix('"')) {
            ensure!(
                !inner.is_empty() && !inner.contains('"') && value.is_none(),
                "{}: invalid or duplicate {key}",
                self_path.display()
            );
            value = Some(start + prefix.len()..start + prefix.len() + inner.len());
        }
        start += line.len() + 1;
    }
    value.with_context(|| {
        format!(
            "{}: frontmatter needs {key}: \"<value>\"",
            self_path.display()
        )
    })
}

pub fn archive(path: &Path, version: &str) -> Result<PathBuf> {
    let name = path
        .file_stem()
        .and_then(|v| v.to_str())
        .context("invalid document filename")?;
    Ok(path.with_file_name(format!("{name}-{version}.md")))
}

pub fn lock(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let file = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

pub fn publish(writes: Vec<(PathBuf, String)>) -> Result<()> {
    let mut staged = Vec::new();
    for (path, text) in writes {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = NamedTempFile::new_in(parent)?;
        match fs::metadata(&path) {
            Ok(m) => temp.as_file().set_permissions(m.permissions())?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        temp.write_all(text.as_bytes())?;
        staged.push((path, temp));
    }
    for (path, temp) in staged {
        temp.persist(&path)
            .with_context(|| format!("publishing {}", path.display()))?;
    }
    Ok(())
}
