/// Safe pure-Rust arithmetic evaluator for the Quick Launcher (`2560 / 1.25`, `= 144 * 16`).
pub fn evaluate_math(raw: &str) -> Option<(String, String)> {
    let typed = raw.trim();
    let typed = typed.strip_prefix('=').unwrap_or(typed).trim();
    let expr = typed.replace(',', ".");

    if expr.is_empty() {
        return None;
    }
    if !expr
        .bytes()
        .all(|b| b.is_ascii_digit() || b"+-*/().% ".contains(&b))
    {
        return None;
    }
    if !expr.bytes().any(|b| b"+-*/%".contains(&b)) {
        return None;
    }

    let bytes = expr.as_bytes();
    let mut pos = 0;
    let val = parse_expr(bytes, &mut pos, 0)?;
    skip_ws(bytes, &mut pos);
    if pos != bytes.len() || !val.is_finite() {
        return None;
    }

    let mut formatted = format_result(val);
    // Whoever types a decimal comma gets one back.
    if typed.contains(',') {
        formatted = formatted.replace('.', ",");
    }
    Some((typed.to_string(), formatted))
}

/// At least six decimals, more if a small number needs them for ten significant digits, but
/// never more digits than the calculation is good for.
fn format_result(val: f64) -> String {
    if val == 0.0 {
        return "0".into();
    }
    let magnitude = val.abs().log10().floor() as i32;
    let trim = |s: &str| s.trim_end_matches('0').trim_end_matches('.').to_string();
    if magnitude < -12 {
        let s = format!("{val:.9e}");
        let (digits, exponent) = s.split_once('e').unwrap_or((&s, "0"));
        return format!("{}e{exponent}", trim(digits));
    }
    let decimals = (9 - magnitude).max(6).min(14 - magnitude).max(0) as usize;
    let s = format!("{val:.decimals$}");
    if decimals == 0 {
        s
    } else {
        trim(&s)
    }
}

const MAX_CALC_DEPTH: u8 = 64;

fn skip_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && b[*pos].is_ascii_whitespace() {
        *pos += 1;
    }
}

fn parse_expr(b: &[u8], pos: &mut usize, depth: u8) -> Option<f64> {
    if depth >= MAX_CALC_DEPTH {
        return None;
    }
    let mut val = parse_term(b, pos, depth + 1)?;
    let mut largest = val.abs();
    loop {
        skip_ws(b, pos);
        match b.get(*pos) {
            Some(b'+') => {
                *pos += 1;
                let rhs = parse_term(b, pos, depth + 1)?;
                largest = largest.max(rhs.abs());
                val += rhs;
            }
            Some(b'-') => {
                *pos += 1;
                let rhs = parse_term(b, pos, depth + 1)?;
                largest = largest.max(rhs.abs());
                val -= rhs;
            }
            _ => break,
        }
    }
    // What is left of 0.1 + 0.2 - 0.3 is a rounding error, not a result. Whole numbers are
    // exact however large the others were.
    if val.fract() != 0.0 && val.abs() < largest * 1e-15 {
        val = 0.0;
    }
    Some(val)
}

fn parse_term(b: &[u8], pos: &mut usize, depth: u8) -> Option<f64> {
    if depth >= MAX_CALC_DEPTH {
        return None;
    }
    let mut val = parse_factor(b, pos, depth + 1)?;
    loop {
        skip_ws(b, pos);
        match b.get(*pos) {
            Some(b'*') => {
                *pos += 1;
                val *= parse_factor(b, pos, depth + 1)?;
            }
            Some(b'/') => {
                *pos += 1;
                let rhs = parse_factor(b, pos, depth + 1)?;
                if rhs == 0.0 {
                    return None;
                }
                val /= rhs;
            }
            Some(b'%') => {
                *pos += 1;
                let rhs = parse_factor(b, pos, depth + 1)?;
                if rhs == 0.0 {
                    return None;
                }
                val %= rhs;
            }
            _ => break,
        }
    }
    Some(val)
}

fn parse_factor(b: &[u8], pos: &mut usize, depth: u8) -> Option<f64> {
    if depth >= MAX_CALC_DEPTH {
        return None;
    }
    skip_ws(b, pos);
    match b.get(*pos) {
        Some(b'+') => {
            *pos += 1;
            parse_factor(b, pos, depth + 1)
        }
        Some(b'-') => {
            *pos += 1;
            Some(-parse_factor(b, pos, depth + 1)?)
        }
        Some(b'(') => {
            *pos += 1;
            let val = parse_expr(b, pos, depth + 1)?;
            skip_ws(b, pos);
            if b.get(*pos) != Some(&b')') {
                return None;
            }
            *pos += 1;
            Some(val)
        }
        _ => {
            let start = *pos;
            let mut has_dot = false;
            while *pos < b.len() {
                if b[*pos].is_ascii_digit() {
                    *pos += 1;
                } else if b[*pos] == b'.' && !has_dot {
                    has_dot = true;
                    *pos += 1;
                } else {
                    break;
                }
            }
            if *pos == start {
                return None;
            }
            std::str::from_utf8(&b[start..*pos])
                .ok()?
                .parse::<f64>()
                .ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_basic_expressions() {
        assert_eq!(
            evaluate_math("144 * 16"),
            Some(("144 * 16".into(), "2304".into()))
        );
        assert_eq!(
            evaluate_math("= 2560 / 1.25"),
            Some(("2560 / 1.25".into(), "2048".into()))
        );
        assert_eq!(
            evaluate_math("(10 + 5) * 2"),
            Some(("(10 + 5) * 2".into(), "30".into()))
        );
        assert_eq!(evaluate_math("foot"), None);
    }

    #[test]
    fn results_keep_their_digits_and_the_decimal_comma() {
        let result = |q: &str| evaluate_math(q).map(|(_, r)| r).unwrap();
        for (query, expected) in [
            ("1/10000000", "0.0000001"),
            ("1/3000000", "0.0000003333333333"),
            ("-1/8", "-0.125"),
            ("2/3", "0.6666666667"),
            ("0.1+0.2", "0.3"),
            ("0.1+0.2-0.3", "0"),
            ("100.1-100-0.1", "0"),
            ("5-5", "0"),
            ("0*-1", "0"),
            ("1000000000000000+1-1000000000000000", "1"),
            ("100000000000000,5-100000000000000", "0,5"),
            ("123456789.55*1", "123456789.55"),
            ("1000000*1000000", "1000000000000"),
            ("1000000000*10000000000", "10000000000000000000"),
            ("1/1000000000/1000000/3", "3.333333333e-16"),
            ("1/1000000000/1000000", "1e-15"),
            ("2,5*3", "7,5"),
            ("2,5*2", "5"),
            ("2.5*3", "7.5"),
        ] {
            assert_eq!(result(query), expected, "{query}");
        }
        // The line in the launcher repeats what was typed.
        assert_eq!(evaluate_math("= 2,5 * 3").unwrap().0, "2,5 * 3");
        assert_eq!(evaluate_math("1.234,5 * 2"), None);
    }
}
