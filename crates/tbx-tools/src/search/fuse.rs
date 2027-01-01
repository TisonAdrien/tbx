//! Ranking helpers shared by the search command: FTS5 query escaping and
//! reciprocal-rank fusion (RRF).

use std::collections::BTreeMap;

/// RRF damping constant from the original Cormack et al. paper.
pub(crate) const RRF_K: f32 = 60.0;

/// Turn an arbitrary user query into a safe FTS5 MATCH expression.
///
/// FTS5 has its own query grammar (barewords, `AND`/`OR`/`NOT`, column filters,
/// prefix `*`, parentheses, quotes, ...). Passing a user's natural-language
/// query straight to MATCH makes punctuation such as `-`, `:` or `"` a syntax
/// error, so we tokenize the query on Unicode alphanumerics/underscore and
/// emit each token as a double-quoted string joined with `OR`. Quoted terms are
/// always treated as literal phrase tokens, and `"` itself is escaped by
/// doubling it (it cannot appear inside a token, but escaping keeps this
/// function safe if the tokenizer is ever changed).
///
/// Returns `None` when the query contains no indexable token; callers then
/// skip the keyword search instead of sending an empty MATCH expression.
pub(crate) fn fts_query(query: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut has_alnum = false;

    let flush = |current: &mut String, has_alnum: &mut bool, terms: &mut Vec<String>| {
        if *has_alnum && !current.is_empty() {
            terms.push(std::mem::take(current));
        } else {
            current.clear();
        }
        *has_alnum = false;
    };

    for ch in query.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
            if ch.is_alphanumeric() {
                has_alnum = true;
            }
        } else {
            flush(&mut current, &mut has_alnum, &mut terms);
        }
    }
    flush(&mut current, &mut has_alnum, &mut terms);

    if terms.is_empty() {
        return None;
    }

    let mut seen = std::collections::HashSet::new();
    let mut quoted = Vec::new();
    for term in terms {
        let key = term.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        quoted.push(format!("\"{}\"", term.replace('"', "\"\"")));
    }
    // `OR` is explicit so the default AND semantics do not hide relevant
    // chunks when only some query terms occur. A trailing operator would be a
    // syntax error, so there is always at least one quoted term.
    Some(quoted.join(" OR "))
}

/// RRF contribution of a document at a 1-based rank.
pub(crate) fn rrf_contribution(rank: usize, k: f32) -> f32 {
    debug_assert!(rank >= 1);
    1.0 / (k + rank as f32)
}

/// Fuse several ranked lists of document keys with Reciprocal Rank Fusion.
///
/// Each ranking is ordered best-first; duplicates inside one ranking count
/// once (the earliest occurrence). Returned entries are sorted by descending
/// fused score and then by key so the result is deterministic for ties.
pub(crate) fn fuse_rrf(rankings: &[Vec<String>], k: f32) -> Vec<(String, f32)> {
    let mut scores: BTreeMap<String, f32> = BTreeMap::new();
    for ranking in rankings {
        let mut seen = std::collections::HashSet::new();
        for (index, key) in ranking.iter().enumerate() {
            if !seen.insert(key.as_str()) {
                continue;
            }
            *scores.entry(key.clone()).or_insert(0.0) += rrf_contribution(index + 1, k);
        }
    }
    let mut fused: Vec<(String, f32)> = scores.into_iter().collect();
    fused.sort_by(|(left_key, left_score), (right_key, right_score)| {
        right_score
            .partial_cmp(left_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left_key.cmp(right_key))
    });
    fused
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts_query_quotes_terms_and_drops_punctuation() {
        assert_eq!(
            fts_query("rust ownership!").as_deref(),
            Some("\"rust\" OR \"ownership\"")
        );
        // FTS operators and punctuation become literal terms instead of being
        // interpreted as query syntax.
        assert_eq!(
            fts_query("C++ \"quoted\" OR foo-bar").as_deref(),
            Some("\"C\" OR \"quoted\" OR \"OR\" OR \"foo\" OR \"bar\"")
        );
        assert_eq!(
            fts_query("path:C\\file AND (x)").as_deref(),
            Some("\"path\" OR \"C\" OR \"file\" OR \"AND\" OR \"x\"")
        );
        // Duplicates are removed after lowercasing.
        assert_eq!(fts_query("Rust rust RUST").as_deref(), Some("\"Rust\""));
        assert_eq!(fts_query("+++ --- \"\"  "), None);
        assert_eq!(fts_query(""), None);
    }

    #[test]
    fn fts_query_keeps_unicode_words() {
        assert_eq!(
            fts_query("héllo wörld 日本語").as_deref(),
            Some("\"héllo\" OR \"wörld\" OR \"日本語\"")
        );
    }

    #[test]
    fn rrf_fuses_ranked_lists() {
        let keyword = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let semantic = vec!["b".to_string(), "a".to_string()];
        let fused = fuse_rrf(&[keyword, semantic], 60.0);

        let score = |key: &str| {
            fused
                .iter()
                .find(|(candidate, _)| candidate == key)
                .map(|(_, score)| *score)
                .unwrap()
        };
        assert!((score("a") - (1.0 / 61.0 + 1.0 / 62.0)).abs() < 1e-6);
        assert!((score("b") - (1.0 / 62.0 + 1.0 / 61.0)).abs() < 1e-6);
        assert!((score("c") - 1.0 / 63.0).abs() < 1e-6);
        assert_eq!(fused.len(), 3);
    }

    #[test]
    fn rrf_orders_by_score_then_key() {
        let fused = fuse_rrf(
            &[
                vec!["z".to_string()],
                vec!["a".to_string()],
                vec!["m".to_string()],
            ],
            60.0,
        );
        assert_eq!(
            fused
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "m", "z"]
        );
    }

    #[test]
    fn rrf_empty_lists() {
        assert!(fuse_rrf(&[], 60.0).is_empty());
        assert!(fuse_rrf(&[vec![], vec![]], 60.0).is_empty());
    }
}
