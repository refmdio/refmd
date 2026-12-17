//! `fzf`-style extended fuzzy query parser, Smith-Waterman scorer, and match
//! position extractor shared across `refmd-engine`, `app`, and `refmd-cli`.
//!
//! Supported extended search syntax (matching `fzf --extended`):
//! - Whitespace-separated terms are AND-ed together (`plan q4`).
//! - `|` separates OR alternatives within a clause (`plan | spec q4`).
//! - `'term` matches an exact contiguous substring.
//! - `^term` matches a prefix at the start of the text.
//! - `term$` matches a suffix at the end of the text.
//! - `^term$` matches the entire text exactly.
//! - `!term` negates a term (excludes items matching it); combinable with
//!   `'`, `^`, `$` (`!draft`, `!'old`, `!^tmp`, `!.bak$`).
//! - Smart-case: matching is case-insensitive unless a term contains an
//!   uppercase character.

use std::ops::Range;

const SCORE_MATCH: i32 = 16;
const SCORE_GAP_START: i32 = -3;
const SCORE_GAP_EXTENSION: i32 = -1;
const BONUS_START_OF_STRING: i32 = 10;
const BONUS_BOUNDARY_DELIMITER: i32 = 9;
const BONUS_BOUNDARY: i32 = 8;
const BONUS_CAMEL: i32 = 7;
const BONUS_CONSECUTIVE: i32 = 5;
const BONUS_FIRST_CHAR_MULTIPLIER: i32 = 2;

/// Maximum DP cell count (`haystack_chars * needle_chars`) before narrowing to
/// a tight matching window so matching huge document bodies stays linear.
const MAX_DP_CELLS: usize = 150_000;

/// Result of matching a [`Query`] against a single text string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher is better.
    pub score: i32,
    /// Sorted, deduplicated UTF-8 byte offsets in the haystack pointing to the
    /// start of each matched character.
    pub positions: Vec<usize>,
}

/// Result of matching a [`Query`] across multiple weighted fields (for example
/// title, folder path, tags, and body).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldMatch {
    /// Combined score across all matched clauses.
    pub score: i32,
    /// Per-field sorted, deduplicated UTF-8 byte offsets of matched characters.
    pub field_positions: Vec<Vec<usize>>,
}

/// How an individual search term matches a haystack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermKind {
    /// Optimal fuzzy subsequence alignment (`foo`).
    Fuzzy,
    /// Exact contiguous substring (`'foo`).
    Exact,
    /// Exact prefix at start of text (`^foo`).
    Prefix,
    /// Exact suffix at end of text (`foo$`).
    Suffix,
    /// Exact full-string match (`^foo$`).
    ExactBoundary,
}

/// A single parsed term in an extended query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    pub pattern: String,
    pub kind: TermKind,
    pub negated: bool,
    pub case_sensitive: bool,
}

/// One AND clause consisting of one or more `|`-separated OR alternatives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clause {
    pub alternatives: Vec<Term>,
}

/// A parsed `fzf` extended query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    pub clauses: Vec<Clause>,
}

impl Query {
    /// Parses a raw user query using `fzf` extended syntax and smart-case.
    pub fn parse(raw: &str) -> Self {
        Self::parse_with_case(raw, true)
    }

    /// Parses a raw user query forcing case-insensitive matching.
    pub fn parse_case_insensitive(raw: &str) -> Self {
        Self::parse_with_case(raw, false)
    }

    fn parse_with_case(raw: &str, smart_case: bool) -> Self {
        let tokens = split_tokens(raw);
        let mut clauses: Vec<Clause> = Vec::new();
        let mut join_next_with_or = false;

        for token in tokens {
            if token == "|" {
                if !clauses.is_empty() {
                    join_next_with_or = true;
                }
                continue;
            }

            let Some(term) = parse_term(&token, smart_case) else {
                // Incomplete operator while the user is typing (e.g. bare `!`
                // or `'`); ignore it so results do not flicker to empty.
                continue;
            };

            if join_next_with_or {
                if let Some(last) = clauses.last_mut() {
                    last.alternatives.push(term);
                } else {
                    clauses.push(Clause {
                        alternatives: vec![term],
                    });
                }
                join_next_with_or = false;
            } else {
                clauses.push(Clause {
                    alternatives: vec![term],
                });
            }
        }

        Self { clauses }
    }

