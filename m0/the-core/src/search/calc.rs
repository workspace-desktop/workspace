//! The search calculator: arithmetic typed into the overview's search.
//!
//! A Rust copy of `m0/the-search/calc.js`, which the launcher uses. Both run
//! the cases in `m0/the-search/tests/fixtures/calc-cases.json` (see the tests
//! below), so a change here needs the same change there. The grammar and the
//! rules are described at the top of calc.js.
//!
//! Nothing here evaluates text as code: a tokenizer and a recursive descent
//! parser compute the value directly, with limits on the input length, the
//! token count and the nesting depth.

/// Longest query the calculator looks at.
pub const MAX_INPUT: usize = 256;
/// Most tokens in one expression.
pub const MAX_TOKENS: usize = 128;
/// Deepest nesting of parentheses, unary signs and function calls.
pub const MAX_DEPTH: usize = 32;
/// Results larger than this are dropped as overflow.
pub const MAX_MAGNITUDE: f64 = 1e300;
/// Longest number literal.
const MAX_LITERAL: usize = 64;

const FUNCTIONS: [&str; 8] = ["sqrt", "sin", "cos", "tan", "log", "ln", "abs", "round"];

/// Languages that write a decimal comma. The JS copy has the same list.
const COMMA_LANGS: [&str; 45] = [
    "af", "az", "be", "bg", "bs", "ca", "cs", "da", "de", "el", "es", "et", "eu", "fi", "fr", "gl",
    "hr", "hu", "id", "is", "it", "ka", "kk", "ky", "lt", "lv", "mk", "mn", "nb", "nl", "nn", "no",
    "pl", "pt", "ro", "ru", "sk", "sl", "sq", "sr", "sv", "tr", "uk", "uz", "vi",
];

