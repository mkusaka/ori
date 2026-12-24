//! JSON output. Ported from json-writer.c.
//!
//! The writer only builds text; keys are not checked for uniqueness, and
//! strings are assumed to be UTF-8 already. `BUG!` is raised for calls that
//! would produce an ill-formed document.

use crate::usage::b;

#[derive(Clone, Debug, Default)]
pub struct JsonWriter {
    /// Buffer of the in-progress JSON currently being composed.
    pub json: Vec<u8>,
    /// Simple stack of the currently open array and object forms, as a string
    /// of '{' and '['. This is used to know how to close them.
    open_stack: Vec<u8>,
    need_comma: bool,
    pretty: bool,
}

/// As in C, a NUL ends the string.
fn append_quoted_string(out: &mut Vec<u8>, s: &[u8]) {
    out.push(b'"');
    for &c in s.iter().take_while(|&&c| c != 0) {
        match c {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x0c => out.extend_from_slice(b"\\f"),
            0x08 => out.extend_from_slice(b"\\b"),
            1..0x20 => addf!(*out, "\\u{c:04x}"),
            _ => out.push(c),
        }
    }
    out.push(b'"');
}

impl JsonWriter {
    pub fn new() -> JsonWriter {
        JsonWriter::default()
    }

    fn indent_pretty(&mut self) {
        self.json.resize(self.json.len() + 2 * self.open_stack.len(), b' ');
    }

    /// Begin an object or array (either top-level or nested within the
    /// currently open object or array).
    fn begin(&mut self, ch_open: u8, pretty: bool) {
        self.pretty = pretty;
        self.json.push(ch_open);
        self.open_stack.push(ch_open);
        self.need_comma = false;
    }

    fn assert_in_object(&self, key: &[u8]) {
        match self.open_stack.last() {
            None => BUG!("json-writer: object: missing jw_object_begin(): '{}'", b(key)),
            Some(b'{') => (),
            Some(_) => BUG!("json-writer: object: not in object: '{}'", b(key)),
        }
    }

    fn assert_in_array(&self) {
        match self.open_stack.last() {
            None => BUG!("json-writer: array: missing jw_array_begin()"),
            Some(b'[') => (),
            Some(_) => BUG!("json-writer: array: not in array"),
        }
    }

    /// Add comma if we have already seen a member at this level.
    fn maybe_add_comma(&mut self) {
        if self.need_comma {
            self.json.push(b',');
        } else {
            self.need_comma = true;
        }
    }

    fn fmt_double(&mut self, precision: i32, value: f64) {
        if value.is_nan() {
            self.json.extend_from_slice(b"nan");
            return;
        }
        let precision = usize::try_from(precision).unwrap_or(6);
        addf!(self.json, "{value:.precision$}");
    }

    fn new_member(&mut self) {
        self.maybe_add_comma();
        if self.pretty {
            self.json.push(b'\n');
            self.indent_pretty();
        }
    }

    fn object_common(&mut self, key: &[u8]) {
        self.assert_in_object(key);
        self.new_member();
        append_quoted_string(&mut self.json, key);
        self.json.push(b':');
        if self.pretty {
            self.json.push(b' ');
        }
    }

    fn array_common(&mut self) {
        self.assert_in_array();
        self.new_member();
    }

    /// Assert that the given JSON object or JSON array has been properly
    /// terminated. (Has closing bracket.)
    fn assert_is_terminated(&self) {
        if !self.open_stack.is_empty() {
            BUG!("json-writer: object: missing jw_end(): '{}'", b(&self.json));
        }
    }

    /// Starts an object. `pretty` selects indented output, one member per
    /// line, instead of the compact canonical form.
    pub fn object_begin(&mut self, pretty: bool) {
        self.begin(b'{', pretty);
    }

    pub fn object_string(&mut self, key: impl AsRef<[u8]>, value: impl AsRef<[u8]>) {
        self.object_common(key.as_ref());
        append_quoted_string(&mut self.json, value.as_ref());
    }

    pub fn object_intmax(&mut self, key: impl AsRef<[u8]>, value: i64) {
        self.object_common(key.as_ref());
        addf!(self.json, "{value}");
    }

    /// A negative precision selects the default of `printf("%f")`.
    pub fn object_double(&mut self, key: impl AsRef<[u8]>, precision: i32, value: f64) {
        self.object_common(key.as_ref());
        self.fmt_double(precision, value);
    }

    pub fn object_true(&mut self, key: impl AsRef<[u8]>) {
        self.object_common(key.as_ref());
        self.json.extend_from_slice(b"true");
    }

    pub fn object_false(&mut self, key: impl AsRef<[u8]>) {
        self.object_common(key.as_ref());
        self.json.extend_from_slice(b"false");
    }

