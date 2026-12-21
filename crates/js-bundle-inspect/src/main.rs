use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use flate2::{Compression, write::GzEncoder};
use oxc_allocator::Allocator;
use oxc_ast::ast::{ImportExpression, Statement};
use oxc_ast_visit::Visit;
use oxc_parser::Parser as JsParser;
use oxc_span::SourceType;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

#[derive(Parser)]
#[command(about = "Inspect JavaScript bundle sources, evaluation order, and size")]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect emitted JavaScript and source maps under a directory.
    Analyze {
        #[arg(long)]
        directory: PathBuf,
        /// JavaScript entry file relative to the bundle directory.
        #[arg(long)]
        entry: PathBuf,
    },
    /// Reject any dynamic import in a source file or directory of JavaScript chunks.
    CheckStatic { path: PathBuf },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceMap {
    version: u32,
    #[serde(default)]
    source_root: String,
    sources: Vec<Option<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Analysis {
    startup_order: Vec<PathBuf>,
    raw: usize,
    gzip: usize,
    sources: BTreeMap<PathBuf, Vec<PathBuf>>,
}

fn main() -> Result<()> {
    match Args::parse().command {
        Command::Analyze { directory, entry } => {
            let result = analyze(&directory, &entry)?;
            let mut stdout = io::stdout().lock();
            serde_json::to_writer(&mut stdout, &result)?;
            writeln!(stdout)?;
        }
        Command::CheckStatic { path } => check_static(&path)?,
    }
    Ok(())
}

fn javascript_files(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in WalkDir::new(directory).sort_by_file_name() {
        let entry = entry.with_context(|| format!("Reading {}", directory.display()))?;
        if !entry.file_type().is_dir() && entry.path().extension().is_some_and(|ext| ext == "js") {
            paths.push(entry.into_path());
        }
    }
    Ok(paths)
}

fn analyze(directory: &Path, entry: &Path) -> Result<Analysis> {
    let directory = normalize(&std::path::absolute(directory)?);
    ensure!(
        directory.is_dir(),
        "Not a directory: {}",
        directory.display()
    );
    let mut code = BTreeMap::new();
    let mut sources = BTreeMap::new();
    for path in javascript_files(&directory)? {
        let content =
            fs::read_to_string(&path).with_context(|| format!("Reading {}", path.display()))?;
        sources.insert(path.clone(), chunk_sources(&path, &content)?);
        code.insert(path, content);
    }
    let entry = normalize(&directory.join(entry));
    ensure!(
        code.contains_key(&entry),
        "Missing JavaScript entry: {}",
        entry.display()
    );
    let startup_order = evaluation_order(entry, &code)?;
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    let mut raw = 0;
    for chunk in &startup_order {
        let content = code.get(chunk).context("Missing startup chunk")?;
        gzip.write_all(content.as_bytes())?;
        raw += content.len();
    }
    Ok(Analysis {
        startup_order,
        raw,
        gzip: gzip.finish()?.len(),
        sources,
    })
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    normalized
}

fn chunk_sources(chunk: &Path, content: &str) -> Result<Vec<PathBuf>> {
    let Some(map_name) = content.lines().find_map(|line| {
        line.strip_prefix("//# sourceMappingURL=")
            .filter(|name| !name.is_empty())
    }) else {
        return Ok(Vec::new());
    };
    let map_path = normalize(&chunk.with_file_name(map_name));
    let source_map = fs::read(&map_path)
        .with_context(|| format!("Reading source map {}", map_path.display()))?;
    let map: SourceMap = serde_json::from_slice(&source_map)
        .with_context(|| format!("Reading source map {}", map_path.display()))?;
    ensure!(
        map.version == 3,
        "Unsupported source map version: {}",
        map_path.display()
    );
    let directory = map_path.parent().context("Missing source map directory")?;
    let root = directory.join(map.source_root);
    Ok(map
        .sources
        .into_iter()
        .flatten()
        .map(|src| normalize(&root.join(src)))
        .collect())
}

fn parse<'a>(
    path: &Path,
    input: &'a str,
    allocator: &'a Allocator,
) -> Result<oxc_ast::ast::Program<'a>> {
    let source_type = SourceType::from_path(path)
        .with_context(|| format!("Unknown source type: {}", path.display()))?;
    let result = JsParser::new(allocator, input, source_type).parse();
    if !result.diagnostics.is_empty() {
        let errors = result
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        anyhow::bail!("{}: {}", path.display(), errors.join("\n"));
    }
    Ok(result.program)
}

fn evaluation_order(entry: PathBuf, code: &BTreeMap<PathBuf, String>) -> Result<Vec<PathBuf>> {
    let mut order = Vec::new();
    let mut seen = BTreeSet::new();
    let mut pending = vec![(entry, false)];
    while let Some((chunk, evaluated)) = pending.pop() {
        if evaluated {
            order.push(chunk);
            continue;
        }
        let Some(input) = code.get(&chunk) else {
            continue;
        };
        if !seen.insert(chunk.clone()) {
            continue;
        }
        let allocator = Allocator::default();
        let program = parse(&chunk, input, &allocator)?;
        pending.push((chunk.clone(), true));
        for statement in program.body.iter().rev() {
            let source = match statement {
                Statement::ImportDeclaration(node) => Some(&node.source),
                Statement::ExportAllDeclaration(node) => Some(&node.source),
                Statement::ExportFromDeclaration(node) => Some(&node.source),
                _ => None,
            };
            if let Some(specifier) = source
                .and_then(|source| source.value.as_str())
                .filter(|source| source.starts_with('.'))
            {
                pending.push((normalize(&chunk.with_file_name(specifier)), false));
            }
        }
    }
    Ok(order)
}

#[derive(Default)]
struct DynamicImports(bool);

impl<'a> Visit<'a> for DynamicImports {
    fn visit_import_expression(&mut self, _: &ImportExpression<'a>) {
        self.0 = true;
    }
}

fn check_static(path: &Path) -> Result<()> {
    let files = if path.is_dir() {
        javascript_files(path)?
    } else {
        vec![path.to_owned()]
    };
    let mut violations = Vec::new();
    for file in files {
        let input =
            fs::read_to_string(&file).with_context(|| format!("Reading {}", file.display()))?;
        let allocator = Allocator::default();
        let program = parse(&file, &input, &allocator)?;
        let mut imports = DynamicImports::default();
        imports.visit_program(&program);
        if imports.0 {
            violations.push(format!(
                "{}: dynamic import() found in eager-import target.",
                file.display()
            ));
        }
    }
    ensure!(violations.is_empty(), "{}", violations.join("\n"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_static_reexports_and_terminates_cycles() -> Result<()> {
        let entry = PathBuf::from("/out/index.js");
        let shared = PathBuf::from("/out/shared.js");
        let lazy = PathBuf::from("/out/lazy.js");
        let code = BTreeMap::from([
            (
                entry.clone(),
                "export { value } from './shared.js'; const lazy = () => import('./lazy.js');"
                    .into(),
            ),
            (
                shared.clone(),
                "import './index.js'; export const value = 1;".into(),
            ),
            (lazy, "export default 2;".into()),
        ]);
        assert_eq!(evaluation_order(entry.clone(), &code)?, [shared, entry]);
        Ok(())
    }
}