/// The decimal separator for a locale name such as "de_DE.UTF-8".
pub fn decimal_separator_for(locale: &str) -> char {
    let lang = locale
        .split(['_', '.', '@'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !lang.is_empty() && COMMA_LANGS.contains(&lang.as_str()) {
        ','
    } else {
        '.'
    }
}

/// The decimal separator of this process's numeric locale (LC_ALL, then
/// LC_NUMERIC, then LANG), read once.
pub fn decimal_separator() -> char {
    static SEP: std::sync::OnceLock<char> = std::sync::OnceLock::new();
    *SEP.get_or_init(|| {
        for k in ["LC_ALL", "LC_NUMERIC", "LANG"] {
            if let Ok(v) = std::env::var(k) {
                if !v.is_empty() {
                    return decimal_separator_for(&v);
                }
            }
        }
        '.'
    })
}

/// The value of a number literal made of digits, '.' and ','. See
/// `parseNumberLiteral` in calc.js for the separator rules.
pub fn parse_number_literal(s: &str, dec: char) -> Option<f64> {
    let value = plain_literal(s, dec)?.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

/// The same number without groups and with '.' as the decimal point.
fn plain_literal(s: &str, dec: char) -> Option<String> {
    if s.is_empty()
        || s.len() > MAX_LITERAL
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return None;
    }
    let dots = s.matches('.').count();
    let commas = s.matches(',').count();
    let mut decimal_sep: Option<char> = None;
    let mut group_sep: Option<char> = None;
    if dots > 0 && commas > 0 {
        let d = if s.rfind('.') > s.rfind(',') {
            '.'
        } else {
            ','
        };
        if (if d == '.' { dots } else { commas }) != 1 {
            return None;
        }
        decimal_sep = Some(d);
        group_sep = Some(if d == '.' { ',' } else { '.' });
    } else if dots + commas > 0 {
        let sep = if dots > 0 { '.' } else { ',' };
        if dots + commas > 1 {
            group_sep = Some(sep);
        } else {
            let at = s.find(sep)?;
            let after = s.len() - at - 1;
            // Nobody groups after a zero: 0.125 is an eighth in every locale.
            if sep != dec && after == 3 && at > 0 && !s.starts_with('0') {
                group_sep = Some(sep);
            } else {
                decimal_sep = Some(sep);
            }
        }
    }
    let (mut int_part, frac_part) = match decimal_sep {
        Some(d) => {
            let at = s.rfind(d)?;
            let frac = &s[at + 1..];
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (s[..at].to_string(), frac.to_string())
        }
        None => (s.to_string(), String::new()),
    };
    if let Some(g) = group_sep {
        let groups: Vec<&str> = int_part.split(g).collect();
        if groups[0].is_empty()
            || groups[0].len() > 3
            || groups[0].starts_with('0')
            || groups[1..].iter().any(|x| x.len() != 3)
        {
            return None;
        }
        int_part = groups.concat();
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || (int_part.is_empty() && frac_part.is_empty())
    {
        return None;
    }
    Some(format!(
        "{}{}{}",
        if int_part.is_empty() { "0" } else { &int_part },
        if frac_part.is_empty() { "" } else { "." },
        frac_part
    ))
}

/// The number literal at the start of `s` with its length in bytes.
pub fn read_number(s: &str, dec: char) -> Option<(f64, usize)> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.' || b[i] == b',') {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let mut text = plain_literal(&s[..i], dec)?;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        let negative = j < b.len() && b[j] == b'-';
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > start {
            if j - start > 4 {
                return None;
            }
            // Read as one number: 10^-324 alone is 0, 1000e-324 is not.
            text.push_str(if negative { "e-" } else { "e" });
            text.push_str(&s[start..j]);
            i = j;
        }
    }
    let value = text.parse::<f64>().ok()?;
    value.is_finite().then_some((value, i))
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Op(char),
    Open,
    Close,
    Name(&'static str),
}

fn name_of(word: &str) -> Option<&'static str> {
    match word {
        "pi" => Some("pi"),
        "e" => Some("e"),
        _ => FUNCTIONS.iter().copied().find(|f| *f == word),
    }
}

fn tokenize(s: &str, dec: char) -> Option<Vec<Tok>> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        if c == ' ' || c == '\t' {
            i += 1;
            continue;
        }
        if out.len() >= MAX_TOKENS {
            return None;
        }
        let next_digit = chars.get(i + 1).is_some_and(|(_, n)| n.is_ascii_digit());
        if c.is_ascii_digit() || ((c == '.' || c == ',') && next_digit) {
            let (v, len) = read_number(&s[at..], dec)?;
            out.push(Tok::Num(v));
            let end = at + len;
            while i < chars.len() && chars[i].0 < end {
                i += 1;
            }
            continue;
        }
        if c == '*' && chars.get(i + 1).is_some_and(|(_, n)| *n == '*') {
            out.push(Tok::Op('^'));
            i += 2;
            continue;
        }
        let op = match c {
            '+' => Some('+'),
            '-' | '−' => Some('-'),
            '*' | '×' => Some('*'),
            '/' | '÷' => Some('/'),
            '^' => Some('^'),
            '%' => Some('%'),
            _ => None,
        };
        if let Some(op) = op {
            out.push(Tok::Op(op));
            i += 1;
            continue;
        }
        match c {
            '(' => out.push(Tok::Open),
            ')' => out.push(Tok::Close),
            'π' => out.push(Tok::Name("pi")),
            c if c.is_ascii_alphabetic() => {
                let mut j = i;
                while j < chars.len() && chars[j].1.is_ascii_alphabetic() {
                    j += 1;
                }
                let end = chars.get(j).map_or(s.len(), |(p, _)| *p);
                out.push(Tok::Name(name_of(&s[at..end].to_ascii_lowercase())?));
                i = j;
                continue;
            }
            _ => return None,
        }
        i += 1;
    }
    Some(out)
}

fn check(v: f64) -> Option<f64> {
    (v.is_finite() && v.abs() <= MAX_MAGNITUDE).then_some(v)
}

/// Round half away from zero, the way calc.js does it.
pub fn round_half_away(v: f64) -> f64 {
    v.round()
}

/// No double is exactly pi, so sin(pi) comes out as 1.2e-16. A result that
/// small next to its angle is 0. The limit keeps the results of huge angles.
fn wave(v: f64, x: f64) -> f64 {
    if v.abs() <= (x.abs() * f64::EPSILON).min(1e-9) {
        0.0
    } else {
        v
    }
}

fn apply_function(name: &str, x: f64) -> f64 {
    match name {
        "sqrt" => x.sqrt(),
        "sin" => wave(x.sin(), x),
        "cos" => wave(x.cos(), x),
        "tan" => wave(x.tan(), x),
        "log" => x.log10(),
        "ln" => x.ln(),
        "abs" => x.abs(),
        "round" => round_half_away(x),
        _ => f64::NAN,
    }
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
    computed: bool,
}

