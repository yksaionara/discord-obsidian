//! Code blocks coloured as Discord's client colours them: highlight.js's
//! classes (keyword, type, built-in, title, literal, string, number, comment,
//! meta, attribute, section, addition and deletion), which the window colours
//! with Discord's `--text-code-*` palette. A small tokenizer for each family
//! of languages covers those posted most; any other stays plain, as code
//! without a language does in Discord. Ported from RustCord's highlighter.
//!
//! It runs as a message's row is made, on that block alone, and keeps
//! nothing.

use std::borrow::Cow;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Keyword,
    Type,
    BuiltIn,
    /// A definition's or a call's name.
    Title,
    Literal,
    Attribute,
    Meta,
    Number,
    String,
    Comment,
    Section,
    Addition,
    Deletion,
}

#[derive(Default)]
struct Language {
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    builtins: &'static [&'static str],
    literals: &'static [&'static str],
    /// Words whose next name is a definition's (`fn main`).
    defs: &'static [&'static str],
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [u8],
    /// `name(` calls a function.
    calls: bool,
    /// Rust's `#[attributes]`, `macros!` and `'lifetimes`.
    rust: bool,
    /// `@decorators`.
    decorators: bool,
    /// The C family's `#include` lines.
    preprocessor: bool,
    /// JSON's, YAML's and TOML's `key:` and `key =`.
    keys: bool,
    /// TOML's and INI's `[section]` lines.
    sections: bool,
    /// `$variables`, in shells and PHP.
    dollar_vars: bool,
    case_insensitive: bool,
}