    /// Returns `true` when the query imposes no filter constraints.
    pub fn is_empty(&self) -> bool {
        self.clauses.is_empty()
    }

    /// Returns `true` when any term in the query uses negation (`!`).
    pub fn has_negation(&self) -> bool {
        self.clauses
            .iter()
            .any(|clause| clause.alternatives.iter().any(|term| term.negated))
    }

    /// Matches this query against a single haystack string.
    ///
    /// An empty query matches everything with score `0` and no highlight
    /// positions.
    pub fn match_text(&self, text: &str) -> Option<FuzzyMatch> {
        if self.clauses.is_empty() {
            return Some(FuzzyMatch {
                score: 0,
                positions: Vec::new(),
            });
        }

        let hay = Haystack::new(text);
        let mut total_score: i32 = 0;
        let mut positions: Vec<usize> = Vec::new();

        for clause in &self.clauses {
            let mut best: Option<(i32, Vec<usize>)> = None;
            for term in &clause.alternatives {
                if let Some((score, pos)) = match_term_on(&hay, term) {
                    let take = match &best {
                        None => true,
                        Some((best_score, _)) => score > *best_score,
                    };
                    if take {
                        best = Some((score, pos));
                    }
                }
            }
            let (score, pos) = best?;
            total_score = total_score.saturating_add(score);
            positions.extend(pos);
        }

        positions.sort_unstable();
        positions.dedup();
        Some(FuzzyMatch {
            score: total_score,
            positions,
        })
    }

    /// Matches this query across multiple weighted fields `(text, bonus)`.
    ///
    /// - Positive alternatives match if **any** field matches, preferring the
    ///   highest `score + field_bonus`.
    /// - Negated alternatives (`!term`) match only if **no** field matches the
    ///   underlying positive pattern.
    /// - Highlight positions are accumulated per field.
    pub fn match_fields(&self, fields: &[(&str, i32)]) -> Option<FieldMatch> {
        let field_count = fields.len();
        if self.clauses.is_empty() {
            return Some(FieldMatch {
                score: 0,
                field_positions: vec![Vec::new(); field_count],
            });
        }

        let haystacks: Vec<Haystack> = fields.iter().map(|(text, _)| Haystack::new(text)).collect();
        let mut total_score: i32 = 0;
        let mut field_positions: Vec<Vec<usize>> = vec![Vec::new(); field_count];

        for clause in &self.clauses {
            type BestClause = (i32, Option<(usize, Vec<usize>)>);
            let mut best: Option<BestClause> = None;

            for term in &clause.alternatives {
                if term.negated {
                    let any_matched = haystacks
                        .iter()
                        .any(|hay| match_positive_term(hay, term).is_some());
                    if !any_matched && best.is_none() {
                        best = Some((0, None));
                    }
                } else {
                    let mut best_field: Option<(i32, usize, Vec<usize>)> = None;
                    for (idx, (hay, &(_, bonus))) in haystacks.iter().zip(fields).enumerate() {
                        if let Some((score, pos)) = match_positive_term(hay, term) {
                            let weighted = score.saturating_add(bonus);
                            let take = match &best_field {
                                None => true,
                                Some((prev, _, _)) => weighted > *prev,
                            };
                            if take {
                                best_field = Some((weighted, idx, pos));
                            }
                        }
                    }
                    if let Some((weighted, idx, pos)) = best_field {
                        let take = match &best {
                            None => true,
                            Some((prev, _)) => weighted > *prev,
                        };
                        if take {
                            best = Some((weighted, Some((idx, pos))));
                        }
                    }
                }
            }

            let (score, matched) = best?;
            total_score = total_score.saturating_add(score);
            if let Some((idx, pos)) = matched {
                field_positions[idx].extend(pos);
            }
        }

        for positions in &mut field_positions {
            positions.sort_unstable();
            positions.dedup();
        }

        Some(FieldMatch {
            score: total_score,
            field_positions,
        })
    }
}

