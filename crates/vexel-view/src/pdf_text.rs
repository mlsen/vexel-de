//! Text layer of a PDF (`pdftotext -bbox`) and the find-in-document search over it.

/// One word with its box in PDF points (display orientation, origin top-left).
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PageText {
    pub words: Vec<Word>,
    /// Lower-cased words joined by single spaces, for substring search.
    joined: String,
    /// Byte range of each word inside `joined`.
    spans: Vec<(usize, usize)>,
}

impl PageText {
    pub fn from_words(words: Vec<Word>) -> Self {
        let mut joined = String::new();
        let mut spans = Vec::with_capacity(words.len());
        for w in &words {
            if !joined.is_empty() {
                joined.push(' ');
            }
            let start = joined.len();
            joined.push_str(&w.text.to_lowercase());
            spans.push((start, joined.len()));
        }
        Self {
            words,
            joined,
            spans,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchMatch {
    pub page: usize,
    /// Word boxes covered by the match, in points.
    pub rects: Vec<[f64; 4]>,
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn attr(tag: &str, name: &str) -> Option<f64> {
    let pat = format!("{name}=\"");
    let start = tag.find(&pat)? + pat.len();
    let end = tag[start..].find('"')? + start;
    tag[start..end].parse().ok()
}

/// Parses the XHTML written by `pdftotext -bbox`: one `<page>` per page, one `<word>` per word.
pub fn parse_bbox_html(html: &str) -> Vec<PageText> {
    let mut pages: Vec<Vec<Word>> = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        rest = &rest[i..];
        if rest.starts_with("<page") {
            pages.push(Vec::new());
            rest = &rest[5..];
        } else if rest.starts_with("<word") {
            let Some(tag_end) = rest.find('>') else {
                break;
            };
            let tag = &rest[..tag_end];
            let after = &rest[tag_end + 1..];
            let Some(close) = after.find("</word>") else {
                break;
            };
            let text = unescape(after[..close].trim());
            if let (Some(x0), Some(y0), Some(x1), Some(y1), Some(page)) = (
                attr(tag, "xMin"),
                attr(tag, "yMin"),
                attr(tag, "xMax"),
                attr(tag, "yMax"),
                pages.last_mut(),
            ) {
                if !text.is_empty() {
                    page.push(Word {
                        text,
                        x0,
                        y0,
                        x1,
                        y1,
                    });
                }
            }
            rest = &after[close + 7..];
        } else {
            rest = &rest[1..];
        }
    }
    pages.into_iter().map(PageText::from_words).collect()
}

/// Lower-cases and collapses whitespace so `"Foo   bar"` matches the words `foo` `bar`.
pub fn normalize_query(q: &str) -> String {
    q.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Case-insensitive search across word boundaries; returns matches in document order.
pub fn find_matches(pages: &[PageText], query: &str, limit: usize) -> Vec<SearchMatch> {
    let q = normalize_query(query);
    let mut out = Vec::new();
    if q.is_empty() {
        return out;
    }
    for (pi, page) in pages.iter().enumerate() {
        for (start, _) in page.joined.match_indices(q.as_str()) {
            let end = start + q.len();
            let rects = page
                .spans
                .iter()
                .zip(&page.words)
                .filter(|((s, e), _)| *s < end && *e > start)
                .map(|(_, w)| [w.x0, w.y0, w.x1, w.y1])
                .collect::<Vec<_>>();
            if !rects.is_empty() {
                out.push(SearchMatch { page: pi, rects });
            }
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BBOX: &str = r#"<!DOCTYPE html><html><body>
<doc>
  <page width="595.000000" height="842.000000">
    <word xMin="60.000000" yMin="77.240000" xMax="151.840000" yMax="131.720000">Seite</word>
    <word xMin="162.240000" yMin="77.240000" xMax="185.120000" yMax="131.720000">Eins</word>
  </page>
  <page width="595.000000" height="842.000000">
    <word xMin="10" yMin="20" xMax="30" yMax="40">Tom&amp;Jerry</word>
    <word xMin="35" yMin="20" xMax="60" yMax="40">seite</word>
    <word xMin="65" yMin="20" xMax="90" yMax="40">eins&#33;</word>
  </page>
  <page width="595.000000" height="842.000000">
  </page>
</doc></body></html>"#;

    #[test]
    fn parses_pdftotext_bbox_words_per_page() {
        let pages = parse_bbox_html(BBOX);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0].words.len(), 2);
        assert_eq!(pages[1].words[0].text, "Tom&Jerry");
        assert_eq!(pages[1].words[2].text, "eins!");
        assert_eq!(pages[1].words[0].x1, 30.0);
        assert!(pages[2].words.is_empty());
    }

    #[test]
    fn finds_case_insensitive_phrases_across_words() {
        let pages = parse_bbox_html(BBOX);
        let m = find_matches(&pages, "  SEITE   eins ", 100);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].page, 0);
        assert_eq!(m[0].rects.len(), 2);
        assert_eq!(m[1].page, 1);
        assert_eq!(m[1].rects[0], [35.0, 20.0, 60.0, 40.0]);

        let partial = find_matches(&pages, "jer", 100);
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].rects.len(), 1);

        assert!(find_matches(&pages, "   ", 100).is_empty());
        assert_eq!(find_matches(&pages, "e", 2).len(), 2);
    }
}
