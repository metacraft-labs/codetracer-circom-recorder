//! The input signals of a circuit, read from the JSON file that Circom's own
//! witness calculator and snarkjs take:
//!
//! ```json
//! { "a": "3", "b": ["-1", 7], "p": { "x": 1, "y": 2 } }
//! ```
//!
//! A number is a decimal or `0x` string, or a JSON integer. A negative number
//! stands for its value in the prime field.

use eyre::{eyre, Context, Result};
use num_bigint::BigUint;
use serde_json::Value as Json;

use crate::evaluator::{leaf_count, Value};
use crate::field::Field;

/// JavaScript, and so snarkjs, reads larger JSON numbers inexactly.
const MAX_JSON_INTEGER: u64 = (1 << 53) - 1;

/// Give the input signals in `shapes` their values from `json`. Every signal
/// needs a value of its shape, and every value a signal.
pub fn parse_inputs(
    json: &str,
    shapes: &[(String, Value)],
    field: &Field,
) -> Result<Vec<(String, Value)>> {
    let json: Json = serde_json::from_str(json).with_context(|| "the input is not valid JSON")?;
    let Json::Object(given) = json else {
        return Err(eyre!("the input must be a JSON object of signal values"));
    };
    if let Some(name) = given.keys().find(|n| shapes.iter().all(|(s, _)| s != *n)) {
        return Err(eyre!("the circuit has no input signal `{name}`"));
    }
    shapes
        .iter()
        .map(|(name, shape)| {
            let value = given
                .get(name)
                .ok_or_else(|| eyre!("input signal `{name}` has no value"))?;
            Ok((name.clone(), read(name, value, shape, field)?))
        })
        .collect()
}

fn read(name: &str, json: &Json, shape: &Value, field: &Field) -> Result<Value> {
    match (shape, json) {
        (Value::Array(shapes), Json::Array(items)) => {
            // Circom also takes the elements of nested arrays in one flat list.
            let flat = shapes.iter().any(|s| matches!(s, Value::Array(_)))
                && !items.iter().any(Json::is_array);
            if flat && items.len() == leaf_count(shape) {
                let mut items = items.iter();
                return read_flat(name, &mut items, shape, field);
            }
            if items.len() != shapes.len() {
                return Err(eyre!(
                    "input `{name}` needs {} values, got {}",
                    shapes.len(),
                    items.len()
                ));
            }
            let items = shapes.iter().zip(items).enumerate();
            let items = items
                .map(|(i, (shape, item))| read(&format!("{name}[{i}]"), item, shape, field))
                .collect::<Result<_>>()?;
            Ok(Value::Array(items))
        }
        (Value::Bus { bus, fields }, Json::Object(given)) => {
            if let Some(extra) = given.keys().find(|n| fields.iter().all(|(f, _)| f != *n)) {
                return Err(eyre!("input `{name}`: bus `{bus}` has no field `{extra}`"));
            }
            let fields = fields
                .iter()
                .map(|(field_name, shape)| {
                    let full = format!("{name}.{field_name}");
                    let item = given
                        .get(field_name)
                        .ok_or_else(|| eyre!("input `{full}` has no value"))?;
                    Ok((field_name.clone(), read(&full, item, shape, field)?))
                })
                .collect::<Result<_>>()?;
            Ok(Value::Bus {
                bus: bus.clone(),
                fields,
            })
        }
        (Value::Array(_), _) => Err(eyre!("input `{name}` needs an array")),
        (Value::Bus { .. }, _) => Err(eyre!("input `{name}` needs an object")),
        _ => Ok(Value::Int(number(name, json, field)?)),
    }
}

fn read_flat<'j>(
    name: &str,
    items: &mut impl Iterator<Item = &'j Json>,
    shape: &Value,
    field: &Field,
) -> Result<Value> {
    if let Value::Array(shapes) = shape {
        let values = shapes.iter().map(|s| read_flat(name, items, s, field));
        return Ok(Value::Array(values.collect::<Result<_>>()?));
    }
    let item = items.next().expect("the caller counted the values");
    read(name, item, shape, field)
}

fn number(name: &str, json: &Json, field: &Field) -> Result<BigUint> {
    let text = match json {
        Json::String(text) => text.trim().to_string(),
        Json::Number(n) => {
            let size = n.as_u64().or_else(|| n.as_i64().map(i64::unsigned_abs));
            if size.is_none_or(|size| size > MAX_JSON_INTEGER) {
                return Err(eyre!(
                    "input `{name}`: write {n} as a string; JSON readers round such numbers"
                ));
            }
            n.to_string()
        }
        _ => return Err(eyre!("input `{name}` needs a number, got {json}")),
    };
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.as_str()),
    };
    let (digits, radix) = match digits.strip_prefix("0x") {
        Some(rest) if !negative => (rest, 16),
        _ => (digits, 10),
    };
    let only_digits = !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
    let value = only_digits
        .then(|| BigUint::parse_bytes(digits.as_bytes(), radix))
        .flatten()
        .ok_or_else(|| eyre!("input `{name}`: `{text}` is not an integer"))?;
    let value = field.reduce(value);
    Ok(if negative { field.neg(&value) } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shapes() -> Vec<(String, Value)> {
        let row = Value::Array(vec![Value::Unset; 2]);
        vec![
            ("a".to_string(), Value::Unset),
            ("m".to_string(), Value::Array(vec![row; 2])),
        ]
    }

    fn parse(json: &str) -> Result<Vec<(String, Value)>> {
        parse_inputs(json, &shapes(), &Field::default())
    }

    fn numbers(json: &str) -> Vec<BigUint> {
        let values = parse(json).expect("valid input");
        let leaves = values
            .iter()
            .flat_map(|(name, value)| crate::evaluator::value_leaves(name, value));
        leaves.map(|(_, v)| v).collect()
    }

    #[test]
    fn numbers_keep_every_digit() {
        let p = Field::default().prime().clone();
        assert_eq!(
            numbers(r#"{"a": "-1", "m": [["0x10", 2], ["36893488147419103232", 0]]}"#),
            [
                &p - 1u8,
                16u8.into(),
                2u8.into(),
                BigUint::from(1u8) << 65u32,
                0u8.into()
            ]
        );
        assert_eq!(
            numbers(r#"{"a": 1, "m": [2, 3, 4, 5]}"#),
            [1u8, 2, 3, 4, 5].map(BigUint::from)
        );
    }

    #[test]
    fn wrong_inputs_are_refused_by_name() {
        for (json, message) in [
            (r#"{"m": [[1, 2], [3, 4]]}"#, "`a` has no value"),
            (r#"{"a": 1, "m": [[1, 2]]}"#, "`m` needs 2 values, got 1"),
            (r#"{"a": 1, "m": 3}"#, "`m` needs an array"),
            (r#"{"a": 1.5, "m": [1, 2, 3, 4]}"#, "input `a`"),
            (r#"{"a": 9007199254740993, "m": [1, 2, 3, 4]}"#, "input `a`"),
            (r#"{"a": "1_0", "m": [1, 2, 3, 4]}"#, "not an integer"),
            (
                r#"{"a": 1, "m": [1, 2, 3, 4], "b": 1}"#,
                "no input signal `b`",
            ),
            ("[1]", "JSON object"),
        ] {
            let error = parse(json).expect_err(json).to_string();
            assert!(error.contains(message), "{json}: {error}");
        }
    }
}
