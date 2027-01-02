//! Writes JSON the way `JSON.stringify(value, null, 2)` does, so that both Settings apps give the
//! same file for the same change.

use serde_json::{Map, Number, Value};
use std::fmt::Write;

/// `value` as the text of a settings file, with the newline at the end.
pub fn file_text(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0);
    out.push('\n');
    out
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(it) => out.push_str(if *it { "true" } else { "false" }),
        Value::Number(it) => write_number(out, it),
        Value::String(it) => write_string(out, it),
        Value::Array(items) => {
            let items = items.iter().map(|value| (None, value));
            write_all(out, ['[', ']'], items, depth);
        }
        Value::Object(map) => {
            let items = ordered(map)
                .into_iter()
                .map(|(key, value)| (Some(key), value));
            write_all(out, ['{', '}'], items, depth);
        }
    }
}

fn write_all<'a>(
    out: &mut String,
    [open, close]: [char; 2],
    items: impl ExactSizeIterator<Item = (Option<&'a str>, &'a Value)>,
    depth: usize,
) {
    out.push(open);
    let is_empty = items.len() == 0;
    for (at, (key, value)) in items.enumerate() {
        if at > 0 {
            out.push(',');
        }
        out.push('\n');
        indent(out, depth + 1);
        if let Some(key) = key {
            write_string(out, key);
            out.push_str(": ");
        }
        write_value(out, value, depth + 1);
    }
    if !is_empty {
        out.push('\n');
        indent(out, depth);
    }
    out.push(close);
}

fn indent(out: &mut String, depth: usize) {
    out.extend(std::iter::repeat_n("  ", depth));
}

fn write_string(out: &mut String, text: &str) {
    // serde_json escapes the same characters as JavaScript, in the same way.
    out.push_str(&serde_json::to_string(text).expect("a string can always be written"));
}

/// JavaScript lists keys that are array indexes first, from small to large.
fn ordered(map: &Map<String, Value>) -> Vec<(&str, &Value)> {
    let index = |key: &str| {
        let is_plain = key == "0" || !key.starts_with('0');
        let is_digits = !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit());
        (is_plain && is_digits)
            .then(|| key.parse::<u32>().ok())
            .flatten()
            .filter(|n| *n < u32::MAX)
    };
    let mut numbers: Vec<(u32, &str, &Value)> = Vec::new();
    let mut names = Vec::new();
    for (key, value) in map {
        match index(key) {
            Some(n) => numbers.push((n, key, value)),
            None => names.push((key.as_str(), value)),
        }
    }
    numbers.sort_by_key(|(n, ..)| *n);
    let numbers = numbers.into_iter().map(|(_, key, value)| (key, value));
    numbers.chain(names).collect()
}

/// `Number::toString` of ECMAScript. Every number in JavaScript is a double.
fn write_number(out: &mut String, number: &Number) {
    let value = number.as_f64().unwrap_or(f64::NAN);
    if !value.is_finite() {
        out.push_str("null");
        return;
    }
    if value == 0.0 {
        out.push('0');
        return;
    }
    if value < 0.0 {
        out.push('-');
    }
    // The shortest digits that give the number back, such as "1.25e1".
    let short = format!("{:e}", value.abs());
    let (mantissa, exponent) = short.split_once('e').expect("{:e} has an exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let count = digits.len() as i32;
    // Where the decimal point is, counted from the start of the digits.
    let point = exponent.parse::<i32>().expect("{:e} has a number there") + 1;
    if count <= point && point <= 21 {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (point - count) as usize));
    } else if 0 < point && point <= 21 {
        let (whole, part) = digits.split_at(point as usize);
        let _ = write!(out, "{whole}.{part}");
    } else if -6 < point && point <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-point) as usize));
        out.push_str(&digits);
    } else {
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        let sign = if point > 0 { '+' } else { '-' };
        let _ = write!(out, "{first}{dot}{rest}e{sign}{}", (point - 1).abs());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_javascript() {
        let text = r#"{"b":1.0,"a":[0.1,1e21,1e-7,0.000001,-0.0,12345678901234567890,2.5e-10],"10":{},"2":[],"01":"\u001b€\n"}"#;
        let value: Value = serde_json::from_str(text).unwrap();
        // The output of JSON.stringify(JSON.parse(text), null, 2).
        let expected = "{\n  \"2\": [],\n  \"10\": {},\n  \"b\": 1,\n  \"a\": [\n    0.1,\n    1e+21,\n    1e-7,\n    0.000001,\n    0,\n    12345678901234567000,\n    2.5e-10\n  ],\n  \"01\": \"\\u001b€\\n\"\n}\n";
        assert_eq!(file_text(&value), expected);
    }
}
