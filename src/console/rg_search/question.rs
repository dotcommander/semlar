//! Literal candidate expansion and distinct concept coverage for question-only find.
use crate::{ranked_search::STOP_WORDS, store};
use anyhow::{Result, ensure};
use rust_stemmers::{Algorithm, Stemmer};
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::console) struct Query {
    concepts: Vec<BTreeSet<String>>,
    candidates: BTreeSet<String>,
    stemmer: Stemmer,
}

impl Query {
    pub fn new(question: &str) -> Result<Self> {
        let stemmer = Stemmer::create(Algorithm::English);
        let words = store::identifier_words(question);
        let mut concepts = BTreeMap::new();
        let mut candidates = BTreeSet::new();
        for word in words
            .split_whitespace()
            .filter(|word| !STOP_WORDS.contains(word))
        {
            let stem = stemmer.stem(word).into_owned();
            concepts.insert(stem.clone(), BTreeSet::from([stem.clone()]));
            candidates.insert(word.to_owned());
            // Stems are literal substrings, covering common suffixes. Restore
            // English i/y and terminal e forms that stemming can remove.
            candidates.insert(stem.clone());
            if let Some(base) = stem.strip_suffix('i') {
                candidates.insert(format!("{base}y"));
            }
            if let Some(base) = word.strip_suffix('e') {
                candidates.insert(format!("{base}ing"));
            }
        }
        ensure!(
            !concepts.is_empty(),
            "provide a question with searchable terms, for example: semlar find --ask 'When do retries stop?'"
        );
        Ok(Self {
            concepts: concepts.into_values().collect(),
            candidates,
            stemmer,
        })
    }

    pub fn candidates(&self) -> impl Iterator<Item = &str> {
        self.candidates.iter().map(String::as_str)
    }

    pub fn coverage(&self, text: &str) -> usize {
        let words = store::identifier_words(text);
        let stems: BTreeSet<_> = words
            .split_whitespace()
            .map(|word| self.stemmer.stem(word).into_owned())
            .collect();
        self.concepts
            .iter()
            .filter(|concept| !concept.is_disjoint(&stems))
            .count()
    }
}