#[rustfmt::skip]
const RUST_KW: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "type", "union", "unsafe", "use",
    "where", "while", "yield",
];
#[rustfmt::skip]
const RUST_TYPES: &[&str] = &[
    "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize", "f32",
    "f64", "str", "char", "bool", "Box", "Option", "Result", "String", "Vec", "Self",
];
#[rustfmt::skip]
const RUST_BUILTINS: &[&str] = &[
    "Copy", "Send", "Sized", "Sync", "Drop", "Fn", "FnMut", "FnOnce", "ToOwned", "Clone", "Debug",
    "PartialEq", "PartialOrd", "Eq", "Ord", "AsRef", "AsMut", "Into", "From", "Default",
    "Iterator", "Extend", "IntoIterator", "DoubleEndedIterator", "ExactSizeIterator", "ToString",
    "Some", "None", "Ok", "Err", "drop",
];
#[rustfmt::skip]
const JS_KW: &[&str] = &[
    "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
    "default", "delete", "do", "else", "export", "extends", "finally", "for", "from", "function",
    "get", "if", "import", "in", "instanceof", "let", "new", "of", "return", "set", "static",
    "super", "switch", "this", "throw", "try", "typeof", "var", "void", "while", "with", "yield",
    "interface", "type", "enum", "implements", "private", "public", "protected", "readonly",
    "declare", "namespace", "abstract", "keyof",
];
#[rustfmt::skip]
const JS_TYPES: &[&str] = &[
    "string", "number", "boolean", "any", "unknown", "never", "object", "symbol", "bigint",
];
#[rustfmt::skip]
const JS_BUILTINS: &[&str] = &[
    "Object", "Array", "String", "Number", "Boolean", "Function", "Symbol", "Map", "Set",
    "WeakMap", "WeakSet", "Promise", "JSON", "Math", "Date", "RegExp", "Error", "TypeError",
    "console", "window", "document", "require", "module", "exports", "process", "globalThis",
    "setTimeout", "setInterval", "clearTimeout", "clearInterval", "parseInt", "parseFloat",
    "fetch",
];
const JS_LIT: &[&str] = &["true", "false", "null", "undefined", "NaN", "Infinity"];
#[rustfmt::skip]
const PY_KW: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield", "match",
    "case", "self", "cls",
];
#[rustfmt::skip]
const PY_BUILTINS: &[&str] = &[
    "print", "len", "range", "open", "str", "int", "float", "list", "dict", "set", "tuple", "bool",
    "type", "isinstance", "super", "enumerate", "zip", "map", "filter", "sorted", "sum", "min",
    "max", "abs", "input", "repr", "round", "any", "all", "iter", "next", "object", "Exception",
];
const PY_LIT: &[&str] = &["True", "False", "None"];
#[rustfmt::skip]
const C_KW: &[&str] = &[
    "auto", "break", "case", "catch", "class", "const", "constexpr", "continue", "default",
    "delete", "do", "else", "enum", "explicit", "extern", "for", "friend", "goto", "if", "inline",
    "namespace", "new", "operator", "private", "protected", "public", "return", "sizeof",
    "static", "struct", "switch", "template", "this", "throw", "try", "typedef", "typename",
    "union", "using", "virtual", "volatile", "while", "override", "final", "import", "package",
    "extends", "implements", "interface", "abstract", "synchronized", "throws", "instanceof",
    "var", "val", "fun", "when", "is", "in", "out", "object", "companion", "base", "readonly",
    "ref", "foreach", "get", "set", "async", "await", "lock", "params", "go", "func", "chan",
    "defer", "select", "range", "fallthrough", "map", "type",
];
#[rustfmt::skip]
const C_TYPES: &[&str] = &[
    "int", "long", "short", "char", "float", "double", "void", "bool", "unsigned", "signed",
    "size_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "int8_t", "int16_t", "int32_t",
    "int64_t", "string", "String", "boolean", "byte", "decimal", "object", "dynamic", "Integer",
    "Object", "Int", "Unit", "Any", "List", "error", "rune", "uint", "uint8", "uint32", "uint64",
    "int8", "int32", "int64", "float32", "float64", "std",
];
const C_LIT: &[&str] = &["true", "false", "null", "nullptr", "NULL", "nil", "iota"];
#[rustfmt::skip]
const C_BUILTINS: &[&str] = &[
    "printf", "scanf", "malloc", "free", "cout", "cin", "endl", "System", "Console", "println",
    "fmt", "make", "len", "append", "cap", "panic",
];
#[rustfmt::skip]
const LUA_KW: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if", "in", "local",
    "not", "or", "repeat", "return", "then", "until", "while",
];
#[rustfmt::skip]
const LUA_BUILTINS: &[&str] = &[
    "print", "pairs", "ipairs", "type", "tostring", "tonumber", "require", "table", "string",
    "math", "game", "workspace", "script", "Instance", "Vector3", "CFrame", "wait", "task",
    "pcall", "error", "setmetatable", "getmetatable", "select", "next",
];
const LUA_LIT: &[&str] = &["true", "false", "nil"];
#[rustfmt::skip]
const SH_KW: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "do", "done", "case", "esac", "in",
    "function", "return", "export", "local", "until", "select",
];
#[rustfmt::skip]
const SH_BUILTINS: &[&str] = &[
    "echo", "cd", "ls", "cat", "grep", "sed", "awk", "rm", "cp", "mv", "mkdir", "sudo", "apt",
    "npm", "pip", "cargo", "git", "curl", "chmod", "source", "exit", "read", "printf", "set",
    "unset", "Write-Host", "Get-ChildItem", "Set-Location",
];
#[rustfmt::skip]
const SQL_KW: &[&str] = &[
    "select", "from", "where", "insert", "into", "values", "update", "set", "delete", "create",
    "table", "drop", "alter", "add", "join", "left", "right", "inner", "outer", "on", "as", "and",
    "or", "not", "null", "is", "in", "like", "order", "by", "group", "having", "limit", "offset",
    "distinct", "primary", "key", "foreign", "references", "index", "union", "all", "case",
    "when", "then", "else", "end", "exists", "default",
];
#[rustfmt::skip]
const SQL_TYPES: &[&str] = &[
    "int", "integer", "bigint", "text", "varchar", "char", "boolean", "date", "timestamp", "real",
    "float", "decimal", "serial", "blob",
];
#[rustfmt::skip]
const CSS_KW: &[&str] = &[
    "important", "media", "import", "keyframes", "from", "to", "font-face", "supports",
];
const YAML_LIT: &[&str] = &["true", "false", "null", "yes", "no", "on", "off", "~"];

