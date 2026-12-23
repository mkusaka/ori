//! Guessing which lines of a parent the lines of an ignored commit came from.

use crate::ctype::isspace;

/// A fingerprint is intended to loosely represent a string, such that two
/// fingerprints can be quickly compared to give an indication of the similarity
/// of the strings that they represent.
///
/// A fingerprint is represented as a multiset of the lower-cased byte pairs in
/// the string that it represents. Whitespace is added at each end of the
/// string. Whitespace pairs are ignored. Whitespace is converted to '\0'.
/// For example, the string "Darth   Radar" will be converted to the following
/// fingerprint:
/// {"\0d", "da", "da", "ar", "ar", "rt", "th", "h\0", "\0r", "ra", "ad", "r\0"}
///
/// The similarity between two fingerprints is the size of the intersection of
/// their multisets, including repeated elements. See [`Fingerprint::similarity`]
/// for examples.
///
/// The multiset is a sorted list of byte pairs and how often they occur.
#[derive(Clone, Default, Debug)]
pub(super) struct Fingerprint(Vec<(u16, i32)>);

impl Fingerprint {
    fn new(line: &[u8]) -> Fingerprint {
        let mut pairs = Vec::with_capacity(line.len() + 1);
        let mut c0 = 0u8;
        // Always terminate the string with whitespace.
        // Normalise whitespace to 0, and normalise letters to
        // lower case. This won't work for multibyte characters but at
        // worst will match some unrelated characters.
        for &c in line.iter().chain(b" ") {
            let c1 = if isspace(c) { 0 } else { c.to_ascii_lowercase() };
            let pair = u16::from_le_bytes([c0, c1]);
            // Ignore whitespace pairs
            if pair != 0 {
                pairs.push(pair);
            }
            c0 = c1;
        }
        pairs.sort_unstable();
        Fingerprint(pairs.chunk_by(|a, b| a == b).map(|same| (same[0], same.len() as i32)).collect())
    }

    /// The size of the intersection of the multisets, including repeated
    /// elements. The similarity between "cat mat" and "father rather" is 2
    /// because "at" is present twice in both strings while the similarity
    /// between "tim" and "mit" is 0.
    fn similarity(&self, other: &Fingerprint) -> i32 {
        let mut rest = &other.0[..];
        let mut intersection = 0;
        for &(pair, count) in &self.0 {
            while let [(p, _), tail @ ..] = rest
                && *p < pair
            {
                rest = tail;
            }
            match rest {
                [] => break,
                [(p, n), ..] if *p == pair => intersection += count.min(*n),
                _ => {}
            }
        }
        intersection
    }

    /// Subtracts the byte pairs in `other`.
    fn subtract(&mut self, other: &Fingerprint) {
        self.0.retain_mut(|(pair, count)| {
            if let Ok(i) = other.0.binary_search_by_key(pair, |e| e.0) {
                *count -= other.0[i].1;
            }
            *count > 0
        });
    }
}

/// Calculate fingerprints for all lines.
pub(super) fn line_fingerprints(content: &[u8], line_starts: &[usize]) -> Vec<Fingerprint> {
    line_starts.windows(2).map(|w| Fingerprint::new(&content[w[0]..w[1]])).collect()
}

/// This contains the data necessary to linearly map a line number in one half
/// of a diff chunk to the line in the other half of the diff chunk that is
/// closest in terms of its position as a fraction of the length of the chunk.
struct LineNumberMapping {
    destination_start: i32,
    destination_length: i32,
    source_start: i32,
    source_length: i32,
}

impl LineNumberMapping {
    /// Given a line number in one range, offset and scale it to map it onto the
    /// other range.
    /// Essentially this mapping is a simple linear equation but the calculation is
    /// more complicated to allow performing it with integer operations.
    /// Another complication is that if a line could map onto many lines in the
    /// destination range then we want to choose the line at the center of those
    /// possibilities.
    /// Example: if the chunk is 2 lines long in A and 10 lines long in B then the
    /// first 5 lines in B will map onto the first line in the A chunk, while the
    /// last 5 lines will all map onto the second line in the A chunk.
    /// Example: if the chunk is 10 lines long in A and 2 lines long in B then line
    /// 0 in B will map onto line 2 in A, and line 1 in B will map onto line 7 in A.
    fn map(&self, line: i32) -> i32 {
        ((line - self.source_start) * 2 + 1) * self.destination_length / (self.source_length * 2)
            + self.destination_start
    }
}

const CERTAIN_NOTHING_MATCHES: i32 = -2;
const CERTAINTY_NOT_CALCULATED: i32 = -1;

