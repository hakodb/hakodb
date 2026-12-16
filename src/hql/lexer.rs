//! The HQL lexical layer.
//!
//! The keywords are case-insensitive; the identifiers are the engine's data,
//! so they are case-sensitive. The quoted identifier (`"..."`) names a
//! collection or a field literally; the string literal (`'...'`) is a value.

use super::HqlError;

/// One token of an HQL script.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    /// A bare identifier (a keyword is an identifier the parser reads in a
    /// keyword position).
    Ident(String),
    /// A quoted identifier - `"a b"`.
    Quoted(String),
    /// A string literal - `'x'`.
    Str(String),
    /// An integer literal.
    Int(i64),
    /// A float literal.
    Float(f64),
    /// A parameter - `$name` or `$1`.
    Param(String),
    /// A punctuation or an operator.
    Sym(&'static str),
    /// The end of the script.
    Eof,
}

/// A token and its byte offset in the script.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    /// The token itself.
    pub tok: Tok,
    /// The byte offset of the token in the script.
    pub pos: usize,
}

/// The two-character operators - they win over the one-character ones.
const TWO_CHAR_SYMS: [&str; 5] = ["==", "!=", "<>", ">=", "<="];

/// The one-character punctuation and operators.
const ONE_CHAR_SYMS: [&str; 17] = [
    "=", ">", "<", ",", "(", ")", "*", "/", "+", "-", ";", ".", "[", "]", "{", "}", ":",
];

/// Split the script into its tokens.
pub(crate) fn lex(src: &str) -> Result<Vec<Token>, HqlError> {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut out: Vec<Token> = Vec::new();
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                // A line comment - to the end of the line.
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                // A block comment - not nested.
                let start = i;
                i += 2;
                loop {
                    if i + 1 >= bytes.len() {
                        return Err(error(src, start, "unterminated block comment"));
                    }
                    if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            b'"' => {
                let (text, next) = quoted(src, i, b'"')?;
                out.push(Token {
                    tok: Tok::Quoted(text),
                    pos: i,
                });
                i = next;
            }
            b'\'' => {
                let (text, next) = quoted(src, i, b'\'')?;
                out.push(Token {
                    tok: Tok::Str(text),
                    pos: i,
                });
                i = next;
            }
            b'$' => {
                let start = i;
                i += 1;
                let name_start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                if i == name_start {
                    return Err(error(src, start, "a parameter needs a name (`$name` or `$1`)"));
                }
                out.push(Token {
                    tok: Tok::Param(src[name_start..i].to_string()),
                    pos: start,
                });
            }
            b'0'..=b'9' => {
                let start = i;
                let mut float = false;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    float = true;
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if matches!(bytes.get(i), Some(b'e') | Some(b'E')) {
                    let mut j = i + 1;
                    if matches!(bytes.get(j), Some(b'+') | Some(b'-')) {
                        j += 1;
                    }
                    if bytes.get(j).is_some_and(u8::is_ascii_digit) {
                        float = true;
                        i = j;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
                let text = &src[start..i];
                let tok = if float {
                    Tok::Float(text.parse::<f64>().map_err(|_| {
                        error(src, start, "malformed number")
                    })?)
                } else {
                    Tok::Int(
                        text.parse::<i64>()
                            .map_err(|_| error(src, start, "malformed number"))?,
                    )
                };
                out.push(Token { tok, pos: start });
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                out.push(Token {
                    tok: Tok::Ident(src[start..i].to_string()),
                    pos: start,
                });
            }
            _ => {
                let start = i;
                let two: String = src.get(i..i + 2).unwrap_or_default().to_string();
                if TWO_CHAR_SYMS.contains(&two.as_str()) {
                    let sym = TWO_CHAR_SYMS
                        .iter()
                        .find(|s| **s == two)
                        .expect("the two-char symbol is in the table");
                    out.push(Token {
                        tok: Tok::Sym(sym),
                        pos: start,
                    });
                    i += 2;
                    continue;
                }
                let one = &src[i..i + 1];
                if ONE_CHAR_SYMS.contains(&one) {
                    let sym = ONE_CHAR_SYMS
                        .iter()
                        .find(|s| **s == one)
                        .expect("the one-char symbol is in the table");
                    out.push(Token {
                        tok: Tok::Sym(sym),
                        pos: start,
                    });
                    i += 1;
                    continue;
                }
                return Err(error(
                    src,
                    start,
                    &format!("unexpected character `{}`", one),
                ));
            }
        }
    }
    out.push(Token {
        tok: Tok::Eof,
        pos: src.len(),
    });
    Ok(out)
}

/// Read a quoted run: the text and the offset after the closing quote. The
/// quote is doubled to escape it (`""` is one quote).
fn quoted(src: &str, start: usize, quote: u8) -> Result<(String, usize), HqlError> {
    let bytes = src.as_bytes();
    let mut i = start + 1;
    let mut text = String::new();
    loop {
        if i >= bytes.len() {
            let what = if quote == b'"' {
                "unterminated quoted identifier"
            } else {
                "unterminated string literal"
            };
            return Err(error(src, start, what));
        }
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                text.push(quote as char);
                i += 2;
                continue;
            }
            return Ok((text, i + 1));
        }
        let ch = src[i..].chars().next().expect("the offset is on a char boundary");
        text.push(ch);
        i += ch.len_utf8();
    }
}

/// A parse error at the byte offset, with the line and the column in the
/// message.
pub(crate) fn error(src: &str, pos: usize, message: &str) -> HqlError {
    let (line, column) = line_col(src, pos);
    HqlError::Parse {
        message: format!("{message} (line {line}, column {column})"),
        position: pos,
    }
}

/// The line and the column (both 1-based) of a byte offset.
fn line_col(src: &str, pos: usize) -> (usize, usize) {
    let upto = &src[..pos.min(src.len())];
    let line = upto.matches('\n').count() + 1;
    let column = upto.rsplit('\n').next().map_or(1, |l| l.chars().count() + 1);
    (line, column)
}