fn language(name: &str) -> Option<Language> {
    let c_like = || Language {
        keywords: C_KW,
        types: C_TYPES,
        literals: C_LIT,
        builtins: C_BUILTINS,
        defs: &[
            "class",
            "struct",
            "interface",
            "enum",
            "func",
            "fun",
            "namespace",
        ],
        line_comments: &["//"],
        block_comment: Some(("/*", "*/")),
        quotes: b"\"'`",
        calls: true,
        decorators: true,
        preprocessor: true,
        ..Default::default()
    };
    Some(match name {
        "rust" | "rs" => Language {
            keywords: RUST_KW,
            types: RUST_TYPES,
            builtins: RUST_BUILTINS,
            literals: &["true", "false"],
            defs: &["fn", "struct", "enum", "trait", "type", "union", "mod"],
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: b"\"'",
            calls: true,
            rust: true,
            ..Default::default()
        },
        "js" | "javascript" | "jsx" | "mjs" | "cjs" | "ts" | "typescript" | "tsx" | "node" => {
            Language {
                keywords: JS_KW,
                types: JS_TYPES,
                builtins: JS_BUILTINS,
                literals: JS_LIT,
                defs: &["function", "class", "interface", "enum", "type"],
                line_comments: &["//"],
                block_comment: Some(("/*", "*/")),
                quotes: b"\"'`",
                calls: true,
                decorators: true,
                ..Default::default()
            }
        }
        "py" | "python" | "python3" | "py3" | "gyp" => Language {
            keywords: PY_KW,
            builtins: PY_BUILTINS,
            literals: PY_LIT,
            defs: &["def", "class"],
            line_comments: &["#"],
            quotes: b"\"'",
            decorators: true,
            ..Default::default()
        },
        "c" | "h" | "cpp" | "c++" | "cc" | "hpp" | "cxx" | "cs" | "csharp" | "c#" | "java"
        | "kotlin" | "kt" | "go" | "golang" | "swift" | "dart" | "scala" | "php" | "glsl"
        | "hlsl" | "arduino" | "ino" => c_like(),
        "lua" | "luau" => Language {
            keywords: LUA_KW,
            builtins: LUA_BUILTINS,
            literals: LUA_LIT,
            defs: &["function"],
            line_comments: &["--"],
            block_comment: Some(("--[[", "]]")),
            quotes: b"\"'",
            calls: true,
            ..Default::default()
        },
        "sh" | "bash" | "shell" | "zsh" | "console" | "ps1" | "powershell" | "pwsh" | "bat"
        | "cmd" => Language {
            keywords: SH_KW,
            builtins: SH_BUILTINS,
            literals: &["true", "false"],
            line_comments: &["#"],
            quotes: b"\"'",
            dollar_vars: true,
            ..Default::default()
        },
        "sql" | "mysql" | "pgsql" | "postgres" | "sqlite" => Language {
            keywords: SQL_KW,
            types: SQL_TYPES,
            literals: &["true", "false"],
            line_comments: &["--"],
            block_comment: Some(("/*", "*/")),
            quotes: b"'\"",
            case_insensitive: true,
            ..Default::default()
        },
        "json" | "jsonc" | "json5" => Language {
            literals: &["true", "false", "null"],
            line_comments: &["//"],
            quotes: b"\"",
            keys: true,
            ..Default::default()
        },
        "yaml" | "yml" => Language {
            literals: YAML_LIT,
            line_comments: &["#"],
            quotes: b"\"'",
            keys: true,
            ..Default::default()
        },
        "toml" | "ini" | "cfg" | "conf" | "properties" | "env" => Language {
            literals: &["true", "false"],
            line_comments: &["#", ";"],
            quotes: b"\"'",
            keys: true,
            sections: true,
            ..Default::default()
        },
        "css" | "scss" | "sass" | "less" => Language {
            keywords: CSS_KW,
            line_comments: &["//"],
            block_comment: Some(("/*", "*/")),
            quotes: b"\"'",
            keys: true,
            ..Default::default()
        },
        _ => return None,
    })
}

