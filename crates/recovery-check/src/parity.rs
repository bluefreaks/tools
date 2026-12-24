use std::{thread, time::Duration};

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};

use crate::{
    config::{Bucket, Desired, Resources},
    http,
};

pub struct Report {
    pub drift: Vec<String>,
    pub pending: Vec<String>,
}

struct Live {
    job: Value,
    invokers: Value,
    schedule: Value,
    archive: Value,
    archive_policy: Value,
    ledger: Value,
    ledger_policy: Value,
    identity_provider: Value,
    artifact_policy: Value,
}

const BACKOFF: [u64; 3] = [1, 2, 4];

fn get(url: &str, token: &str, project: &str) -> Result<Value> {
    for retry in BACKOFF.into_iter().map(Some).chain([None]) {
        let attempt = http::request(
            "GET",
            url,
            &[
                ("Authorization", &format!("Bearer {token}")),
                ("X-Goog-User-Project", project),
            ],
            None,
            30,
        );
        let error = match attempt {
            Ok(response) if (200..300).contains(&response.status) => {
                match serde_json::from_slice::<Value>(&response.body) {
                    Ok(value) if value.is_object() => return Ok(value),
                    Ok(_) => anyhow!("GET {url} returned a non-object response"),
                    Err(error) => anyhow!("GET {url} returned invalid JSON: {error}"),
                }
            }
            Ok(response) if matches!(response.status, 429 | 500 | 502 | 503 | 504) => {
                anyhow!("GET {url} HTTP {}", response.status)
            }
            Ok(response) => return Err(anyhow!("GET {url} HTTP {}", response.status)),
            Err(error) => error,
        };
        match retry {
            Some(wait) => thread::sleep(Duration::from_secs(wait)),
            None => return Err(error),
        }
    }
    unreachable!()
}

fn fetch(resources: &Resources, token: &str) -> Result<Live> {
    let project = &resources.project;
    let job = format!(
        "projects/{project}/locations/{}/jobs/{}",
        resources.region, resources.job
    );
    let bucket = |name| format!("https://storage.googleapis.com/storage/v1/b/{name}");
    let archive = bucket(&resources.archive_bucket.name);
    let ledger = bucket(&resources.ledger_bucket.name);
    let urls = [
        format!("https://run.googleapis.com/v2/{job}"),
        format!("https://run.googleapis.com/v2/{job}:getIamPolicy"),
        format!("https://cloudscheduler.googleapis.com/v1/{job}"),
        archive.clone(),
        format!("{archive}/iam?optionsRequestedPolicyVersion=3"),
        ledger.clone(),
        format!("{ledger}/iam?optionsRequestedPolicyVersion=3"),
        format!(
            "https://iam.googleapis.com/v1/projects/{project}/locations/global/workloadIdentityPools/{}/providers/{}",
            resources.identity_pool, resources.identity_provider
        ),
        format!(
            "https://artifactregistry.googleapis.com/v1/projects/{project}/locations/{}/repositories/{}:getIamPolicy?options.requestedPolicyVersion=3",
            resources.region, resources.artifact_repository
        ),
    ];
    let results = thread::scope(|scope| {
        let handles = urls
            .iter()
            .map(|url| scope.spawn(|| get(url, token, project)))
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().map_err(|_| anyhow!("HTTP worker panicked"))?)
            .collect::<Result<Vec<_>>>()
    })?;
    let [
        job,
        invokers,
        schedule,
        archive,
        archive_policy,
        ledger,
        ledger_policy,
        identity_provider,
        artifact_policy,
    ]: [Value; 9] = results
        .try_into()
        .map_err(|_| anyhow!("incomplete recovery resource snapshot"))?;
    Ok(Live {
        job,
        invokers,
        schedule,
        archive,
        archive_policy,
        ledger,
        ledger_policy,
        identity_provider,
        artifact_policy,
    })
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn tail(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_default()
        .rsplit('/')
        .next()
        .unwrap_or_default()
}

fn members(policy: &Value) -> impl Iterator<Item = &str> {
    array(&policy["bindings"])
        .iter()
        .flat_map(|binding| array(&binding["members"]).iter().filter_map(Value::as_str))
}

fn well_formed_policy(policy: &Value) -> bool {
    policy.is_object()
        && match policy.get("bindings") {
            None => true,
            Some(Value::Array(bindings)) => bindings.iter().all(|binding| {
                binding["role"]
                    .as_str()
                    .is_some_and(|role| !role.is_empty())
                    && binding["members"]
                        .as_array()
                        .is_some_and(|members| members.iter().all(Value::is_string))
            }),
            Some(_) => false,
        }
}