    pub fn object_bool(&mut self, key: impl AsRef<[u8]>, value: bool) {
        if value {
            self.object_true(key);
        } else {
            self.object_false(key);
        }
    }

    pub fn object_null(&mut self, key: impl AsRef<[u8]>) {
        self.object_common(key.as_ref());
        self.json.extend_from_slice(b"null");
    }

    fn append_sub_jw(&mut self, value: &JsonWriter) {
        // If both are pretty, increase the indentation of the sub_jw to better
        // fit under the super.
        //
        // If the super is pretty, but the sub_jw is compact, leave the sub_jw
        // compact. (We don't want to parse and rebuild the sub_jw for this
        // debug-ish feature.)
        //
        // If the super is compact, and the sub_jw is pretty, convert the
        // sub_jw to compact.
        //
        // If both are compact, keep the sub_jw compact.
        if self.pretty && !self.open_stack.is_empty() && value.pretty {
            for &ch in &value.json {
                self.json.push(ch);
                if ch == b'\n' {
                    self.indent_pretty();
                }
            }
        } else if !self.pretty && value.pretty {
            let mut eat_it = false;
            for &ch in &value.json {
                if eat_it && ch == b' ' {
                    continue;
                }
                eat_it = ch == b'\n';
                if !eat_it {
                    self.json.push(ch);
                }
            }
        } else {
            self.json.extend_from_slice(&value.json);
        }
    }

    pub fn object_sub_jw(&mut self, key: impl AsRef<[u8]>, value: &JsonWriter) {
        value.assert_is_terminated();
        self.object_common(key.as_ref());
        self.append_sub_jw(value);
    }

    pub fn object_inline_begin_object(&mut self, key: impl AsRef<[u8]>) {
        self.object_common(key.as_ref());
        self.object_begin(self.pretty);
    }

    pub fn object_inline_begin_array(&mut self, key: impl AsRef<[u8]>) {
        self.object_common(key.as_ref());
        self.array_begin(self.pretty);
    }

    pub fn array_begin(&mut self, pretty: bool) {
        self.begin(b'[', pretty);
    }

    pub fn array_string(&mut self, value: impl AsRef<[u8]>) {
        self.array_common();
        append_quoted_string(&mut self.json, value.as_ref());
    }

    pub fn array_intmax(&mut self, value: i64) {
        self.array_common();
        addf!(self.json, "{value}");
    }

    pub fn array_double(&mut self, precision: i32, value: f64) {
        self.array_common();
        self.fmt_double(precision, value);
    }

    pub fn array_true(&mut self) {
        self.array_common();
        self.json.extend_from_slice(b"true");
    }

    pub fn array_false(&mut self) {
        self.array_common();
        self.json.extend_from_slice(b"false");
    }

    pub fn array_bool(&mut self, value: bool) {
        if value {
            self.array_true();
        } else {
            self.array_false();
        }
    }

    pub fn array_null(&mut self) {
        self.array_common();
        self.json.extend_from_slice(b"null");
    }

    pub fn array_sub_jw(&mut self, value: &JsonWriter) {
        value.assert_is_terminated();
        self.array_common();
        self.append_sub_jw(value);
    }

    /// `jw_array_argv()` and `jw_array_argc_argv()`.
    pub fn array_argv<T: AsRef<[u8]>>(&mut self, argv: &[T]) {
        for arg in argv {
            self.array_string(arg);
        }
    }

    pub fn array_inline_begin_object(&mut self) {
        self.array_common();
        self.object_begin(self.pretty);
    }

    pub fn array_inline_begin_array(&mut self) {
        self.array_common();
        self.array_begin(self.pretty);
    }

    pub fn is_terminated(&self) -> bool {
        self.open_stack.is_empty()
    }

    /// Closes the innermost open object or array.
    pub fn end(&mut self) {
        let Some(ch_open) = self.open_stack.pop() else {
            BUG!("json-writer: too many jw_end(): '{}'", b(&self.json));
        };
        self.need_comma = true;
        if self.pretty {
            self.json.push(b'\n');
            self.indent_pretty();
        }
        self.json.push(if ch_open == b'{' { b'}' } else { b']' });
    }
}

