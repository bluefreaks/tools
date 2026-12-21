use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use serde::{Deserialize, Serialize};

#[derive(Parser)]
#[command(about = "Validate routes against a parent graph and parameter resolvers")]
struct Args {
    /// Reserved parent identifier for top-level routes.
    #[arg(long)]
    root: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Catalog {
    routes: Vec<Route>,
    resolvers: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    id: String,
    parent: String,
    path: String,
    resolver: Option<String>,
}

#[derive(Debug, Serialize)]
struct Resolved<'a> {
    id: &'a str,
    parameters: Vec<&'a str>,
    trail: Vec<&'a str>,
}

fn resolve<'a>(catalog: &'a Catalog, root: &str) -> Result<Vec<Resolved<'a>>> {
    let routes: BTreeMap<_, _> = catalog
        .routes
        .iter()
        .map(|route| (route.id.as_str(), route))
        .collect();
    ensure!(
        routes.len() == catalog.routes.len(),
        "duplicate route identifier"
    );
    ensure!(
        !routes.contains_key(root),
        "route identifier {root} is reserved"
    );
    let mut resolved = Vec::with_capacity(catalog.routes.len());
    let mut problems = Vec::new();
    for route in &catalog.routes {
        let parameters: Vec<_> = route
            .path
            .split('/')
            .filter_map(|segment| segment.strip_prefix(':'))
            .collect();
        let resolver_parameters = match &route.resolver {
            Some(resolver) => catalog
                .resolvers
                .get(resolver)
                .map(Vec::as_slice)
                .with_context(|| format!("{}: unknown resolver {resolver}", route.id))?,
            None => &[],
        };
        if parameters != resolver_parameters {
            problems.push(format!(
                "{}: route parameters [{}] need a resolver that fills exactly them.",
                route.id,
                parameters.join(", ")
            ));
        }
        let mut visited = BTreeSet::from([route.id.as_str()]);
        let mut trail = Vec::new();
        let mut parent = route.parent.as_str();
        while parent != root {
            ensure!(
                visited.insert(parent),
                "{} has a cyclic parent chain through {parent}.",
                route.id
            );
            let entry = routes
                .get(parent)
                .with_context(|| format!("{} names unknown parent {parent}.", route.id))?;
            trail.push(parent);
            parent = &entry.parent;
        }
        trail.reverse();
        resolved.push(Resolved {
            id: &route.id,
            parameters,
            trail,
        });
    }
    if !problems.is_empty() {
        bail!(problems.join("\n"));
    }
    Ok(resolved)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let catalog = serde_json::from_reader(BufReader::new(io::stdin().lock()))
        .context("read route catalog")?;
    Ok(serde_json::to_writer(
        io::stdout().lock(),
        &resolve(&catalog, &args.root)?,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_ancestors_from_root_to_immediate_parent() {
        let catalog = serde_json::from_str(
            r#"{"routes":[
                {"id":"c","parent":"b","path":"/a/:parameter","resolver":"known"},
                {"id":"a","parent":"root","path":"/a"},
                {"id":"b","parent":"a","path":"/a/b"}
            ],"resolvers":{"known":["parameter"]}}"#,
        )
        .unwrap();
        let resolved = resolve(&catalog, "root").unwrap();
        assert_eq!(resolved[0].trail, ["a", "b"]);
        assert_eq!(resolved[0].parameters, ["parameter"]);
    }
}