/// The coloured runs of `code` in the language a fence names, in order;
/// what's between them is plain. Empty for a language it doesn't know.
pub fn highlight(language_name: &str, code: &str) -> Vec<(Range<usize>, Class)> {
    let name = language_name.trim().to_ascii_lowercase();
    match name.as_str() {
        "diff" | "patch" => diff(code),
        "html" | "xml" | "svg" | "xhtml" | "vue" => markup(code),
        name => language(name).map_or_else(Vec::new, |language| tokens(&language, code)),
    }
}

/// The language a fenced code block names on its opening line, given the
/// message and where the block's code starts in it.
pub fn fence_language(markdown: &str, code_start: usize) -> &str {
    let before = &markdown[..code_start.min(markdown.len())];
    let Some(fence) = before.rfind("```") else {
        return "";
    };
    let line = &before[fence + 3..];
    match line.find('\n') {
        Some(end) => line[..end].trim(),
        None => "",
    }
}

fn tokens(language: &Language, code: &str) -> Vec<(Range<usize>, Class)> {
    let bytes = code.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line_start = true;
    let mut previous: Cow<str> = Cow::Borrowed("");
    let ident_start = |c: u8| c.is_ascii_alphabetic() || c == b'_' || c >= 0x80;
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    let at = |i: usize, s: &str| bytes[i..].starts_with(s.as_bytes());
    let line_end = |i: usize| {
        bytes[i..]
            .iter()
            .position(|&c| c == b'\n')
            .map_or(n, |p| i + p)
    };
    while i < n {
        let c = bytes[i];
        if c == b'\n' {
            line_start = true;
            i += 1;
            continue;
        }
        if c == b' ' || c == b'\t' || c == b'\r' {
            i += 1;
            continue;
        }
        let was_line_start = line_start;
        line_start = false;
        // Block comments first, for Lua's `--[[`.
        if let Some((open, close)) = language.block_comment
            && at(i, open)
        {
            let end = code[i + open.len()..]
                .find(close)
                .map_or(n, |p| i + open.len() + p + close.len());
            out.push((i..end, Class::Comment));
            i = end;
            continue;
        }
        if language.line_comments.iter().any(|p| at(i, p)) && !(language.rust && at(i, "#")) {
            let end = line_end(i);
            out.push((i..end, Class::Comment));
            i = end;
            continue;
        }
        if was_line_start
            && ((language.sections && c == b'[') || (language.preprocessor && c == b'#'))
        {
            let end = line_end(i);
            out.push((
                i..end,
                if c == b'[' {
                    Class::Section
                } else {
                    Class::Meta
                },
            ));
            i = end;
            continue;
        }
        if language.rust && (at(i, "#[") || at(i, "#![")) {
            let mut depth = 0;
            let mut j = i;
            while j < n {
                match bytes[j] {
                    b'[' => depth += 1,
                    b']' => {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    b'\n' => break,
                    _ => {}
                }
                j += 1;
            }
            out.push((i..j, Class::Meta));
            i = j;
            continue;
        }
        if language.decorators && c == b'@' && i + 1 < n && ident_start(bytes[i + 1]) {
            let mut j = i + 1;
            while j < n && (ident(bytes[j]) || bytes[j] == b'.') {
                j += 1;
            }
            out.push((i..j, Class::Meta));
            i = j;
            continue;
        }
        if language.dollar_vars && c == b'$' {
            let mut j = i + 1;
            if j < n && bytes[j] == b'{' {
                while j < n && bytes[j] != b'}' && bytes[j] != b'\n' {
                    j += 1;
                }
                j = (j + 1).min(n);
            } else {
                while j < n && ident(bytes[j]) {
                    j += 1;
                }
            }
            out.push((i..j, Class::Literal));
            i = j;
            continue;
        }
        if language.quotes.contains(&c) {
            // In Rust, 'a is a lifetime, and 'x' or '\n' a character.
            if language.rust && c == b'\'' {
                let character =
                    (i + 2 < n && bytes[i + 2] == b'\'') || (i + 1 < n && bytes[i + 1] == b'\\');
                if !character {
                    let mut j = i + 1;
                    while j < n && ident(bytes[j]) {
                        j += 1;
                    }
                    i = j.max(i + 1);
                    continue;
                }
            }
            let triple =
                (c == b'"' || c == b'\'') && i + 2 < n && bytes[i + 1] == c && bytes[i + 2] == c;
            let mut j = i + if triple { 3 } else { 1 };
            while j < n {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if triple {
                    if j + 2 < n && bytes[j] == c && bytes[j + 1] == c && bytes[j + 2] == c {
                        j += 3;
                        break;
                    }
                } else if bytes[j] == c {
                    j += 1;
                    break;
                } else if bytes[j] == b'\n' && c != b'`' && !(language.rust && c == b'"') {
                    break;
                }
                j += 1;
            }
            let j = j.min(n);
            // A JSON or YAML key is a string before `:`.
            let next = bytes[j..]
                .iter()
                .find(|&&x| x != b' ' && x != b'\t')
                .copied();
            let class = if language.keys && next == Some(b':') {
                Class::Attribute
            } else {
                Class::String
            };
            out.push((i..j, class));
            i = j;
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && i + 1 < n && bytes[i + 1].is_ascii_digit()) {
            let mut j = i + 1;
            while j < n
                && (bytes[j].is_ascii_alphanumeric()
                    || bytes[j] == b'_'
                    || (bytes[j] == b'.' && j + 1 < n && bytes[j + 1].is_ascii_digit()))
            {
                j += 1;
            }
            out.push((i..j, Class::Number));
            i = j;
            continue;
        }
        if ident_start(c) {
            let mut j = i + 1;
            while j < n && (ident(bytes[j]) || (language.keys && bytes[j] == b'-')) {
                j += 1;
            }
            while j < n && !code.is_char_boundary(j) {
                j += 1;
            }
            let word = if language.case_insensitive {
                Cow::Owned(code[i..j].to_ascii_lowercase())
            } else {
                Cow::Borrowed(&code[i..j])
            };
            let next = bytes[j..]
                .iter()
                .find(|&&x| x != b' ' && x != b'\t')
                .copied();
            // Rust's macros, `println!`, which highlight.js calls built in.
            if language.rust && j < n && bytes[j] == b'!' && bytes.get(j + 1) != Some(&b'=') {
                out.push((i..j + 1, Class::BuiltIn));
                previous = word;
                i = j + 1;
                continue;
            }
            let class = if language.keys
                && was_line_start
                && (next == Some(b':') || (language.sections && next == Some(b'=')))
            {
                Some(Class::Attribute)
            } else if language.keywords.contains(&&*word) {
                Some(Class::Keyword)
            } else if language.literals.contains(&&*word) {
                Some(Class::Literal)
            } else if language.types.contains(&&*word) {
                Some(Class::Type)
            } else if language.builtins.contains(&&*word) {
                Some(Class::BuiltIn)
            } else if language.defs.contains(&&*previous) || (language.calls && next == Some(b'('))
            {
                Some(Class::Title)
            } else {
                None
            };
            if let Some(class) = class {
                out.push((i..j, class));
            }
            previous = word;
            i = j;
            continue;
        }
        i += 1;
        while i < n && !code.is_char_boundary(i) {
            i += 1;
        }
    }
    out
}

/// `diff`: added and taken lines, hunks and file headers.
fn diff(code: &str) -> Vec<(Range<usize>, Class)> {
    let mut out = Vec::new();
    let mut start = 0;
    for line in code.split_inclusive('\n') {
        let end = start + line.trim_end_matches('\n').len();
        let class = if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@")
        {
            Some(Class::Meta)
        } else if line.starts_with('+') {
            Some(Class::Addition)
        } else if line.starts_with('-') {
            Some(Class::Deletion)
        } else {
            None
        };
        if let Some(class) = class {
            out.push((start..end, class));
        }
        start += line.len();
    }
    out
}

/// HTML and XML: tag and attribute names, strings and comments.
fn markup(code: &str) -> Vec<(Range<usize>, Class)> {
    let bytes = code.as_bytes();
    let n = bytes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if bytes[i..].starts_with(b"<!--") {
            let end = code[i..].find("-->").map_or(n, |p| i + p + 3);
            out.push((i..end, Class::Comment));
            i = end;
            continue;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        if j < n && matches!(bytes[j], b'/' | b'!' | b'?') {
            j += 1;
        }
        let name = j;
        while j < n && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':') {
            j += 1;
        }
        if j > name {
            out.push((name..j, Class::Section));
        }
        while j < n && bytes[j] != b'>' {
            if bytes[j] == b'"' || bytes[j] == b'\'' {
                let (quote, start) = (bytes[j], j);
                j += 1;
                while j < n && bytes[j] != quote {
                    j += 1;
                }
                j = (j + 1).min(n);
                out.push((start..j, Class::String));
                continue;
            }
            if bytes[j].is_ascii_alphabetic() {
                let start = j;
                while j < n
                    && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b':' | b'_'))
                {
                    j += 1;
                }
                out.push((start..j, Class::Attribute));
                continue;
            }
            j += 1;
        }
        i = (j + 1).min(n);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(language: &str, code: &str) -> Vec<(String, Class)> {
        highlight(language, code)
            .into_iter()
            .map(|(range, class)| (code[range].to_owned(), class))
            .collect()
    }

    #[test]
    fn colours_rust_as_highlight_js_does() {
        let found = classes(
            "rust",
            "fn main() {\n    println!(\"hello\"); // hi\n    let x: u8 = 5;\n}",
        );
        for expected in [
            ("fn", Class::Keyword),
            ("main", Class::Title),
            ("println!", Class::BuiltIn),
            ("\"hello\"", Class::String),
            ("// hi", Class::Comment),
            ("u8", Class::Type),
            ("5", Class::Number),
        ] {
            assert!(
                found.contains(&(expected.0.to_owned(), expected.1)),
                "{expected:?} in {found:?}"
            );
        }
    }

    #[test]
    fn colours_keys_and_leaves_unknown_languages_plain() {
        let found = classes("json", "{\"a\": \"b\", \"n\": 1}");
        assert_eq!(found[0], ("\"a\"".into(), Class::Attribute));
        assert_eq!(found[1], ("\"b\"".into(), Class::String));
        assert!(highlight("brainfuck", "+++").is_empty());
        let found = classes("Python", "def f(x):\n    return None  # é");
        assert!(found.contains(&("f".into(), Class::Title)));
        assert!(found.contains(&("None".into(), Class::Literal)));
        assert!(found.contains(&("# é".into(), Class::Comment)));
        let found = classes("diff", "-old\n+new");
        assert_eq!(
            found,
            [
                ("-old".into(), Class::Deletion),
                ("+new".into(), Class::Addition)
            ]
        );
    }

    #[test]
    fn finds_the_language_a_fence_names() {
        let message = "look:\n```rs\nfn x() {}\n```";
        let start = message.find("fn").unwrap();
        assert_eq!(fence_language(message, start), "rs");
        let bare = "```\ncode\n```";
        assert_eq!(fence_language(bare, bare.find("code").unwrap()), "");
        let inline = "```code```";
        assert_eq!(fence_language(inline, 3), "");
    }
}
