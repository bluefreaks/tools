use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use globset::GlobBuilder;
use serde::Deserialize;
use walkdir::WalkDir;

#[derive(Deserialize)]
struct Pubspec {
    name: String,
    workspace: Option<Vec<String>>,
    dependencies: Option<BTreeMap<String, serde::de::IgnoredAny>>,
    dev_dependencies: Option<BTreeMap<String, serde::de::IgnoredAny>>,
}

pub struct Package {
    pub dir: PathBuf,
    runtime: Vec<String>,
    development: Vec<String>,
}

#[derive(Default)]
pub struct Workspace {
    pub packages: BTreeMap<String, Package>,
    visited: BTreeSet<PathBuf>,
}

impl Workspace {
    pub fn load(root: &Path) -> Result<Self> {
        let mut graph = Self::default();
        graph.visit(root, Path::new(""))?;
        Ok(graph)
    }

    fn visit(&mut self, root: &Path, dir: &Path) -> Result<()> {
        if !self.visited.insert(dir.to_owned()) {
            return Ok(());
        }
        let path = root.join(dir).join("pubspec.yaml");
        let file = fs::File::open(&path).with_context(|| format!("read {}", path.display()))?;
        let pubspec: Pubspec =
            yaml_serde::from_reader(file).with_context(|| format!("parse {}", path.display()))?;
        ensure!(
            !pubspec.name.trim().is_empty(),
            "{}: empty name",
            path.display()
        );
        if self.packages.contains_key(&pubspec.name) {
            bail!(
                "{}: duplicate package name {}",
                path.display(),
                pubspec.name
            );
        }
        self.packages.insert(
            pubspec.name,
            Package {
                dir: dir.to_owned(),
                runtime: pubspec
                    .dependencies
                    .unwrap_or_default()
                    .into_keys()
                    .collect(),
                development: pubspec
                    .dev_dependencies
                    .unwrap_or_default()
                    .into_keys()
                    .collect(),
            },
        );
        match pubspec.workspace {
            Some(entries) => {
                for entry in entries {
                    for member in expand(root, dir, &entry)
                        .with_context(|| format!("{}: workspace entry {entry:?}", path.display()))?
                    {
                        self.visit(root, &member)?;
                    }
                }
            }
            None if dir.as_os_str().is_empty() => {
                bail!("{}: missing workspace list", path.display())
            }
            None => {}
        }
        Ok(())
    }

    pub fn affected(&self, files: &[PathBuf]) -> HashSet<&str> {
        let mut runtime_dirty = HashSet::new();
        let mut test_dirty = HashSet::new();
        let mut runtime_consumers = BTreeMap::<&str, Vec<&str>>::new();
        let mut development_consumers = BTreeMap::<&str, Vec<&str>>::new();
        for (name, package) in &self.packages {
            if package.dir.as_os_str().is_empty() {
                continue;
            }
            for dep in &package.runtime {
                runtime_consumers.entry(dep).or_default().push(name);
            }
            for dep in &package.development {
                development_consumers.entry(dep).or_default().push(name);
            }
        }
        for file in files {
            let owner = self
                .packages
                .iter()
                .filter(|(_, pkg)| !pkg.dir.as_os_str().is_empty() && file.starts_with(&pkg.dir))
                .max_by_key(|(_, pkg)| pkg.dir.components().count());
            if let Some((name, pkg)) = owner {
                if file.starts_with(pkg.dir.join("test")) && file != &pkg.dir.join("test") {
                    test_dirty.insert(name.as_str());
                } else {
                    runtime_dirty.insert(name.as_str());
                }
            }
        }
        let mut queue = VecDeque::from_iter(runtime_dirty.iter().copied());
        while let Some(name) = queue.pop_front() {
            for &consumer in runtime_consumers.get(name).into_iter().flatten() {
                if runtime_dirty.insert(consumer) {
                    queue.push_back(consumer);
                }
            }
        }
        for name in &runtime_dirty {
            test_dirty.extend(
                development_consumers
                    .get(name)
                    .into_iter()
                    .flatten()
                    .copied(),
            );
        }
        test_dirty.extend(runtime_dirty);
        test_dirty
    }

    pub fn depends_on(&self, package: &Package, targets: &[&str]) -> bool {
        let mut queue: VecDeque<&str> = package
            .runtime
            .iter()
            .chain(&package.development)
            .map(String::as_str)
            .collect();
        let mut visited = HashSet::new();
        while let Some(dep) = queue.pop_front() {
            if targets.contains(&dep) {
                return true;
            }
            if visited.insert(dep)
                && let Some(package) = self.packages.get(dep)
            {
                queue.extend(package.runtime.iter().map(String::as_str));
            }
        }
        false
    }
}

pub fn relative_path(path: &Path) -> Result<PathBuf> {
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            _ => bail!("invalid relative path {}", path.display()),
        }
    }
    Ok(relative)
}

fn expand(root: &Path, dir: &Path, entry: &str) -> Result<Vec<PathBuf>> {
    let relative = relative_path(Path::new(entry))?;
    ensure!(!relative.as_os_str().is_empty(), "empty package path");
    if !entry.contains(['*', '?', '[', '{']) {
        return Ok(vec![dir.join(relative)]);
    }
    let relative = relative.to_str().context("workspace path is not UTF-8")?;
    let matcher = GlobBuilder::new(relative)
        .literal_separator(true)
        .build()?
        .compile_matcher();
    let prefix: PathBuf = relative
        .split('/')
        .take_while(|part| !part.contains(['*', '?', '[', '{']))
        .collect();
    let base = root.join(dir);
    let start = base.join(&prefix);
    if !start.try_exists()? {
        return Ok(vec![]);
    }
    let depth = if relative.contains("**") || relative.contains('{') {
        usize::MAX
    } else {
        relative.split('/').count() - prefix.components().count()
    };
    let mut matches = Vec::new();
    for found in WalkDir::new(&start).max_depth(depth) {
        let found = found?;
        if found.file_type().is_dir() {
            let candidate = found.path().strip_prefix(&base)?;
            if matcher.is_match(candidate) && found.path().join("pubspec.yaml").try_exists()? {
                matches.push(dir.join(candidate));
            }
        }
    }
    matches.sort();
    Ok(matches)
}
