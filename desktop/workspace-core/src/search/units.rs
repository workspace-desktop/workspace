//! Unit and currency conversion for the overview's search ("100 km",
//! "30 c in f", "20 usd in eur").
//!
//! A Rust copy of `desktop/workspace-search/units.js`. Both read
//! `desktop/workspace-search/data/units.json` (built in here) and run the cases in
//! `desktop/workspace-search/tests/fixtures/units-cases.json`, so a change here needs
//! the same change there.

use std::collections::HashMap;

use super::calc::{format_quantity, read_number, round_half_away, HUNDREDTHS_END};
use super::rates::Rates;

/// Longest query the converter looks at.
pub const MAX_QUERY: usize = 128;
const CONNECTORS: [&str; 6] = ["in", "to", "as", "into", "=", "->"];

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub category: String,
    pub id: String,
    pub symbol: String,
    pub factor: f64,
    pub offset: f64,
    pub to: String,
}

#[derive(Debug, Default)]
pub struct Units {
    by_name: HashMap<String, usize>,
    by_id: HashMap<String, usize>,
    list: Vec<Unit>,
}

#[derive(serde::Deserialize)]
struct RawUnit {
    id: String,
    symbol: String,
    factor: f64,
    offset: f64,
    to: String,
    names: Vec<String>,
}

#[derive(serde::Deserialize)]
struct RawTable {
    categories: serde_json::Map<String, serde_json::Value>,
}

/// A unit name as the table lists it: lowercase, ² and ³ as 2 and 3, no dots,
/// single spaces.
pub fn normalize_unit_name(s: &str) -> String {
    let s = s
        .to_lowercase()
        .replace('²', "2")
        .replace('³', "3")
        .replace('µ', "u")
        .replace('.', "")
        .replace("° ", "°");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Units {
    pub fn from_json(text: &str) -> Option<Units> {
        let raw: RawTable = serde_json::from_str(text).ok()?;
        let mut units = Units::default();
        for (category, list) in raw.categories {
            let list: Vec<RawUnit> = serde_json::from_value(list).ok()?;
            for u in list {
                let idx = units.list.len();
                units.by_id.insert(format!("{category}:{}", u.id), idx);
                for n in &u.names {
                    units.by_name.insert(normalize_unit_name(n), idx);
                }
                units.list.push(Unit {
                    category: category.clone(),
                    id: u.id,
                    symbol: u.symbol,
                    factor: u.factor,
                    offset: u.offset,
                    to: u.to,
                });
            }
        }
        Some(units)
    }

    /// The table shipped with the shell.
    pub fn builtin() -> &'static Units {
        static UNITS: std::sync::OnceLock<Units> = std::sync::OnceLock::new();
        UNITS.get_or_init(|| {
            Units::from_json(include_str!("../../../workspace-search/data/units.json"))
                .unwrap_or_default()
        })
    }

    fn by_id(&self, category: &str, id: &str) -> Option<Unit> {
        self.by_id
            .get(&format!("{category}:{id}"))
            .map(|&i| self.list[i].clone())
    }
}

fn currency_symbol(name: &str) -> Option<&'static str> {
    match name {
        "$" => Some("USD"),
        "€" => Some("EUR"),
        "£" => Some("GBP"),
        "¥" => Some("JPY"),
        _ => None,
    }
}

fn currency(code: &str) -> Unit {
    Unit {
        category: "currency".into(),
        id: code.into(),
        symbol: code.into(),
        factor: 1.0,
        offset: 0.0,
        to: if code == "EUR" {
            "USD".into()
        } else {
            "EUR".into()
        },
    }
}

fn resolve(text: &str, units: &Units, rates: Option<&Rates>) -> Option<Unit> {
    let name = normalize_unit_name(text);
    if name.is_empty() {
        return None;
    }
    if let Some(&i) = units.by_name.get(&name) {
        return Some(units.list[i].clone());
    }
    let rates = rates?;
    let code = currency_symbol(&name)
        .map(str::to_string)
        .unwrap_or_else(|| name.to_uppercase());
    (code == "EUR" || rates.rates.contains_key(&code)).then(|| currency(&code))
}