struct Matcher {
    /// Maximum distance in lines from the closest line in A for other lines in A
    /// for which similarities may be calculated.
    max_search_distance_a: i32,
    /// An upper bound on the greatest possible distance between lines in B such
    /// that they will both be compared with the same line in A.
    max_search_distance_b: i32,
    map_b_to_a: LineNumberMapping,
}

/// The state of the lines in B that are being matched. All slices begin at the
/// first of these lines.
struct Lines<'a> {
    fingerprints_b: &'a [Fingerprint],
    /// Similarities between lines in A and B, see [`Matcher::similarity_index`].
    similarities: &'a mut [i32],
    /// How strongly a line in B is matched with some line in A.
    certainties: &'a mut [i32],
    /// Absolute indices in A for the second closest match of a line in B.
    second_best_result: &'a mut [i32],
    /// Absolute indices in A for the closest match of a line in B.
    result: &'a mut [i32],
}

impl Matcher {
    fn row(&self) -> usize {
        self.max_search_distance_a as usize * 2 + 1
    }

    /// The index of the similarity between a line in A and a line in B.
    ///
    /// The similarities are stored in a 2-dimensional array. Each "row" in the
    /// array contains the similarities for a line in B. The similarities stored in
    /// a row are the similarities between the line in B and the nearby lines in A.
    /// To keep the length of each row the same, it is padded out with values of -1
    /// where the search range extends beyond the lines in A.
    /// For example, if max_search_distance_a is 2 and the two sides of a diff chunk
    /// look like this:
    /// a | m
    /// b | n
    /// c | o
    /// d | p
    /// e | q
    /// Then the similarity array will contain:
    /// [-1, -1, am, bm, cm,
    ///  -1, an, bn, cn, dn,
    ///  ao, bo, co, do, eo,
    ///  bp, cp, dp, ep, -1,
    ///  cq, dq, eq, -1, -1]
    /// Where similarities are denoted either by -1 for invalid, or the
    /// concatenation of the two lines in the diff being compared.
    fn similarity_index(&self, line_a: i32, local_line_b: usize, closest_line_a: i32) -> usize {
        assert!((line_a - closest_line_a).abs() <= self.max_search_distance_a);
        (line_a - closest_line_a + self.max_search_distance_a) as usize + local_line_b * self.row()
    }

    /// Given a line in B, first calculate its similarities with nearby lines in A
    /// if not already calculated, then identify the most similar and second most
    /// similar lines. The "certainty" is calculated based on those two
    /// similarities.
    fn find_best_line_matches(
        &self,
        start_a: i32,
        start_b: i32,
        i: usize,
        fingerprints_a: &[Fingerprint],
        b: &mut Lines<'_>,
    ) {
        // certainty has already been calculated so no need to redo the work
        if b.certainties[i] != CERTAINTY_NOT_CALCULATED {
            return;
        }

        let closest_line_a = self.map_b_to_a.map(i as i32 + start_b) - start_a;
        let search_start = (closest_line_a - self.max_search_distance_a).max(0);
        let search_end = (closest_line_a + self.max_search_distance_a + 1).min(fingerprints_a.len() as i32);

        let (mut best, mut second_best) = ((0, 0), (0, 0));
        for line_a in search_start..search_end {
            let similarity = &mut b.similarities[self.similarity_index(line_a, i, closest_line_a)];
            if *similarity == -1 {
                // scale the similarity by (1000 - distance from
                // closest line) to act as a tie break between lines
                // that otherwise are equally similar.
                *similarity = b.fingerprints_b[i].similarity(&fingerprints_a[line_a as usize])
                    * (1000 - (line_a - closest_line_a).abs());
            }
            if *similarity > best.0 {
                second_best = best;
                best = (*similarity, line_a);
            } else if *similarity > second_best.0 {
                second_best = (*similarity, line_a);
            }
        }

        if best.0 == 0 {
            // this line definitely doesn't match with anything. Mark it
            // with this special value so it doesn't get invalidated and
            // won't be recalculated.
            b.certainties[i] = CERTAIN_NOTHING_MATCHES;
            b.result[i] = -1;
        } else {
            // Calculate the certainty with which this line matches.
            // If the line matches well with two lines then that reduces
            // the certainty. However we still want to prioritise matching
            // a line that matches very well with two lines over matching a
            // line that matches poorly with one line, hence doubling
            // best_similarity.
            // This means that if we have
            // line X that matches only one line with a score of 3,
            // line Y that matches two lines equally with a score of 5,
            // and line Z that matches only one line with a score or 2,
            // then the lines in order of certainty are X, Y, Z.
            b.certainties[i] = best.0 * 2 - second_best.0;

            // We keep both the best and second best results to allow us to
            // check at a later stage of the matching process whether the
            // result needs to be invalidated.
            b.result[i] = start_a + best.1;
            b.second_best_result[i] = start_a + second_best.1;
        }
    }