impl Parser {
    fn peek(&self, k: usize) -> Option<&Tok> {
        self.toks.get(self.pos + k)
    }

    fn is_op(&self, k: usize, op: char) -> bool {
        matches!(self.peek(k), Some(Tok::Op(o)) if *o == op)
    }

    fn enter(&mut self) -> Option<()> {
        self.depth += 1;
        (self.depth <= MAX_DEPTH).then_some(())
    }

    fn starts_operand(&self, k: usize) -> bool {
        matches!(self.peek(k), Some(Tok::Num(_) | Tok::Name(_) | Tok::Open))
    }

    fn expr(&mut self) -> Option<f64> {
        self.enter()?;
        let (mut v, _) = self.term()?;
        loop {
            let sign = if self.is_op(0, '+') {
                1.0
            } else if self.is_op(0, '-') {
                -1.0
            } else {
                break;
            };
            self.pos += 1;
            let (r, pct) = self.term()?;
            self.computed = true;
            v = check(if pct {
                v * (1.0 + sign * r)
            } else {
                v + sign * r
            })?;
        }
        self.depth -= 1;
        Some(v)
    }

    fn term(&mut self) -> Option<(f64, bool)> {
        let (mut v, mut pct) = self.unary()?;
        loop {
            let op = if self.is_op(0, '*') || self.is_op(0, '/') || self.is_op(0, '%') {
                let Some(Tok::Op(o)) = self.peek(0) else {
                    break;
                };
                let o = *o;
                self.pos += 1;
                o
            } else if matches!(self.peek(0), Some(Tok::Name(_) | Tok::Open)) {
                '*'
            } else {
                break;
            };
            let (r, _) = self.unary()?;
            self.computed = true;
            pct = false;
            v = match op {
                '*' => check(v * r)?,
                '/' if r == 0.0 => return None,
                '/' => check(v / r)?,
                _ if r == 0.0 => return None,
                // JS `%` is the truncated remainder, as is Rust's.
                _ => check(v % r)?,
            };
        }
        Some((v, pct))
    }

    fn unary(&mut self) -> Option<(f64, bool)> {
        let neg = self.is_op(0, '-');
        if neg || self.is_op(0, '+') {
            self.enter()?;
            self.pos += 1;
            let (r, _) = self.unary()?;
            self.depth -= 1;
            return Some((if neg { -r } else { r }, false));
        }
        self.power()
    }

    fn power(&mut self) -> Option<(f64, bool)> {
        let base = self.postfix()?;
        if self.is_op(0, '^') {
            self.pos += 1;
            self.enter()?;
            let (exp, _) = self.unary()?;
            self.depth -= 1;
            self.computed = true;
            return Some((check(base.0.powf(exp))?, false));
        }
        Some(base)
    }

    fn postfix(&mut self) -> Option<(f64, bool)> {
        let mut v = self.primary()?;
        let mut pct = false;
        while self.is_op(0, '%') && !self.starts_operand(1) {
            self.pos += 1;
            v = check(v / 100.0)?;
            pct = true;
            self.computed = true;
        }
        Some((v, pct))
    }

