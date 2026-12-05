//! A port of graphql-js 17's lexer (`language/lexer.ts`), with its exact
//! syntax-error descriptions.

use super::GqlError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sof,
    Eof,
    Bang,
    Dollar,
    Amp,
    ParenL,
    ParenR,
    Dot,
    Spread,
    Colon,
    Equals,
    At,
    BracketL,
    BracketR,
    BraceL,
    Pipe,
    BraceR,
    Name,
    Int,
    Float,
    String,
    BlockString,
    Comment,
}

impl Kind {
    pub fn desc(self) -> &'static str {
        match self {
            Kind::Sof => "<SOF>",
            Kind::Eof => "<EOF>",
            Kind::Bang => "!",
            Kind::Dollar => "$",
            Kind::Amp => "&",
            Kind::ParenL => "(",
            Kind::ParenR => ")",
            Kind::Dot => ".",
            Kind::Spread => "...",
            Kind::Colon => ":",
            Kind::Equals => "=",
            Kind::At => "@",
            Kind::BracketL => "[",
            Kind::BracketR => "]",
            Kind::BraceL => "{",
            Kind::Pipe => "|",
            Kind::BraceR => "}",
            Kind::Name => "Name",
            Kind::Int => "Int",
            Kind::Float => "Float",
            Kind::String => "String",
            Kind::BlockString => "BlockString",
            Kind::Comment => "Comment",
        }
    }

    pub fn is_punctuator(self) -> bool {
        matches!(
            self,
            Kind::Bang
                | Kind::Dollar
                | Kind::Amp
                | Kind::ParenL
                | Kind::ParenR
                | Kind::Dot
                | Kind::Spread
                | Kind::Colon
                | Kind::Equals
                | Kind::At
                | Kind::BracketL
                | Kind::BracketR
                | Kind::BraceL
                | Kind::Pipe
                | Kind::BraceR
        )
    }

    /// graphql-js `getTokenKindDesc`.
    pub fn kind_desc(self) -> String {
        if self.is_punctuator() {
            format!("\"{}\"", self.desc())
        } else {
            self.desc().to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: Kind,
    /// Byte offsets into the source.
    pub start: usize,
    pub end: usize,
    pub value: Option<String>,
}

impl Token {
    /// graphql-js `getTokenDesc`.
    pub fn desc(&self) -> String {
        match &self.value {
            Some(v) => format!("{} \"{v}\"", self.kind.kind_desc()),
            None => self.kind.kind_desc(),
        }
    }
}

pub struct Lexer<'a> {
    pub source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    pub token: Token,
    pub last_end: usize,
}

fn syntax(source: &str, at: usize, description: impl Into<String>) -> GqlError {
    GqlError::syntax(source, at, description.into())
}

impl<'a> Lexer<'a> {
    pub fn new(source: &'a str) -> Self {
        Lexer {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            token: Token {
                kind: Kind::Sof,
                start: 0,
                end: 0,
                value: None,
            },
            last_end: 0,
        }
    }

    /// Advance to the next significant token.
    pub fn advance(&mut self) -> Result<&Token, GqlError> {
        self.last_end = self.token.end;
        loop {
            let t = self.read_token()?;
            if t.kind != Kind::Comment {
                self.token = t;
                return Ok(&self.token);
            }
        }
    }

    /// The token after the current one, without consuming it.
    pub fn lookahead(&self) -> Result<Token, GqlError> {
        let mut copy = Lexer {
            source: self.source,
            bytes: self.bytes,
            pos: self.pos,
            token: self.token.clone(),
            last_end: self.last_end,
        };
        Ok(copy.advance()?.clone())
    }

    fn char_at(&self, p: usize) -> Option<char> {
        self.source[p..].chars().next()
    }

    /// graphql-js `printCodePointAt`.
    fn print_code_point_at(&self, p: usize) -> String {
        match self.char_at(p) {
            None => "<EOF>".into(),
            Some(c) => {
                let code = c as u32;
                if (0x20..=0x7e).contains(&code) {
                    if c == '"' {
                        "'\"'".into()
                    } else {
                        format!("\"{c}\"")
                    }
                } else {
                    format!("U+{code:04X}")
                }
            }
        }
    }

    fn tok(&self, kind: Kind, start: usize, end: usize, value: Option<String>) -> Token {
        Token {
            kind,
            start,
            end,
            value,
        }
    }

