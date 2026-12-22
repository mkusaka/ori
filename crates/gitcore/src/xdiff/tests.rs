use super::xutils::{xdl_blankline, xdl_hash_record, xdl_recmatch};
use super::*;
use std::rc::Rc;

struct Text(Vec<u8>);

impl XdEmitCb for Text {
    fn out_line(&mut self, mb: &[&[u8]]) -> i32 {
        mb.iter().for_each(|part| self.0.extend_from_slice(part));
        0
    }
}

fn diff(a: &str, b: &str, xpp: &XpParam<'_>, xecfg: &XdEmitConf<'_>) -> String {
    let mut out = Text(Vec::new());
    xdl_diff(a.as_bytes(), b.as_bytes(), xpp, xecfg, &mut out).unwrap();
    String::from_utf8(out.0).unwrap()
}

fn context(ctxlen: i64) -> XdEmitConf<'static> {
    XdEmitConf { ctxlen, ..Default::default() }
}

#[test]
fn whitespace_flags_nest() {
    let table: [(&[u8], &[u8], u64); 6] = [
        (b"a b\n", b"ab\n", XDF_IGNORE_WHITESPACE),
        (b"a  b\n", b"a\tb \n", XDF_IGNORE_WHITESPACE | XDF_IGNORE_WHITESPACE_CHANGE),
        (b"a b \t\n", b"a b\n", XDF_IGNORE_WHITESPACE | XDF_IGNORE_WHITESPACE_CHANGE | XDF_IGNORE_WHITESPACE_AT_EOL),
        (b"a\r\n", b"a\n", XDF_WHITESPACE_FLAGS),
        (b"a\r", b"a", XDF_WHITESPACE_FLAGS & !XDF_IGNORE_CR_AT_EOL),
        (b"a\n", b"b\n", 0),
    ];
    for (l1, l2, matching) in table {
        assert!(!xdl_recmatch(l1, l2, 0));
        for bit in 1..=4 {
            let flag = 1 << bit;
            let want = matching & flag != 0;
            assert_eq!(xdl_recmatch(l1, l2, flag), want, "{l1:?} {l2:?} {flag}");
            if want {
                assert_eq!(xdl_hash_record(l1, flag).0, xdl_hash_record(l2, flag).0);
            }
        }
    }
    assert!(xdl_blankline(b"\n", 0) && !xdl_blankline(b" \n", 0));
    assert!(xdl_blankline(b" \t\n", XDF_IGNORE_WHITESPACE));
}

#[test]
fn hash_covers_one_line() {
    let djb2 = |s: &[u8]| s.iter().fold(5381u64, |h, &c| h.wrapping_mul(33).wrapping_add(u64::from(c)));
    for line in [&b""[..], b"a", b"ab", b"abc", b"a longer line of text"] {
        assert_eq!(xdl_hash_record(line, 0), (djb2(line), line.len()));
        let text = [line, b"\nnext\n"].concat();
        assert_eq!(xdl_hash_record(&text, 0), (djb2(line), line.len() + 1));
    }
}

#[test]
fn hunk_header_names_the_function() {
    let body = "\n one\n two\n three\n four\n";
    let old = format!("int main(void){body}");
    let new = old.replace("four", "five");
    let xecfg = XdEmitConf { ctxlen: 1, flags: XDL_EMIT_FUNCNAMES, ..Default::default() };
    assert_eq!(
        diff(&old, &new, &XpParam::default(), &xecfg),
        "@@ -4,2 +4,2 @@ int main(void)\n  three\n- four\n+ five\n"
    );
}

#[test]
fn anchors_keep_a_line_in_place() {
    let anchors = [b"c".to_vec()];
    let xpp = XpParam { flags: XDF_PATIENCE_DIFF, anchors: &anchors, ..Default::default() };
    assert_eq!(diff("a\nb\nc\n", "c\na\nb\n", &xpp, &context(0)), "@@ -1,2 +0,0 @@\n-a\n-b\n@@ -3,0 +2,2 @@\n+a\n+b\n");
    let xpp = XpParam { anchors: &[], ..xpp };
    assert_eq!(diff("a\nb\nc\n", "c\na\nb\n", &xpp, &context(0)), "@@ -0,0 +1 @@\n+c\n@@ -3 +3,0 @@\n-c\n");
}

#[test]
fn ignored_changes_are_dropped() {
    let xpp = XpParam { flags: XDF_IGNORE_BLANK_LINES, ..Default::default() };
    assert_eq!(diff("a\nb\n", "a\n\nb\n", &xpp, &context(1)), "");
    let ignore_regex = [Rc::new(Regex::new(b"^#", 0).unwrap())];
    let xpp = XpParam { ignore_regex: &ignore_regex, ..Default::default() };
    assert_eq!(diff("#1\na\nb\nc\n", "#2\na\nb\nd\n", &xpp, &context(0)), "@@ -4 +4 @@\n-c\n+d\n");
}

#[test]
fn histogram_gives_up_on_full_chains() {
    // The table for 65 lines has 128 buckets. After the common line in the
    // middle, the first file only has lines whose classes share a bucket.
    let distinct: String = (0..128 * 66).map(|i| format!("{i}\n")).collect();
    let colliding: String = (0..65).map(|k| format!("{}\n", 128 * k + (128 - k) % 128)).collect();
    let old = format!("{distinct}middle\n{colliding}");
    let xpp = XpParam { flags: XDF_HISTOGRAM_DIFF, ..Default::default() };
    let run = |new: &str| xdl_diff(old.as_bytes(), new.as_bytes(), &xpp, &context(0), &mut Text(Vec::new()));
    assert_eq!(run(&format!("{distinct}middle\nother\n")), Err(XdiffError));
    assert_eq!(run(&format!("{distinct}middle\n")), Ok(()));
}

#[test]
fn merge_styles() {
    let merge = |style, favor| {
        let xmp = XmParam {
            level: XDL_MERGE_ZEALOUS_ALNUM,
            style,
            favor,
            file1: b"ours",
            ancestor: b"base",
            file2: b"theirs",
            ..Default::default()
        };
        let r = xdl_merge(b"1\n2\n3\n", b"1\nx\na\ny\n3\n", b"1\nx\nb\ny\n3\n", &xmp).unwrap();
        (r.conflicts, String::from_utf8(r.buf).unwrap())
    };
    assert_eq!(merge(0, 0), (1, "1\nx\n<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\ny\n3\n".into()));
    assert_eq!(
        merge(XDL_MERGE_DIFF3, 0),
        (1, "1\n<<<<<<< ours\nx\na\ny\n||||||| base\n2\n=======\nx\nb\ny\n>>>>>>> theirs\n3\n".into())
    );
    assert_eq!(
        merge(XDL_MERGE_ZEALOUS_DIFF3, 0),
        (1, "1\nx\n<<<<<<< ours\na\n||||||| base\n2\n=======\nb\n>>>>>>> theirs\ny\n3\n".into())
    );
    assert_eq!(merge(0, XDL_MERGE_FAVOR_UNION), (0, "1\nx\na\nb\ny\n3\n".into()));
}
