//! `vexel-files --choose open|save …`: the file manager as a file picker for
//! xdg-desktop-portal-vexel. The contract (arguments, stdout lines, exit codes)
//! is described in crates/vexel-portal/src/chooser.rs:
//!
//! - stdout: one `file:///…` URI per chosen item, then `filter N` (index of the
//!   active filter, if filters were given) and `choice ID VALUE` lines;
//! - exit code 0 = chosen, 1 = cancelled.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq)]
pub enum Rule {
    /// Lowercased glob such as `*.png`.
    Glob(String),
    Mime(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Filter {
    pub label: String,
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// `(id, label)`; empty = a boolean checkbox with value "true"/"false".
    pub options: Vec<(String, String)>,
    pub value: String,
}

impl Choice {
    pub fn is_bool(&self) -> bool {
        self.options.is_empty()
    }

    /// Text on the button: "☑ Label" or "Label: Option".
    pub fn display(&self) -> String {
        if self.is_bool() {
            let on = self.value == "true";
            format!("{} {}", if on { "☑" } else { "☐" }, self.label)
        } else {
            let opt = self
                .options
                .iter()
                .find(|(id, _)| *id == self.value)
                .map(|(_, l)| l.as_str())
                .unwrap_or("—");
            format!("{}: {opt}", self.label)
        }
    }

    /// Next value (toggles a checkbox, cycles through options).
    pub fn advance(&mut self) {
        if self.is_bool() {
            self.value = if self.value == "true" {
                "false"
            } else {
                "true"
            }
            .into();
            return;
        }
        let i = self
            .options
            .iter()
            .position(|(id, _)| *id == self.value)
            .map(|i| (i + 1) % self.options.len())
            .unwrap_or(0);
        self.value = self.options[i].0.clone();
    }
}

#[derive(Debug, Clone, Default)]
pub struct ChooseOpts {
    pub save: bool,
    pub multiple: bool,
    pub directory: bool,
    pub title: Option<String>,
    pub accept_label: Option<String>,
    pub current_name: Option<String>,
    pub current_folder: Option<PathBuf>,
    pub current_file: Option<PathBuf>,
    pub filters: Vec<Filter>,
    pub current_filter: usize,
    pub choices: Vec<Choice>,
}

/// `LABEL|glob:*.png;mime:image/png`
pub fn parse_filter(s: &str) -> Option<Filter> {
    let (label, rules) = s.rsplit_once('|')?;
    let rules = rules
        .split(';')
        .filter_map(|r| {
            if let Some(g) = r.strip_prefix("glob:") {
                Some(Rule::Glob(g.to_lowercase()))
            } else {
                r.strip_prefix("mime:").map(|m| Rule::Mime(m.to_string()))
            }
        })
        .collect();
    Some(Filter {
        label: label.to_string(),
        rules,
    })
}

/// `ID|LABEL|DEFAULT|optid=optlabel;optid2=optlabel2`
pub fn parse_choice(s: &str) -> Option<Choice> {
    let mut parts = s.splitn(4, '|');
    let id = parts.next()?.to_string();
    let label = parts.next()?.to_string();
    let default = parts.next()?.to_string();
    let options: Vec<(String, String)> = parts
        .next()
        .unwrap_or("")
        .split(';')
        .filter(|o| !o.is_empty())
        .map(|o| match o.split_once('=') {
            Some((a, b)) => (a.to_string(), b.to_string()),
            None => (o.to_string(), o.to_string()),
        })
        .collect();
    if id.is_empty() {
        return None;
    }
    let value = if options.is_empty() {
        if default == "true" { "true" } else { "false" }.to_string()
    } else if options.iter().any(|(o, _)| *o == default) {
        default
    } else {
        options[0].0.clone()
    };
    Some(Choice {
        id,
        label,
        options,
        value,
    })
}

/// Case-insensitive glob with `*` and `?` (the patterns portals pass).
pub fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

impl Filter {
    pub fn matches(&self, name: &str) -> bool {
        if self.rules.is_empty() {
            return true;
        }
        let mut mime_types: Option<Vec<String>> = None;
        self.rules.iter().any(|r| match r {
            Rule::Glob(g) => glob_match(g, name),
            Rule::Mime(m) => {
                let types = mime_types.get_or_insert_with(|| {
                    let db = crate::mime::MimeDb::global();
                    db.type_for_name(name)
                        .map(|t| db.with_parents(&t))
                        .unwrap_or_default()
                });
                types.iter().any(|t| {
                    t == m
                        || m.strip_suffix("/*")
                            .is_some_and(|major| t.starts_with(&format!("{major}/")))
                })
            }
        })
    }
}

/// What the file list shows while picking (set once the picker starts).
static VIEW: Mutex<Option<(Option<Filter>, bool)>> = Mutex::new(None);

pub fn set_view(filter: Option<Filter>, directories_only: bool) {
    if let Ok(mut v) = VIEW.lock() {
        *v = Some((filter, directories_only));
    }
}

/// Whether the list shows this entry (folders always, files by the active filter).
pub fn shows(name: &str, is_dir: bool) -> bool {
    let Ok(v) = VIEW.lock() else {
        return true;
    };
    match v.as_ref() {
        None => true,
        Some(_) if is_dir => true,
        Some((_, true)) => false,
        Some((Some(f), false)) => f.matches(name),
        Some((None, false)) => true,
    }
}

/// The lines printed on success.
pub fn output(paths: &[PathBuf], opts: &ChooseOpts) -> String {
    let mut out = String::new();
    for p in paths {
        out.push_str(&crate::mime::file_uri(p));
        out.push('\n');
    }
    if !opts.filters.is_empty() {
        out.push_str(&format!("filter {}\n", opts.current_filter));
    }
    for c in &opts.choices {
        out.push_str(&format!("choice {} {}\n", c.id, c.value));
    }
    out
}

/// Start folder: the current file's folder, the requested folder, else home.
pub fn start_dir(opts: &ChooseOpts) -> Option<PathBuf> {
    opts.current_file
        .as_deref()
        .and_then(Path::parent)
        .or(opts.current_folder.as_deref())
        .filter(|d| d.is_dir())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_contract() {
        let f = parse_filter("Bilder|glob:*.PNG;mime:image/jpeg").unwrap();
        assert_eq!(f.label, "Bilder");
        assert_eq!(
            f.rules,
            vec![Rule::Glob("*.png".into()), Rule::Mime("image/jpeg".into())]
        );
        assert!(f.matches("Foto.png"));
        assert!(!f.matches("notes.txt"));
        let c = parse_choice("enc|Encoding|utf8|latin1=Latin 1;utf8=UTF-8").unwrap();
        assert_eq!(c.value, "utf8");
        assert_eq!(c.display(), "Encoding: UTF-8");
        let mut b = parse_choice("re|Reencode|true|").unwrap();
        assert!(b.is_bool());
        b.advance();
        assert_eq!(b.value, "false");
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.tar.gz", "a.TAR.GZ"));
        assert!(glob_match("img_??.*", "IMG_01.jpg"));
        assert!(!glob_match("*.png", "png"));
        assert!(glob_match("*", ""));
    }

    #[test]
    fn output_lines() {
        let opts = ChooseOpts {
            filters: vec![parse_filter("A|glob:*").unwrap()],
            current_filter: 0,
            choices: vec![parse_choice("x|X|a|a=A;b=B").unwrap()],
            ..Default::default()
        };
        assert_eq!(
            output(&[PathBuf::from("/tmp/a b.txt")], &opts),
            "file:///tmp/a%20b.txt\nfilter 0\nchoice x a\n"
        );
    }
}
