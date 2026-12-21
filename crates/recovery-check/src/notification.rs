use std::{thread, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{config::Notifications, http, parity::Report};

#[derive(Deserialize)]
struct Issue {
    number: u64,
    body: Option<String>,
    created_at: DateTime<Utc>,
    labels: Vec<Label>,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

pub struct GitHub<'a> {
    token: &'a str,
    repo: &'a str,
    api_version: &'a str,
}

impl<'a> GitHub<'a> {
    pub fn new(token: &'a str, repo: &'a str, api_version: &'a str) -> Result<Self> {
        let valid_part = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        };
        ensure!(
            repo.split_once('/')
                .is_some_and(|(owner, name)| valid_part(owner) && valid_part(name)),
            "expected GitHub owner/repository"
        );
        Ok(Self {
            token,
            repo,
            api_version,
        })
    }

    fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value)> {
        let path = format!("https://api.github.com/repos/{}/{}", self.repo, path);
        for delay in [Some(1), Some(2), Some(4), None] {
            let response = http::request(
                method,
                &path,
                &[
                    ("Authorization", &format!("Bearer {}", self.token)),
                    ("User-Agent", "recovery-check"),
                    ("Accept", "application/vnd.github+json"),
                    ("Content-Type", "application/json"),
                    ("X-GitHub-Api-Version", self.api_version),
                ],
                body,
                60,
            )?;
            let code = response.status;
            match code {
                200..=299 => {
                    let body = serde_json::from_slice(&response.body)
                        .with_context(|| format!("read GitHub response from {path}"))?;
                    return Ok((code, body));
                }
                404 => return Ok((404, Value::Null)),
                429 | 500 | 502 | 503 if delay.is_some() => {
                    thread::sleep(Duration::from_secs(delay.unwrap_or_default()));
                }
                _ => return Err(anyhow::anyhow!("{method} {path}: HTTP {code}")),
            }
        }
        unreachable!()
    }

    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let (code, body) = self.api(method, path, body)?;
        ensure!((200..300).contains(&code), "{method} {path}: HTTP {code}");
        Ok(body)
    }

    pub fn branch_sha(&self, branch: &str) -> Result<String> {
        let path = format!("git/ref/heads/{}", uri_component(branch));
        let response = self.request("GET", &path, None)?;
        let sha = response["object"]["sha"]
            .as_str()
            .context("missing branch SHA")?;
        ensure!(
            sha.len() == 40
                && sha
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "invalid branch SHA"
        );
        Ok(sha.to_owned())
    }

    fn find(&self, notice: &Notifications) -> Result<Option<Issue>> {
        let mut page = 1;
        let label = uri_component(&notice.label);
        loop {
            let path = format!("issues?state=open&labels={label}&per_page=100&page={page}");
            let issues: Vec<Issue> = serde_json::from_value(self.request("GET", &path, None)?)?;
            let last_page = issues.len() < 100;
            if let Some(issue) = issues.into_iter().find(|issue| {
                issue
                    .body
                    .as_deref()
                    .is_some_and(|body| body.contains(&notice.marker))
            }) {
                return Ok(Some(issue));
            }
            if last_page {
                return Ok(None);
            }
            page += 1;
        }
    }

    pub fn sync(&self, notice: &Notifications, report: &Report) -> Result<bool> {
        let existing = self.find(notice)?;
        if report.pending.is_empty() {
            if let Some(issue) = existing.filter(|_| report.drift.is_empty()) {
                self.request(
                    "POST",
                    &format!("issues/{}/comments", issue.number),
                    Some(&json!({"body": notice.converged})),
                )?;
                self.request(
                    "PATCH",
                    &format!("issues/{}", issue.number),
                    Some(&json!({"state": "closed"})),
                )?;
            }
            return Ok(false);
        }
        if self
            .api(
                "GET",
                &format!("labels/{}", uri_component(&notice.label)),
                None,
            )?
            .0
            == 404
        {
            let result = self.request(
                "POST",
                "labels",
                Some(&json!({
                    "name": notice.label,
                    "color": "d93f0b",
                    "description": "Pending recovery rollout",
                })),
            );
            if let Err(error) = result
                && self
                    .api(
                        "GET",
                        &format!("labels/{}", uri_component(&notice.label)),
                        None,
                    )?
                    .0
                    != 200
            {
                return Err(error);
            }
        }

        let differences = report
            .pending
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n");
        let steps = guidance(notice, report).join("\n");
        let body = format!(
            "{}\n{}\n\n### 差分\n{differences}\n\n### 反映手順\n{steps}\n\n{}",
            notice.marker, notice.introduction, notice.footer
        );
        let Some(issue) = existing else {
            self.request(
                "POST",
                "issues",
                Some(&json!({
                    "title": notice.title,
                    "body": body,
                    "labels": [notice.label],
                })),
            )?;
            return Ok(false);
        };
        if issue.body.as_deref() != Some(&body) {
            self.request(
                "PATCH",
                &format!("issues/{}", issue.number),
                Some(&json!({"body": body})),
            )?;
        }
        let elapsed = Utc::now().signed_duration_since(issue.created_at);
        let breached = elapsed.num_hours() >= i64::from(notice.escalation_hours);
        if breached
            && !issue
                .labels
                .iter()
                .any(|label| label.name == notice.escalation_label)
        {
            self.request(
                "POST",
                &format!("issues/{}/labels", issue.number),
                Some(&json!({"labels": [notice.escalation_label]})),
            )?;
        }
        Ok(breached)
    }
}

fn uri_component(value: &str) -> String {
    let mut escaped = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            escaped.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(escaped, "%{byte:02X}");
        }
    }
    escaped
}

pub fn guidance<'a>(notice: &'a Notifications, report: &Report) -> &'a [String] {
    if report
        .pending
        .iter()
        .all(|item| item.starts_with("image_digest:"))
    {
        &notice.image_rollout
    } else {
        &notice.other_rollout
    }
}

pub fn status(drift: usize, breached: bool) -> Result<()> {
    if drift > 0 || breached {
        bail!("Recovery parity verification failed");
    }
    Ok(())
}
