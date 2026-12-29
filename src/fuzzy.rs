//! Dependency-free, case-insensitive search for media metadata.
//!
//! A word typed matches, best first: the whole field, its start, a whole
//! word in it, the start of a word, any part of a word, and last (names
//! only, not paths) its letters in order close together (`mtn` in
//! "Mountain"). Lists put better matches first.

/// A normalized searchable field. Reuse it across queries when the data is unchanged.
pub(crate) struct SearchField {
    chars: Vec<char>,
    /// Where words start: after a space or `.`, `_`, `-`…, at a capital
    /// inside a word (`KlapaKmeti`), and where letters and digits meet
    /// (`Kmeti2024`, `C0324`), as file names avoid spaces.
    starts: Vec<bool>,
    /// Whether letters in order count (names), or only the word itself (paths).
    loose: bool,
}

impl SearchField {
    pub(crate) fn new(text: &str) -> Self {
        let original: Vec<char> = text.chars().collect();
        let mut chars = Vec::with_capacity(original.len());
        let mut starts = Vec::with_capacity(original.len());
        for (i, &c) in original.iter().enumerate() {
            let before = i.checked_sub(1).map(|j| original[j]);
            let after = original.get(i + 1).copied();
            let start = match before {
                None => true,
                Some(b) if !b.is_alphanumeric() => true,
                Some(b) if !c.is_alphanumeric() => !b.is_alphanumeric(),
                // camelCase, and the last capital of a run before lower case (`HTTPServer`).
                Some(b)
                    if c.is_uppercase()
                        && (b.is_lowercase() || (b.is_uppercase() && after.is_some_and(char::is_lowercase))) =>
                {
                    true
                }
                Some(b) => b.is_numeric() != c.is_numeric(),
            };
            for (k, lower) in c.to_lowercase().enumerate() {
                chars.push(lower);
                starts.push(start && k == 0);
            }
        }
        Self { chars, starts, loose: true }
    }

    /// A field matched by what was typed as it is (a path: in a long one,
    /// nearly any letters turn up in order somewhere).
    pub(crate) fn literal(text: &str) -> Self {
        Self { loose: false, ..Self::new(text) }
    }
}

/// A query prepared once for matching against multiple media items.
pub(crate) struct SearchQuery {
    tokens: Vec<Vec<char>>,
}