fn public_member(member: &str) -> bool {
    matches!(member, "allUsers" | "allAuthenticatedUsers")
}

impl Report {
    fn check(&mut self, condition: bool, diagnostic: impl Into<String>) {
        if !condition {
            self.drift.push(diagnostic.into());
        }
    }

    fn compare(&mut self, live: &Value, label: &str, expected: &[(&str, Value)]) {
        for (path, value) in expected {
            self.check(
                live.pointer(path) == Some(value),
                format!("{label} {} drifted", path[1..].replace('/', ".")),
            );
        }
    }

    fn pending(&mut self, key: &str, live: &str, desired: &str) {
        if live != desired {
            self.pending
                .push(format!("{key}: live `{live}` != desired `{desired}`"));
        }
    }

    fn bucket(&mut self, label: &str, meta: &Value, bindings: &Value, spec: &Bucket) {
        let tag = format!("{label} {}", spec.name);
        self.check(
            well_formed_policy(bindings),
            format!("{tag} IAM unparsable"),
        );
        self.compare(
            meta,
            &tag,
            &[
                ("/retentionPolicy/isLocked", json!(true)),
                (
                    "/iamConfiguration/uniformBucketLevelAccess/enabled",
                    json!(true),
                ),
                (
                    "/iamConfiguration/publicAccessPrevention",
                    json!("enforced"),
                ),
            ],
        );
        let period = &meta["retentionPolicy"]["retentionPeriod"];
        let expected = spec.retention_seconds.to_string();
        self.check(
            period.as_u64() == Some(spec.retention_seconds) || period.as_str() == Some(&expected),
            format!("{tag} retentionPolicy.retentionPeriod drifted"),
        );
        let rules = &meta["lifecycle"]["rule"];
        if let Some(days) = spec.delete_after_days {
            let has_delete = array(rules).iter().any(|rule| {
                rule["action"]["type"] == "Delete"
                    && rule["condition"]["age"].as_u64() == Some(days)
            });
            let soft_delete = &meta["softDeletePolicy"]["retentionDurationSeconds"];
            self.check(
                has_delete && (soft_delete == "0" || soft_delete == 0),
                format!("{tag} lifecycle"),
            );
        } else {
            self.check(
                rules.is_null() || rules.as_array().is_some_and(Vec::is_empty),
                format!("{tag} unexpected lifecycle"),
            );
        }
        self.check(
            !members(bindings).any(public_member),
            format!("{tag} public IAM"),
        );
        let append = array(&bindings["bindings"]).iter().find(|binding| {
            binding["role"]
                .as_str()
                .is_some_and(|role| role.ends_with(&spec.append_role))
        });
        let prefix = format!(
            "projects/_/buckets/{}/objects/{}/",
            spec.name, spec.append_prefix
        );
        self.check(
            append
                .and_then(|binding| binding["condition"]["expression"].as_str())
                .is_some_and(|expression| expression.contains(&prefix)),
            format!("{tag} prefix"),
        );
    }
}

