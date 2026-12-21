use crate::registry::Registry;
use crate::{
    emit_models::{self, LOWERED_FILE},
    lowering::{self, Lowering, Lowerings},
    model::{
        Kind, Models, OptionalField, Wire, camel, dart_string, identifier, object, pascal, snake,
    },
    operations::{self, Operation},
    values::{self, Patterns},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};

pub(crate) const GENERATED: &str = "// GENERATED CODE - DO NOT MODIFY BY HAND";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Contract {
    schema_path: String,
    exclude_tags: Vec<String>,
    tolerates_unknown_enum_values: bool,
    validates_response_constraints: bool,
    enforces_declared_success_statuses: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Preload {
    schema: String,
    tag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Configuration {
    pub(crate) client_directory: String,
    pub(crate) model_directory: String,
    pub(crate) root_file: String,
    root_class: String,
    client_import: String,
    pub(crate) wire_import: String,
    #[serde(default)]
    preload: Vec<Preload>,
    #[serde(default)]
    optional_fields: Vec<OptionalField>,
    #[serde(default)]
    pub(crate) reported_fields: BTreeMap<String, String>,
    #[serde(default)]
    lower_enums: BTreeMap<String, Lowering>,
    #[serde(default = "timeout_default")]
    timeout_extension: String,
    #[serde(default)]
    operation_extensions: Vec<String>,
}

fn timeout_default() -> String {
    "x-timeout-ms".into()
}

pub(crate) fn read_schema_path(path: &Path) -> Result<()> {
    let manifest: Contract = crate::read_json(path)?;
    ensure!(!manifest.schema_path.is_empty(), "schemaPath is empty");
    let resolved = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(manifest.schema_path);
    println!("{}", resolved.display());
    Ok(())
}

fn path_part(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_directory(path: &str) -> bool {
    path.split('/').all(path_part)
}

pub(crate) fn valid_file(path: &str) -> bool {
    path.strip_suffix(".dart").is_some_and(valid_directory)
}

pub(crate) fn valid_uri(uri: &str) -> Result<()> {
    ensure!(
        !uri.is_empty() && !uri.contains(['\'', '\\', '$', '\r', '\n']),
        "invalid Dart import {uri}"
    );
    Ok(())
}

pub(crate) fn generate(
    specification: &Value,
    contract: Contract,
    configuration: Configuration,
    target: &Path,
) -> Result<()> {
    ensure!(!contract.schema_path.is_empty(), "schemaPath is empty");
    ensure!(
        !contract.tolerates_unknown_enum_values
            && contract.validates_response_constraints
            && contract.enforces_declared_success_statuses,
        "unsupported contract options"
    );
    ensure!(
        specification
            .get("jsonSchemaDialect")
            .is_none_or(|value| value == "https://spec.openapis.org/oas/3.1/dialect/base"),
        "unsupported schema dialect"
    );
    ensure!(
        valid_directory(&configuration.client_directory)
            && valid_directory(&configuration.model_directory)
            && valid_file(&configuration.root_file)
            && identifier(&configuration.root_class)
            && configuration.model_directory != configuration.client_directory,
        "invalid client output layout"
    );
    valid_uri(&configuration.client_import)?;
    valid_uri(&configuration.wire_import)?;
    let version = if let Some(info) = specification.get("info") {
        info["version"]
            .as_str()
            .context("missing OpenAPI version")?
    } else {
        "1.0.0"
    };
    let schemas = object(
        &specification["components"]["schemas"],
        "/components/schemas",
    )?;
    let mut registry = Registry::new(schemas, &configuration.optional_fields);
    for model in &configuration.preload {
        registry.preload(&model.schema, &model.tag)?;
    }
    let operations = operations::read(
        specification,
        &contract.exclude_tags,
        &mut registry,
        &configuration.timeout_extension,
        &configuration.operation_extensions,
    )?;
    let lower = lowering::resolve(&registry.models, &configuration.lower_enums)?;
    let mut sources = emit_models::emit(
        &configuration,
        &registry.models,
        operations.iter().map(|operation| operation.tag.to_owned()),
        &lower,
    )?;
    for (file, source) in emit_clients(
        &operations,
        &registry.models,
        &configuration,
        version,
        &lower,
    )? {
        ensure!(
            sources.insert(file.clone(), source).is_none(),
            "conflicting output {file}"
        );
    }
    crate::output::write_files(target, &configuration, &sources)
}

fn dart_parameter(name: &str, wire: &Wire, required: bool, lowering: &Lowerings) -> String {
    let t = if matches!(wire.kind, Kind::Scalar("binary", _)) {
        "Object".into()
    } else {
        values::dart_type(wire, false, lowering)
    };
    let null = if !required || wire.nullable { "?" } else { "" };
    let prefix = if required { "required " } else { "" };
    format!("{prefix}{t}{null} {name}")
}

fn emit_method(op: &Operation<'_>, local: &HashSet<&str>, lowering: &Lowerings) -> String {
    let mut path = op.path.to_owned();
    let mut params = Vec::new();
    let mut query = Vec::new();
    let mut headers = Vec::new();
    let mut options = Vec::new();
    for param in &op.parameters {
        let fallback = param
            .default
            .as_ref()
            .map_or_else(String::new, |value| format!(" = {value}"));
        params.push(format!(
            "{}{fallback}",
            dart_parameter(&param.dart, &param.wire, param.required, lowering)
        ));
        let wire = param
            .wire
            .with_nullable(!param.required || param.wire.nullable);
        let value = values::encode(&wire, &param.dart, lowering);
        if param.location == "path" {
            path = path.replace(
                &format!("{{{}}}", param.name),
                &format!("{}{{encodePathSegment({value})}}", '$'),
            );
        } else {
            let map = if param.location == "query" {
                &mut query
            } else {
                &mut headers
            };
            let nullable = if param.required { "" } else { "?" };
            map.push(format!("{}: {nullable}{value}", dart_string(param.name)));
        }
    }
    if let Some(ms) = op.timeout_ms {
        options.push(format!("timeoutMs: {ms}"));
    }
    if let Some((body, required)) = &op.body {
        params.push(dart_parameter("body", body, *required, lowering));
        if matches!(body.kind, Kind::Scalar("binary", _)) {
            params.extend([
                "int? contentLength".into(),
                "ProgressCallback? onSendProgress".into(),
            ]);
            headers.push("Headers.contentLengthHeader: ?contentLength".into());
            options.extend([
                "onSendProgress: onSendProgress".into(),
                "binary: body".into(),
            ]);
        } else {
            let wire = body.with_nullable(!required || body.nullable);
            options.push(format!("json: {}", values::encode(&wire, "body", lowering)));
        }
    }
    if !query.is_empty() {
        options.push(format!("query: {{{}}}", query.join(", ")));
    }
    if !headers.is_empty() {
        options.push(format!("headers: {{{}}}", headers.join(", ")));
    }
    params.push("RequestExtras? extras".into());
    let mut args = vec![format!("'{path}'"), "extras".into()];
    args.extend(options);
    let receiver =
        if local.contains(op.method) || op.parameters.iter().any(|param| param.dart == op.method) {
            "RestRequests(this)."
        } else {
            ""
        };
    let conditional = op.statuses.contains(&304);
    let standard: &[u16] = if conditional {
        &[200, 304]
    } else if op.response.is_none() {
        &[204]
    } else {
        &[200]
    };
    let id = dart_string(op.id);
    let (result, read, mut read_args) = if let Some(response) = &op.response {
        match &response.kind {
            Kind::Scalar("binary", _) if conditional => (
                "Future<ConditionalBinaryContent>".into(),
                "conditionalBinary",
                vec![id],
            ),
            Kind::Scalar("binary", _) => ("Stream<Uint8List>".into(), "binaryStream", vec![id]),
            _ => {
                let t = values::dart_type(response, true, lowering);
                let result = if conditional {
                    format!("Future<ConditionalJsonContent<{t}>>")
                } else {
                    format!("Future<ApiResponse<{t}>>")
                };
                if matches!(
                    response.kind,
                    Kind::Ref {
                        enumeration: false,
                        ..
                    }
                ) && !response.nullable
                {
                    let read = if conditional {
                        "conditionalObject"
                    } else {
                        "object"
                    };
                    (result, read, vec![id, format!("{t}.fromJson")])
                } else {
                    let read = if conditional {
                        "conditionalValue"
                    } else {
                        "value"
                    };
                    let location = dart_string(&format!("{}.response", op.id));
                    let decode =
                        values::decode(response, "data", &location, &Patterns::new(), lowering);
                    (result, read, vec![format!("(data) => {decode}")])
                }
            }
        }
    } else {
        ("Future<ApiResponse<void>>".into(), "noContent", Vec::new())
    };
    if op.statuses != standard {
        let statuses = op
            .statuses
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        read_args.push(format!("statuses: const {{{statuses}}}"));
    }
    format!(
        "{result} {}({{{}}}) => {receiver}{}({}).{read}({});",
        op.id,
        params.join(", "),
        op.method,
        args.join(", "),
        read_args.join(", ")
    )
}

fn relative(from_file: &str, target_file: &str) -> String {
    let from: Vec<_> = from_file.split('/').collect();
    let target: Vec<_> = target_file.split('/').collect();
    let shared = from[..from.len() - 1]
        .iter()
        .zip(&target)
        .take_while(|(left, right)| left == right)
        .count();
    "../".repeat(from.len() - 1 - shared) + &target[shared..].join("/")
}

fn emit_clients(
    operations: &[Operation<'_>],
    models: &Models,
    config: &Configuration,
    version: &str,
    lowering: &Lowerings,
) -> Result<BTreeMap<String, String>> {
    let mut groups = BTreeMap::<_, Vec<&Operation<'_>>>::new();
    for op in operations {
        groups.entry(op.tag).or_default().push(op);
    }
    let mut files = BTreeMap::new();
    let mut imports = Vec::new();
    let mut accessors = Vec::new();
    let root = &config.root_class;
    let model_directory = &config.model_directory;
    for (tag, group) in groups {
        let stem = snake(tag);
        let file = format!("{}/{stem}_client.dart", config.client_directory);
        let name = format!("{}Client", pascal(tag));
        let local: HashSet<_> = group.iter().map(|item| item.id).collect();
        ensure!(local.len() == group.len(), "{tag}: duplicate operation ids");
        let methods = group
            .into_iter()
            .map(|op| emit_method(op, &local, lowering))
            .collect::<Vec<_>>()
            .join("\n");
        let mut directives = Vec::new();
        if methods.contains("Uint8List") {
            directives.push("import 'dart:typed_data';".into());
        }
        if methods.contains("ProgressCallback") {
            directives.push("import 'package:dio/dio.dart';".into());
        }
        directives.extend(lowering::imports(&methods, lowering));
        let base_client = relative(&file, &config.client_import);
        directives.push(format!("import '{base_client}';"));
        if methods.contains("wire.") {
            directives.push(format!("import '{}' as wire;", config.wire_import));
        }
        if methods.contains("lower.") {
            let lower = relative(&file, &format!("{model_directory}/{LOWERED_FILE}"));
            directives.push(format!("import '{lower}' as lower;"));
        }
        let visible: BTreeSet<_> = models
            .iter()
            .filter(|(name, model)| model.tags.contains(tag) && !lowering.contains_key(*name))
            .map(|(_, model)| model.tags.len() == 1)
            .collect();
        for (local, name) in [(true, stem.as_str()), (false, "shared")] {
            if visible.contains(&local) {
                let model = relative(&file, &format!("{model_directory}/{name}.dart"));
                directives.extend([format!("import '{model}';"), format!("export '{model}';")]);
            }
        }
        let directives = directives.join("\n");
        let file_import = relative(&config.root_file, &file);
        imports.push(format!("import '{file_import}';"));
        accessors.push(format!(
            "late final {} = {name}(_dio, baseUrl: _baseUrl);",
            camel(tag)
        ));
        files.insert(file, format!("{GENERATED}\n{directives}\nclass {name}(super.dio, {{super.baseUrl}}) extends RestApiClient {{\n{methods}\n}}\n"));
    }
    let imports = imports.join("\n");
    let accessors = accessors.join("\n");
    let version = dart_string(version);
    ensure!(
        files.insert(config.root_file.clone(), format!(
            "{GENERATED}\nimport 'package:dio/dio.dart';\n{imports}\nclass {root} {{\n  {root}(this._dio, {{String? baseUrl}}) : _baseUrl = baseUrl;\n  final Dio _dio;\n  final String? _baseUrl;\n  static String get version => {version};\n  {accessors}\n}}\n"
        )).is_none(),
        "root file conflicts with generated client"
    );
    Ok(files)
}
