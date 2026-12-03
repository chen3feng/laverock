//! Manifest parameter validation shared by the synth endpoint and the
//! audiobook editor. Both send raw form values keyed by parameter name; the
//! manifest declares the type, range and choice list.

use laverock_core::{CoreError, ParamKind, ParamSpec};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// Resolve raw form values into typed engine parameters. Missing values take
/// the manifest default; unknown names and out-of-range values are rejected.
pub(crate) fn resolve(
    specs: &[ParamSpec],
    raw: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Value>, CoreError> {
    let mut out = BTreeMap::new();
    for spec in specs {
        let ParamSpec {
            name,
            kind,
            options,
            default,
            ..
        } = spec;
        let value = match raw.get(name) {
            Some(v) if !v.trim().is_empty() => parse(spec, v.trim())?,
            _ => default.clone(),
        };
        if *kind == ParamKind::Choice {
            if let Value::String(choice) = &value {
                if !options.iter().any(|o| &o.value == choice) {
                    return Err(CoreError::BadRequest(format!("{name}: invalid option")));
                }
            }
        }
        out.insert(name.clone(), value);
    }
    let known: HashSet<&str> = specs.iter().map(|p| p.name.as_str()).collect();
    if let Some(name) = raw.keys().map(String::as_str).find(|n| !known.contains(n)) {
        return Err(CoreError::BadRequest(format!("unknown parameter: {name}")));
    }
    Ok(out)
}

/// Speed and step count live in the parameter list and also as typed fields
/// on the synthesis request. Both callers resolve them here so the synth
/// page and audiobooks cannot drift.
pub(crate) fn speed_and_steps(
    params: &BTreeMap<String, Value>,
    defaults: &laverock_core::SynthDefaults,
) -> (f32, i32) {
    let speed = params
        .get("speed")
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .unwrap_or(defaults.speed);
    let num_steps = params
        .get("num_steps")
        .and_then(Value::as_i64)
        .map(|v| v as i32)
        .unwrap_or(defaults.num_steps);
    (speed, num_steps)
}

fn parse(spec: &ParamSpec, raw: &str) -> Result<Value, CoreError> {
    let name = &spec.name;
    let range_ok = |n: f64| -> bool {
        spec.min
            .as_ref()
            .and_then(|v| v.as_f64())
            .is_none_or(|min| n >= min)
            && spec
                .max
                .as_ref()
                .and_then(|v| v.as_f64())
                .is_none_or(|max| n <= max)
    };
    let value = match spec.kind {
        ParamKind::Float => {
            let n: f64 = raw
                .parse()
                .map_err(|_| CoreError::BadRequest(format!("{name}: expected a number")))?;
            if !range_ok(n) {
                return Err(CoreError::BadRequest(format!("{name}: out of range")));
            }
            serde_json::json!(n)
        }
        ParamKind::Int => {
            let n: i64 = raw
                .parse()
                .map_err(|_| CoreError::BadRequest(format!("{name}: expected an integer")))?;
            if !range_ok(n as f64) {
                return Err(CoreError::BadRequest(format!("{name}: out of range")));
            }
            serde_json::json!(n)
        }
        ParamKind::Bool => serde_json::json!(matches!(
            raw.to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        )),
        ParamKind::Choice => Value::String(raw.to_string()),
        ParamKind::Text | ParamKind::TextArea => {
            // Free-form text: bounded so a stray paste cannot bloat the
            // request or the engine command line. Lyrics for a full song
            // comfortably fit in 4000 characters.
            const MAX_TEXT_PARAM: usize = 4000;
            let text = raw.trim();
            if text.chars().count() > MAX_TEXT_PARAM {
                return Err(CoreError::BadRequest(format!(
                    "{name}: text is too long ({MAX_TEXT_PARAM} characters max)"
                )));
            }
            Value::String(text.to_string())
        }
    };
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use laverock_core::{Localized, ParamOption};

    fn spec(name: &str, kind: ParamKind, default: Value) -> ParamSpec {
        ParamSpec::new(name, "", kind, default, "")
    }

    fn choice(name: &str, values: &[&str]) -> ParamSpec {
        let mut spec = spec(
            name,
            ParamKind::Choice,
            Value::String(values.first().copied().unwrap_or("").to_string()),
        );
        spec.options = values
            .iter()
            .map(|value| ParamOption {
                label: Localized::Text((*value).to_string()),
                value: (*value).to_string(),
            })
            .collect();
        spec
    }

    #[test]
    fn resolves_defaults_and_overrides() {
        let specs = vec![
            spec("speed", ParamKind::Float, serde_json::json!(1.0)),
            choice("speaker", &["Vivian", "Serena"]),
        ];
        let raw = BTreeMap::from([("speaker".to_string(), "Serena".to_string())]);
        let params = resolve(&specs, &raw).unwrap();
        assert_eq!(params["speed"], serde_json::json!(1.0));
        assert_eq!(params["speaker"], serde_json::json!("Serena"));
    }

    #[test]
    fn rejects_unknown_names_and_bad_choices() {
        let specs = vec![choice("speaker", &["Vivian"])];
        let raw = BTreeMap::from([("nope".to_string(), "1".to_string())]);
        assert!(resolve(&specs, &raw).is_err());
        let raw = BTreeMap::from([("speaker".to_string(), "Nobody".to_string())]);
        assert!(resolve(&specs, &raw).is_err());
    }
}