fn audit(desired: &Desired, config: &Resources, live: &Live) -> Report {
    let mut report = Report {
        drift: Vec::new(),
        pending: Vec::new(),
    };
    let t = &live.job["template"]["template"];
    report.compare(
        t,
        "Job",
        &[
            ("/serviceAccount", json!(config.runner)),
            ("/vpcAccess/egress", json!("ALL_TRAFFIC")),
            ("/containers/0/args", json!(config.job_arguments)),
            ("/volumes/0/name", json!(config.secret_volume)),
            ("/volumes/0/secret/items/0/path", json!(config.secret_path)),
        ],
    );
    let networks = array(&t["vpcAccess"]["networkInterfaces"]);
    let containers = array(&t["containers"]);
    let volumes = array(&t["volumes"]);
    report.check(
        networks.len() == 1,
        "Job vpcAccess.networkInterfaces.length drifted",
    );
    report.check(containers.len() == 1, "Job containers.length drifted");
    report.check(volumes.len() == 1, "Job volumes.length drifted");
    report.check(
        tail(&t["vpcAccess"]["networkInterfaces"][0]["network"]) == config.network,
        "Job vpcAccess.networkInterfaces.0.network drifted",
    );
    report.check(
        tail(&t["vpcAccess"]["networkInterfaces"][0]["subnetwork"]) == config.subnetwork,
        "Job vpcAccess.networkInterfaces.0.subnetwork drifted",
    );
    let volume = &t["volumes"][0]["secret"];
    report.check(
        tail(&volume["secret"]) == config.secret,
        "Job volumes.0.secret.secret drifted",
    );
    if volumes.len() == 1 && tail(&volume["secret"]) == config.secret {
        report.pending(
            "age_identity_version",
            volume["items"][0]["version"].as_str().unwrap_or_default(),
            &desired.age_identity_version.to_string(),
        );
    }
    if let Some(container) = containers.first() {
        let image = container["image"].as_str().unwrap_or_default();
        if let Some(digest) = image.strip_prefix(&config.image_prefix) {
            report.pending("image_digest", digest, &desired.image_digest);
        } else {
            report.check(false, format!("Job image outside repo: {image}"));
        }
        let environment = array(&container["env"]);
        for (name, value) in &config.env {
            report.check(
                environment
                    .iter()
                    .any(|entry| entry["name"] == *name && entry["value"] == *value),
                format!("Job env {name} drifted"),
            );
        }
        report.check(environment.len() == config.env.len(), "Job env extra keys");
    }
    report.compare(
        &live.invokers,
        "Job IAM",
        &[(
            "/bindings",
            json!([{
                "role": "roles/run.invoker",
                "members": [format!("serviceAccount:{}", config.scheduler)],
            }]),
        )],
    );
    report.compare(
        &live.schedule,
        "Scheduler",
        &[
            ("/schedule", json!(config.scheduler_cron)),
            ("/timeZone", json!(config.scheduler_time_zone)),
            ("/httpTarget/httpMethod", json!("POST")),
            (
                "/httpTarget/uri",
                json!(format!(
                    "https://run.googleapis.com/v2/projects/{}/locations/{}/jobs/{}:run",
                    config.project, config.region, config.job
                )),
            ),
            (
                "/httpTarget/oauthToken/serviceAccountEmail",
                json!(config.scheduler),
            ),
        ],
    );
    report.pending(
        "schedules_enabled",
        live.schedule["state"].as_str().unwrap_or_default(),
        if desired.schedules_enabled {
            "ENABLED"
        } else {
            "PAUSED"
        },
    );
    report.bucket(
        "Archive",
        &live.archive,
        &live.archive_policy,
        &config.archive_bucket,
    );
    report.bucket(
        "Ledger",
        &live.ledger,
        &live.ledger_policy,
        &config.ledger_bucket,
    );
    report.check(
        live.identity_provider["disabled"] != true
            && live.identity_provider["attributeCondition"] == config.deploy_condition,
        "Deploy identity provider differs from the configured condition",
    );
    report.check(
        well_formed_policy(&live.artifact_policy),
        "Artifact Registry IAM unparsable",
    );
    let deployer = format!("serviceAccount:{}", config.deployer);
    report.check(
        members(&live.artifact_policy).eq([deployer.as_str()]),
        "Artifact Registry IAM members other than the deployer",
    );
    report.check(
        !members(&live.artifact_policy).any(public_member),
        "Artifact Registry public IAM",
    );
    report
}

