// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. If a copy of the MPL was not distributed with this file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The TOML sm.exe reads (3A): [a.b] tables of key = value, where a value
//! is a "string", an integer (decimal or 0x hex), true or false, an
//! [array] or an { inline = table }, each on one line; # comments. Keys
//! are bare. Anything else is an error naming its line.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(test)]
extern crate std;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
    Array(Vec<Value>),
    Table(Vec<(String, Value)>),
}

/// A [name] and its keys, in file order. The keys before the first
/// header are in the table named "".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub name: String,
    pub keys: Vec<(String, Value)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error {
    pub line: usize,
    pub msg: &'static str,
}

impl Table {
    pub fn get(&self, key: &str) -> Option<&Value> {
        get(&self.keys, key)
    }
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
}

fn get<'a>(keys: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    keys.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// The tables of src, the "" table first.
pub fn parse(src: &str) -> Result<Vec<Table>, Error> {
    let mut tables = vec![Table { name: String::new(), keys: Vec::new() }];
    for (n, line) in src.lines().enumerate() {
        let err = |msg| Error { line: n + 1, msg };
        let mut c = Cur { s: line.as_bytes(), i: 0 };
        c.ws();
        match c.peek() {
            None | Some(b'#') => continue,
            Some(b'[') => {
                let name = c.header().map_err(err)?;
                if tables.iter().any(|t| t.name == name) {
                    return Err(err("duplicate table"));
                }
                tables.push(Table { name, keys: Vec::new() });
            }
            _ => {
                let (k, v) = c.pair().map_err(err)?;
                c.end().map_err(err)?;
                let t = tables.last_mut().unwrap();
                if get(&t.keys, &k).is_some() {
                    return Err(err("duplicate key"));
                }
                t.keys.push((k, v));
            }
        }
    }
    Ok(tables)
}

// One line, i the next byte.
struct Cur<'a> {
    s: &'a [u8],
    i: usize,
}

type Res<T> = Result<T, &'static str>;

impl Cur<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() != Some(c) {
            return false;
        }
        self.i += 1;
        true
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.i += 1;
        }
    }

    // Nothing left on the line but a comment.
    fn end(&mut self) -> Res<()> {
        self.ws();
        match self.peek() {
            None | Some(b'#') => Ok(()),
            _ => Err("junk after value"),
        }
    }

    fn word(&mut self) -> &str {
        let j = self.i;
        while matches!(self.peek(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-' | b'+')) {
            self.i += 1;
        }
        // Only ASCII was taken.
        core::str::from_utf8(&self.s[j..self.i]).unwrap_or("")
    }

    fn key(&mut self) -> Res<String> {
        let k = self.word();
        if k.is_empty() || k.contains('+') {
            return Err("bad key");
        }
        Ok(String::from(k))
    }

    // [a.b], at the [.
    fn header(&mut self) -> Res<String> {
        self.i += 1;
        if self.peek() == Some(b'[') {
            return Err("arrays of tables are not supported");
        }
        self.ws();
        let mut name = self.key()?;
        while self.eat(b'.') {
            name.push('.');
            name.push_str(&self.key()?);
        }
        self.ws();
        if !self.eat(b']') {
            return Err("expected ]");
        }
        self.end()?;
        Ok(name)
    }

    fn pair(&mut self) -> Res<(String, Value)> {
        let k = self.key()?;
        self.ws();
        if !self.eat(b'=') {
            return Err("expected =");
        }
        self.ws();
        Ok((k, self.value()?))
    }

    fn value(&mut self) -> Res<Value> {
        match self.peek() {
            Some(b'"') => self.string(),
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                self.list(b']', |c| {
                    a.push(c.value()?);
                    Ok(())
                })?;
                Ok(Value::Array(a))
            }
            Some(b'{') => {
                self.i += 1;
                let mut t: Vec<(String, Value)> = Vec::new();
                self.list(b'}', |c| {
                    let (k, v) = c.pair()?;
                    if get(&t, &k).is_some() {
                        return Err("duplicate key");
                    }
                    t.push((k, v));
                    Ok(())
                })?;
                Ok(Value::Table(t))
            }
            _ => match self.word() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                w => int(w).map(Value::Int).ok_or("bad value"),
            },
        }
    }

    // Comma-separated items up to close, a trailing comma allowed.
    fn list(&mut self, close: u8, mut item: impl FnMut(&mut Self) -> Res<()>) -> Res<()> {
        loop {
            self.ws();
            if self.eat(close) {
                return Ok(());
            }
            item(self)?;
            self.ws();
            if self.eat(close) {
                return Ok(());
            }
            if !self.eat(b',') {
                return Err("expected , or end of list");
            }
        }
    }

    // "...", at the opening quote.
    fn string(&mut self) -> Res<Value> {
        self.i += 1;
        let mut v = Vec::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("unterminated string");
            };
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    let e = self.peek().ok_or("unterminated string")?;
                    self.i += 1;
                    v.push(match e {
                        b'\\' => b'\\',
                        b'"' => b'"',
                        b'n' => b'\n',
                        b't' => b'\t',
                        b'r' => b'\r',
                        _ => return Err("bad escape"),
                    });
                }
                _ => v.push(c),
            }
        }
        // Escapes are ASCII and the rest came whole from a &str.
        String::from_utf8(v).map(Value::Str).map_err(|_| "bad string")
    }
}

