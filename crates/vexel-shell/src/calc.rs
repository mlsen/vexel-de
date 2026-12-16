/// Safe pure-Rust arithmetic evaluator for the Quick Launcher (`2560 / 1.25`, `= 144 * 16`).
pub fn evaluate_math(raw: &str) -> Option<(String, String)> {
    let expr = raw
        .trim()
        .strip_prefix('=')
        .unwrap_or(raw.trim())
        .replace(',', ".")
        .trim()
        .to_string();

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

    let formatted = if (val - val.round()).abs() < 1e-9 && val.abs() < 1e15 {
        format!("{}", val.round() as i64)
    } else {
        let s = format!("{val:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    Some((expr, formatted))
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
    loop {
        skip_ws(b, pos);
        match b.get(*pos) {
            Some(b'+') => {
                *pos += 1;
                val += parse_term(b, pos, depth + 1)?;
            }
            Some(b'-') => {
                *pos += 1;
                val -= parse_term(b, pos, depth + 1)?;
            }
            _ => break,
        }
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
}
