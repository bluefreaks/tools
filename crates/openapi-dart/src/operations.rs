use crate::model::{
    Kind, Wire, camel, contains_word, identifier, keys, object, pascal, pointer, snake, text,
};
use crate::registry::Registry;
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

const RESERVED: &str = "assert break case catch class const continue default do else enum extends false final finally for if in is new null rethrow return super switch this throw true try var void while with";
const CLIENT_PARAMETERS: &str =
    "body extras onSendProgress contentLength dio baseUrl request response wire encodePathSegment";

pub(crate) struct Operation<'a> {
    pub(crate) tag: &'a str,
    pub(crate) id: &'a str,
    pub(crate) method: &'a str,
    pub(crate) path: &'a str,
    pub(crate) parameters: Vec<Parameter<'a>>,
    pub(crate) body: Option<(Wire, bool)>,
    pub(crate) response: Option<Wire>,
    pub(crate) statuses: Vec<u16>,
    pub(crate) timeout_ms: Option<u64>,
}

pub(crate) struct Parameter<'a> {
    pub(crate) name: &'a str,
    pub(crate) dart: String,
    pub(crate) location: &'a str,
    pub(crate) wire: Wire,
    pub(crate) required: bool,
    pub(crate) default: Option<String>,
}

#[derive(PartialEq)]
struct Media<'a> {
    schema: &'a Value,
    binary: bool,
}

fn media<'a>(value: &'a Value, at: &str) -> Result<Media<'a>> {
    let content = object(value, at)?;
    ensure!(content.len() == 1, "{at}: expected one media type");
    let (key, body) = content.iter().next().context("missing media type")?;
    ensure!(
        matches!(
            key.as_str(),
            "application/json" | "application/octet-stream"
        ),
        "{at}: unsupported media type {key}"
    );
    let schema = body
        .get("schema")
        .with_context(|| format!("{at}: missing schema"))?;
    object(schema, at)?;
    Ok(Media {
        schema,
        binary: key == "application/octet-stream",
    })
}

fn wire(
    registry: &mut Registry<'_>,
    source: Media<'_>,
    at: &str,
    id: &str,
    tag: &str,
    request: bool,
) -> Result<Wire> {
    let media = if source.binary {
        "application/octet-stream"
    } else {
        "application/json"
    };
    let at = pointer(at, media);
    let name = format!(
        "{}{}",
        pascal(id),
        if request { "Request" } else { "Response" }
    );
    let ty = registry.read(source.schema, &pointer(&at, "schema"), &name, tag, request)?;
    let binary = matches!(ty.kind, Kind::Scalar("binary", _));
    ensure!(!binary || !ty.nullable, "{at}: nullable binary");
    ensure!(
        !(request || source.binary) || binary == source.binary,
        "{at}: incompatible binary media type"
    );
    Ok(ty)
}

struct Responses<'a> {
    statuses: Vec<u16>,
    success: Option<(String, Media<'a>)>,
}

fn responses<'a>(value: &'a Value, at: &str, method: &str) -> Result<Responses<'a>> {
    let replies = object(value, at)?;
    let mut sorted: Vec<_> = replies.iter().collect();
    sorted.sort_by_key(|(left, _)| *left);
    let mut statuses = Vec::new();
    let mut success = None;
    let mut saw_success = false;
    let mut upgrade = false;
    for (code, response) in sorted {
        let at = pointer(at, code);
        let number = code
            .parse::<u16>()
            .ok()
            .filter(|code| (100..=599).contains(code))
            .filter(|_| code.len() == 3)
            .with_context(|| format!("{at}: invalid HTTP status"))?;
        let response = object(response, &at)?;
        keys(response, "description headers content", &at)?;
        ensure!(
            response.get("description").is_some_and(Value::is_string),
            "{at}: missing response description"
        );
        let content_at = pointer(&at, "content");
        let content = response.get("content");
        match number {
            200..=299 => {
                let body = content
                    .map(|content| media(content, &content_at))
                    .transpose()?;
                ensure!(
                    number != 204 || body.is_none(),
                    "{content_at}: 204 carries no body"
                );
                if saw_success {
                    ensure!(
                        success.as_ref().map(|(_, media)| media) == body.as_ref(),
                        "{at}: different success bodies"
                    );
                }
                success = body.map(|body| (content_at, body));
                saw_success = true;
                statuses.push(number);
            }
            304 if content.is_none() => {
                ensure!(
                    method == "get",
                    "{at}: 304 is only supported for GET operations"
                );
                statuses.push(304);
            }
            101 if content.is_none() => upgrade = true,
            416 if content.is_none() => {}
            400..=599 => {
                let content = content.context("missing problem content")?;
                let problem = &content["application/problem+json"]["schema"];
                let discriminator = &problem["discriminator"];
                ensure!(
                    content
                        .as_object()
                        .is_some_and(|content| content.len() == 1)
                        && discriminator["propertyName"] == "code"
                        && discriminator["mapping"]
                            .as_object()
                            .is_some_and(|entries| entries.values().all(Value::is_string))
                        && problem["oneOf"]
                            .as_array()
                            .is_some_and(|items| !items.is_empty()
                                && items.iter().all(|item| item["$ref"].is_string())),
                    "{content_at}: invalid problem response"
                );
            }
            _ => bail!("{at}: unsupported response"),
        }
    }
    ensure!(
        upgrade == statuses.is_empty(),
        "{at}: expected REST success or a WebSocket upgrade"
    );
    ensure!(
        !statuses.contains(&304) || (success.is_some() && statuses.contains(&200)),
        "{at}: 304 requires a 200 response with a representation"
    );
    Ok(Responses { statuses, success })
}

