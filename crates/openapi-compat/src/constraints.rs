use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::model::{Verdict, first_rejection, has};
use crate::schema::Mode;

pub(super) fn num(node: &Value, key: &str, default: f64) -> f64 {
    node[key].as_f64().unwrap_or(default)
}

pub(super) fn upper(node: &Value, key: &str) -> f64 {
    num(node, key, f64::INFINITY)
}

fn bound(node: &Value, upper: bool, integer: bool) -> (f64, bool) {
    let (sign, inf, inclusive, exclusive) = if upper {
        (-1.0, f64::INFINITY, "maximum", "exclusiveMaximum")
    } else {
        (1.0, f64::NEG_INFINITY, "minimum", "exclusiveMinimum")
    };
    let (i, e) = (num(node, inclusive, inf), num(node, exclusive, inf));
    let safe = |n: f64| n.abs() < 9e15;
    let fi = if integer && safe(i) {
        (sign * i).ceil() * sign
    } else {
        i
    };
    let fe = if integer && safe(e) {
        ((sign * e).floor() + 1.0) * sign
    } else {
        e
    };
    let use_exclusive = sign * fe >= sign * fi && e != inf;
    if use_exclusive {
        (fe, !integer || !safe(e))
    } else {
        (fi, false)
    }
}

pub(super) fn number_bounds(a: &Value, b: &Value, at: &str, int: bool) -> Verdict {
    let ((al, alo), (ah, aho)) = (bound(a, false, int), bound(a, true, int));
    if al > ah || (al == ah && (alo || aho)) {
        return Verdict::Proven;
    }
    let ((bl, blo), (bh, bho)) = (bound(b, false, int), bound(b, true, int));
    first_rejection(
        [
            (al < bl || (al == bl && blo && !alo), "lower"),
            (ah > bh || (ah == bh && bho && !aho), "upper"),
        ],
        at,
    )
}

fn regex_js(pattern: &str) -> Result<regress::Regex, regress::Error> {
    regress::Regex::with_flags(pattern, "u")
}

fn pattern_max(pattern: &str) -> f64 {
    static ESCAPES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\\(?:u[0-9a-fA-F]{4}|x[0-9a-fA-F]{2}|[dwsfnrtv0^$\\.*+?()\[\]{}|/\-])")
            .unwrap()
    });
    static CLASSES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^^\]]+\]").unwrap());
    static ATOMS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r".\{(\d+)(?:,(\d*))?\}|.\?|.").unwrap());
    if pattern.len() < 2
        || !pattern.starts_with('^')
        || !pattern.ends_with('$')
        || regex_js(pattern).is_err()
    {
        return f64::INFINITY;
    }
    let escaped = ESCAPES.replace_all(&pattern[1..pattern.len() - 1], "a");
    let simple = CLASSES.replace_all(&escaped, "a");
    if simple.contains(['\\', '[', ']', '(', ')', '.', '*', '+', '|']) {
        return f64::INFINITY;
    }
    ATOMS
        .captures_iter(&simple)
        .map(|cap| {
            let limit = cap.get(2).or_else(|| cap.get(1));
            limit.map_or(1.0, |v| v.as_str().parse().unwrap_or(f64::INFINITY))
        })
        .sum()
}

pub(super) fn string_bounds(a: &Value, b: &Value, at: &str, mode: Mode) -> Verdict {
    let max = upper(b, "maxLength");
    let len = first_rejection(
        [
            (num(a, "minLength", 0.0) < num(b, "minLength", 0.0), "min"),
            (
                upper(a, "maxLength") > max
                    && a["pattern"]
                        .as_str()
                        .is_none_or(|pattern| pattern_max(pattern) > max),
                "max",
            ),
        ],
        at,
    );
    len.then(|| {
        if has(b, "pattern") && b["pattern"] != a["pattern"] {
            return Verdict::unknown(at, "pattern");
        }
        let Some(format) = b["format"].as_str() else {
            return Verdict::Proven;
        };
        if a["format"] == format {
            return Verdict::Proven;
        }
        if mode == Mode::Decoder
            && !has(a, "format")
            && ["binary", "date-time", "uuid"].contains(&format)
        {
            return Verdict::reject(at, format!("format {format}"));
        }
        Verdict::unknown(at, "format")
    })
}

pub(super) fn string_value(value: &str, node: &Value, at: &str, mode: Mode) -> Verdict {
    let codepoints = value.chars().count() as f64;
    let max = if mode == Mode::Decoder {
        codepoints
    } else {
        value.encode_utf16().count() as f64
    };
    if codepoints < num(node, "minLength", 0.0) || max > upper(node, "maxLength") {
        return Verdict::reject(at, "length");
    }
    if let Some(pattern) = node["pattern"].as_str() {
        match regex_js(pattern) {
            Ok(regex) if regex.find(value).is_none() => return Verdict::reject(at, "pattern"),
            Err(_) => return Verdict::unknown(at, "pattern"),
            Ok(_) => {}
        }
    }
    let Some(format) = node["format"].as_str() else {
        return Verdict::Proven;
    };
    let valid = match (mode, format) {
        (Mode::Decoder, "uuid") => {
            static UUID: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?i-u)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").unwrap()
            });
            UUID.is_match(value)
        }
        (Mode::Decoder, "date-time") => valid_date_time(value),
        _ => return Verdict::unknown(at, format!("format {format}")),
    };
    if valid {
        Verdict::Proven
    } else {
        Verdict::reject(at, format)
    }
}

fn valid_date_time(value: &str) -> bool {
    static DATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{4})-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])[Tt](?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]+)?(?:[Zz]|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])$").unwrap()
    });
    let Some(caps) = DATE.captures(value) else {
        return false;
    };
    let (mut year, month, day) = (
        caps[1].parse::<u32>().unwrap(),
        caps[2].parse::<u32>().unwrap(),
        caps[3].parse::<u32>().unwrap(),
    );
    if year < 100 {
        year += 1900;
    }
    let last = match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    day <= last
}