    fn read_token(&mut self) -> Result<Token, GqlError> {
        let len = self.bytes.len();
        let mut p = self.pos;
        while p < len {
            let b = self.bytes[p];
            match b {
                // BOM, whitespace, line terminators, commas
                b' ' | b'\t' | b',' | b'\n' | b'\r' => {
                    p += 1;
                    continue;
                }
                0xEF if self.source[p..].starts_with('\u{FEFF}') => {
                    p += 3;
                    continue;
                }
                b'#' => {
                    let start = p;
                    p += 1;
                    while p < len && self.bytes[p] != b'\n' && self.bytes[p] != b'\r' {
                        p += self.char_at(p).map(|c| c.len_utf8()).unwrap_or(1);
                    }
                    self.pos = p;
                    return Ok(self.tok(
                        Kind::Comment,
                        start,
                        p,
                        Some(self.source[start + 1..p].to_string()),
                    ));
                }
                _ => {}
            }
            let single = |k: Kind| Some(k);
            let punct = match b {
                b'!' => single(Kind::Bang),
                b'$' => single(Kind::Dollar),
                b'&' => single(Kind::Amp),
                b'(' => single(Kind::ParenL),
                b')' => single(Kind::ParenR),
                b':' => single(Kind::Colon),
                b'=' => single(Kind::Equals),
                b'@' => single(Kind::At),
                b'[' => single(Kind::BracketL),
                b']' => single(Kind::BracketR),
                b'{' => single(Kind::BraceL),
                b'|' => single(Kind::Pipe),
                b'}' => single(Kind::BraceR),
                _ => None,
            };
            if let Some(k) = punct {
                self.pos = p + 1;
                return Ok(self.tok(k, p, p + 1, None));
            }
            if b == b'.' {
                if self.source[p..].starts_with("...") {
                    self.pos = p + 3;
                    return Ok(self.tok(Kind::Spread, p, p + 3, None));
                }
                if self.source[p..].starts_with("..") {
                    return Err(syntax(
                        self.source,
                        p,
                        "Unexpected \"..\", did you mean \"...\"?",
                    ));
                }
                return Err(syntax(
                    self.source,
                    p,
                    format!("Unexpected character: {}.", self.print_code_point_at(p)),
                ));
            }
            if b == b'_' || b.is_ascii_alphabetic() {
                let start = p;
                while p < len && (self.bytes[p] == b'_' || self.bytes[p].is_ascii_alphanumeric()) {
                    p += 1;
                }
                self.pos = p;
                return Ok(self.tok(
                    Kind::Name,
                    start,
                    p,
                    Some(self.source[start..p].to_string()),
                ));
            }
            if b.is_ascii_digit() || b == b'-' {
                return self.read_number(p);
            }
            if b == b'"' {
                if self.source[p..].starts_with("\"\"\"") {
                    return self.read_block_string(p);
                }
                return self.read_string(p);
            }
            let msg = if b == b'\'' {
                "Unexpected single quote character ('), did you mean to use a double quote (\")?"
                    .to_string()
            } else {
                let c = self.char_at(p).unwrap_or('\0');
                let printable = c == '\t' || (c as u32 >= 0x20 && c as u32 != 0x7f);
                if printable && !(c as u32 >= 0x80 && c.is_control()) {
                    format!("Unexpected character: {}.", self.print_code_point_at(p))
                } else {
                    format!("Invalid character: {}.", self.print_code_point_at(p))
                }
            };
            return Err(syntax(self.source, p, msg));
        }
        self.pos = len;
        Ok(self.tok(Kind::Eof, len, len, None))
    }

    fn read_digits(&self, mut p: usize) -> Result<usize, GqlError> {
        if p >= self.bytes.len() || !self.bytes[p].is_ascii_digit() {
            return Err(syntax(
                self.source,
                p,
                format!(
                    "Invalid number, expected digit but got: {}.",
                    self.print_code_point_at(p)
                ),
            ));
        }
        while p < self.bytes.len() && self.bytes[p].is_ascii_digit() {
            p += 1;
        }
        Ok(p)
    }

    fn read_number(&mut self, start: usize) -> Result<Token, GqlError> {
        let mut p = start;
        let mut is_float = false;
        if self.bytes[p] == b'-' {
            p += 1;
        }
        if p < self.bytes.len() && self.bytes[p] == b'0' {
            p += 1;
            if p < self.bytes.len() && self.bytes[p].is_ascii_digit() {
                return Err(syntax(
                    self.source,
                    p,
                    format!(
                        "Invalid number, unexpected digit after 0: {}.",
                        self.print_code_point_at(p)
                    ),
                ));
            }
        } else {
            p = self.read_digits(p)?;
        }
        if p < self.bytes.len() && self.bytes[p] == b'.' {
            is_float = true;
            p = self.read_digits(p + 1)?;
        }
        if p < self.bytes.len() && (self.bytes[p] == b'e' || self.bytes[p] == b'E') {
            is_float = true;
            p += 1;
            if p < self.bytes.len() && (self.bytes[p] == b'+' || self.bytes[p] == b'-') {
                p += 1;
            }
            p = self.read_digits(p)?;
        }
        if p < self.bytes.len()
            && (self.bytes[p] == b'.'
                || self.bytes[p] == b'_'
                || self.bytes[p].is_ascii_alphabetic())
        {
            return Err(syntax(
                self.source,
                p,
                format!(
                    "Invalid number, expected digit but got: {}.",
                    self.print_code_point_at(p)
                ),
            ));
        }
        self.pos = p;
        Ok(self.tok(
            if is_float { Kind::Float } else { Kind::Int },
            start,
            p,
            Some(self.source[start..p].to_string()),
        ))
    }