fn required(value: Option<&Value>, at: &str) -> Result<bool> {
    value
        .map(|value| {
            value
                .as_bool()
                .with_context(|| format!("{at}: expected boolean"))
        })
        .transpose()
        .map(|value| value.unwrap_or(false))
}

fn scalar_parameter(ty: &Wire) -> bool {
    !ty.nullable
        && matches!(
            ty.kind,
            Kind::Scalar("integer" | "number" | "string" | "boolean" | "date-time", _)
                | Kind::Ref {
                    enumeration: true,
                    ..
                }
        )
}

fn parameters<'a>(
    value: Option<&'a Value>,
    registry: &mut Registry<'_>,
    at: &str,
    path: &str,
    tag: &str,
    placeholders: &Regex,
) -> Result<Vec<Parameter<'a>>> {
    let mut remaining: BTreeSet<_> = placeholders
        .captures_iter(path)
        .map(|capture| capture.get(1).unwrap().as_str())
        .collect();
    let mut names = HashSet::new();
    let mut result = Vec::new();
    let parameters = value
        .map(|value| {
            value
                .as_array()
                .map(Vec::as_slice)
                .context("parameters must be an array")
        })
        .transpose()?
        .unwrap_or_default();
    for (index, parameter) in parameters.iter().enumerate() {
        let at = pointer(at, index.to_string());
        let parameter = object(parameter, &at)?;
        keys(parameter, "name in required description schema", &at)?;
        let name = text(parameter.get("name").unwrap_or(&Value::Null), &at)?;
        let dart = camel(name);
        ensure!(
            name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && name
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
                && !contains_word(CLIENT_PARAMETERS, &dart)
                && !contains_word(RESERVED, &dart)
                && names.insert(dart.clone()),
            "{at}/name: conflicting or invalid parameter"
        );
        let location = text(parameter.get("in").unwrap_or(&Value::Null), &at)?;
        ensure!(
            matches!(location, "path" | "header" | "query"),
            "{at}/in: unsupported parameter location"
        );
        let required = required(parameter.get("required"), &at)?;
        ensure!(
            location != "path" || (required && remaining.remove(name)),
            "{at}: expected a required path placeholder"
        );
        let schema_at = pointer(&at, "schema");
        let mut schema =
            object(parameter.get("schema").unwrap_or(&Value::Null), &schema_at)?.clone();
        let default = schema.shift_remove("default");
        let wire = registry.read(&Value::Object(schema), &schema_at, &pascal(name), tag, true)?;
        let scalar = match &wire.kind {
            Kind::Array { item, .. } if location == "query" => {
                !wire.nullable && scalar_parameter(item)
            }
            _ => scalar_parameter(&wire),
        };
        ensure!(scalar, "{schema_at}: unsupported parameter type");
        if let Some(value) = &default {
            ensure!(
                !required
                    && matches!(wire.kind, Kind::Scalar("integer", _))
                    && value
                        .as_f64()
                        .is_some_and(|number| number.fract() == 0.0
                            && number.abs() <= 9_007_199_254_740_991.0),
                "{schema_at}/default: expected optional integer"
            );
        }
        result.push(Parameter {
            name,
            dart,
            location,
            wire,
            required,
            default: default.as_ref().map(crate::model::literal),
        });
    }
    ensure!(remaining.is_empty(), "{at}: missing path parameter");
    Ok(result)
}