/// Convenience helper: parses `query` with `fzf` extended syntax and matches it
/// against `text`.
pub fn fuzzy_match(query: &str, text: &str) -> Option<FuzzyMatch> {
    Query::parse(query).match_text(text)
}

/// Converts sorted matched character start byte offsets into coalesced,
/// non-overlapping UTF-8 byte ranges suitable for `StyledText::with_highlights`.
pub fn highlight_ranges(text: &str, positions: &[usize]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for &start in positions {
        if start >= text.len() || !text.is_char_boundary(start) {
            continue;
        }
        let Some(ch) = text[start..].chars().next() else {
            continue;
        };
        let end = start + ch.len_utf8();
        if let Some(last) = ranges.last_mut()
            && last.end == start
        {
            last.end = end;
        } else {
            ranges.push(start..end);
        }
    }
    ranges
}

/// Splits a query string on whitespace, supporting `\ ` for an escaped literal
/// space inside a token and separating standalone `|` tokens.
fn split_tokens(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && next.is_whitespace()
        {
            current.push(chars.next().unwrap());
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn parse_term(token: &str, smart_case: bool) -> Option<Term> {
    let mut rest = token;
    let negated = if let Some(stripped) = rest.strip_prefix('!') {
        rest = stripped;
        true
    } else {
        false
    };

    if rest.is_empty() {
        return None;
    }

    let exact_prefix = if let Some(stripped) = rest.strip_prefix('\'') {
        rest = stripped;
        true
    } else {
        false
    };

    let prefix = if let Some(stripped) = rest.strip_prefix('^') {
        rest = stripped;
        true
    } else {
        false
    };

    let suffix = if let Some(stripped) = rest.strip_suffix('$') {
        rest = stripped;
        true
    } else {
        false
    };

    if rest.is_empty() {
        return None;
    }

    let kind = match (prefix, suffix, exact_prefix) {
        (true, true, _) => TermKind::ExactBoundary,
        (true, false, _) => TermKind::Prefix,
        (false, true, _) => TermKind::Suffix,
        (false, false, true) => TermKind::Exact,
        (false, false, false) => TermKind::Fuzzy,
    };

    let case_sensitive = smart_case && rest.chars().any(char::is_uppercase);

    Some(Term {
        pattern: rest.to_owned(),
        kind,
        negated,
        case_sensitive,
    })
}

#[inline]
fn fold_char(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

struct Haystack {
    offsets: Vec<usize>,
    orig: Vec<char>,
    lower: Vec<char>,
    bonuses: Vec<i32>,
}

impl Haystack {
    fn new(text: &str) -> Self {
        let mut offsets = Vec::new();
        let mut orig = Vec::new();
        let mut lower = Vec::new();
        let mut bonuses = Vec::new();
        let mut prev: Option<char> = None;

        for (offset, ch) in text.char_indices() {
            offsets.push(offset);
            orig.push(ch);
            lower.push(fold_char(ch));
            bonuses.push(char_bonus(prev, ch));
            prev = Some(ch);
        }

        Self {
            offsets,
            orig,
            lower,
            bonuses,
        }
    }

    fn len(&self) -> usize {
        self.orig.len()
    }

    fn chars(&self, case_sensitive: bool) -> &[char] {
        if case_sensitive {
            &self.orig
        } else {
            &self.lower
        }
    }
}

#[inline]
fn char_bonus(prev: Option<char>, curr: char) -> i32 {
    match prev {
        None => BONUS_START_OF_STRING,
        Some('/' | '\\') => BONUS_BOUNDARY_DELIMITER,
        Some(p) if !p.is_alphanumeric() => BONUS_BOUNDARY,
        Some(p)
            if (p.is_lowercase() && curr.is_uppercase())
                || (!p.is_ascii_digit() && curr.is_ascii_digit()) =>
        {
            BONUS_CAMEL
        }
        Some(_) => 0,
    }
}

fn match_term_on(hay: &Haystack, term: &Term) -> Option<(i32, Vec<usize>)> {
    if term.negated {
        match match_positive_term(hay, term) {
            Some(_) => None,
            None => Some((0, Vec::new())),
        }
    } else {
        match_positive_term(hay, term)
    }
}

fn match_positive_term(hay: &Haystack, term: &Term) -> Option<(i32, Vec<usize>)> {
    let needle: Vec<char> = if term.case_sensitive {
        term.pattern.chars().collect()
    } else {
        term.pattern.chars().map(fold_char).collect()
    };
    if needle.is_empty() {
        return Some((0, Vec::new()));
    }
    let hay_chars = hay.chars(term.case_sensitive);
    if needle.len() > hay_chars.len() {
        return None;
    }

    match term.kind {
        TermKind::ExactBoundary => {
            if hay_chars == needle.as_slice() {
                let score = score_contiguous(hay, 0, needle.len()) + 32;
                let positions = hay.offsets[0..needle.len()].to_vec();
                Some((score, positions))
            } else {
                None
            }
        }
        TermKind::Prefix => {
            if hay_chars.starts_with(&needle) {
                let score = score_contiguous(hay, 0, needle.len()) + 16;
                let positions = hay.offsets[0..needle.len()].to_vec();
                Some((score, positions))
            } else {
                None
            }
        }
        TermKind::Suffix => {
            let start = hay_chars.len() - needle.len();
            if hay_chars[start..] == needle[..] {
                let score = score_contiguous(hay, start, needle.len()) + 12;
                let positions = hay.offsets[start..].to_vec();
                Some((score, positions))
            } else {
                None
            }
        }
        TermKind::Exact => match_exact_substring(hay, hay_chars, &needle),
        TermKind::Fuzzy => match_fuzzy_sw(hay, hay_chars, &needle),
    }
}

fn score_contiguous(hay: &Haystack, start: usize, len: usize) -> i32 {
    if len == 0 {
        return 0;
    }
    let first_bonus = hay.bonuses[start];
    let mut score = SCORE_MATCH + first_bonus * BONUS_FIRST_CHAR_MULTIPLIER;
    let mut run_bonus = first_bonus.max(BONUS_CONSECUTIVE);
    for &bonus in &hay.bonuses[(start + 1)..(start + len)] {
        run_bonus = run_bonus.max(bonus);
        score += SCORE_MATCH + run_bonus;
    }
    score - length_penalty(hay.len(), len)
}

#[inline]
fn length_penalty(hay_len: usize, needle_len: usize) -> i32 {
    (hay_len.saturating_sub(needle_len) as i32).min(64) / 4
}

fn match_exact_substring(
    hay: &Haystack,
    hay_chars: &[char],
    needle: &[char],
) -> Option<(i32, Vec<usize>)> {
    let m = needle.len();
    let n = hay_chars.len();
    let mut best: Option<(i32, usize)> = None;

    for start in 0..=(n - m) {
        if hay_chars[start..start + m] == needle[..] {
            let score = score_contiguous(hay, start, m) + 8;
            let take = match best {
                None => true,
                Some((best_score, _)) => score > best_score,
            };
            if take {
                best = Some((score, start));
            }
        }
    }

    best.map(|(score, start)| (score, hay.offsets[start..start + m].to_vec()))
}

/// Optimal Smith-Waterman fuzzy alignment with affine gap penalties and
/// word-boundary / camelCase / consecutive bonuses.
fn match_fuzzy_sw(
    hay: &Haystack,
    hay_chars: &[char],
    needle: &[char],
) -> Option<(i32, Vec<usize>)> {
    let m = needle.len();
    let n = hay_chars.len();

    // O(N) subsequence pre-check so non-matching haystacks skip DP completely.
    let mut first_match = 0usize;
    let mut last_match = 0usize;
    let mut ni = 0usize;
    for (hi, &ch) in hay_chars.iter().enumerate() {
        if ch == needle[ni] {
            if ni == 0 {
                first_match = hi;
            }
            ni += 1;
            if ni == m {
                last_match = hi;
                break;
            }
        }
    }
    if ni < m {
        return None;
    }

    // For single-character queries, just pick the highest-bonus occurrence.
    if m == 1 {
        let mut best_score = i32::MIN;
        let mut best_idx = first_match;
        for (hi, &ch) in hay_chars.iter().enumerate().skip(first_match) {
            if ch == needle[0] {
                let score = SCORE_MATCH + hay.bonuses[hi] * BONUS_FIRST_CHAR_MULTIPLIER
                    - length_penalty(n, 1);
                if score > best_score {
                    best_score = score;
                    best_idx = hi;
                }
            }
        }
        return Some((best_score, vec![hay.offsets[best_idx]]));
    }

    // Narrow very large haystacks (e.g. long document bodies) around the
    // tightest subsequence window so DP remains bounded and fast.
    let (win_start, win_end) = if n.saturating_mul(m) > MAX_DP_CELLS {
        let mut tight_start = last_match;
        let mut back_ni = m;
        for hi in (first_match..=last_match).rev() {
            if hay_chars[hi] == needle[back_ni - 1] {
                back_ni -= 1;
                if back_ni == 0 {
                    tight_start = hi;
                    break;
                }
            }
        }
        let max_len = (MAX_DP_CELLS / m).max(m);
        let span = last_match - tight_start + 1;
        if span >= max_len {
            // Span itself exceeds cap; return the tight greedy alignment.
            let mut positions = Vec::with_capacity(m);
            let mut idx_ni = 0;
            for (hi, &ch) in hay_chars.iter().enumerate().skip(tight_start) {
                if ch == needle[idx_ni] {
                    positions.push(hay.offsets[hi]);
                    idx_ni += 1;
                    if idx_ni == m {
                        break;
                    }
                }
            }
            return Some((SCORE_MATCH * m as i32 - length_penalty(n, m), positions));
        }
        let pad = (max_len - span) / 2;
        let start = tight_start.saturating_sub(pad);
        let end = (last_match + 1 + pad).min(n);
        (start, end)
    } else {
        (first_match, n)
    };

    let wn = win_end - win_start;
    let slice = &hay_chars[win_start..win_end];
    let bonuses = &hay.bonuses[win_start..win_end];
    const NEG_INF: i32 = i32::MIN / 4;

    // `m_prev` / `m_curr`: best score matching needle[0..=i] ending at col j.
    // `c_prev` / `c_curr`: inherited consecutive bonus ending at col j.
    // `back[i * wn + j]`: previous col in row i-1 that transitioned to (i, j).
    let mut m_prev = vec![NEG_INF; wn];
    let mut c_prev = vec![0i32; wn];
    let mut m_curr = vec![NEG_INF; wn];
    let mut c_curr = vec![0i32; wn];
    let mut back = vec![0u32; m * wn];

    // Row 0: matching needle[0].
    for j in 0..wn {
        if slice[j] == needle[0] {
            m_prev[j] = SCORE_MATCH + bonuses[j] * BONUS_FIRST_CHAR_MULTIPLIER;
            c_prev[j] = bonuses[j];
        }
    }

    // Rows 1..m.
    for i in 1..m {
        m_curr.fill(NEG_INF);
        c_curr.fill(0);

        // `best_gap_score` holds the optimal score for matching needle[0..=i-1]
        // ending at some p <= j - 2, INCLUDING affine gap penalties paid up to
        // col j - 1 (so transitioning to col j pays no additional gap cost).
        let mut best_gap_score = NEG_INF;
        let mut best_gap_col = 0usize;

        for j in i..wn {
            // Update `best_gap_score` by advancing the previous gap by 1 col,
            // or starting a new gap from p = j - 2 (which skips col j - 1).
            if best_gap_score > NEG_INF {
                best_gap_score += SCORE_GAP_EXTENSION;
            }
            if j >= 2 && m_prev[j - 2] > NEG_INF {
                let start_gap = m_prev[j - 2] + SCORE_GAP_START;
                if start_gap > best_gap_score {
                    best_gap_score = start_gap;
                    best_gap_col = j - 2;
                }
            }

            if slice[j] != needle[i] {
                continue;
            }

            let mut best_score = NEG_INF;
            let mut best_consec = 0i32;
            let mut best_from = 0usize;

            // Transition 1: consecutive match from (i - 1, j - 1).
            if m_prev[j - 1] > NEG_INF {
                let run_bonus = c_prev[j - 1].max(BONUS_CONSECUTIVE).max(bonuses[j]);
                let cand = m_prev[j - 1] + SCORE_MATCH + run_bonus;
                best_score = cand;
                best_consec = run_bonus;
                best_from = j - 1;
            }

            // Transition 2: non-consecutive match after a gap from best_gap_col.
            if best_gap_score > NEG_INF {
                let cand = best_gap_score + SCORE_MATCH + bonuses[j];
                if cand > best_score {
                    best_score = cand;
                    best_consec = bonuses[j];
                    best_from = best_gap_col;
                }
            }

            if best_score > NEG_INF {
                m_curr[j] = best_score;
                c_curr[j] = best_consec;
                back[i * wn + j] = best_from as u32;
            }
        }

        std::mem::swap(&mut m_prev, &mut m_curr);
        std::mem::swap(&mut c_prev, &mut c_curr);
    }

    // Find best ending column in final row.
    let mut best_score = NEG_INF;
    let mut best_col = 0usize;
    for (j, &score) in m_prev.iter().enumerate() {
        if score > best_score {
            best_score = score;
            best_col = j;
        }
    }
    if best_score <= NEG_INF {
        return None;
    }

    // Backtrack matched positions.
    let mut positions = vec![0usize; m];
    let mut col = best_col;
    for i in (0..m).rev() {
        positions[i] = hay.offsets[win_start + col];
        if i > 0 {
            col = back[i * wn + col] as usize;
        }
    }

    Some((best_score - length_penalty(n, m), positions))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_matches_everything() {
        let m = fuzzy_match("", "Anything").unwrap();
        assert_eq!(m.score, 0);
        assert!(m.positions.is_empty());

        let m = fuzzy_match("   ", "Anything").unwrap();
        assert_eq!(m.score, 0);
        assert!(m.positions.is_empty());
    }

    #[test]
    fn smith_waterman_prefers_word_boundaries_over_earlier_scattered_letters() {
        let m = fuzzy_match("nd", "Find Next Document").unwrap();
        assert_eq!(m.positions, vec![5, 10]);

        let m = fuzzy_match("nd", "New Document").unwrap();
        assert_eq!(m.positions, vec![0, 4]);
    }

    #[test]
    fn start_of_string_and_consecutive_matches_outrank_mid_word() {
        let prev_tab = fuzzy_match("prev", "Previous Tab").unwrap();
        let toggle_prev = fuzzy_match("prev", "Toggle Preview").unwrap();
        assert!(prev_tab.score > toggle_prev.score);

        let split_right = fuzzy_match("sr", "Split Right").unwrap();
        let search_replace = fuzzy_match("sr", "Search Workspace").unwrap();
        assert!(split_right.score > search_replace.score);
    }

    #[test]
    fn extended_operators_exact_prefix_suffix_negation_and_or() {
        // Exact substring `'`:
        assert!(fuzzy_match("'doc", "My Document").is_some());
        assert!(fuzzy_match("'dcm", "My Document").is_none());

        // Prefix `^`:
        assert!(fuzzy_match("^plan", "Plan Q4").is_some());
        assert!(fuzzy_match("^q4", "Plan Q4").is_none());

        // Suffix `$`:
        assert!(fuzzy_match("q4$", "Plan Q4").is_some());
        assert!(fuzzy_match("plan$", "Plan Q4").is_none());

        // Full exact `^...$`:
        assert!(fuzzy_match("^plan$", "Plan").is_some());
        assert!(fuzzy_match("^plan$", "Plan Q4").is_none());

        // Negation `!`:
        assert!(fuzzy_match("plan !draft", "Plan Q4").is_some());
        assert!(fuzzy_match("plan !draft", "Plan Draft").is_none());
        assert!(fuzzy_match("plan !^draft", "Plan Draft").is_some());
        assert!(fuzzy_match("plan !^draft", "Draft Plan").is_none());

        // Multi-term AND + OR (`|`):
        assert!(fuzzy_match("q3 | q4 plan", "Plan Q4").is_some());
        assert!(fuzzy_match("q3 | q4 plan", "Plan Q3").is_some());
        assert!(fuzzy_match("q3 | q4 plan", "Plan Q2").is_none());
        assert!(fuzzy_match("q3 | q4 plan", "Notes Q4").is_none());
    }

    #[test]
    fn smart_case_is_case_insensitive_until_uppercase_is_typed() {
        assert!(fuzzy_match("roadmap", "Q4 Roadmap").is_some());
        assert!(fuzzy_match("Roadmap", "Q4 Roadmap").is_some());
        assert!(fuzzy_match("Roadmap", "q4 roadmap").is_none());
    }

    #[test]
    fn unicode_and_japanese_highlight_ranges_stay_on_char_boundaries() {
        let text = "設計 / 会議メモ 2026";
        let m = fuzzy_match("議メ", text).unwrap();
        let ranges = highlight_ranges(text, &m.positions);
        let highlighted: String = ranges.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(highlighted, "議メ");

        assert!(fuzzy_match("^設計 !下書き", text).is_some());
        assert!(fuzzy_match("メモ$", "会議メモ").is_some());
    }

    #[test]
    fn trailing_incomplete_operators_do_not_drop_results() {
        assert!(fuzzy_match("plan !", "Plan Q4").is_some());
        assert!(fuzzy_match("plan '", "Plan Q4").is_some());
        assert!(fuzzy_match("plan ^", "Plan Q4").is_some());
        assert!(fuzzy_match("plan |", "Plan Q4").is_some());
    }

    #[test]
    fn match_fields_negates_across_all_fields_and_tracks_per_field_positions() {
        let q = Query::parse("arch !secret");
        let hit = q
            .match_fields(&[
                ("Architecture", 32),
                ("docs / specs", 8),
                ("public body", 0),
            ])
            .unwrap();
        assert_eq!(
            highlight_ranges("Architecture", &hit.field_positions[0]),
            vec![0..4]
        );
        assert!(hit.field_positions[1].is_empty());

        // Negation rejects if ANY field contains the excluded term.
        let excluded = q.match_fields(&[
            ("Architecture", 32),
            ("docs / specs", 8),
            ("contains secret note", 0),
        ]);
        assert!(excluded.is_none());
    }

    #[test]
    fn large_haystack_stays_fast_and_valid() {
        let mut body = "lorem ipsum dolor sit amet ".repeat(2000);
        body.push_str("zanzibar milestone");
        let m = fuzzy_match("znbr", &body).unwrap();
        let ranges = highlight_ranges(&body, &m.positions);
        assert!(!ranges.is_empty());
        for range in ranges {
            assert!(body.is_char_boundary(range.start));
            assert!(body.is_char_boundary(range.end));
        }
    }
}