fn int(w: &str) -> Option<i64> {
    let w: String = w.chars().filter(|&c| c != '_').collect();
    match w.strip_prefix("0x") {
        Some(h) if !h.starts_with(['+', '-']) => i64::from_str_radix(h, 16).ok(),
        Some(_) => None,
        None => w.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRIVERS: &str = r#"
# boot drivers
[driver.virtio_blk]
path = "\\drv\\sys-virtio-blk.sys"
ring = "kernel"
match = { pci_class = "01:00:00" }
boot = true

[driver.ps2kbd]   # amd64 only
path = "\\drv\\sys-ps2kbd.sys"
arch = "amd64"
ports = [0x60, 0x64,]
boot = false
"#;

    fn s(v: &str) -> Value {
        Value::Str(String::from(v))
    }

    #[test]
    fn drivers() {
        let t = parse(DRIVERS).unwrap();
        assert_eq!(t.len(), 3);
        assert_eq!(t[0].name, "");
        assert!(t[0].keys.is_empty());
        assert_eq!(t[1].name, "driver.virtio_blk");
        assert_eq!(t[1].get("path"), Some(&s("\\drv\\sys-virtio-blk.sys")));
        assert_eq!(t[1].get("match"), Some(&Value::Table(vec![(String::from("pci_class"), s("01:00:00"))])));
        assert_eq!(t[1].get("boot").and_then(Value::as_bool), Some(true));
        assert_eq!(t[2].get("ports"), Some(&Value::Array(vec![Value::Int(0x60), Value::Int(0x64)])));
        assert_eq!(t[2].get("srv"), None);
    }

    #[test]
    fn values() {
        let t = parse("a = -12\nb = 1_000\nc = \"x\\ty\\\"\"\nd = []\ne = {}\nf = [[1], {g = \"h\"}]").unwrap();
        let k = &t[0];
        assert_eq!(k.get("a"), Some(&Value::Int(-12)));
        assert_eq!(k.get("b"), Some(&Value::Int(1000)));
        assert_eq!(k.get("c"), Some(&s("x\ty\"")));
        assert_eq!(k.get("d"), Some(&Value::Array(vec![])));
        assert_eq!(k.get("e"), Some(&Value::Table(vec![])));
        let f = k.get("f").and_then(Value::as_array).unwrap();
        assert_eq!(f[0], Value::Array(vec![Value::Int(1)]));
    }

    #[test]
    fn errors() {
        let bad = |src: &str, line, msg| assert_eq!(parse(src), Err(Error { line, msg }), "{src}");
        bad("a = 1\na = 2", 2, "duplicate key");
        bad("[x]\n[x]", 2, "duplicate table");
        bad("\n[[x]]", 2, "arrays of tables are not supported");
        bad("[x", 1, "expected ]");
        bad("a = \"x", 1, "unterminated string");
        bad("a = \"\\q\"", 1, "bad escape");
        bad("a = 1 2", 1, "junk after value");
        bad("a = [1 2]", 1, "expected , or end of list");
        bad("a = 0x-1", 1, "bad value");
        bad("a = yes", 1, "bad value");
        bad("a.b = 1", 1, "expected =");
        bad("a = {b = 1, b = 2}", 1, "duplicate key");
        bad("= 1", 1, "bad key");
    }
}