pub(crate) fn read<'a>(
    specification: &'a Value,
    exclusions: &[String],
    registry: &mut Registry<'_>,
    timeout_extension: &str,
    operation_extensions: &[String],
) -> Result<Vec<Operation<'a>>> {
    let path_template = Regex::new(r"^(?:/(?:[A-Za-z0-9_.-]+|\{[A-Za-z][A-Za-z0-9_]*\}))+$")?;
    let placeholders = Regex::new(r"\{([A-Za-z][A-Za-z0-9_]*)\}")?;
    let mut available = HashSet::new();
    if let Some(tags) = specification.get("tags") {
        for tag in tags.as_array().context("expected declared tags")? {
            available.insert(text(&tag["name"], "/tags/name")?);
        }
    }
    let exclusions: HashSet<_> = exclusions.iter().map(String::as_str).collect();
    let allowed = format!(
        "operationId tags parameters summary description security requestBody responses {timeout_extension} {}",
        operation_extensions.join(" ")
    );
    let mut result = Vec::new();
    let mut names = HashMap::new();
    for (path, path_item) in object(&specification["paths"], "/paths")? {
        let at = pointer("/paths", path);
        for (method, value) in object(path_item, &at)? {
            let at = pointer(&at, method);
            let operation = object(value, &at)?;
            let tag = operation
                .get("tags")
                .and_then(Value::as_array)
                .filter(|tags| tags.len() == 1)
                .and_then(|tags| tags[0].as_str())
                .with_context(|| format!("{at}/tags: expected one tag"))?;
            available.insert(tag);
            if exclusions.contains(tag) {
                continue;
            }
            ensure!(
                path_template.is_match(path),
                "{at}: unsupported path template"
            );
            ensure!(
                matches!(method.as_str(), "get" | "post" | "put" | "delete" | "head"),
                "{at}: unsupported method"
            );
            keys(operation, &allowed, &at)?;
            ensure!(
                tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    && tag
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b' ' || byte == b'-')
                    && !contains_word(RESERVED, &camel(tag))
                    && names.entry(snake(tag)).or_insert(tag) == &tag,
                "{at}/tags: conflicting client name"
            );
            let id = text(&value["operationId"], &pointer(&at, "operationId"))?;
            ensure!(
                identifier(id)
                    && id.as_bytes()[0].is_ascii_lowercase()
                    && !contains_word(RESERVED, id)
                    && id != "request",
                "{at}/operationId: invalid or reserved method"
            );
            let timeout_ms = operation
                .get(timeout_extension)
                .map(|value| {
                    value
                        .as_u64()
                        .filter(|value| *value > 0 && *value <= 9_007_199_254_740_991)
                        .with_context(|| format!("{at}/{timeout_extension}: invalid timeout"))
                })
                .transpose()?;
            let Responses { statuses, success } =
                responses(&value["responses"], &pointer(&at, "responses"), method)?;
            let request_at = pointer(&at, "requestBody");
            let request = operation
                .get("requestBody")
                .map(|value| {
                    let body = object(value, &request_at)?;
                    keys(body, "content required description", &request_at)?;
                    let content_at = pointer(&request_at, "content");
                    let content = body
                        .get("content")
                        .with_context(|| format!("{content_at}: missing content"))?;
                    Ok::<_, anyhow::Error>((
                        media(content, &content_at)?,
                        required(body.get("required"), &request_at)?,
                        content_at,
                    ))
                })
                .transpose()?;
            if statuses.is_empty() {
                continue;
            }
            let body = request
                .map(|(source, required, at)| {
                    wire(registry, source, &at, id, tag, true).map(|wire| (wire, required))
                })
                .transpose()?;
            let response = success
                .map(|(at, source)| wire(registry, source, &at, id, tag, false))
                .transpose()?;
            let parameters = parameters(
                operation.get("parameters"),
                registry,
                &pointer(&at, "parameters"),
                path,
                tag,
                &placeholders,
            )?;
            result.push(Operation {
                tag,
                id,
                method,
                path,
                parameters,
                body,
                response,
                statuses,
                timeout_ms,
            });
        }
    }
    if let Some(missing) = exclusions.difference(&available).min() {
        bail!("/excludeTags/{missing}: tag does not exist in OpenAPI");
    }
    Ok(result)
}