    fn read_string(&mut self, start: usize) -> Result<Token, GqlError> {
        let mut p = start + 1;
        let mut value = String::new();
        loop {
            let Some(c) = self.char_at(p) else {
                return Err(syntax(self.source, p, "Unterminated string."));
            };
            match c {
                '"' => {
                    self.pos = p + 1;
                    return Ok(self.tok(Kind::String, start, p + 1, Some(value)));
                }
                '\n' | '\r' => return Err(syntax(self.source, p, "Unterminated string.")),
                '\\' => {
                    let next = self.char_at(p + 1);
                    let (ch, size) = match next {
                        Some('"') => ('"', 2),
                        Some('\\') => ('\\', 2),
                        Some('/') => ('/', 2),
                        Some('b') => ('\u{8}', 2),
                        Some('f') => ('\u{c}', 2),
                        Some('n') => ('\n', 2),
                        Some('r') => ('\r', 2),
                        Some('t') => ('\t', 2),
                        Some('u') => self.read_unicode_escape(p)?,
                        _ => {
                            let end = (p + 2).min(self.source.len());
                            return Err(syntax(
                                self.source,
                                p,
                                format!(
                                    "Invalid character escape sequence: \"{}\".",
                                    &self.source[p..end]
                                ),
                            ));
                        }
                    };
                    value.push(ch);
                    p += size;
                }
                c => {
                    if (c as u32) < 0x20 && c != '\t' {
                        return Err(syntax(
                            self.source,
                            p,
                            format!(
                                "Invalid character within String: {}.",
                                self.print_code_point_at(p)
                            ),
                        ));
                    }
                    value.push(c);
                    p += c.len_utf8();
                }
            }
        }
    }

    fn read_unicode_escape(&self, p: usize) -> Result<(char, usize), GqlError> {
        let src = self.source;
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        if src[p..].starts_with("\\u{") {
            if let Some(close) = src[p + 3..].find('}') {
                let digits = &src[p + 3..p + 3 + close];
                if let Some(code) = hex(digits).filter(|_| !digits.is_empty() && digits.len() <= 8)
                {
                    if let Some(c) = char::from_u32(code) {
                        return Ok((c, 4 + close));
                    }
                }
            }
            let end = src[p..].find('}').map(|i| p + i + 1).unwrap_or(src.len());
            return Err(syntax(
                src,
                p,
                format!("Invalid Unicode escape sequence: \"{}\".", &src[p..end]),
            ));
        }
        let end = (p + 6).min(src.len());
        let digits = src.get(p + 2..end).unwrap_or("");
        if digits.len() == 4 {
            if let Some(code) = hex(digits) {
                if let Some(c) = char::from_u32(code) {
                    return Ok((c, 6));
                }
                // a surrogate pair: 😀
                if (0xD800..0xDC00).contains(&code) && src[end..].starts_with("\\u") {
                    if let Some(low) = src.get(end + 2..end + 6).and_then(hex) {
                        if (0xDC00..0xE000).contains(&low) {
                            let c = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            if let Some(c) = char::from_u32(c) {
                                return Ok((c, 12));
                            }
                        }
                    }
                }
            }
        }
        Err(syntax(
            src,
            p,
            format!("Invalid Unicode escape sequence: \"{}\".", &src[p..end]),
        ))
    }

    fn read_block_string(&mut self, start: usize) -> Result<Token, GqlError> {
        let src = self.source;
        let mut p = start + 3;
        let mut raw = String::new();
        loop {
            if p >= src.len() {
                return Err(syntax(src, p, "Unterminated string."));
            }
            if src[p..].starts_with("\"\"\"") {
                self.pos = p + 3;
                return Ok(self.tok(
                    Kind::BlockString,
                    start,
                    p + 3,
                    Some(dedent_block_string(&raw)),
                ));
            }
            if src[p..].starts_with("\\\"\"\"") {
                raw.push_str("\"\"\"");
                p += 4;
                continue;
            }
            let c = self.char_at(p).expect("in bounds");
            if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') {
                return Err(syntax(
                    src,
                    p,
                    format!(
                        "Invalid character within String: {}.",
                        self.print_code_point_at(p)
                    ),
                ));
            }
            raw.push(c);
            p += c.len_utf8();
        }
    }
}

/// graphql-js `dedentBlockStringLines`, joined with `\n`.
fn dedent_block_string(raw: &str) -> String {
    let lines: Vec<&str> = raw
        .split("\r\n")
        .flat_map(|l| l.split(['\n', '\r']))
        .collect();
    let mut common: Option<usize> = None;
    let mut first_non_empty: Option<usize> = None;
    let mut last_non_empty: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        if indent == line.chars().count() {
            continue;
        }
        first_non_empty.get_or_insert(i);
        last_non_empty = Some(i);
        if i != 0 && common.is_none_or(|c| indent < c) {
            common = Some(indent);
        }
    }
    let (Some(first), Some(last)) = (first_non_empty, last_non_empty) else {
        return String::new();
    };
    let common = common.unwrap_or(0);
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if i == 0 {
                l.to_string()
            } else {
                l.chars().skip(common).collect()
            }
        })
        .collect::<Vec<_>>()[first..=last]
        .join("\n")
}
