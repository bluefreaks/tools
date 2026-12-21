mod lookup;
mod request;

use std::{collections::HashMap, fs, path::PathBuf, process::ExitCode};

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::Parser;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Parser)]
#[command(about = "Look up matching records across two paginated JSON endpoints")]
struct Cli {
    /// JSON lookup configuration that declares the operation's flags and endpoints.
    #[arg(long)]
    config: PathBuf,
    /// Arguments for the configured operation, after --.
    #[arg(last = true, allow_hyphen_values = true)]
    operation: Vec<String>,
}

#[derive(Deserialize)]
struct Config {
    help: Vec<String>,
    options: Options,
    targets: Vec<Target>,
    categories: Vec<String>,
    window: Window,
    max_results: usize,
    parallelism: usize,
    request: request::Settings,
    parents: lookup::Page,
    records: lookup::Page,
    parent_key: String,
    parent_parameter: String,
    match_paths: Vec<String>,
    timestamp_path: String,
    fields: Vec<lookup::Field>,
    shapes: HashMap<String, Map<String, Value>>,
    output: Output,
}

#[derive(Deserialize)]
struct Options {
    selectors: Vec<String>,
    aliases: HashMap<String, HashMap<String, String>>,
    ids: String,
    center: String,
    radius: String,
    categories: String,
    limit: String,
    token: String,
}

#[derive(Deserialize)]
struct Target {
    selectors: Vec<String>,
    variables: Map<String, Value>,
}

#[derive(Deserialize)]
struct Window {
    radius_hours: f64,
    min_hours: f64,
    max_hours: f64,
    start_parameter: String,
    end_parameter: String,
}

#[derive(Deserialize)]
struct Output {
    ids: String,
    start: String,
    end: String,
    categories: String,
    count: String,
    matched_key: String,
}

struct Query {
    metadata: Map<String, Value>,
    ids: Vec<String>,
    dates: Vec<(String, String)>,
    categories: Vec<String>,
    limit: usize,
    token: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let config: Config = serde_json::from_slice(
        &fs::read(&cli.config).with_context(|| format!("read {}", cli.config.display()))?,
    )
    .context("invalid lookup configuration")?;
    let args = arguments(&config.options, cli.operation)?;
    if args.contains_key("help") {
        println!("{}", config.help.join("\n"));
        return Ok(());
    }
    let query = query(&config, args)?;
    let transport =
        request::Transport::new(&config.request, &query.metadata, query.token.as_deref())?;
    let (count, truncated, matches) = lookup::scan(&config, &query, &transport)?;
    let mut result = Map::new();
    result.insert("query".into(), json!(query.metadata));
    result.insert(config.output.count, json!(count));
    result.insert("scanTruncated".into(), json!(truncated));
    result.insert("matches".into(), json!(matches));
    println!("{}", Value::Object(result));
    Ok(())
}

fn arguments(options: &Options, args: Vec<String>) -> Result<HashMap<String, String>> {
    let allowed = [
        &options.ids,
        &options.center,
        &options.radius,
        &options.categories,
        &options.limit,
        &options.token,
    ];
    let mut args = args.into_iter();
    let mut values = HashMap::new();
    while let Some(arg) = args.next() {
        if arg == "--help" {
            values.insert("help".into(), String::new());
            continue;
        }
        let Some(flag) = arg.strip_prefix("--") else {
            if arg.starts_with('-') && arg != "-" {
                bail!(
                    "Unknown option '{}'",
                    arg.chars().take(2).collect::<String>()
                );
            }
            bail!("Unexpected argument '{arg}'. This command does not take positional arguments");
        };
        let (key, inline) = flag
            .split_once('=')
            .map_or((flag, None), |(k, v)| (k, Some(v)));
        ensure!(
            allowed
                .iter()
                .copied()
                .chain(&options.selectors)
                .any(|name| name == key),
            "Unknown option '--{key}'"
        );
        let value = if let Some(value) = inline {
            value.to_owned()
        } else {
            match args.next() {
                Some(value) if !value.starts_with('-') || value == "-" => value,
                Some(_) => bail!(
                    "Option '--{key}' argument is ambiguous.\nDid you forget to specify the option argument for '--{key}'?\nTo specify an option argument starting with a dash use '--{key}=-XYZ'."
                ),
                None => bail!("Option '--{key} <value>' argument missing"),
            }
        };
        values.insert(key.to_owned(), value);
    }
    Ok(values)
}

fn expected(values: &[String]) -> String {
    format!(
        "Expected {}",
        values
            .iter()
            .map(|text| json!(text).to_string())
            .collect::<Vec<_>>()
            .join(" | ")
    )
}

