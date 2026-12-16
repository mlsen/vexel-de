use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Plain,
    Rust,
    Nix,
    Toml,
    Kdl,
    Json,
    Shell,
    Python,
    JsTs,
    CStyle,
    Markdown,
    Css,
}

impl Language {
    pub fn from_path(path: Option<&Path>) -> Self {
        let Some(ext) = path.and_then(|p| p.extension()).and_then(|e| e.to_str()) else {
            return Self::Plain;
        };
        match ext.to_ascii_lowercase().as_str() {
            "rs" => Self::Rust,
            "nix" => Self::Nix,
            "toml" | "ini" | "cfg" => Self::Toml,
            "kdl" => Self::Kdl,
            "json" | "jsonc" => Self::Json,
            "sh" | "bash" | "zsh" | "fish" => Self::Shell,
            "py" => Self::Python,
            "js" | "jsx" | "ts" | "tsx" | "mjs" => Self::JsTs,
            "c" | "h" | "cpp" | "hpp" | "cc" | "go" | "java" => Self::CStyle,
            "md" | "markdown" => Self::Markdown,
            "css" | "scss" => Self::Css,
            _ => Self::Plain,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Plain => "TEXT",
            Self::Rust => "RUST",
            Self::Nix => "NIX",
            Self::Toml => "TOML",
            Self::Kdl => "KDL",
            Self::Json => "JSON",
            Self::Shell => "SHELL",
            Self::Python => "PYTHON",
            Self::JsTs => "JS/TS",
            Self::CStyle => "C/C++",
            Self::Markdown => "MD",
            Self::Css => "CSS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Normal,
    Keyword,
    Type,
    String,
    Comment,
    Number,
    Macro,
}

/// Fast single-line syntax tokenizer returning one `TokenKind` per char in `line`.
pub fn tokenize_line(line: &str, lang: Language) -> Vec<TokenKind> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut kinds = vec![TokenKind::Normal; n];
    if lang == Language::Plain || n == 0 {
        return kinds;
    }

    if lang == Language::Markdown {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            kinds.fill(TokenKind::Keyword);
            return kinds;
        }
        if trimmed.starts_with("```") {
            kinds.fill(TokenKind::Macro);
            return kinds;
        }
        if trimmed.starts_with('>') {
            kinds.fill(TokenKind::Comment);
            return kinds;
        }
    }

    let hash_comment = matches!(
        lang,
        Language::Nix | Language::Toml | Language::Shell | Language::Python
    );
    let slash_comment = matches!(
        lang,
        Language::Rust | Language::Kdl | Language::JsTs | Language::CStyle | Language::Css
    );

    let mut i = 0;
    while i < n {
        let ch = chars[i];

        // Comments to end of line
        if hash_comment && ch == '#' {
            for k in &mut kinds[i..n] {
                *k = TokenKind::Comment;
            }
            break;
        }
        if slash_comment && ch == '/' && i + 1 < n && chars[i + 1] == '/' {
            for k in &mut kinds[i..n] {
                *k = TokenKind::Comment;
            }
            break;
        }

        // Quoted strings ("..." or '...')
        if ch == '"' || (ch == '\'' && lang != Language::Rust) {
            let quote = ch;
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            for k in &mut kinds[start..i] {
                *k = TokenKind::String;
            }
            continue;
        }

        // TOML [section] headers
        if lang == Language::Toml && ch == '[' {
            let start = i;
            while i < n && chars[i] != ']' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            for k in &mut kinds[start..i] {
                *k = TokenKind::Macro;
            }
            continue;
        }

        // Rust attributes (#[...]) / CSS hex colors
        if lang == Language::Rust
            && ch == '#'
            && i + 1 < n
            && (chars[i + 1] == '[' || chars[i + 1] == '!')
        {
            let start = i;
            while i < n && chars[i] != ']' {
                i += 1;
            }
            if i < n {
                i += 1;
            }
            for k in &mut kinds[start..i] {
                *k = TokenKind::Macro;
            }
            continue;
        }

        // Numbers
        if ch.is_ascii_digit()
            && (i == 0 || (!chars[i - 1].is_ascii_alphanumeric() && chars[i - 1] != '_'))
        {
            let start = i;
            while i < n && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            for k in &mut kinds[start..i] {
                *k = TokenKind::Number;
            }
            continue;
        }

        // Identifiers / Keywords / Types / Macros
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < n
                && (chars[i].is_ascii_alphanumeric()
                    || chars[i] == '_'
                    || (lang == Language::Kdl && chars[i] == '-'))
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let is_macro = lang == Language::Rust && i < n && chars[i] == '!';
            let tok = if is_macro {
                i += 1;
                TokenKind::Macro
            } else if is_keyword(&word, lang) {
                TokenKind::Keyword
            } else if word.starts_with(|c: char| c.is_ascii_uppercase())
                && matches!(
                    lang,
                    Language::Rust | Language::JsTs | Language::CStyle | Language::Python
                )
            {
                TokenKind::Type
            } else {
                TokenKind::Normal
            };
            for k in &mut kinds[start..i] {
                *k = tok;
            }
            continue;
        }

