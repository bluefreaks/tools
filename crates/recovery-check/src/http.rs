use std::{
    io::Write,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tempfile::NamedTempFile;

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
    timeout_seconds: u32,
) -> Result<Response> {
    let request_body = body
        .map(|body| -> Result<NamedTempFile> {
            let file = NamedTempFile::new()?;
            serde_json::to_writer(file.as_file(), body)?;
            Ok(file)
        })
        .transpose()?;
    let mut command = Command::new("curl");
    command.args([
        "--disable",
        "--config",
        "-",
        "--silent",
        "--show-error",
        "--max-time",
        &timeout_seconds.to_string(),
        "--request",
        method,
        "--write-out",
        "\n%{http_code}",
    ]);
    if let Some(file) = request_body.as_ref() {
        command
            .arg("--data-binary")
            .arg(format!("@{}", file.path().display()));
    }
    let mut config = String::new();
    for (name, value) in headers {
        ensure!(
            value
                .bytes()
                .all(|byte| byte.is_ascii_graphic() || byte == b' '),
            "invalid {name} header"
        );
        let value = value.replace('\\', "\\\\").replace('"', "\\\"");
        config.push_str(&format!("header = \"{name}: {value}\"\n"));
    }
    let mut child = command
        .arg("--")
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("start curl")?;
    let input_result = child
        .stdin
        .take()
        .context("open curl config input")?
        .write_all(config.as_bytes());
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "{method} {url}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    input_result.context("write curl config")?;
    let split = output
        .stdout
        .iter()
        .rposition(|byte| *byte == b'\n')
        .context("missing HTTP status")?;
    let status = std::str::from_utf8(&output.stdout[split + 1..])?
        .parse()
        .context("invalid HTTP status")?;
    Ok(Response {
        status,
        body: output.stdout[..split].to_vec(),
    })
}
