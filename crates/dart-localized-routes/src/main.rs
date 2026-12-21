use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;

#[derive(Parser)]
#[command(about = "Generate Dart route enums and localized breadcrumb switches")]
struct Args {
    /// Localized route records as JSON, or - for standard input
    #[arg(long)]
    input: String,
    /// Catalogs selected by the caller
    #[arg(long, required = true, num_args = 1..)]
    catalog: Vec<PathBuf>,
    /// Suffix to strip from catalog file names to obtain namespaces
    #[arg(long)]
    catalog_suffix: String,
    /// Prefix for the import of each selected localization package
    #[arg(long)]
    localization_import_prefix: String,
    /// Suffix for the import of each selected localization package
    #[arg(long)]
    localization_import_suffix: String,
    #[arg(long)]
    model_import: String,
    #[arg(long)]
    enum_name: String,
    #[arg(long)]
    destination_type: String,
    #[arg(long)]
    enum_variant: String,
    #[arg(long)]
    enum_field: String,
    #[arg(long)]
    location_function: String,
    #[arg(long)]
    enum_location_function: String,
    #[arg(long)]
    header: String,
    #[arg(long)]
    enum_output: PathBuf,
    #[arg(long)]
    location_output: PathBuf,
    /// Optional Dart formatter executable
    #[arg(long)]
    formatter: Option<String>,
    #[arg(long)]
    formatter_arg: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Label {
    namespace: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    id: String,
    label: Label,
    trail: Vec<String>,
    variant: Option<String>,
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("parse {}", path.display()))
}

fn identifier(value: &str) -> Result<()> {
    let mut bytes = value.bytes();
    ensure!(
        bytes
            .next()
            .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
            && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric()),
        "invalid Dart identifier: {value}"
    );
    Ok(())
}

fn route_member(id: &str) -> Result<String> {
    let mut parts = id.split('-');
    let head = parts.next().unwrap_or_default();
    ensure!(
        head.as_bytes().first().is_some_and(u8::is_ascii_lowercase) && valid_part(head),
        "invalid route id: {id}"
    );
    let mut name = head.to_owned();
    for part in parts {
        ensure!(valid_part(part), "invalid route id: {id}");
        name.push_str(&capitalize(part));
    }
    Ok(name)
}

fn valid_part(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

fn capitalize(value: &str) -> String {
    let mut characters = value.chars();
    let Some(initial) = characters.next() else {
        return String::new();
    };
    format!("{}{}", initial.to_ascii_uppercase(), characters.as_str())
}

fn catalog_keys(args: &Args) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut catalogs = BTreeMap::new();
    for path in &args.catalog {
        let namespace = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(&args.catalog_suffix))
            .with_context(|| format!("invalid localization catalog path: {}", path.display()))?;
        identifier(namespace)?;
        let messages: serde_json::Map<String, serde_json::Value> = read_json(path)?;
        ensure!(
            catalogs
                .insert(
                    namespace.to_owned(),
                    messages.into_iter().map(|(key, _)| key).collect()
                )
                .is_none(),
            "duplicate localization namespace: {namespace}"
        );
    }
    Ok(catalogs)
}

fn resolve_label<'a>(
    label: &'a Label,
    catalogs: &'a BTreeMap<String, BTreeSet<String>>,
) -> Result<(&'a str, String)> {
    identifier(&label.key)?;
    let owners: Vec<_> = catalogs
        .iter()
        .filter_map(|(name, keys)| keys.contains(&label.key).then_some(name.as_str()))
        .collect();
    let namespace = match owners.as_slice() {
        owners if owners.contains(&label.namespace.as_str()) => label.namespace.as_str(),
        [only] => only,
        _ => bail!(
            "cannot resolve localization {}:{} ({})",
            label.namespace,
            label.key,
            owners.join(", ")
        ),
    };
    let class: String = namespace.split('_').map(capitalize).collect();
    Ok((
        namespace,
        format!("{class}Localizations.of(context).{}", label.key),
    ))
}