        i += 1;
    }

    kinds
}

fn is_keyword(w: &str, lang: Language) -> bool {
    match lang {
        Language::Rust => matches!(
            w,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "use"
                | "mod"
                | "if"
                | "else"
                | "match"
                | "for"
                | "while"
                | "loop"
                | "return"
                | "break"
                | "continue"
                | "const"
                | "static"
                | "type"
                | "where"
                | "as"
                | "in"
                | "ref"
                | "async"
                | "await"
                | "move"
                | "unsafe"
                | "crate"
                | "super"
                | "self"
                | "Self"
                | "true"
                | "false"
        ),
        Language::Nix => matches!(
            w,
            "let"
                | "in"
                | "with"
                | "inherit"
                | "rec"
                | "if"
                | "then"
                | "else"
                | "assert"
                | "or"
                | "import"
                | "builtins"
                | "true"
                | "false"
                | "null"
        ),
        Language::Toml | Language::Json => matches!(w, "true" | "false" | "null"),
        Language::Kdl => matches!(
            w,
            "theme"
                | "ui"
                | "outputs"
                | "output"
                | "keybinds"
                | "bind"
                | "spawn"
                | "snap"
                | "scale"
                | "reload"
                | "true"
                | "false"
                | "null"
        ),
        Language::Shell => matches!(
            w,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "do"
                | "done"
                | "while"
                | "case"
                | "esac"
                | "in"
                | "function"
                | "export"
                | "local"
                | "return"
                | "exit"
                | "echo"
        ),
        Language::Python => matches!(
            w,
            "def"
                | "class"
                | "import"
                | "from"
                | "as"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "while"
                | "return"
                | "yield"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "pass"
                | "break"
                | "continue"
                | "lambda"
                | "and"
                | "or"
                | "not"
                | "in"
                | "is"
                | "None"
                | "True"
                | "False"
                | "async"
                | "await"
        ),
        Language::JsTs => matches!(
            w,
            "function"
                | "const"
                | "let"
                | "var"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "break"
                | "continue"
                | "class"
                | "extends"
                | "import"
                | "export"
                | "from"
                | "default"
                | "async"
                | "await"
                | "new"
                | "try"
                | "catch"
                | "interface"
                | "type"
                | "true"
                | "false"
                | "null"
                | "undefined"
        ),
        Language::CStyle => matches!(
            w,
            "int"
                | "void"
                | "char"
                | "float"
                | "double"
                | "bool"
                | "struct"
                | "enum"
                | "typedef"
                | "const"
                | "static"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "switch"
                | "case"
                | "break"
                | "continue"
                | "sizeof"
                | "true"
                | "false"
                | "NULL"
                | "auto"
                | "class"
                | "public"
                | "private"
                | "namespace"
                | "func"
                | "package"
        ),
        Language::Css => matches!(
            w,
            "var" | "calc" | "rgb" | "rgba" | "linear-gradient" | "radial-gradient" | "important"
        ),
        _ => false,
    }
}