    /// This finds the line that we can match with the most confidence, and
    /// uses it as a partition. It then calls itself on the lines on either side of
    /// that partition. In this way we avoid lines appearing out of order, and
    /// retain a sensible line ordering.
    ///
    /// `fingerprints_a` are those of the lines in A from `start_a` with which the
    /// lines in B from `start_b` may be compared.
    fn find_matching_lines(&self, start_a: i32, start_b: i32, fingerprints_a: &mut [Fingerprint], b: &mut Lines<'_>) {
        let length_b = b.result.len();
        let mut most_certain = None;
        let mut most_certain_line_certainty = -1;
        for i in 0..length_b {
            self.find_best_line_matches(start_a, start_b, i, fingerprints_a, b);
            if b.certainties[i] > most_certain_line_certainty {
                most_certain_line_certainty = b.certainties[i];
                most_certain = Some(i);
            }
        }

        // No matches.
        let Some(most_certain_line_b) = most_certain else { return };
        let most_certain_line_a = b.result[most_certain_line_b];
        let local_line_a = most_certain_line_a - start_a;

        // Subtract the most certain line's fingerprint in B from the matched
        // fingerprint in A. This means that other lines in B can't also match
        // the same parts of the line in A.
        fingerprints_a[local_line_a as usize].subtract(&b.fingerprints_b[most_certain_line_b]);

        // Invalidate results that may be affected by the choice of most
        // certain line.
        let distance = self.max_search_distance_b as usize;
        let invalidate_min = most_certain_line_b.saturating_sub(distance);
        let invalidate_max = (most_certain_line_b + distance + 1).min(length_b);

        // As the fingerprint in A has changed, discard previously calculated
        // similarity values with that fingerprint.
        for i in invalidate_min..invalidate_max {
            let closest_line_a = self.map_b_to_a.map(i as i32 + start_b) - start_a;
            // Check that the lines in A and B are close enough that there
            // is a similarity value for them.
            if (local_line_a - closest_line_a).abs() <= self.max_search_distance_a {
                b.similarities[self.similarity_index(local_line_a, i, closest_line_a)] = -1;
            }
        }

        // More invalidating of results that may be affected by the choice of
        // most certain line.
        // Discard the matches for lines in B that are currently matched with a
        // line in A such that their ordering contradicts the ordering imposed
        // by the choice of most certain line.
        for i in invalidate_min..invalidate_max {
            let contradicts = |line_a: i32| match i.cmp(&most_certain_line_b) {
                std::cmp::Ordering::Less => line_a >= most_certain_line_a,
                std::cmp::Ordering::Equal => false,
                std::cmp::Ordering::Greater => line_a <= most_certain_line_a,
            };
            if b.certainties[i] >= 0 && (contradicts(b.result[i]) || contradicts(b.second_best_result[i])) {
                b.certainties[i] = CERTAINTY_NOT_CALCULATED;
            }
        }

        let row = self.row();
        // Repeat the matching process for lines before the most certain line.
        if most_certain_line_b > 0 {
            let n = most_certain_line_b;
            let mut before = Lines {
                fingerprints_b: &b.fingerprints_b[..n],
                similarities: &mut b.similarities[..n * row],
                certainties: &mut b.certainties[..n],
                second_best_result: &mut b.second_best_result[..n],
                result: &mut b.result[..n],
            };
            self.find_matching_lines(start_a, start_b, &mut fingerprints_a[..=local_line_a as usize], &mut before);
        }
        // Repeat the matching process for lines after the most certain line.
        if most_certain_line_b + 1 < length_b {
            let n = most_certain_line_b + 1;
            let mut after = Lines {
                fingerprints_b: &b.fingerprints_b[n..],
                similarities: &mut b.similarities[n * row..],
                certainties: &mut b.certainties[n..],
                second_best_result: &mut b.second_best_result[n..],
                result: &mut b.result[n..],
            };
            self.find_matching_lines(
                most_certain_line_a,
                start_b + n as i32,
                &mut fingerprints_a[local_line_a as usize..],
                &mut after,
            );
        }
    }
}