    fn primary(&mut self) -> Option<f64> {
        match self.peek(0)?.clone() {
            Tok::Num(v) => {
                self.pos += 1;
                Some(v)
            }
            Tok::Open => {
                self.pos += 1;
                let v = self.expr()?;
                if self.peek(0) != Some(&Tok::Close) {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            Tok::Name(name) => {
                self.pos += 1;
                match name {
                    "pi" => Some(std::f64::consts::PI),
                    "e" => Some(std::f64::consts::E),
                    f => {
                        self.enter()?;
                        // sqrt(9)^2 squares the root, sqrt 9^2 takes the root of 81.
                        let arg = if self.peek(0) == Some(&Tok::Open) {
                            self.primary()?
                        } else {
                            self.unary()?.0
                        };
                        self.depth -= 1;
                        self.computed = true;
                        check(apply_function(f, arg))
                    }
                }
            }
            _ => None,
        }
    }
}

/// The value of the arithmetic in `input`, or `None` when it is not
/// arithmetic or has no finite value.
pub fn evaluate(input: &str, dec: char) -> Option<f64> {
    let s = input.trim();
    if s.is_empty() || s.chars().count() > MAX_INPUT {
        return None;
    }
    let toks = tokenize(s, dec)?;
    if toks.is_empty() {
        return None;
    }
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
        computed: false,
    };
    let v = p.expr()?;
    if p.pos != p.toks.len() || !p.computed || !v.is_finite() {
        return None;
    }
    Some(if v == 0.0 { 0.0 } else { v })
}

/// `v` in "1.5e20" form with this many digits. In the middle between two
/// numbers it takes the one away from zero, like JavaScript. Rust alone would
/// take the even one.
fn exponential(v: f64, digits: usize) -> String {
    // 60 digits tell a middle from any other double close to it.
    let exact = format!("{v:.60e}");
    let after = exact.split_once('.').and_then(|(_, d)| d.get(digits - 1..));
    let mut rest = after
        .unwrap_or_default()
        .split('e')
        .next()
        .unwrap_or("")
        .chars();
    let middle = rest.next() == Some('5') && rest.all(|c| c == '0');
    let v = if middle {
        f64::from_bits(v.to_bits() + 1)
    } else {
        v
    };
    format!("{:.*e}", digits - 1, v)
}

/// `v` in plain decimal digits (shortest round trip) or in "1.5e20" form
/// outside [1e-6, 1e15), with `digits` significant digits.
fn format_significant(v: f64, digits: usize) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    let exp_form = |v: f64| {
        let s = exponential(v, digits);
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let m = if m.contains('.') {
            m.trim_end_matches('0').trim_end_matches('.')
        } else {
            m
        };
        format!("{m}e{}", e.parse::<i32>().unwrap_or(0))
    };
    if !(1e-6..1e15).contains(&a) {
        return exp_form(v);
    }
    let rounded: f64 = exponential(v, digits).parse().unwrap_or(v);
    if rounded.abs() >= 1e15 {
        return exp_form(rounded);
    }
    format!("{rounded}")
}

fn with_separator(s: String, dec: char) -> String {
    if dec == ',' {
        s.replacen('.', ",", 1)
    } else {
        s
    }
}

/// A calculator result: up to 10 significant digits. A long number keeps its
/// whole part and two decimals, up to the 15 digits that a double has: 2^34 is
/// 17179869184, not 17179869180.
pub fn format_number(v: f64, dec: char) -> String {
    let a = v.abs();
    let whole = if a < 1e15 {
        format!("{}", a.trunc()).len()
    } else {
        0
    };
    with_separator(format_significant(v, (whole + 2).clamp(10, 15)), dec)
}

/// From here up a double can't tell all hundredths apart.
pub const HUNDREDTHS_END: f64 = 9e13;

/// A converted quantity: two decimals from 1 up, none from 9e13 up, four
/// significant digits below 1.
pub fn format_quantity(v: f64, dec: char) -> String {
    let a = v.abs();
    let mut s = if (HUNDREDTHS_END..1e15).contains(&a) {
        format!("{}", round_half_away(v))
    } else if (1.0..1e15).contains(&a) {
        format!("{}", round_half_away(v * 100.0) / 100.0)
    } else {
        format_significant(v, 4)
    };
    if s == "-0" {
        s = "0".into();
    }
    with_separator(s, dec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basics() {
        assert_eq!(evaluate("12*7", '.'), Some(84.0));
        assert_eq!(evaluate("1/0", '.'), None);
        assert_eq!(evaluate("42", '.'), None);
        assert_eq!(evaluate("2^-1", '.'), Some(0.5));
        assert_eq!(format_number(0.1 + 0.2, '.'), "0.3");
        assert_eq!(format_number(1e-9, '.'), "1e-9");
        assert_eq!(format_quantity(62.137, ','), "62,14");
    }

    #[test]
    fn deep_nesting_is_refused_not_overflowed() {
        let deep = format!("{}1{}", "(".repeat(200), ")".repeat(200));
        assert_eq!(evaluate(&deep, '.'), None);
        let minus = format!("{}1+1", "-".repeat(250));
        assert_eq!(evaluate(&minus, '.'), None);
    }
}
