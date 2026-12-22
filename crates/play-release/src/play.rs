use std::{env, fmt, net::IpAddr, thread, time::Duration};

use anyhow::{Context, Result, ensure};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use ureq::{
    Agent,
    http::{Method, Request, Uri},
};

pub const DEFAULT_ORIGIN: &str = "https://androidpublisher.googleapis.com";
const REVIEW_REFUSED: &str = "Google Play cannot send changes for review through the API while a rejected submission is unresolved, so nothing was changed. Make this change in Play Console and send it for review from Publishing overview, then run the command again";

#[derive(Debug)]
struct RequestError {
    operation: &'static str,
    status: Option<u16>,
    retryable: bool,
    detail: String,
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.operation)?;
        match self.status {
            Some(status) => write!(f, " HTTP {status}")?,
            None => write!(f, " outcome unknown")?,
        }
        if !self.detail.is_empty() {
            write!(f, ": {}", self.detail)?;
        }
        Ok(())
    }
}

impl std::error::Error for RequestError {}

pub fn decimal_version(version: &str) -> bool {
    version.starts_with(|c: char| ('1'..='9').contains(&c))
        && version.bytes().all(|b| b.is_ascii_digit())
}

pub fn segment(input: &str) -> String {
    utf8_percent_encode(input, NON_ALPHANUMERIC).to_string()
}

#[derive(Deserialize)]
pub struct Edit {
    pub id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bundle {
    pub sha256: Option<String>,
    pub version_code: Option<i64>,
}

#[derive(Default, Deserialize)]
pub struct Bundles {
    pub bundles: Option<Vec<Bundle>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    version_code: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub release_lifecycle_state: Option<String>,
    pub release_name: Option<String>,
    active_artifacts: Option<Vec<Artifact>>,
}

impl Summary {
    pub fn contains(&self, version: &str) -> bool {
        self.active_artifacts.iter().flatten().any(|artifact| {
            artifact
                .version_code
                .is_some_and(|code| code.to_string() == version)
        })
    }

    pub fn lifecycle_is(&self, state: &str) -> bool {
        self.release_lifecycle_state
            .as_deref()
            .and_then(|value| value.strip_prefix("RELEASE_LIFECYCLE_STATE_"))
            == Some(state)
    }
}

#[derive(Deserialize)]
struct Summaries {
    releases: Option<Vec<Summary>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_codes: Option<Vec<String>>,
    #[serde(flatten)]
    pub metadata: Map<String, Value>,
}

impl Release {
    pub fn contains(&self, version: &str) -> bool {
        self.version_codes
            .iter()
            .flatten()
            .any(|code| code == version)
    }

    pub fn status_is(&self, status: &str) -> bool {
        self.status.as_deref() == Some(status)
    }
}

#[derive(Deserialize)]
pub struct Track {
    pub track: Option<String>,
    pub releases: Option<Vec<Release>>,
}

enum Payload<'a> {
    Empty,
    Json(&'a [u8]),
    Bundle(&'a [u8]),
}

pub struct Play {
    agent: Agent,
    origin: String,
    package: String,
    token: String,
    retry_delay: Duration,
    pub poll_delay: Duration,
    pub delivery_poll: Duration,
    pub commit_poll: Duration,
}

impl Play {
    pub fn new(origin: String, package: &str, token_env: &str) -> Result<Self> {
        let uri: Uri = origin.parse().context("invalid API origin")?;
        let loopback = uri.host().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        ensure!(
            uri.authority()
                .is_some_and(|value| !value.as_str().contains('@'))
                && (uri.scheme_str() == Some("https")
                    || (uri.scheme_str() == Some("http") && loopback))
                && uri.path() == "/"
                && uri.query().is_none(),
            "API origin must be HTTPS or a loopback HTTP origin"
        );
        let mut config = Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(60)));
        if loopback {
            config = config.proxy(None);
        }
        let token = env::var(token_env).with_context(|| format!("missing {token_env}"))?;
        ensure!(!token.is_empty(), "missing {token_env}");
        Ok(Self {
            agent: config.build().into(),
            origin: origin.trim_end_matches('/').to_string(),
            package: segment(package),
            token,
            retry_delay: Duration::from_secs(2),
            poll_delay: Duration::from_secs(10),
            delivery_poll: Duration::from_secs(300),
            commit_poll: Duration::from_secs(60),
        })
    }

    fn send(
        &self,
        operation: &'static str,
        method: Method,
        path: &str,
        payload: Payload<'_>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let is_delete = method == Method::DELETE;
        let (prefix, content_type, bytes, timeout) = match payload {
            Payload::Empty => ("", None, &[][..], if is_delete { 30 } else { 60 }),
            Payload::Json(bytes) => ("", Some("application/json"), bytes, 60),
            Payload::Bundle(bytes) => ("/upload", Some("application/octet-stream"), bytes, 120),
        };
        let url = format!(
            "{}{prefix}/androidpublisher/v3/applications/{}{path}",
            self.origin, self.package
        );
        let mut request = Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", format!("Bearer {}", self.token));
        if let Some(content_type) = content_type {
            request = request.header("Content-Type", content_type);
        }
        let request = request.body(bytes).context("invalid Play request")?;
        let request = self
            .agent
            .configure_request(request)
            .timeout_global(Some(Duration::from_secs(timeout)))
            .build();
        self.agent.run(request).map_err(|_| {
            RequestError {
                operation,
                status: None,
                retryable: true,
                detail: String::new(),
            }
            .into()
        })
    }

