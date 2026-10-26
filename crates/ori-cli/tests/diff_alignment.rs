mod support;

use support::Twin;

fn lines(words: &[&str]) -> String {
    words.iter().map(|word| format!("{word}\n")).collect()
}

/// Compares the hunks Git and ori pick for `old` -> `new` with every listed
/// option set, at zero and default context.
fn same_hunks(old: &str, new: &str, option_sets: &[&[&str]]) {
    let t = Twin::new();
    t.write("old", old).write("new", new);
    for options in option_sets {
        for context in ["-U0", "-U3"] {
            let mut args = vec!["diff", "--no-index", context];
            args.extend_from_slice(options);
            args.extend(["old", "new"]);
            t.both("", &args);
        }
    }
}

/// Deterministic lines drawn from a small vocabulary, so many lines repeat.
fn pseudo_random_lines(count: usize, vocabulary: u64, mut seed: u64) -> String {
    (0..count)
        .map(|_| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            format!("s{}\n", (seed >> 33) % vocabulary)
        })
        .collect()
}

#[test]
fn equally_short_edit_scripts_break_ties_like_git() {
    for (old, new) in [
        (&["A", "B", "C", "D"][..], &["C", "D", "A", "B"][..]),
        (&["B", "B", "A"], &["A", "B"]),
        (&["B", "C", "A"], &["A", "C"]),
        (&["A", "B"], &["B", "A", "A", "B", "A", "A", "B", "B"]),
        (&["B", "A", "A", "B", "B"], &["A"]),
    ] {
        same_hunks(&lines(old), &lines(new), &[&[], &["--minimal"]]);
    }
}

#[test]
fn lines_missing_from_the_other_side_do_not_steer_matching() {
    same_hunks(
        &lines(&["B"]),
        &lines(&["A", "B", "B", "A"]),
        &[&[], &["--minimal"]],
    );
}

#[test]
fn frequent_line_amid_unmatched_lines_is_not_matched_by_default() {
    let old = lines(&["A", "D", "D", "B", "B", "E", "B", "C", "D", "B"]);
    let new = lines(&["E", "E", "E", "E", "A"]);
    same_hunks(&old, &new, &[&[], &["--minimal"]]);
}

#[test]
fn expensive_diffs_stop_searching_for_the_shortest_script() {
    let old = pseudo_random_lines(600, 150, 7);
    let new = pseudo_random_lines(600, 150, 11);
    let t = Twin::new();
    t.write("old", &old).write("new", &new);
    let default = t.reference("", &["diff", "--no-index", "-U0", "old", "new"]);
    let minimal = t.reference(
        "",
        &["diff", "--no-index", "-U0", "--minimal", "old", "new"],
    );
    assert_ne!(
        default, minimal,
        "the case must exceed Git's search cost limit"
    );
    same_hunks(&old, &new, &[&[], &["--minimal"]]);
}

#[test]
fn zero_context_drops_unchanged_tail_blocks_before_matching() {
    let filler: String = (0..102).map(|i| format!("f{i:08}\n")).collect();
    for extra in ["", "g\n", "gg\n", "ggggg\n"] {
        let tail = format!("M\n}}\n{filler}{extra}");
        let old = format!("b\nX\nb\n{tail}");
        let new = format!("}}\nb\nb\nY\nb\n{tail}");
        same_hunks(&old, &new, &[&["--minimal"], &[]]);
    }
}

#[test]
fn slider_positions_follow_blank_lines_and_indentation() {
    same_hunks(
        &lines(&["1", "2", "a", "", "b", "3", "4"]),
        &lines(&["1", "2", "a", "", "b", "a", "", "b", "3", "4"]),
        &[&[], &["--no-indent-heuristic"]],
    );
    let (end, open) = ("\t\t\t\tend", "        {");
    for above in [&["x"][..], &["x", ""]] {
        for below in [&[][..], &["z"], &["                                z"]] {
            let mut old = above.to_vec();
            old.extend([end, open, end, open]);
            old.extend(below);
            let mut new = above.to_vec();
            new.extend([end, open]);
            new.extend(below);
            same_hunks(
                &lines(&old),
                &lines(&new),
                &[&[], &["--no-indent-heuristic"]],
            );
        }
    }
}