/// The number of a quantity query and the words after it.
pub fn parse_quantity_query(query: &str, dec: char) -> Option<(f64, Vec<String>)> {
    let mut s = query.trim();
    if s.is_empty() || s.chars().count() > MAX_QUERY {
        return None;
    }
    let mut sign = 1.0;
    if let Some(rest) = s.strip_prefix('-').or_else(|| s.strip_prefix('−')) {
        sign = -1.0;
        s = rest;
    } else if let Some(rest) = s.strip_prefix('+') {
        s = rest;
    }
    let mut prefix = "";
    if let Some(c) = s.chars().next() {
        if currency_symbol(&c.to_string()).is_some() {
            prefix = &s[..c.len_utf8()];
            s = s[c.len_utf8()..].trim_start();
        }
    }
    let (n, len) = read_number(s, dec)?;
    let mut rest = s[len..]
        .replace("->", " -> ")
        .replace('→', " -> ")
        .replace('=', " = ")
        .trim()
        .to_string();
    if !prefix.is_empty() {
        rest = if rest.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix} {rest}")
        };
    }
    if rest.is_empty() {
        return None;
    }
    let words = rest.split_whitespace().map(str::to_string).collect();
    Some((sign * n, words))
}

/// A finished conversion.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversion {
    pub value: f64,
    pub unit: Unit,
    pub from_value: f64,
    pub from_unit: Unit,
}

impl Conversion {
    pub fn is_currency(&self) -> bool {
        self.unit.category == "currency"
    }
}

/// The conversion `query` asks for. `rates` is `None` when currency
/// conversion is off.
pub fn convert(query: &str, units: &Units, dec: char, rates: Option<&Rates>) -> Option<Conversion> {
    let (value, words) = parse_quantity_query(query, dec)?;
    let named = |words: &[String]| resolve(&words.join(" "), units, rates);
    // The first connector with a unit on both sides splits the query: in
    // "5 sq in in cm2" the first "in" belongs to the unit.
    let split = (1..words.len().saturating_sub(1))
        .filter(|&i| CONNECTORS.contains(&words[i].to_lowercase().as_str()))
        .find_map(|i| Some((named(&words[..i])?, named(&words[i + 1..])?)));
    let (from, to) = match split {
        Some(both) => both,
        None => {
            let from = named(&words)?;
            let to = if from.category == "currency" {
                resolve(&from.to, units, rates)?
            } else {
                units.by_id(&from.category, &from.to)?
            };
            (from, to)
        }
    };
    if to.category != from.category {
        return None;
    }
    let result = if from.category == "currency" {
        let rates = rates?;
        let rate = |c: &str| {
            if c == "EUR" {
                Some(1.0)
            } else {
                rates.rates.get(c).copied()
            }
        };
        (value / rate(&from.id)?) * rate(&to.id)?
    } else if from.factor == to.factor && from.offset == to.offset {
        value
    } else {
        let base = value * from.factor;
        let above = base + from.offset - to.offset;
        // 32 °F is 0 °C, not the 6e-14 that rounding the numbers in between leaves over.
        let rounding = 4.0 * f64::EPSILON * base.abs().max(from.offset.abs()).max(to.offset.abs());
        if above.abs() < rounding {
            0.0
        } else {
            above / to.factor
        }
    };
    if !result.is_finite() || result.abs() > 1e300 {
        return None;
    }
    Some(Conversion {
        value: result,
        unit: to,
        from_value: value,
        from_unit: from,
    })
}

/// An amount of money: two decimals from 1 up, none from 9e13 up, four
/// significant digits below 1.
pub fn format_money(v: f64, dec: char) -> String {
    if v.abs() < 1.0 || v.abs() >= HUNDREDTHS_END {
        return format_quantity(v, dec);
    }
    let cents = round_half_away(v * 100.0);
    let sign = if cents < 0.0 { "-" } else { "" };
    let a = cents.abs();
    let s = format!("{sign}{}.{:02}", (a / 100.0).floor(), (a % 100.0) as u64);
    if dec == ',' {
        s.replacen('.', ",", 1)
    } else {
        s
    }
}

fn amount(v: f64, currency: bool, dec: char) -> String {
    if currency {
        format_money(v, dec)
    } else {
        format_quantity(v, dec)
    }
}

/// "62.14 mi": the result as shown and copied.
pub fn format_conversion(c: &Conversion, dec: char) -> String {
    format!(
        "{} {}",
        amount(c.value, c.is_currency(), dec),
        c.unit.symbol
    )
}

/// "100 km": what the conversion started from.
pub fn format_source(c: &Conversion, dec: char) -> String {
    format!(
        "{} {}",
        amount(c.from_value, c.is_currency(), dec),
        c.from_unit.symbol
    )
}
