use std::io::Write;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

fn batch(input: &Value) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_openapi-compat"))
        .arg("batch")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn response(schema: Value) -> Value {
    json!({"content":{"application/json":{"schema":schema}}})
}

fn doc(operation: Value) -> Value {
    json!({"paths": {"/records": {"get":operation}}})
}

#[test]
fn reports_proofs_and_refutations_in_input_order() {
    let original = doc(json!({"responses":{"200":response(json!({"const":"blue"}))}}));
    let expanded = doc(json!({"responses":{"200":response(json!({"enum":["blue","orange"]}))}}));
    let result =
        batch(&json!({"server":expanded,"clients":[{"contract":expanded},{"contract":original}]}));
    assert_eq!(result.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value[0]["findings"][0]["verdict"], json!({"kind":"proven"}));
    assert_eq!(
        value[1]["findings"][0]["verdict"],
        json!({
            "kind":"refuted", "at":"GET /records response (200)", "reason":"\"orange\"",
        })
    );
}

#[test]
fn a_removed_optional_query_parameter_is_not_a_proof() {
    let responses = json!({"200":response(json!({"type":"string"}))});
    let filtered = doc(json!({
        "parameters":[{"name":"state","in":"query","schema":{"type":"string"}}],
        "responses":responses,
    }));
    let unfiltered = doc(json!({"responses":responses}));
    let result = batch(
        &json!({"server":unfiltered,"clients":[{"contract":unfiltered},{"contract":filtered}]}),
    );
    assert_eq!(result.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value[0]["findings"][0]["verdict"], json!({"kind":"proven"}));
    assert_eq!(value[1]["findings"][0]["verdict"]["kind"], "unknown");
}

#[test]
fn unsupported_schema_is_not_a_proof() {
    let input = doc(json!({"responses":{"200":response(json!({"allOf":[{"type":"integer"}]}))}}));
    let result = batch(&json!({"server":input,"clients":[{"contract":input}]}));
    assert_eq!(result.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value[0]["findings"][0]["verdict"]["kind"], "unknown");
}

#[test]
fn validates_consumer_operation_selection() {
    let mut input =
        doc(json!({"operationId":"list", "responses":{"200":response(json!({"type":"string"}))}}));
    input["x-client"] = json!(["other"]);
    let result =
        batch(&json!({"server":input,"clients":[{"contract":input,"idsExtension":"x-client"}]}));
    assert_eq!(result.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        value[0]["error"],
        "client contract is missing selected operation ids"
    );
}

#[test]
fn rejects_empty_batch_and_invalid_server() {
    let server = doc(json!({"responses":{"200":response(json!({"type":"string"}))}}));
    let empty = batch(&json!({"server":server,"clients":[]}));
    assert_eq!(empty.status.code(), Some(2));
    assert!(
        String::from_utf8(empty.stderr)
            .unwrap()
            .contains("no client contracts")
    );
    let malformed = batch(&json!({"server":{"paths":[]}, "clients":[{"contract":server}]}));
    assert_eq!(malformed.status.code(), Some(2));
    assert!(
        String::from_utf8(malformed.stderr)
            .unwrap()
            .contains("server contract")
    );
}

fn variant_schema(tag: &str) -> Value {
    json!({
        "type":"object", "required":["kind"],
        "properties":{"kind":{"type":"string","enum":[tag]}}
    })
}

fn filtered_contract(include_second: bool) -> Value {
    let mut variants = vec![json!({"$ref":"#/components/schemas/First"})];
    let mut mapping = json!({"first":"#/components/schemas/First"});
    if include_second {
        variants.push(json!({"$ref":"#/components/schemas/Second"}));
        mapping["second"] = json!("#/components/schemas/Second");
    }
    let mut document = doc(json!({
        "x-projection-filter":"categories",
        "parameters":[{
            "name":"categories","in":"query","required":true,
            "schema":{"type":"array","minItems":1,"items":{"type":"string"}}
        }],
        "responses":{"200":response(json!({"$ref":"#/components/schemas/Result"}))}
    }));
    document["components"]["schemas"] = json!({
        "Result":{
            "type":"object","required":["value"],
            "properties":{"value":{"$ref":"#/components/schemas/Choice"}}
        },
        "Choice":{"oneOf":variants,"discriminator":{"propertyName":"kind","mapping":mapping}},
        "First":variant_schema("first"),"Second":variant_schema("second"),
    });
    document
}

#[test]
fn proves_filtered_response_only_with_decoder_evidence() {
    let server = filtered_contract(true);
    let client = filtered_contract(false);
    let profile = json!({"projections":[{
        "extension":"x-projection-filter", "parameter":"categories",
        "operations":["GET /records"], "input":{"kind":"decoder"},
        "root":"Result", "targets":[{
            "path":[{"property":"value","component":"Choice"}],
            "selection":{"kind":"union","discriminator":"kind"}
        }]
    }]});
    let result = batch(&json!({
        "server":server, "profile":profile,
        "clients":[
            {"contract":client,"decoder":{"responseFilters":{"categories":["first"]}}},
            {"contract":client}
        ],
    }));
    assert_eq!(result.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(value[0]["findings"][0]["verdict"]["kind"], "proven");
    assert_eq!(value[1]["findings"][0]["verdict"]["kind"], "refuted");
}

fn problem_contract(status: i64) -> Value {
    let mut document = doc(json!({"responses":{
        "200":response(json!({"type":"string"})),
        status.to_string():{"content":{"application/problem+json":{"schema":{
            "oneOf":[{"$ref":"#/components/schemas/Conflict"}],
            "discriminator":{"propertyName":"code","mapping":{"in-use":"#/components/schemas/Conflict"}}
        }}}}
    }}));
    document["components"]["schemas"] = json!({
        "Problem": {
            "type":"object","required":["code","status"],
            "properties":{"code":{"type":"string"},"status":{"type":"integer"}}
        },
        "Conflict": {
            "type":"object","required":["code","status"],
            "properties":{"code":{"const":"in-use"},"status":{"const":status}}
        }
    });
    document
}

#[test]
fn detects_handled_problem_moving_to_another_status() {
    let result = batch(&json!({
        "server": problem_contract(422),
        "clients":[{"contract":problem_contract(409)}],
        "profile":{"problem":{
            "mediaType":"application/problem+json","baseSchema":"Problem",
            "statusField":"status","codeField":"code","handlers":{"409":{"codes":["in-use"]}}
        }}
    }));
    assert_eq!(result.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        value[0]["findings"][0]["verdict"],
        json!({
            "kind":"refuted","at":"GET /records (409)/in-use","reason":"in-use 409->422"
        })
    );
}