impl SearchQuery {
    pub(crate) fn new(text: &str) -> Self {
        Self { tokens: text.split_whitespace().map(|token| token.to_lowercase().chars().collect()).collect() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// Every token must match at least one field. Higher scores are better.
    /// Field order does not affect the score; callers choose their result order.
    pub(crate) fn score(&self, fields: &[SearchField]) -> Option<u64> {
        let mut total = 0u64;
        for token in &self.tokens {
            let best = fields.iter().filter_map(|field| token_score(token, field)).max()?;
            total = total.saturating_add(best);
        }
        Some(total)
    }
}

fn token_score(token: &[char], field: &SearchField) -> Option<u64> {
    let (text, loose) = (&field.chars[..], field.loose);
    // A word starts at `i` (or the text ends there).
    let word_at = |i: usize| text.get(i).is_none_or(|c| !c.is_alphanumeric()) || field.starts[i];
    if token.len() > text.len() {
        return None;
    }
    if token == text {
        return Some(600);
    }
    if text.starts_with(token) {
        return Some(500);
    }
    let mut best = None;
    for (start, window) in text.windows(token.len()).enumerate() {
        if window == token {
            let starts = field.starts[start];
            let ends = word_at(start + token.len());
            let score = match (starts, ends) {
                (true, true) => 450,
                (true, false) => 400,
                _ => 300,
            };
            best = best.max(Some(score));
        }
    }
    if best.is_some() || !loose {
        return best;
    }

    // Greedy subsequence matching, with a bounded penalty for gaps and late starts.
    // This is linear in the field length and does not allocate while matching.
    let mut matched = 0;
    let mut first = 0;
    // Initials ("žš" for "Život Šume") may lie any distance apart.
    let mut initials = true;
    for (i, &ch) in text.iter().enumerate() {
        if ch == token[matched] {
            if matched == 0 {
                first = i;
            }
            initials &= field.starts[i];
            matched += 1;
            if matched == token.len() {
                let gaps = i - first + 1 - matched;
                // Letters strewn far apart say nothing about the word.
                if gaps > 2 * token.len() && !initials {
                    return None;
                }
                let penalty = gaps.saturating_mul(3).saturating_add(first).min(99);
                return Some(199 - penalty as u64);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(query: &str, fields: &[&str]) -> Option<u64> {
        let fields: Vec<_> = fields.iter().map(|field| SearchField::new(field)).collect();
        SearchQuery::new(query).score(&fields)
    }

    #[test]
    fn empty_query_matches_everything() {
        assert!(SearchQuery::new(" \t\n ").is_empty());
        assert_eq!(score("  ", &[]), Some(0));
        assert_eq!(score("", &["Alien"]), Some(0));
        assert_eq!(score("alien", &[]), None);
    }

    #[test]
    fn ranks_match_types() {
        let fields = ["alien", "aliens", "the alien", "xalien", "a-l-i-e-n"];
        let scores: Vec<_> = fields.iter().map(|field| score("alien", &[*field]).unwrap()).collect();
        assert!(scores.windows(2).all(|pair| pair[0] > pair[1]));
    }

    #[test]
    fn matches_abbreviations_in_order() {
        assert!(score("mtn lnd", &["Mountain Landscape.mp4"]).is_some());
        assert_eq!(score("lien a", &["Alien"]), Some(800));
        assert_eq!(score("neila", &["Alien"]), None);
        assert_eq!(score("zz", &["Alien"]), None);
        assert_eq!(score("aa", &["Alien"]), None);
    }

    #[test]
    fn whole_words_rank_above_parts_of_words() {
        assert!(score("kmeti", &["Klapa Kmeti - verzija 1"]) > score("kmeti", &["Kmetija.mp4"]).map(|s| s - 100));
        assert_eq!(score("kmeti", &["Klapa Kmeti - verzija 1"]), Some(450));
        assert_eq!(score("kmeti", &["Kmetija"]), Some(500));
        assert_eq!(score("kmeti", &["Kmetija u selu"]), Some(500));
        assert_eq!(score("meti", &["Kmetija"]), Some(300));
    }

    #[test]
    fn file_names_have_words_without_spaces() {
        for name in ["Klapa_Kmeti.mp4", "klapa-kmeti-2024", "KlapaKmeti", "Kmeti2024", "KMETIVideo"] {
            assert_eq!(score("kmeti", &[name]).map(|s| s >= 450), Some(true), "{name}");
        }
        assert_eq!(score("0324", &["C0324.MP4"]), Some(450));
        assert_eq!(score("video", &["KMETIVideo"]), Some(450));
        // Inside a word it is still only part of one.
        assert_eq!(score("meti", &["Kmetija"]), Some(300));
        assert_eq!(score("kk", &["KlapaKmeti"]).map(|s| s > 0), Some(true));
    }

    #[test]
    fn strewn_letters_and_paths_need_the_word() {
        // In order, but far apart: no match.
        assert_eq!(score("kmeti", &["Kamera mala tekst i"]), None);
        let path = [SearchField::literal("/mnt/win_d/video/kmeti/capture/c0324.mp4")];
        assert!(SearchQuery::new("capture").score(&path).is_some());
        assert!(SearchQuery::new("cptr").score(&path).is_none());
    }

    #[test]
    fn compact_subsequences_rank_higher() {
        assert!(score("abc", &["a-b-c"]) > score("abc", &["a----b----c"]));
    }

    #[test]
    fn tokens_can_match_different_fields() {
        assert!(score("scifi alien", &["Science Fiction", "Alien (1979)"]).is_some());
        assert_eq!(score("alien missing", &["Alien", "Science Fiction"]), None);
        assert_eq!(
            score("alien scifi", &["Alien", "Science Fiction"]),
            score("scifi alien", &["Science Fiction", "Alien"])
        );
    }

    #[test]
    fn unicode_case_is_preserved() {
        assert_eq!(score("ČĆŽŠĐ", &["čćžšđ"]), Some(600));
        assert!(score("žš", &["Život Šume"]).is_some());
        assert_eq!(score("c", &["č"]), None);
        assert!(score("東京", &["映画 東京"]).is_some());
    }
}
