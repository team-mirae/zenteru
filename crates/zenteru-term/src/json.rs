//! A small JSON value type with a parser and serializer, so the API server
//! needs no serde. Numbers are kept as f64 (integers up to 2^53 round-trip).

use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Json {
    #[default]
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    pub fn obj() -> Self {
        Json::Obj(BTreeMap::new())
    }

    /// Builder: `Json::obj().with("a", 1)`.
    pub fn with(mut self, k: &str, v: impl Into<Json>) -> Self {
        if let Json::Obj(m) = &mut self {
            m.insert(k.to_string(), v.into());
        }
        self
    }

    pub fn set(&mut self, k: &str, v: impl Into<Json>) {
        if let Json::Obj(m) = self {
            m.insert(k.to_string(), v.into());
        }
    }

    pub fn get(&self, k: &str) -> &Json {
        static NULL: Json = Json::Null;
        match self {
            Json::Obj(m) => m.get(k).unwrap_or(&NULL),
            _ => &NULL,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64().filter(|n| n.fract() == 0.0).map(|n| n as i64)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> &[Json] {
        match self {
            Json::Arr(a) => a,
            _ => &[],
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn to_string(&self) -> String {
        let mut s = String::new();
        self.write(&mut s);
        s
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Num(n) => {
                if !n.is_finite() {
                    out.push_str("null");
                } else if n.fract() == 0.0 && n.abs() < 1e15 {
                    let _ = write!(out, "{}", *n as i64);
                } else {
                    let _ = write!(out, "{n}");
                }
            }
            Json::Str(s) => write_str(s, out),
            Json::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    v.write(out);
                }
                out.push(']');
            }
            Json::Obj(m) => {
                out.push('{');
                for (i, (k, v)) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_str(k, out);
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }

    pub fn parse(s: &str) -> Result<Json, String> {
        let mut p = P { b: s.as_bytes(), i: 0, depth: 0 };
        p.ws();
        let v = p.value()?;
        p.ws();
        if p.i != p.b.len() {
            return Err(format!("trailing data at {}", p.i));
        }
        Ok(v)
    }
}

/// The bytes a JSON string can't always hold as they are: controls, the
/// quote, the backslash, 0xC2, which starts U+0085, and 0xE2, which starts
/// U+2028 and U+2029 (and much else).
const SPECIAL: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = 0;
    while i < 0x20 {
        t[i] = true;
        i += 1;
    }
    t[b'"' as usize] = true;
    t[b'\\' as usize] = true;
    t[0xC2] = true;
    t[0xE2] = true;
    t
};

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    // Most text needs no escaping: copy the runs between the characters
    // that do, instead of pushing one character at a time. Every byte
    // looked for is ASCII or starts a character, so the cuts fall on
    // character boundaries.
    let b = s.as_bytes();
    let (mut from, mut i) = (0, 0);
    while i < b.len() {
        if !SPECIAL[b[i] as usize] {
            i += 1;
            continue;
        }
        let (esc, len) = match b[i] {
            b'"' => ("\\\"", 1),
            b'\\' => ("\\\\", 1),
            b'\n' => ("\\n", 1),
            b'\r' => ("\\r", 1),
            b'\t' => ("\\t", 1),
            c if c < 0x20 => {
                out.push_str(&s[from..i]);
                let _ = write!(out, "\\u{c:04x}");
                i += 1;
                from = i;
                continue;
            }
            // U+0085, U+2028 and U+2029 end a line for some readers, as the
            // C0 controls do: a string must never look like two messages.
            0xC2 if b[i + 1..].starts_with(&[0x85]) => ("\\u0085", 2),
            0xE2 if b[i + 1..].starts_with(&[0x80, 0xA8]) => ("\\u2028", 3),
            0xE2 if b[i + 1..].starts_with(&[0x80, 0xA9]) => ("\\u2029", 3),
            _ => {
                i += 1;
                continue;
            }
        };
        out.push_str(&s[from..i]);
        out.push_str(esc);
        i += len;
        from = i;
    }
    out.push_str(&s[from..]);
    out.push('"');
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
    depth: usize,
}

impl P<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn err<T>(&self, m: &str) -> Result<T, String> {
        Err(format!("{m} at {}", self.i))
    }

    fn lit(&mut self, l: &str, v: Json) -> Result<Json, String> {
        if self.b[self.i..].starts_with(l.as_bytes()) {
            self.i += l.len();
            Ok(v)
        } else {
            self.err("bad literal")
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.depth += 1;
        if self.depth > 128 {
            return self.err("too deep");
        }
        let r = match self.b.get(self.i) {
            None => self.err("unexpected end"),
            Some(b'n') => self.lit("null", Json::Null),
            Some(b't') => self.lit("true", Json::Bool(true)),
            Some(b'f') => self.lit("false", Json::Bool(false)),
            Some(b'"') => self.string().map(Json::Str),
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                } else {
                    loop {
                        self.ws();
                        a.push(self.value()?);
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b']') => {
                                self.i += 1;
                                break;
                            }
                            _ => return self.err("expected , or ]"),
                        }
                    }
                }
                Ok(Json::Arr(a))
            }
            Some(b'{') => {
                self.i += 1;
                let mut m = BTreeMap::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                } else {
                    loop {
                        self.ws();
                        if self.b.get(self.i) != Some(&b'"') {
                            return self.err("expected key");
                        }
                        let k = self.string()?;
                        self.ws();
                        if self.b.get(self.i) != Some(&b':') {
                            return self.err("expected :");
                        }
                        self.i += 1;
                        self.ws();
                        let v = self.value()?;
                        m.insert(k, v);
                        self.ws();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b'}') => {
                                self.i += 1;
                                break;
                            }
                            _ => return self.err("expected , or }"),
                        }
                    }
                }
                Ok(Json::Obj(m))
            }
            Some(c) if *c == b'-' || c.is_ascii_digit() => {
                let st = self.i;
                self.i += 1;
                while self.i < self.b.len()
                    && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                {
                    self.i += 1;
                }
                std::str::from_utf8(&self.b[st..self.i])
                    .ok()
                    .and_then(|s| s.parse::<f64>().ok())
                    .map(Json::Num)
                    .ok_or_else(|| format!("bad number at {st}"))
            }
            _ => self.err("unexpected character"),
        };
        self.depth -= 1;
        r
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let h = self.b.get(self.i..self.i + 4).ok_or("short \\u escape")?;
        // Four hex digits (from_str_radix alone would take "+123").
        let s = std::str::from_utf8(h).ok().filter(|_| h.iter().all(u8::is_ascii_hexdigit)).ok_or("bad \\u")?;
        let v = u32::from_str_radix(s, 16).map_err(|_| "bad \\u")?;
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let st = self.i;
            while self.i < self.b.len() && self.b[self.i] != b'"' && self.b[self.i] != b'\\' {
                self.i += 1;
            }
            out.push_str(std::str::from_utf8(&self.b[st..self.i]).map_err(|_| "bad utf-8")?);
            match self.b.get(self.i) {
                None => return self.err("unterminated string"),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                _ => {
                    self.i += 1;
                    let e = *self.b.get(self.i).ok_or("bad escape")?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp)
                                && self.b.get(self.i..self.i + 2) == Some(b"\\u")
                            {
                                let next = self.i;
                                self.i += 2;
                                let lo = self.hex4()?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                } else {
                                    // Not a pair: that escape is a character
                                    // of its own, read on the next round.
                                    self.i = next;
                                }
                            }
                            out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                        }
                        _ => return self.err("bad escape"),
                    }
                }
            }
        }
    }
}

