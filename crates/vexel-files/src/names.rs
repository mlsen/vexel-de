//! Comparing file names the way people read them: capitals and accents do not matter
//! ("übersicht" finds "Übersicht", "Ärzte" sorts with the As) and numbers count by value
//! ("Bild 2" before "Bild 10").

use std::cmp::Ordering;

/// Key for searching and sorting: lower case, without accents. A letter with a separate
/// accent (as in names from a Mac) gets the same key as the single letter.
pub fn fold(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars().flat_map(char::to_lowercase) {
        match base_letters(c) {
            Some(base) => out.push_str(base),
            None if ('\u{300}'..='\u{36f}').contains(&c) => {}
            None => out.push(c),
        }
    }
    out
}

/// Latin letters with accents, and ligatures (lower case only).
fn base_letters(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ð' | 'ď' | 'đ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        // Cyrillic letters that also exist as letter + accent.
        'й' => "и",
        'ё' => "е",
        'ї' => "і",
        'ў' => "у",
        _ => return None,
    })
}

/// Order of two [`fold`]ed names, with runs of digits compared by value. Names that only
/// differ in capitals, accents or leading zeros are equal here.
pub fn cmp_folded(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        let (Some(&x), Some(&y)) = (a.first(), b.first()) else {
            return a.len().cmp(&b.len());
        };
        if x.is_ascii_digit() && y.is_ascii_digit() {
            let (na, rest_a) = split_number(a);
            let (nb, rest_b) = split_number(b);
            // Without leading zeros the longer number is the larger one.
            let ord = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if ord != Ordering::Equal {
                return ord;
            }
            (a, b) = (rest_a, rest_b);
        } else {
            if x != y {
                return x.cmp(&y);
            }
            (a, b) = (&a[1..], &b[1..]);
        }
    }
}

/// The digits at the start without leading zeros, and what follows.
fn split_number(s: &[u8]) -> (&[u8], &[u8]) {
    let end = s
        .iter()
        .position(|c| !c.is_ascii_digit())
        .unwrap_or(s.len());
    let zeros = s[..end].iter().take_while(|&&c| c == b'0').count();
    (&s[zeros..end], &s[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_and_capitals_do_not_matter() {
        assert_eq!(fold("ÜBERSICHT.PDF"), "ubersicht.pdf");
        // Letter and accent as two characters.
        assert_eq!(fold("U\u{308}bersicht"), fold("Übersicht"));
        assert_eq!(fold("Straße"), "strasse");
        assert_eq!(fold("STRASSE"), "strasse");
        assert_eq!(fold("Čapek Œuvre Łódź"), "capek oeuvre lodz");
        assert_eq!(fold("日本 Ω"), "日本 ω");
        assert_eq!(fold("и\u{306}"), fold("Й"));
    }

    #[test]
    fn numbers_sort_by_value() {
        let sorted = |names: &[&str]| {
            let mut v: Vec<String> = names.iter().map(|n| fold(n)).collect();
            v.sort_by(|a, b| cmp_folded(a, b));
            v
        };
        assert_eq!(
            sorted(&["Bild 10", "bild 2", "Bild 1", "Bild", "Bild 2b"]),
            ["bild", "bild 1", "bild 2", "bild 2b", "bild 10"]
        );
        // Longer than any integer type, and leading zeros.
        assert_eq!(
            sorted(&["100000000000000000000000000001", "099999999999", "7"]),
            ["7", "099999999999", "100000000000000000000000000001"]
        );
        assert_eq!(cmp_folded("a01b", "a1b"), Ordering::Equal);
        assert_eq!(cmp_folded("a0", "a00"), Ordering::Equal);
        assert_eq!(cmp_folded("2024-01-31", "2024-1-4"), Ordering::Greater);
    }
}