    fn json<T: DeserializeOwned>(
        &self,
        operation: &'static str,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let bytes = body.map(serde_json::to_vec).transpose()?;
        let response = self.send(
            operation,
            method,
            path,
            bytes.as_deref().map_or(Payload::Empty, Payload::Json),
        )?;
        read_json(operation, response)
    }

    pub fn retry<T>(&self, mut work: impl FnMut() -> Result<T>) -> Result<T> {
        for attempt in 0.. {
            match work() {
                Err(error)
                    if attempt < 3
                        && error
                            .downcast_ref::<RequestError>()
                            .is_some_and(|error| error.retryable) =>
                {
                    thread::sleep(self.retry_delay);
                }
                result => return result,
            }
        }
        unreachable!("retry returns on the fourth attempt")
    }

    pub fn create_edit(&self) -> Result<String> {
        let edit: Edit =
            self.retry(|| self.json("create", Method::POST, "/edits", Some(&json!({}))))?;
        ensure!(!edit.id.is_empty(), "missing edit id");
        Ok(segment(&edit.id))
    }

    pub fn remove_edit(&self, id: &str) {
        let removed = self
            .send(
                "delete",
                Method::DELETE,
                &format!("/edits/{id}"),
                Payload::Empty,
            )
            .is_ok_and(|r| r.status().is_success() || r.status() == 404);
        if !removed {
            eprintln!("Warning: Play edit {id} cleanup failed.");
        }
    }

    pub fn summaries(&self, track: &str) -> Result<Vec<Summary>> {
        let path = format!("/tracks/{}/releases", segment(track));
        let summaries: Summaries =
            self.retry(|| self.json("read releases", Method::GET, &path, None))?;
        Ok(summaries.releases.unwrap_or_default())
    }

    pub fn bundle(&self, id: &str, version: &str) -> Result<Option<Bundle>> {
        let bundles: Bundles = self.json(
            "bundles",
            Method::GET,
            &format!("/edits/{id}/bundles"),
            None,
        )?;
        Ok(bundles
            .bundles
            .unwrap_or_default()
            .into_iter()
            .find(|bundle| {
                bundle
                    .version_code
                    .is_some_and(|code| code.to_string() == version)
            }))
    }

    pub fn upload(&self, id: &str, bytes: &[u8]) -> Result<Bundle> {
        let response = self.send(
            "upload",
            Method::POST,
            &format!("/edits/{id}/bundles?uploadType=media"),
            Payload::Bundle(bytes),
        )?;
        read_json("upload", response)
    }

    pub fn track(&self, id: &str, track: &str) -> Result<Track> {
        let path = format!("/edits/{id}/tracks/{}", segment(track));
        self.retry(|| self.json("read track", Method::GET, &path, None))
    }

    pub fn update_track(&self, id: &str, track: &str, releases: &[Release]) -> Result<Track> {
        let path = format!("/edits/{id}/tracks/{}", segment(track));
        let body = json!({ "releases": releases });
        self.retry(|| self.json("update track", Method::PUT, &path, Some(&body)))
    }

    pub fn commit(
        &self,
        id: &str,
        hold_if_refused: bool,
        reconcile: impl FnOnce() -> bool,
    ) -> Result<bool> {
        let mut held = false;
        let mut first_error = None;
        for attempt in 0.. {
            let hold = if held {
                "changesNotSentForReview=true&"
            } else {
                ""
            };
            let path =
                format!("/edits/{id}:commit?{hold}changesInReviewBehavior=ERROR_IF_IN_REVIEW");
            let error = match self.json::<Edit>("commit", Method::POST, &path, None) {
                Ok(edit) => {
                    ensure!(segment(&edit.id) == id, "edit id mismatch");
                    return Ok(held);
                }
                Err(error) => error,
            };
            let Some(request) = error.downcast_ref::<RequestError>() else {
                return Err(error);
            };
            if !held && request.detail.contains("changesNotSentForReview") {
                if !hold_if_refused {
                    return Err(error.context(REVIEW_REFUSED));
                }
                held = true;
                continue;
            }
            let possibly_applied = attempt > 0 && matches!(request.status, Some(400 | 404 | 409));
            if !request.retryable && !possibly_applied {
                return Err(error);
            }
            first_error.get_or_insert(error);
            if possibly_applied || attempt >= 3 {
                return if reconcile() {
                    Ok(held)
                } else {
                    Err(first_error.context("missing commit error")?)
                };
            }
            thread::sleep(self.retry_delay);
        }
        unreachable!("commit returns once its retries run out")
    }
}

fn read_json<T: DeserializeOwned>(
    operation: &'static str,
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<T> {
    let status = response.status().as_u16();
    if !response.status().is_success() {
        let detail = response
            .body_mut()
            .read_json::<Value>()
            .ok()
            .and_then(|body| body.pointer("/error/message")?.as_str().map(str::to_string))
            .unwrap_or_default();
        return Err(RequestError {
            operation,
            status: Some(status),
            retryable: matches!(status, 408 | 429 | 500 | 502 | 503 | 504),
            detail,
        }
        .into());
    }
    response
        .body_mut()
        .read_json()
        .with_context(|| format!("{operation}: malformed Play response"))
}
