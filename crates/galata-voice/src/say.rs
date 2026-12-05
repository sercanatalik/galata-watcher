//! How a figure is said.
//!
//! Money of 950 dollars or more is whole thousands and "k"; from 50 up to
//! 950 it is the nearest hundred dollars; under 50 it has no number at all.
//! A percentage has one decimal place. A price is said as written. A sign is
//! never said: the direction is a word.

/// Which way a figure points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
}

impl Dir {
    /// The direction of a signed figure; a zero points up, as the watcher
    /// writes it `+0`.
    pub fn of(v: f64) -> Self {
        if v < 0.0 { Dir::Down } else { Dir::Up }
    }
}

/// A money amount as spoken, without its direction: `3k`, `400 dollars`.
/// `None` under 50 dollars, where no number is said.
pub fn money(v: f64) -> Option<String> {
    let a = v.abs();
    if a >= 950.0 {
        Some(format!("{}k", (a / 1000.0).round() as u64))
    } else if a >= 50.0 {
        Some(format!("{} dollars", ((a / 100.0).round() as u64).max(1) * 100))
    } else {
        None
    }
}

/// A percentage as spoken, without its direction: `9.2 percent`.
pub fn percent(v: f64) -> String {
    format!("{} percent", one_decimal(v.abs()))
}

/// To one decimal place, a whole number without its `.0`.
pub fn one_decimal(v: f64) -> String {
    let s = format!("{:.1}", v);
    s.strip_suffix(".0").map_or(s.clone(), str::to_string)
}

/// A whole number as the watcher writes a count.
pub fn count(v: u64) -> String {
    v.to_string()
}

/// Read an amount as the watcher writes one: `+$12.3k`, `-1,234`, `+72`,
/// `+$1.2M`, `30.0k`. `None` for `n/a` and anything that is not an amount.
pub fn amount(written: &str) -> Option<f64> {
    let s = written.replace('−', "-").replace(['$', ','], "");
    let (sign, s) = match s.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, s.strip_prefix('+').unwrap_or(&s)),
    };
    let (digits, scale) = match s.as_bytes().last()? {
        b'k' => (&s[..s.len() - 1], 1_000.0),
        b'M' => (&s[..s.len() - 1], 1_000_000.0),
        _ => (s, 1.0),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') || digits.matches('.').count() > 1 {
        return None;
    }
    digits.parse::<f64>().ok().map(|v| sign * v * scale)
}

/// Read a signed change as the market update writes one: `+0.29`, `-2.3`.
pub fn change(written: &str) -> Option<f64> {
    if !(written.starts_with('+') || written.starts_with('-')) {
        return None;
    }
    amount(written)
}

/// Whether a word is a price as the watcher writes one: `61,240`, `447.24`.
pub fn is_price(written: &str) -> bool {
    !written.is_empty()
        && written.starts_with(|c: char| c.is_ascii_digit())
        && written.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '.')
}

/// A script as the voice should be given it: `3k` is said "3 K", which the
/// voice otherwise swallows.
pub fn for_voice(script: &str) -> String {
    let chars: Vec<char> = script.chars().collect();
    let mut out = String::with_capacity(script.len() + 8);
    for (i, c) in chars.iter().enumerate() {
        let after_digit = i > 0 && chars[i - 1].is_ascii_digit();
        let ends_word = chars.get(i + 1).is_none_or(|n| !n.is_alphanumeric());
        if *c == 'k' && after_digit && ends_word {
            out.push_str(" K");
        } else {
            out.push(*c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_is_whole_k_from_950_dollars() {
        assert_eq!(money(950.0).as_deref(), Some("1k"));
        assert_eq!(money(3420.0).as_deref(), Some("3k"));
        assert_eq!(money(-3420.0).as_deref(), Some("3k"));
        assert_eq!(money(1499.0).as_deref(), Some("1k"));
        assert_eq!(money(1500.0).as_deref(), Some("2k"));
        assert_eq!(money(123_456.0).as_deref(), Some("123k"));
    }

    #[test]
    fn money_from_50_is_the_nearest_hundred_dollars() {
        assert_eq!(money(50.0).as_deref(), Some("100 dollars"));
        assert_eq!(money(370.0).as_deref(), Some("400 dollars"));
        assert_eq!(money(949.0).as_deref(), Some("900 dollars"));
        assert_eq!(money(-149.0).as_deref(), Some("100 dollars"));
    }

    #[test]
    fn money_under_50_has_no_number() {
        assert_eq!(money(49.0), None);
        assert_eq!(money(12.0), None);
        assert_eq!(money(-49.99), None);
        assert_eq!(money(0.0), None);
    }

    #[test]
    fn a_percentage_has_one_decimal_and_no_sign() {
        assert_eq!(percent(-9.18), "9.2 percent");
        assert_eq!(percent(8.04), "8 percent");
        assert_eq!(percent(1.0), "1 percent");
        assert_eq!(percent(0.26), "0.3 percent");
    }

    #[test]
    fn the_direction_agrees_with_the_sign() {
        assert_eq!(Dir::of(-9.18), Dir::Down);
        assert_eq!(Dir::of(9.18), Dir::Up);
    }

    #[test]
    fn amounts_are_read_as_the_watcher_writes_them() {
        assert_eq!(amount("+$12.3k"), Some(12_300.0));
        assert_eq!(amount("-1,234"), Some(-1234.0));
        assert_eq!(amount("+72"), Some(72.0));
        assert_eq!(amount("-$412"), Some(-412.0));
        assert_eq!(amount("+$1.2M"), Some(1_200_000.0));
        assert_eq!(amount("30.0k"), Some(30_000.0));
        assert_eq!(amount("n/a"), None);
        assert_eq!(amount("k"), None);
        assert_eq!(amount("1.2.3"), None);
        assert_eq!(amount("12%"), None);
        assert_eq!(change("-2.3"), Some(-2.3));
        assert_eq!(change("2.3"), None);
        assert!(is_price("61,240") && is_price("447.24") && !is_price("n/a") && !is_price("+3"));
    }

    #[test]
    fn k_is_spelled_out_for_the_voice() {
        assert_eq!(for_voice("up about 3k on the day, 12k gross."), "up about 3 K on the day, 12 K gross.");
        assert_eq!(for_voice("the 3kg weight, Nikkei"), "the 3kg weight, Nikkei");
    }
}