/// Find the lines in the parent line range that most closely match the lines in
/// the target line range. This is accomplished by matching fingerprints in each
/// blame_origin, and choosing the best matches that preserve the line ordering.
///
/// The performance is believed to be O(n log n) in the typical case and O(n^2)
/// in a pathological case, where n is the number of lines in the target range.
///
/// Returns the line of the parent for each target line, or -1.
fn fuzzy_find_matching_lines(
    parent: &mut [Fingerprint],
    target: &[Fingerprint],
    tlno: i32,
    parent_slno: i32,
    same: i32,
    parent_len: i32,
) -> Option<Vec<i32>> {
    // We use the terminology "A" for the left hand side of the diff AKA
    // parent, and "B" for the right hand side of the diff AKA target.
    let (start_a, length_a) = (parent_slno, parent_len);
    let (start_b, length_b) = (tlno, same - tlno);

    if length_a <= 0 {
        return None;
    }

    // max_search_distance_a means that given a line in B, compare it to
    // the line in A that is closest to its position, and the lines in A
    // that are no greater than max_search_distance_a lines away from the
    // closest line in A.
    let max_search_distance_a = (length_a - 1).min(10);
    let matcher = Matcher {
        max_search_distance_a,
        max_search_distance_b: ((2 * max_search_distance_a + 1) * length_b - 1) / length_a,
        map_b_to_a: LineNumberMapping {
            destination_start: start_a,
            destination_length: length_a,
            source_start: start_b,
            source_length: length_b,
        },
    };

    let n = length_b as usize;
    let mut result = vec![-1; n];
    matcher.find_matching_lines(
        start_a,
        start_b,
        &mut parent[start_a as usize..][..length_a as usize],
        &mut Lines {
            fingerprints_b: &target[start_b as usize..][..n],
            similarities: &mut vec![-1; n * matcher.row()],
            certainties: &mut vec![CERTAINTY_NOT_CALCULATED; n],
            second_best_result: &mut vec![-1; n],
            result: &mut result,
        },
    );
    Some(result)
}

#[derive(Clone, Copy)]
pub(super) struct BlameLineTracker {
    pub is_parent: bool,
    pub s_lno: i32,
}

impl BlameLineTracker {
    pub fn is_adjacent_to(self, next: BlameLineTracker) -> bool {
        self.is_parent == next.is_parent && self.s_lno + 1 == next.s_lno
    }
}

fn scan_parent_range(p_fps: &[Fingerprint], t_fps: &[Fingerprint], t_idx: i32) -> Option<i32> {
    const FINGERPRINT_FILE_THRESHOLD: i32 = 10;
    let mut best_sim_val = FINGERPRINT_FILE_THRESHOLD;
    let mut best_sim_idx = None;
    for (p_idx, p) in (0..).zip(p_fps) {
        let sim = t_fps[t_idx as usize].similarity(p);
        if sim < best_sim_val {
            continue;
        }
        // Break ties with the closest-to-target line number
        if sim == best_sim_val && best_sim_idx.is_some_and(|best: i32| (best - t_idx).abs() < (p_idx - t_idx).abs()) {
            continue;
        }
        best_sim_val = sim;
        best_sim_idx = Some(p_idx);
    }
    best_sim_idx
}

/// The first pass checks the blame entry (from the target) against the parent's
/// diff chunk.  If that fails for a line, the second pass tries to match that
/// line to any part of parent file.  That catches cases where a change was
/// broken into two chunks by 'context.'
pub(super) fn guess_line_blames(
    parent: &mut [Fingerprint],
    target: &[Fingerprint],
    tlno: i32,
    offset: i32,
    same: i32,
    parent_len: i32,
) -> Vec<BlameLineTracker> {
    let fuzzy_matches = fuzzy_find_matching_lines(parent, target, tlno, tlno + offset, same, parent_len);
    (tlno..same)
        .map(|target_idx| {
            let fuzzy = fuzzy_matches.as_ref().map(|m| m[(target_idx - tlno) as usize]).filter(|&m| m >= 0);
            match fuzzy.or_else(|| scan_parent_range(parent, target, target_idx)) {
                Some(best_idx) => BlameLineTracker { is_parent: true, s_lno: best_idx },
                None => BlameLineTracker { is_parent: false, s_lno: target_idx },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints() {
        let sim = |a: &[u8], b: &[u8]| Fingerprint::new(a).similarity(&Fingerprint::new(b));
        assert_eq!(sim(b"cat mat", b"father rather"), 2);
        assert_eq!(sim(b"tim", b"mit"), 0);
        assert_eq!(Fingerprint::new(b"Darth   Radar").0.iter().map(|e| e.1).sum::<i32>(), 12);
        let mut a = Fingerprint::new(b"abab");
        a.subtract(&Fingerprint::new(b"ab"));
        assert_eq!(a.similarity(&Fingerprint::new(b"abab")), 2); // "ab" and "ba"
    }

    #[test]
    fn mapping() {
        let map = LineNumberMapping { destination_start: 0, destination_length: 10, source_start: 0, source_length: 2 };
        assert_eq!((map.map(0), map.map(1)), (2, 7));
    }
}
