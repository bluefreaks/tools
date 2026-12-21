use serde_json::Value;

pub fn is_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

pub fn has_unknown(value: &Value) -> bool {
    match value {
        Value::Bool(value) => *value,
        Value::Object(object) => object.values().any(has_unknown),
        Value::Array(array) => array.iter().any(has_unknown),
        _ => false,
    }
}

fn single(value: &Value) -> Option<&Value> {
    let [value] = value.as_array()?.as_slice() else {
        return None;
    };
    value.is_object().then_some(value)
}

fn container(template: &Value) -> Option<&Value> {
    single(&single(&single(template)?["template"])?["containers"])
}

pub fn image_swap(
    before: &Value,
    after: &Value,
    image_prefix: &str,
    target_digest: Option<&str>,
) -> Vec<&'static str> {
    let image = |value| container(value).and_then(|c| c["image"].as_str());
    let (Some(old), Some(new)) = (image(before), image(after)) else {
        return vec!["invalid single-container template"];
    };
    let valid = |reference: &str| reference.strip_prefix(image_prefix).is_some_and(is_digest);
    let target_matches = match target_digest {
        Some(digest) => new.strip_prefix(image_prefix) == Some(digest),
        None => valid(new),
    };
    let mut expected = before.clone();
    expected[0]["template"][0]["containers"][0]["image"] = Value::String(new.to_owned());
    [
        (valid(old), "unexpected prior image"),
        (target_matches, "target image mismatch"),
        (old != new, "update did not change image"),
        (expected == *after, "non-image template mutation"),
    ]
    .into_iter()
    .filter_map(|(passes, error)| (!passes).then_some(error))
    .collect()
}
