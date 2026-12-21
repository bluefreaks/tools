use std::{
    env,
    io::{self, Read},
    process::ExitCode,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;
use ureq::{
    Agent, Body,
    http::{Request, Response},
};
use url::{Host, Url};

#[derive(Parser)]
#[command(about = "Send a JSON request using a CI-issued OIDC token")]
struct Args {
    #[arg(long)]
    url: Url,
    /// OIDC audience expected by the receiving service.
    #[arg(long)]
    audience: String,
    #[arg(long)]
    token_url_env: String,
    #[arg(long)]
    request_token_env: String,
    /// POST the JSON payload from standard input. Otherwise send a GET.
    #[arg(long)]
    json_stdin: bool,
    #[arg(long, default_value_t = 30)]
    timeout_seconds: u64,
    /// Retry delays in milliseconds, one argument per additional attempt.
    #[arg(long)]
    retry_delay_ms: Vec<u64>,
    /// HTTP status that permits a retry; transport failures are also retried.
    #[arg(long)]
    retry_status: Vec<u16>,
}

#[derive(Deserialize)]
struct Token {
    value: String,
}

fn loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

fn validate_url(url: &Url) -> Result<()> {
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && loopback(url)))
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "request URL must use HTTPS or loopback HTTP with no user information or fragment"
    );
    Ok(())
}

fn agent(url: &Url, timeout: Duration) -> Agent {
    let mut config = Agent::config_builder()
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .http_status_as_error(false);
    if loopback(url) {
        config = config.proxy(None);
    }
    config.build().into()
}

fn get_token(args: &Args, timeout: Duration) -> Result<String> {
    let endpoint =
        env::var(&args.token_url_env).with_context(|| format!("missing {}", args.token_url_env))?;
    let mut endpoint =
        Url::parse(&endpoint).map_err(|_| anyhow::anyhow!("invalid OIDC token URL"))?;
    validate_url(&endpoint)?;
    let query = endpoint
        .query_pairs()
        .into_owned()
        .filter(|(name, _)| name != "audience")
        .collect::<Vec<_>>();
    endpoint
        .query_pairs_mut()
        .clear()
        .extend_pairs(query)
        .append_pair("audience", &args.audience);
    let token = env::var(&args.request_token_env)
        .with_context(|| format!("missing {}", args.request_token_env))?;
    ensure!(!token.is_empty(), "missing {}", args.request_token_env);
    let mut response = agent(&endpoint, timeout)
        .get(endpoint.as_str())
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .map_err(|_| anyhow::anyhow!("OIDC token request failed"))?;
    ensure!(
        response.status().is_success(),
        "OIDC token endpoint HTTP {}",
        response.status().as_u16()
    );
    let token: Token = response
        .body_mut()
        .read_json()
        .map_err(|_| anyhow::anyhow!("malformed OIDC token response"))?;
    ensure!(!token.value.is_empty(), "missing OIDC token");
    Ok(token.value)
}

fn send(
    agent: &Agent,
    url: &Url,
    token: &str,
    payload: Option<&[u8]>,
) -> Result<Response<Body>, ureq::Error> {
    let request = Request::builder()
        .uri(url.as_str())
        .method(if payload.is_some() { "POST" } else { "GET" })
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .body(payload.unwrap_or_default())?;
    agent.run(request)
}

fn run(args: Args) -> Result<()> {
    validate_url(&args.url)?;
    ensure!(!args.audience.is_empty(), "empty OIDC audience");
    ensure!(args.timeout_seconds > 0, "timeout must be positive");
    let timeout = Duration::from_secs(args.timeout_seconds);
    let payload = args
        .json_stdin
        .then(|| {
            let mut buffer = Vec::new();
            io::stdin().read_to_end(&mut buffer)?;
            Ok::<_, io::Error>(buffer)
        })
        .transpose()
        .context("read request payload")?;
    let token = get_token(&args, timeout)?;
    let agent = agent(&args.url, timeout);
    let mut delays = args.retry_delay_ms.into_iter();
    loop {
        let response = send(&agent, &args.url, &token, payload.as_deref());
        match response {
            Ok(mut response) if response.status().is_success() => {
                io::copy(
                    &mut response.body_mut().as_reader(),
                    &mut io::stdout().lock(),
                )?;
                return Ok(());
            }
            Ok(response) => {
                let status = response.status().as_u16();
                drop(response);
                match delays.next() {
                    Some(ms) if args.retry_status.contains(&status) => {
                        thread::sleep(Duration::from_millis(ms));
                    }
                    _ => bail!("request HTTP {status}"),
                }
            }
            Err(_) => match delays.next() {
                Some(ms) => thread::sleep(Duration::from_millis(ms)),
                None => bail!("request failed"),
            },
        }
    }
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
