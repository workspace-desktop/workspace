//! A few things that have to come out as JavaScript writes them, because the old check was
//! written in it and the website reads its reports.

use chrono::{DateTime, Local, NaiveDate};
use serde_json::Value;

/// `v.toFixed(digits)`: a tie goes up, not to the even digit.
pub fn fixed(v: f64, digits: usize) -> String {
    // 80 places write out every double of the sizes here exactly.
    let exact = format!("{:.80}", v.abs());
    let dot = exact.find('.').unwrap_or(exact.len());
    let end = if digits == 0 { dot } else { dot + 1 + digits };
    let up = exact
        .as_bytes()
        .get(dot + 1 + digits)
        .is_some_and(|b| *b >= b'5');
    let mut out: Vec<u8> = exact.as_bytes()[..end].to_vec();
    if up {
        let mut at = out.len();
        loop {
            if at == 0 {
                out.insert(0, b'1');
                break;
            }
            at -= 1;
            match out[at] {
                b'.' => {}
                b'9' => out[at] = b'0',
                _ => {
                    out[at] += 1;
                    break;
                }
            }
        }
    }
    let text = String::from_utf8_lossy(&out).into_owned();
    if v < 0.0 { format!("-{text}") } else { text }
}

/// A number as JSON.stringify writes it: 1 and not 1.0.
pub fn number(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9e15 {
        Value::from(v as i64)
    } else {
        serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)
    }
}

/// `${v}` for a value from outside.
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => match n.as_f64() {
            Some(f) => number(f).to_string(),
            None => n.to_string(),
        },
        Value::Null => "undefined".into(),
        other => other.to_string(),
    }
}

/// Whether JavaScript takes it for true.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `Number(text)` for what the kernel writes: whole numbers, decimals and `0x` numbers.
pub fn parse(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0.0);
    }
    if let Some(hex) = text.strip_prefix("0x") {
        return u64::from_str_radix(hex, 16).ok().map(|n| n as f64);
    }
    text.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

pub fn upper(text: &str) -> String {
    upper_first(text)
}

/// "29 December at 13:00", in the time of this computer.
pub fn when(at: &str) -> String {
    DateTime::parse_from_rfc3339(at).map_or_else(
        |_| "an unknown day".into(),
        |d| {
            d.with_timezone(&Local)
                .format("%-d %B at %H:%M")
                .to_string()
        },
    )
}

/// "27 October 2022" for "2022-10-27".
pub fn long_day(day: &str) -> Option<String> {
    let day = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    Some(day.format("%-d %B %Y").to_string())
}

/// "October 2022" for "2022-10-27".
pub fn month(day: &str) -> Option<String> {
    let day = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    Some(day.format("%B %Y").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_like_javascript() {
        // What `toFixed` of SpiderMonkey and V8 gives.
        for (v, digits, want) in [
            (2.5, 0, "3"),
            (0.125, 2, "0.13"),
            (1.005, 2, "1.00"),
            (9.96, 1, "10.0"),
            (0.5, 0, "1"),
            (1.25, 1, "1.3"),
            (143.998, 1, "144.0"),
            (0.0, 1, "0.0"),
        ] {
            assert_eq!(fixed(v, digits), want, "{v}");
        }
        assert_eq!(number(3.0).to_string(), "3");
        assert_eq!(number(-0.0).to_string(), "0");
        assert_eq!(number(1.5).to_string(), "1.5");
    }
}
