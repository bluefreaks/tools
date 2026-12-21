use crate::client::{Configuration, GENERATED, valid_file};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Write},
    path::Path,
};

pub(crate) fn write_files(
    output: &Path,
    config: &Configuration,
    files: &BTreeMap<String, String>,
) -> Result<()> {
    let mut directories = BTreeSet::from([
        output.join(&config.client_directory),
        output.join(&config.model_directory),
    ]);
    for file in files.keys() {
        ensure!(valid_file(file), "unexpected generated path {file}");
        directories.extend(
            Path::new(file)
                .ancestors()
                .skip(1)
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| output.join(dir)),
        );
    }
    directories.insert(output.to_path_buf());
    for directory in &directories {
        validate_destination(directory, true)?;
    }
    for file in files.keys() {
        validate_destination(&output.join(file), false)?;
    }
    for (file, contents) in files {
        let path = output.join(file);
        let directory = path.parent().context("generated file has no parent")?;
        fs::create_dir_all(directory)?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        temp.write_all(contents.as_bytes())?;
        temp.persist(&path)
            .with_context(|| format!("write {}", path.display()))?;
    }
    for directory in [&config.client_directory, &config.model_directory] {
        let directory = output.join(directory);
        if directory.is_dir() {
            prune(output, &directory, files)?;
        }
    }
    Ok(())
}

fn validate_destination(path: &Path, directory: bool) -> Result<()> {
    match path.symlink_metadata() {
        Ok(metadata) => ensure!(
            if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            },
            "invalid output path {}",
            path.display()
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    }
    Ok(())
}

fn prune(output: &Path, directory: &Path, files: &BTreeMap<String, String>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            prune(output, &path, files)?;
        } else if file_type.is_file()
            && path.extension().is_some_and(|ext| ext == "dart")
            && !files.contains_key(path.strip_prefix(output)?.to_string_lossy().as_ref())
        {
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("read {}", path.display()));
                }
            };
            let mut header = String::new();
            BufReader::new(file).read_line(&mut header)?;
            if header.trim_end() == GENERATED {
                match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| format!("remove {}", path.display()));
                    }
                }
            }
        }
    }
    Ok(())
}
