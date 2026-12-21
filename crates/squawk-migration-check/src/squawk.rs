use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use glob::Pattern;
use regex::Regex;
use serde::Deserialize;

pub(crate) const CONCURRENT_DDL: &str = "ban-concurrent-index-creation-in-transaction";
pub(crate) const SYNTAX: &str = "syntax-error";
pub(crate) const TRANSACTION_NESTING: &str = "transaction-nesting";

pub(crate) struct Squawk<'a> {
    executable: &'a Path,
    lint_config: String,
    runtime_config: String,
}

#[derive(Deserialize)]
pub(crate) struct Diagnostic {
    pub(crate) file: PathBuf,
    pub(crate) line: usize,
    pub(crate) message: String,
    pub(crate) rule_name: String,
}

#[derive(Deserialize)]
struct Ast {
    version: String,
    stmts: Vec<Statement>,
}

#[derive(Deserialize)]
struct Statement {
    #[serde(rename = "type")]
    statement_type: String,
}

impl<'a> Squawk<'a> {
    pub(crate) fn new(executable: &'a Path, config: &Path, scratch: &Path) -> Result<Self> {
        let input = fs::read_to_string(config)
            .with_context(|| format!("reading Squawk config {}", config.display()))?;
        let excluded_rules = Regex::new(r"(?m)^[ \t]*excluded_rules[ \t]*=[ \t]*\[")?;
        let config_start = excluded_rules
            .find(&input)
            .context("expected excluded_rules array in Squawk config")?;
        let (before, after) = input.split_at(config_start.end());
        let lint_config = scratch.join("lint.toml");
        fs::write(
            &lint_config,
            format!("{before}\n  \"{CONCURRENT_DDL}\",{after}"),
        )?;
        let runtime_config = scratch.join("runtime.toml");
        fs::write(&runtime_config, "")?;
        Ok(Self {
            executable,
            lint_config: lint_config
                .to_str()
                .context("Squawk config path is not UTF-8")?
                .to_owned(),
            runtime_config: runtime_config
                .to_str()
                .context("Squawk config path is not UTF-8")?
                .to_owned(),
        })
    }

    fn check(&self, args: &[&str]) -> Result<(bool, String)> {
        let output = Command::new(self.executable)
            .arg("check")
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .with_context(|| format!("running {}", self.executable.display()))?;
        let status = output.status;
        ensure!(
            matches!(status.code(), Some(0 | 1)),
            "Squawk exited with {status}"
        );
        Ok((
            status.success(),
            String::from_utf8(output.stdout).context("Squawk output is not UTF-8")?,
        ))
    }

    fn scratch_pattern(scratch: &Path, suffix: &str) -> Result<String> {
        let scratch = scratch.to_str().context("scratch path is not UTF-8")?;
        Ok(format!("{}/{suffix}", Pattern::escape(scratch)))
    }

    pub(crate) fn lint(&self, paths: Vec<String>, transactional: bool) -> Result<bool> {
        if paths.is_empty() {
            return Ok(true);
        }
        let mut args = vec![
            "--config",
            &self.lint_config,
            "--no-error-on-unmatched-pattern",
        ];
        if !transactional {
            args.push("--no-assume-in-transaction");
        }
        args.push("--");
        args.extend(paths.iter().map(String::as_str));
        let (ok, output) = self.check(&args)?;
        io::stdout().write_all(output.as_bytes())?;
        Ok(ok)
    }

    pub(crate) fn violations(
        &self,
        scratch: &Path,
        suffix: &str,
        transactional: bool,
    ) -> Result<Vec<Diagnostic>> {
        let assumption = if transactional {
            "--assume-in-transaction"
        } else {
            "--no-assume-in-transaction"
        };
        let pattern = Self::scratch_pattern(scratch, suffix)?;
        let (_, output) = self.check(&[
            "--config",
            &self.runtime_config,
            assumption,
            "--reporter",
            "json",
            "--",
            &pattern,
        ])?;
        serde_json::from_str(&output).context("expected a JSON array of Squawk diagnostics")
    }

    pub(crate) fn statement_counts(&self, scratch: &Path) -> Result<Vec<usize>> {
        let pattern = Self::scratch_pattern(scratch, "chunk-count-*.sql")?;
        let (ok, output) = self.check(&[
            "--config",
            &self.runtime_config,
            "--debug",
            "ast",
            "--",
            &pattern,
        ])?;
        ensure!(ok, "Squawk failed to produce a JSON AST");
        serde_json::Deserializer::from_str(&output)
            .into_iter::<Ast>()
            .map(|document| {
                let ast = document.context("unexpected Squawk JSON AST")?;
                if ast.version != "0.1" {
                    bail!("unsupported Squawk JSON AST version {}", ast.version);
                }
                Ok(ast
                    .stmts
                    .into_iter()
                    .filter(|stmt| stmt.statement_type != "EMPTY_STMT")
                    .count())
            })
            .collect()
    }
}