fn query(config: &Config, mut args: HashMap<String, String>) -> Result<Query> {
    let options = &config.options;
    let mut target_candidates = config.targets.iter().collect::<Vec<_>>();
    let mut metadata = Map::new();
    for (index, selector) in options.selectors.iter().enumerate() {
        let mut choices = Vec::new();
        for target in &target_candidates {
            let choice = target
                .selectors
                .get(index)
                .context("target is missing a selector")?;
            if !choices.contains(choice) {
                choices.push(choice.clone());
            }
        }
        let selected = args
            .get(selector)
            .and_then(|value| {
                let canonical = options
                    .aliases
                    .get(selector)
                    .and_then(|aliases| aliases.get(value));
                choices
                    .iter()
                    .find(|candidate| *candidate == canonical.unwrap_or(value))
            })
            .ok_or_else(|| anyhow!(expected(&choices)))?;
        target_candidates.retain(|target| &target.selectors[index] == selected);
        metadata.insert(selector.clone(), json!(selected));
    }
    let target = target_candidates.first().context("no configured target")?;
    metadata.extend(target.variables.clone());
    let mut ids = Vec::new();
    for (index, id) in csv(args.get(&options.ids).map_or("", String::as_str)).enumerate() {
        let id = id.to_lowercase();
        ensure!(is_uuid(&id), "Expected a UUID\n  at [{index}]");
        if !ids.contains(&id) {
            ids.push(id);
        }
    }

    let categories = if let Some(value) = args.get(&options.categories) {
        csv(value).map(str::to_owned).collect()
    } else {
        config.categories.clone()
    };
    for (i, category) in categories.iter().enumerate() {
        ensure!(
            config.categories.contains(category),
            "{}\n  at [{}]",
            expected(&config.categories),
            i
        );
    }
    let limit = if let Some(value) = args.get(&options.limit) {
        let value = number(value)?;
        ensure!(value.fract() == 0.0, "Expected an integer");
        ensure!(value > 0.0, "Expected a value greater than 0");
        value as usize
    } else {
        config.max_results
    };
    let window = &config.window;
    ensure!(
        window.min_hours.is_finite()
            && window.max_hours.is_finite()
            && window.min_hours <= window.max_hours,
        "invalid radius bounds"
    );
    let hours = args
        .get(&options.radius)
        .map_or(Ok(window.radius_hours), |value| number(value))?;
    let radius = hours.clamp(window.min_hours, window.max_hours) * 3_600_000.0;
    let now = Timestamp::now().as_millisecond() as f64;
    let center = args.get(&options.center).map_or(Ok(now), |value| {
        instant(value).map(|time| time.as_nanosecond().div_euclid(1_000_000) as f64)
    })?;
    let start = center - radius;
    ensure!(
        start < now,
        "--{} produces an empty time window",
        options.center
    );
    let end = now.min(center + radius);
    let start = iso_milliseconds(start as i64)?;
    let end = iso_milliseconds(end as i64)?;
    metadata.insert(config.output.ids.clone(), json!(ids));
    metadata.insert(config.output.start.clone(), json!(start));
    metadata.insert(config.output.end.clone(), json!(end));
    metadata.insert(config.output.categories.clone(), json!(categories));

    Ok(Query {
        metadata,
        ids,
        dates: vec![
            (window.start_parameter.clone(), start),
            (window.end_parameter.clone(), end),
        ],
        categories,
        limit,
        token: args.remove(&options.token),
    })
}

fn csv(text: &str) -> impl Iterator<Item = &str> {
    text.split(',').map(str::trim)
}

fn is_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    if id == "00000000-0000-0000-0000-000000000000" || id == "ffffffff-ffff-ffff-ffff-ffffffffffff"
    {
        return true;
    }
    b"12345678".contains(&bytes[14])
        && b"89ab".contains(&bytes[19])
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn number(input: &str) -> Result<f64> {
    let value = input.trim();
    let parsed = match value.as_bytes() {
        [] => Some(0.0),
        [b'0', b'x' | b'X', rest @ ..] => radix(rest, 16),
        [b'0', b'o' | b'O', rest @ ..] => radix(rest, 8),
        [b'0', b'b' | b'B', rest @ ..] => radix(rest, 2),
        _ => value.parse::<f64>().ok(),
    };
    parsed
        .filter(|value| value.is_finite())
        .ok_or_else(|| anyhow!("Expected a finite number"))
}

fn radix(digits: &[u8], base: u32) -> Option<f64> {
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0.0, |value, digit| {
        char::from(*digit)
            .to_digit(base)
            .map(|digit| value * f64::from(base) + f64::from(digit))
    })
}

fn instant(text: &str) -> Result<Timestamp> {
    text.parse().context("Invalid ISO-8601 timestamp")
}

fn iso_milliseconds(milliseconds: i64) -> Result<String> {
    let time = Timestamp::from_millisecond(milliseconds).context("Invalid time value")?;
    Ok(format!("{time:.3}"))
}

#[cfg(test)]
mod tests {
    use super::{instant, is_uuid, iso_milliseconds};

    #[test]
    fn timestamps_keep_submillisecond_sort_precision() {
        let local = instant("2025-01-01T09:00:00.000000002+09:00").unwrap();
        let utc = instant("2025-01-01T00:00:00.000000001Z").unwrap();
        assert!(local > utc);
        assert_eq!(
            instant("2025-01-01T09:00+09:00").unwrap(),
            instant("2025-01-01T00:00Z").unwrap()
        );
        assert_eq!(
            iso_milliseconds(local.as_millisecond()).unwrap(),
            "2025-01-01T00:00:00.000Z"
        );
    }

    #[test]
    fn uuid_requires_dash_format_version_and_variant() {
        assert!(is_uuid("00000000-0000-0000-0000-000000000000"));
        assert!(is_uuid("ffffffff-ffff-ffff-ffff-ffffffffffff"));
        assert!(is_uuid("123e4567-e89b-42d3-a456-426614174000"));
        assert!(!is_uuid("123e4567-e89b-92d3-a456-426614174000"));
        assert!(!is_uuid("123e4567-e89b-42d3-f456-426614174000"));
        assert!(!is_uuid("123e4567e89b42d3a456426614174000"));
    }
}