// Ported from t/helper/test-json-writer.c.
#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(pretty: bool, expect: &str, build: impl FnOnce(&mut JsonWriter, bool)) {
        let mut jw = JsonWriter::new();
        build(&mut jw, pretty);
        assert!(jw.is_terminated());
        assert_eq!(String::from_utf8_lossy(&jw.json), expect);
    }

    #[test]
    fn nul_ends_a_string() {
        check(false, r#"["a","","\u0001b"]"#, |jw, pretty| {
            jw.array_begin(pretty);
            jw.array_string("a\0b");
            jw.array_string("\0");
            jw.array_string("\u{1}b\0");
            jw.end();
        });
    }

    fn obj1(jw: &mut JsonWriter, pretty: bool) {
        jw.object_begin(pretty);
        jw.object_string("a", "abc");
        jw.object_intmax("b", 42);
        jw.object_true("c");
        jw.end();
    }

    fn arr1(jw: &mut JsonWriter, pretty: bool) {
        jw.array_begin(pretty);
        jw.array_string("abc");
        jw.array_intmax(42);
        jw.array_true();
        jw.end();
    }

    #[test]
    fn scalars() {
        check(false, r#"{"a":"abc","b":42,"c":true}"#, obj1);
        check(true, "{\n  \"a\": \"abc\",\n  \"b\": 42,\n  \"c\": true\n}", obj1);
        check(false, r#"["abc",42,true]"#, arr1);
        check(true, "[\n  \"abc\",\n  42,\n  true\n]", arr1);
        check(false, r#"{"a":-1,"b":2147483647,"c":9223372036854775807}"#, |jw, p| {
            jw.object_begin(p);
            jw.object_intmax("a", -1);
            jw.object_intmax("b", 0x7fffffff);
            jw.object_intmax("c", i64::MAX);
            jw.end();
        });
        check(false, r#"{"t":true,"f":false,"n":null}"#, |jw, p| {
            jw.object_begin(p);
            jw.object_bool("t", true);
            jw.object_bool("f", false);
            jw.object_null("n");
            jw.end();
        });
        check(false, r#"{"abc\tdef":"abc\\def"}"#, |jw, p| {
            jw.object_begin(p);
            jw.object_string("abc\tdef", "abc\\def");
            jw.end();
        });
        check(false, r#"{"a":3.25,"b":3.251590}"#, |jw, p| {
            jw.object_begin(p);
            jw.object_double("a", 2, 3.25159);
            jw.object_double("b", -1, 3.25159);
            jw.end();
        });
        check(false, r#"[true,false,null,"\"\f\b\n\r\u0001"]"#, |jw, p| {
            jw.array_begin(p);
            jw.array_true();
            jw.array_false();
            jw.array_null();
            jw.array_argv(&["\"\x0c\x08\n\r\x01"]);
            jw.end();
        });
    }

    #[test]
    fn inline_nesting() {
        let inline1 = |jw: &mut JsonWriter, p| {
            jw.object_begin(p);
            jw.object_inline_begin_object("obj1");
            jw.object_string("a", "abc");
            jw.object_intmax("b", 42);
            jw.object_true("c");
            jw.end();
            jw.object_inline_begin_array("arr1");
            jw.array_string("abc");
            jw.array_intmax(42);
            jw.array_true();
            jw.end();
            jw.end();
        };
        check(false, r#"{"obj1":{"a":"abc","b":42,"c":true},"arr1":["abc",42,true]}"#, inline1);
        check(
            true,
            "{\n  \"obj1\": {\n    \"a\": \"abc\",\n    \"b\": 42,\n    \"c\": true\n  },\n  \
             \"arr1\": [\n    \"abc\",\n    42,\n    true\n  ]\n}",
            inline1,
        );
        let inline2 = |jw: &mut JsonWriter, p| {
            jw.array_begin(p);
            for pair in [[1, 2], [3, 4]] {
                jw.array_inline_begin_array();
                pair.into_iter().for_each(|v| jw.array_intmax(v));
                jw.end();
            }
            jw.array_inline_begin_object();
            jw.object_string("a", "abc");
            jw.end();
            jw.end();
        };
        check(false, r#"[[1,2],[3,4],{"a":"abc"}]"#, inline2);
        check(true, "[\n  [\n    1,\n    2\n  ],\n  [\n    3,\n    4\n  ],\n  {\n    \"a\": \"abc\"\n  }\n]", inline2);
    }

    #[test]
    fn mixed_sub_writers() {
        let mixed1 = |jw: &mut JsonWriter, p| {
            let (mut obj, mut arr) = (JsonWriter::new(), JsonWriter::new());
            obj1(&mut obj, false);
            arr1(&mut arr, true);
            jw.object_begin(p);
            jw.object_sub_jw("obj1", &obj);
            jw.object_sub_jw("arr1", &arr);
            jw.end();
        };
        check(false, r#"{"obj1":{"a":"abc","b":42,"c":true},"arr1":["abc",42,true]}"#, mixed1);
        check(
            true,
            "{\n  \"obj1\": {\"a\":\"abc\",\"b\":42,\"c\":true},\n  \"arr1\": [\n    \"abc\",\n    42,\n    true\n  ]\n}",
            mixed1,
        );
    }
}
