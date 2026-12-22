//! Weighted edit distance. Ported from levenshtein.c.

/// This function implements the Damerau-Levenshtein algorithm to calculate a
/// distance between strings.
///
/// Basically, it says how many letters need to be swapped, substituted,
/// deleted from, or added to `string1`, at least, to get `string2`.
///
/// The idea is to build a distance matrix for the substrings of both strings.
/// To avoid a large space complexity, only the last three rows are kept in
/// memory (if swaps had the same or higher cost as one deletion plus one
/// insertion, only two rows would be needed).
///
/// At any stage, `i + 1` denotes the length of the current substring of
/// `string1` that the distance is calculated for.
///
/// `row2` holds the current row, `row1` the previous row (i.e. for the
/// substring of `string1` of length `i`), and `row0` the row before that.
///
/// The costs are weighted: `w` (as in "sWap"), `s` (as in "Substitution"),
/// `a` (for insertion, AKA "Add") and `d` (as in "Deletion").
///
/// Note that this algorithm calculates a distance _iff_ d == a.
pub fn levenshtein(string1: &[u8], string2: &[u8], w: i32, s: i32, a: i32, d: i32) -> i32 {
    let len2 = string2.len();
    let mut row0 = vec![0; len2 + 1];
    let mut row1: Vec<i32> = (0..=len2 as i32).map(|j| j * a).collect();
    let mut row2 = vec![0; len2 + 1];

    for i in 0..string1.len() {
        row2[0] = (i as i32 + 1) * d;
        for j in 0..len2 {
            // substitution
            row2[j + 1] = row1[j] + s * i32::from(string1[i] != string2[j]);
            // swap
            if i > 0 && j > 0 && string1[i - 1] == string2[j] && string1[i] == string2[j - 1] {
                row2[j + 1] = row2[j + 1].min(row0[j - 1] + w);
            }
            // deletion
            row2[j + 1] = row2[j + 1].min(row1[j + 1] + d);
            // insertion
            row2[j + 1] = row2[j + 1].min(row2[j] + a);
        }
        std::mem::swap(&mut row0, &mut row1);
        std::mem::swap(&mut row1, &mut row2);
    }
    row1[len2]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_operations() {
        assert_eq!(levenshtein(b"", b"abc", 0, 2, 1, 3), 3);
        assert_eq!(levenshtein(b"abc", b"", 0, 2, 1, 3), 9);
        // help.c uses these weights, which make swaps free.
        assert_eq!(levenshtein(b"stauts", b"status", 0, 2, 1, 3), 0);
        assert_eq!(levenshtein(b"kitten", b"sitting", 1, 1, 1, 1), 3);
    }
}