pub fn check(desired: &Desired, resources: &Resources, token: &str) -> Result<Report> {
    let live = fetch(resources, token).context("could not read recovery resources")?;
    Ok(audit(desired, resources, &live))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    fn bucket_policy(name: &str, prefix: &str) -> Value {
        json!({"bindings": [{
            "role": "projects/example/roles/append",
            "members": ["serviceAccount:writer@example.iam.gserviceaccount.com"],
            "condition": {"expression": format!("resource.name.startsWith(\"projects/_/buckets/{name}/objects/{prefix}/\")")}
        }]})
    }

    #[test]
    fn detects_pending_values_separately_from_storage_and_iam_drift() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let config: Resources = serde_json::from_value(json!({
            "project": "example-dr", "region": "us-west1", "job": "recover", "job_arguments": ["recover"],
            "runner": "dr@example.iam.gserviceaccount.com", "scheduler": "cron@example.iam.gserviceaccount.com",
            "network": "isolated", "subnetwork": "private", "secret": "backup-key", "secret_volume": "secret",
            "secret_path": "key", "scheduler_cron": "0 1 * * *", "scheduler_time_zone": "UTC",
            "env": {"BUCKET": "archive"}, "image_prefix": "example.invalid/images/restore@",
            "archive_bucket": {"name": "archive", "retention_seconds": 86400, "delete_after_days": 1, "append_role": "/roles/append", "append_prefix": "objects"},
            "ledger_bucket": {"name": "ledger", "retention_seconds": 86400, "delete_after_days": null, "append_role": "/roles/append", "append_prefix": "events"},
            "artifact_repository": "images", "identity_pool": "ci", "identity_provider": "dispatch",
            "deployer": "deployer@example.iam.gserviceaccount.com", "deploy_condition": "assertion.ref == 'refs/heads/main'"
        })).unwrap();
        let desired = Desired {
            image_digest: digest.clone(),
            age_identity_version: 2,
            schedules_enabled: true,
        };
        let bucket = json!({
            "retentionPolicy": {"isLocked": true, "retentionPeriod": "86400"},
            "iamConfiguration": {"uniformBucketLevelAccess": {"enabled": true}, "publicAccessPrevention": "enforced"}
        });
        let mut archive = bucket.clone();
        archive["lifecycle"]["rule"] =
            json!([{"action": {"type": "Delete"}, "condition": {"age": 1}}]);
        archive["softDeletePolicy"]["retentionDurationSeconds"] = json!("0");
        let mut live = Live {
            job: json!({"template": {"template": {
                "serviceAccount": config.runner,
                "vpcAccess": {"egress": "ALL_TRAFFIC", "networkInterfaces": [{"network": "projects/example/networks/isolated", "subnetwork": "private"}]},
                "containers": [{"args": ["recover"], "image": format!("{}{digest}", config.image_prefix), "env": [{"name": "BUCKET", "value": "archive"}]}],
                "volumes": [{"name": "secret", "secret": {"secret": "projects/example/secrets/backup-key", "items": [{"path": "key", "version": "2"}]}}]
            }}}),
            invokers: json!({"bindings": [{"role": "roles/run.invoker", "members": ["serviceAccount:cron@example.iam.gserviceaccount.com"]}]}),
            schedule: json!({"schedule": "0 1 * * *", "timeZone": "UTC", "state": "ENABLED", "httpTarget": {
                "httpMethod": "POST", "uri": "https://run.googleapis.com/v2/projects/example-dr/locations/us-west1/jobs/recover:run",
                "oauthToken": {"serviceAccountEmail": config.scheduler}
            }}),
            archive,
            archive_policy: bucket_policy("archive", "objects"),
            ledger: bucket,
            ledger_policy: bucket_policy("ledger", "events"),
            identity_provider: json!({"attributeCondition": config.deploy_condition}),
            artifact_policy: json!({"bindings": [{"role": "roles/artifactregistry.writer", "members": [format!("serviceAccount:{}", config.deployer)]}]}),
        };
        let report = audit(&desired, &config, &live);
        assert!(report.drift.is_empty(), "{:?}", report.drift);
        assert!(report.pending.is_empty());

        live.schedule["state"] = json!("PAUSED");
        live.job["template"]["template"]["volumes"][0]["secret"]["items"][0]["version"] =
            json!("1");
        let report = audit(&desired, &config, &live);
        assert_eq!(report.pending.len(), 2);
        assert!(report.drift.is_empty());

        live.archive["retentionPolicy"]["isLocked"] = json!(false);
        live.ledger_policy["bindings"][0]["members"][0] = json!("allUsers");
        live.artifact_policy["bindings"] = json!([{"role": "roles/artifactregistry.writer", "members": [format!("serviceAccount:{}", config.deployer), "user:someone@example.com"]}]);
        live.identity_provider["attributeCondition"] = json!("true");
        let report = audit(&desired, &config, &live);
        assert_eq!(report.pending.len(), 2);
        assert_eq!(report.drift.len(), 4, "{:?}", report.drift);
    }

    #[test]
    fn retries_transient_http_and_json_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/example", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for response in [
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n{",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            ] {
                let (mut connection, _) = listener.accept().unwrap();
                let headers = BufReader::new(&connection)
                    .lines()
                    .take_while(|line| line.as_ref().is_ok_and(|line| !line.is_empty()))
                    .map(|line| line.unwrap())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    headers
                        .to_lowercase()
                        .contains("authorization: bearer synthetic-token")
                );
                assert!(
                    headers
                        .to_lowercase()
                        .contains("x-goog-user-project: example")
                );
                connection.write_all(response.as_bytes()).unwrap();
            }
        });
        let got = get(&url, "synthetic-token", "example").unwrap();
        assert_eq!(got, json!({}));
        server.join().unwrap();
    }
}
