//! A small JSON writer, so a receipt is a document rather than a printed line.
//!
//! The kit writes receipts with `serde_json`. This crate carries no dependency,
//! so the writer is here: objects, arrays, strings, whole numbers, real numbers
//! and booleans, written in the order a caller writes them. A receipt a tool can
//! parse is what makes a result checkable by an auditor who does not trust the
//! prose beside it.

pub struct Json {
    out: String,
    /// Whether the value at each depth is the first, so a separator is only
    /// written between values and never before the first one.
    first: Vec<bool>,
    /// Set by [`Json::key`], cleared by the value that follows, so the value of
    /// a key is not given a second separator.
    after_key: bool,
}

impl Default for Json {
    fn default() -> Self {
        Self::new()
    }
}

impl Json {
    pub fn new() -> Self {
        Self {
            out: String::new(),
            first: vec![true],
            after_key: false,
        }
    }

    fn prefix(&mut self) {
        if self.after_key {
            self.after_key = false;
            return;
        }
        let last = self.first.len() - 1;
        if self.first[last] {
            self.first[last] = false;
        } else {
            self.out.push(',');
        }
    }

    pub fn object(&mut self) -> &mut Self {
        self.prefix();
        self.out.push('{');
        self.first.push(true);
        self
    }

    pub fn end_object(&mut self) -> &mut Self {
        self.first.pop();
        self.out.push('}');
        self
    }

    pub fn array(&mut self) -> &mut Self {
        self.prefix();
        self.out.push('[');
        self.first.push(true);
        self
    }

    pub fn end_array(&mut self) -> &mut Self {
        self.first.pop();
        self.out.push(']');
        self
    }

    pub fn key(&mut self, name: &str) -> &mut Self {
        self.prefix();
        self.push_string(name);
        self.out.push(':');
        self.after_key = true;
        self
    }

    pub fn string(&mut self, value: &str) -> &mut Self {
        self.prefix();
        self.push_string(value);
        self
    }

    fn push_string(&mut self, value: &str) {
        self.out.push('"');
        for character in value.chars() {
            match character {
                '"' => self.out.push_str("\\\""),
                '\\' => self.out.push_str("\\\\"),
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                control if (control as u32) < 0x20 => {
                    self.out.push_str(&format!("\\u{:04x}", control as u32));
                }
                other => self.out.push(other),
            }
        }
        self.out.push('"');
    }

    pub fn number(&mut self, value: f64) -> &mut Self {
        self.prefix();
        if !value.is_finite() {
            self.out.push_str("null");
            return self;
        }
        // Three decimals is enough for a measurement, and it stops a float from
        // printing as 0.30000000000000004 in a receipt an auditor reads.
        let rounded = (value * 1000.0).round() / 1000.0;
        if rounded == rounded.trunc() && rounded.abs() < 1e15 {
            self.out.push_str(&format!("{}", rounded as i64));
        } else {
            self.out.push_str(&format!("{rounded}"));
        }
        self
    }

    pub fn int(&mut self, value: u64) -> &mut Self {
        self.prefix();
        self.out.push_str(&value.to_string());
        self
    }

    pub fn bool(&mut self, value: bool) -> &mut Self {
        self.prefix();
        self.out.push_str(if value { "true" } else { "false" });
        self
    }

    pub fn null(&mut self) -> &mut Self {
        self.prefix();
        self.out.push_str("null");
        self
    }

    /// A value a caller has already rendered, used for a nested writer's output.
    pub fn raw(&mut self, value: &str) -> &mut Self {
        self.prefix();
        self.out.push_str(value);
        self
    }

    /// A string list, which is a receipt's usual `refs` field.
    pub fn strings(&mut self, values: &[&str]) -> &mut Self {
        self.array();
        for value in values {
            self.string(value);
        }
        self.end_array()
    }

    pub fn finish(self) -> String {
        self.out
    }
}
