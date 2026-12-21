use std::{
    env,
    io::{Read, Write},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};
use wait_timeout::ChildExt;

#[derive(Deserialize)]
pub(crate) struct Settings {
    service: String,
    base: String,
    headers: Vec<(String, String)>,
    auth_env: String,
    auth_command: Vec<String>,
    timeout_seconds: u64,
    pub(crate) token_parameter: String,
}

pub(crate) struct Transport<'a> {
    settings: &'a Settings,
    base: String,
    headers: String,
}

impl<'a> Transport<'a> {
    pub(crate) fn new(
        settings: &'a Settings,
        variables: &Map<String, Value>,
        token: Option<&str>,
    ) -> Result<Self> {
        let base = expand(&settings.base, variables);
        let access_token = if let Some(token) = token {
            token.to_owned()
        } else if let Some(token) = env::var_os(&settings.auth_env) {
            token
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid credential encoding"))?
        } else {
            authenticate(settings)?
        };
        let headers = settings
            .headers
            .iter()
            .map(|(name, value)| {
                let value = expand(value, variables).replace("{token}", &access_token);
                ensure!(
                    !name.contains(['\r', '\n', ':']) && !value.contains(['\r', '\n']),
                    "invalid request header"
                );
                Ok(format!("{name}: {value}\n"))
            })
            .collect::<Result<String>>()?;
        Ok(Self {
            settings,
            base,
            headers,
        })
    }

    pub(crate) fn get(&self, endpoint: &str, parameters: &[(String, String)]) -> Result<Value> {
        let url = format!("{}{}", self.base, endpoint);
        let path = url.splitn(4, '/').nth(3).unwrap_or("");
        let mut command = Command::new("curl");
        command
            .args([
                "-q",
                "--silent",
                "--show-error",
                "--globoff",
                "--get",
                "--proto",
                "=https",
                "--max-time",
            ])
            .arg(self.settings.timeout_seconds.to_string())
            .args([
                "--write-out",
                "\n%{http_code}",
                "--header",
                "@-",
                "--url",
                &url,
            ])
            .env_remove(&self.settings.auth_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in parameters {
            ensure!(!key.contains(['@', '=']), "invalid query parameter name");
            command.args(["--data-urlencode", &format!("{key}={value}")]);
        }
        let mut child = command.spawn().context("could not start curl")?;
        let written = child
            .stdin
            .take()
            .context("could not open curl input")?
            .write_all(self.headers.as_bytes());
        let response = child.wait_with_output().context("wait for curl")?;
        if response.status.code() == Some(28) {
            bail!("The operation was aborted due to timeout");
        }
        ensure!(
            response.status.success(),
            "{} GET /{path} failed (curl {})",
            self.settings.service,
            response.status
        );
        written.context("send request headers")?;
        let split = response
            .stdout
            .iter()
            .rposition(|byte| *byte == b'\n')
            .context("missing HTTP status")?;
        let (body, status) = response.stdout.split_at(split);
        let status = std::str::from_utf8(&status[1..])?
            .parse::<u16>()
            .context("invalid HTTP status")?;
        ensure!(
            (200..300).contains(&status),
            "{} GET /{path} failed (HTTP {status})",
            self.settings.service
        );
        serde_json::from_slice(body).context("invalid response JSON")
    }
}

fn expand(template: &str, variables: &Map<String, Value>) -> String {
    let mut result = template.to_owned();
    for (key, value) in variables {
        if let Some(value) = value.as_str() {
            result = result.replace(&format!("{{{key}}}"), value);
        }
    }
    result
}

fn authenticate(settings: &Settings) -> Result<String> {
    let (program, args) = settings
        .auth_command
        .split_first()
        .context("no credential command configured")?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("spawnSync {program} ENOENT"))?;
    let Some(status) = child.wait_timeout(Duration::from_secs(settings.timeout_seconds))? else {
        child.kill()?;
        child.wait()?;
        bail!("spawnSync {program} ETIMEDOUT");
    };
    ensure!(
        status.success(),
        "Command failed: {}",
        settings.auth_command.join(" ")
    );
    let mut output = String::new();
    child
        .stdout
        .take()
        .context("no credential output")?
        .read_to_string(&mut output)?;
    Ok(output.trim().to_owned())
}