fn render(args: &Args, routes: &[Route]) -> Result<(String, String)> {
    for name in [
        &args.enum_name,
        &args.destination_type,
        &args.enum_variant,
        &args.enum_field,
        &args.location_function,
        &args.enum_location_function,
    ] {
        identifier(name)?;
    }
    ensure!(
        !args.header.contains(['\n', '\r']),
        "header must be a single line"
    );
    ensure!(
        args.enum_output != args.location_output,
        "output paths must differ"
    );

    let catalogs = catalog_keys(args)?;
    let mut imports = BTreeSet::from([
        args.model_import.clone(),
        "package:flutter/widgets.dart".to_owned(),
    ]);
    let mut labels = BTreeMap::new();
    for route in routes {
        let (namespace, expression) = resolve_label(&route.label, &catalogs)?;
        ensure!(
            labels.insert(&route.id, expression).is_none(),
            "duplicate route ID: {}",
            route.id
        );
        imports.insert(format!(
            "{}{namespace}{}",
            args.localization_import_prefix, args.localization_import_suffix
        ));
    }

    let mut members = BTreeSet::new();
    let mut variants = BTreeSet::from([args.enum_variant.as_str()]);
    let mut enum_arms = String::new();
    let mut resolved_arms = String::new();
    let mut enumeration = format!(
        "// {}\nenum {}(final String wireValue) {{\n",
        args.header, args.enum_name
    );
    for route in routes {
        let trail = route
            .trail
            .iter()
            .map(|id| {
                labels
                    .get(id)
                    .map(String::as_str)
                    .with_context(|| format!("{} trail names unknown route {id}", route.id))
            })
            .collect::<Result<Vec<_>>>()?
            .join(", ");
        let location = format!("(trail: [{trail}], title: {})", labels[&route.id]);
        if let Some(variant) = &route.variant {
            identifier(variant)?;
            ensure!(
                variants.insert(variant),
                "duplicate destination variant: {variant}"
            );
            writeln!(resolved_arms, "  {variant}() => {location},")?;
        } else {
            let member = route_member(&route.id)?;
            ensure!(
                members.insert(member.clone()),
                "duplicate Dart enum member: {member}"
            );
            writeln!(enumeration, "  {member}('{}'),", route.id)?;
            writeln!(enum_arms, "  .{member} => {location},")?;
        }
    }
    enumeration.push_str("}\n");

    let mut location = format!("// {}\n", args.header);
    for import in imports {
        ensure!(
            import.starts_with("package:") && !import.contains(['\'', '$', '\\', '\n', '\r']),
            "invalid Dart package import: {import}"
        );
        writeln!(location, "import '{import}';")?;
    }
    write!(
        location,
        "
({{List<String> trail, String title}}) {}(
  BuildContext context,
  {} destination,
) => switch (destination) {{
  {}(:final {}) => {}(context, {}),
{resolved_arms}}};

({{List<String> trail, String title}}) {}(
  BuildContext context,
  {} {},
) => switch ({}) {{
{enum_arms}}};
",
        args.location_function,
        args.destination_type,
        args.enum_variant,
        args.enum_field,
        args.enum_location_function,
        args.enum_field,
        args.enum_location_function,
        args.enum_name,
        args.enum_field,
        args.enum_field,
    )?;
    Ok((enumeration, location))
}

fn prepare_output(path: &Path, source: &str) -> Result<tempfile::NamedTempFile> {
    let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
    let mut temp = tempfile::Builder::new()
        .prefix(".localized-routes-")
        .suffix(".dart")
        .tempfile_in(parent.unwrap_or_else(|| Path::new(".")))
        .with_context(|| format!("prepare {}", path.display()))?;
    temp.write_all(source.as_bytes())
        .with_context(|| format!("write {}", path.display()))?;
    Ok(temp)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let routes: Vec<Route> = if args.input == "-" {
        serde_json::from_reader(io::stdin().lock()).context("parse route records from stdin")?
    } else {
        read_json(Path::new(&args.input))?
    };
    let (enumeration, location) = render(&args, &routes)?;
    let enum_file = prepare_output(&args.enum_output, &enumeration)?;
    let location_file = prepare_output(&args.location_output, &location)?;
    if let Some(executable) = &args.formatter {
        let result = Command::new(executable)
            .args(&args.formatter_arg)
            .arg(enum_file.path())
            .arg(location_file.path())
            .output()
            .with_context(|| format!("run Dart formatter {executable}"))?;
        ensure!(
            result.status.success(),
            "Dart formatter failed: {}{}",
            String::from_utf8_lossy(&result.stderr),
            String::from_utf8_lossy(&result.stdout)
        );
    }
    enum_file
        .persist(&args.enum_output)
        .with_context(|| format!("publish {}", args.enum_output.display()))?;
    location_file
        .persist(&args.location_output)
        .with_context(|| format!("publish {}", args.location_output.display()))?;
    Ok(())
}