impl From<&str> for Json {
    fn from(s: &str) -> Self {
        Json::Str(s.to_string())
    }
}
impl From<String> for Json {
    fn from(s: String) -> Self {
        Json::Str(s)
    }
}
impl From<&String> for Json {
    fn from(s: &String) -> Self {
        Json::Str(s.clone())
    }
}
impl From<bool> for Json {
    fn from(b: bool) -> Self {
        Json::Bool(b)
    }
}
macro_rules! num {
    ($($t:ty),*) => {$(impl From<$t> for Json { fn from(n: $t) -> Self { Json::Num(n as f64) } })*};
}
num!(i32, i64, u16, u32, u64, usize, f32, f64);
impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(o: Option<T>) -> Self {
        o.map_or(Json::Null, Into::into)
    }
}
impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(v: Vec<T>) -> Self {
        Json::Arr(v.into_iter().map(Into::into).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = r#"{"a":[1,2.5,true,null],"b":"x\"\n한é","c":{}}"#;
        let v = Json::parse(s).unwrap();
        assert_eq!(v.get("b").as_str(), Some("x\"\n한é"));
        assert_eq!(v.get("a").as_arr()[1].as_f64(), Some(2.5));
        assert_eq!(Json::parse(&v.to_string()).unwrap(), v);
    }

    /// How strings were written before: one character at a time (with
    /// U+0085, which is escaped now too).
    fn write_str_by_char(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 || c == '\u{85}' || c == '\u{2028}' || c == '\u{2029}' => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }

    #[test]
    fn strings_are_escaped_as_before() {
        let mut cases: Vec<String> = ["", "plain", "한글 テキスト 全角 😀", "a\"b\\c", "tab\there\r\n", "\u{2028}x\u{2029}", "€ … ‧ \u{2027}\u{202a}", "\u{1b}[0m\u{7f}\u{0}", "ends with \\", "\"", "â"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // Every character up to U+2FFF, alone and between others.
        cases.extend((0..0x3000u32).filter_map(char::from_u32).flat_map(|c| [c.to_string(), format!("가{c}b{c}{c}")]));
        for s in &cases {
            let (mut new, mut old) = (String::new(), String::new());
            write_str(s, &mut new);
            write_str_by_char(s, &mut old);
            assert_eq!(new, old, "{s:?}");
            assert_eq!(Json::parse(&new).unwrap(), Json::Str(s.clone()));
        }
    }

    #[test]
    fn one_value_is_one_line() {
        // Whatever a screen, a title or a plugin puts into a string, the
        // message stays on one line (for splitlines() too).
        let hostile = "a\nb\r\u{0}\u{1b}]0;x\u{7}\u{b}\u{c}\u{1c}\u{1e}\u{85}\u{2028}\u{2029}\"\\{\"id\":\"srv1\"}";
        let v = Json::obj().with(hostile, hostile).with("n", Json::Arr(vec![Json::Num(f64::NAN), Json::Num(f64::INFINITY), Json::Num(1e300)]));
        let line = v.to_string();
        assert!(!line.chars().any(|c| (c as u32) < 0x20 || c == '\u{85}' || c == '\u{2028}' || c == '\u{2029}'), "{line}");
        let back = Json::parse(&line).unwrap();
        assert_eq!(back.get(hostile).as_str(), Some(hostile));
        // Numbers JSON has no word for become null; a huge one stays a number.
        assert!(back.get("n").as_arr()[0].is_null() && back.get("n").as_arr()[1].is_null());
        assert_eq!(back.get("n").as_arr()[2].as_f64(), Some(1e300));
    }

    #[test]
    fn limits_and_odd_input() {
        // Nesting: 128 levels, not the stack's.
        assert!(Json::parse(&format!("{}1{}", "[".repeat(127), "]".repeat(127))).is_ok());
        assert!(Json::parse(&format!("{}1{}", "[".repeat(200_000), "]".repeat(200_000))).is_err());
        assert!(Json::parse(&"[".repeat(200_000)).is_err());
        // Numbers: no panic, no wrap-around.
        assert_eq!(Json::parse("1e999").unwrap().as_i64(), None);
        assert_eq!(Json::parse("1e300").unwrap().as_i64(), Some(i64::MAX));
        assert_eq!(Json::parse("-1e300").unwrap().as_i64(), Some(i64::MIN));
        for bad in ["-", "1e", "+1", "0x10", "NaN", "Infinity", "--1"] {
            assert!(Json::parse(bad).is_err(), "{bad}");
        }
        // A key given twice: the last one counts.
        assert_eq!(Json::parse(r#"{"a":1,"a":2}"#).unwrap().get("a").as_i64(), Some(2));
        // An escape takes four hex digits; half a surrogate pair is U+FFFD
        // and does not swallow the escape after it.
        for bad in [r#""\u+041""#, r#""\u00g1""#, r#""\u12""#] {
            assert!(Json::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Json::parse(r#""\ud83d\u0041\udc00""#).unwrap(), Json::Str("\u{fffd}A\u{fffd}".into()));
        assert_eq!(Json::parse(r#""\ud83d\ud83d\ude00""#).unwrap(), Json::Str("\u{fffd}😀".into()));
    }

    #[test]
    fn surrogates_and_errors() {
        assert_eq!(Json::parse(r#""😀""#).unwrap(), Json::Str("😀".into()));
        assert!(Json::parse("{").is_err());
        assert!(Json::parse("[1,]").is_err());
        assert!(Json::parse("1 2").is_err());
    }
}
