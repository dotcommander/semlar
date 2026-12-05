//! Rank a closed grep result set using the question, the owning symbol and
//! independent matching lines. The grep shortlist is deliberately biased, so
//! document frequency within it is not a corpus-wide rarity estimate.
use super::Block;
use crate::{ranked_search::STOP_WORDS, store};
use rust_stemmers::{Algorithm, Stemmer};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Query {
    terms: BTreeSet<String>,
    stemmer: Stemmer,
}

impl Query {
    pub fn new(words: &str) -> Self {
        let stemmer = Stemmer::create(Algorithm::English);
        let terms = words
            .split_whitespace()
            .filter(|word| !STOP_WORDS.contains(word))
            .map(|word| stemmer.stem(word).into_owned())
            .collect();
        Self { terms, stemmer }
    }

    fn term(&self, word: &str) -> Option<&String> {
        // A query stem can itself be a source identifier. Stemming that
        // identifier again can erase an additional suffix (e.g. embed).
        self.terms
            .get(word)
            .or_else(|| self.terms.get(self.stemmer.stem(word).as_ref()))
    }

    pub fn score(&self, block: &Block, input: &str) -> f64 {
        if self.terms.is_empty() {
            return 0.;
        }
        let mut counts = BTreeMap::new();
        for word in store::identifier_words(input).split_whitespace() {
            if let Some(term) = self.term(word) {
                *counts.entry(term).or_insert(0usize) += 1;
            }
        }
        if counts.is_empty() {
            return 0.;
        }
        // Saturate repeated words so a frequently used identifier cannot
        // swamp coverage of the rest of the question.
        let coverage = counts
            .values()
            .map(|&n| n as f64 / (1. + n as f64))
            .sum::<f64>()
            / self.terms.len() as f64;
        let Some(symbol) = &block.symbol else {
            return coverage;
        };
        let symbol_words = store::identifier_words(symbol);
        let named = !symbol_words.is_empty()
            && symbol_words
                .split_whitespace()
                .all(|w| self.term(w).is_some());
        let mut count = 0;
        let mut previous = 0;
        for lines in block.matched_lines.iter().flatten() {
            let first = lines.start_line.max(previous + 1);
            if first <= lines.end_line {
                count += lines.end_line - first + 1;
                previous = lines.end_line;
            }
        }
        // Geometric length normalization rewards multiple independent lines
        // of evidence without giving one-line wrappers an automatic win.
        let length = (block.end_line - block.start_line + 1) as f64;
        let support = count as f64 / length.sqrt();
        let structure = support / (1. + support);
        // Combine bounded signals. A complete symbol named by the query is
        // stronger evidence than sharing only one component of its name.
        let relevance = coverage + (1. - coverage) * structure;
        // A declaration match identifies the implementation regardless of its length.
        let relevance = if block.declaration_hit {
            relevance + (1. - relevance) * 0.25
        } else {
            relevance
        };
        if named {
            (1. + relevance) / 2.
        } else {
            relevance
        }
    }
}
