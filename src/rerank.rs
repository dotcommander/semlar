//! Cheap, deterministic second-stage scoring for source passages.
use crate::{Hit, store};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent {
    General,
    Tests,
    Callers,
    Notes,
}

pub(crate) struct Query<'a> {
    raw: &'a str,
    terms: HashSet<String>,
    intent: Intent,
}

#[rustfmt::skip]
const STOP_WORDS: &[&str] = &[
    "a","an","and","are","as","at","be","by","can","do","does","did","find","for","from",
    "how","i","in","into","is","it","of","on","or","our","show","that","the","their",
    "them","there","these","this","to","we","what","when","where","which","while","with",
];

fn references(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .take(48)
}

fn content_terms(text: &str) -> HashSet<String> {
    store::identifier_words(text)
        .split_whitespace()
        .filter(|word| !STOP_WORDS.contains(word))
        .take(512)
        .map(|s| {
            if s.len() > 4 && !s.ends_with("ss") {
                s.strip_suffix('s').unwrap_or(s).to_owned()
            } else {
                s.to_owned()
            }
        })
        .collect()
}

impl<'a> Query<'a> {
    pub(crate) fn new(raw: &'a str) -> Self {
        let terms = content_terms(raw);
        let lowercase = raw.to_lowercase();
        let asks_for_callers = terms.contains("caller")
            || [
                "who calls",
                "what calls",
                "calls to ",
                "call sites",
                "callsites",
                "which functions call",
                " invokes ",
                " called from",
                " is called",
                " usages of ",
            ]
            .iter()
            .any(|s| lowercase.contains(s));
        let intent = if ["test", "spec"].iter().any(|s| terms.contains(*s)) {
            Intent::Tests
        } else if asks_for_callers {
            Intent::Callers
        } else if ["documentation", "readme", "note", "plan", "roadmap"]
            .iter()
            .any(|s| terms.contains(*s))
        {
            Intent::Notes
        } else {
            Intent::General
        };
        Self {
            raw: raw.trim(),
            terms,
            intent,
        }
    }

    fn coverage(&self, field: &str) -> f64 {
        let terms = content_terms(field);
        self.terms.intersection(&terms).count() as f64 / self.terms.len().max(1) as f64
    }

    pub(crate) fn score(&self, hit: &Hit, relation: f64) -> f64 {
        // Reserve the largest single boost for the actual declaration of a bare
        // symbol. Continuations carry the same symbol and signature.
        let declares = (hit.start_line..=hit.end_line).contains(&hit.declaration_line);
        let exact = !hit.symbol.is_empty() && hit.symbol == self.raw && declares;
        let rank_decay = |rank: Option<usize>| rank.map_or(0.0, |r| 10.0 / (9.0 + r as f64));
        let path = Path::new(&hit.path)
            .strip_prefix(&hit.root)
            .unwrap_or(Path::new(&hit.path));
        let kind = match (self.intent, hit.kind.as_str()) {
            (Intent::Tests, "test") => 0.32,
            (Intent::Notes, "note") => 0.26,
            (Intent::General | Intent::Callers, "code") => 0.04,
            _ => 0.0,
        };
        let declaration = if declares { 0.025 } else { 0.0 };
        0.32 * rank_decay(hit.lexical_rank)
            + 0.42 * rank_decay(hit.semantic_rank)
            + 0.24 * self.coverage(&hit.symbol)
            + 0.12 * self.coverage(&hit.signature)
            + 0.09 * self.coverage(&path.to_string_lossy())
            + 0.15 * self.coverage(&hit.text)
            + declaration
            + kind
            + relation
            + if exact { 2.0 } else { 0.0 }
    }

    pub(crate) fn explicit_definitions(
        &self,
        db: &Connection,
        scope: Option<&str>,
    ) -> Result<Vec<(i64, String, String)>> {
        let mut stmt = db.prepare_cached("SELECT id,root,symbol FROM passages WHERE symbol=?1 AND (?2 IS NULL OR kind IN (SELECT value FROM json_each(?2))) AND declaration_line BETWEEN start_line AND end_line ORDER BY path,start_line LIMIT 16")?;
        let mut defs = Vec::new();
        let mut words = BTreeSet::new();
        let mut previous = "";
        for word in references(self.raw) {
            let named = matches!(
                previous,
                "call" | "calls" | "invoke" | "invokes" | "for" | "of"
            ) || word.contains('_')
                || word.chars().any(char::is_uppercase)
                || self.raw.contains(&format!("`{word}`"))
                || self.raw.contains(&format!("{word}("));
            previous = word;
            if word != self.raw
                && !(matches!(self.intent, Intent::Tests | Intent::Callers) && named)
            {
                continue;
            }
            if words.insert(word) {
                let rows = stmt.query_map(params![word, scope], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?;
                for row in rows {
                    defs.push(row?);
                }
            }
        }
        Ok(defs)
    }

    pub(crate) fn related(
        &self,
        db: &Connection,
        seeds: &[&Hit],
        explicit: &[(i64, String, String)],
        scope: Option<&str>,
    ) -> Result<HashMap<i64, f64>> {
        if !matches!(self.intent, Intent::Tests | Intent::Callers) {
            return Ok(HashMap::new());
        }
        let mut targets = Vec::new();
        if explicit.is_empty() {
            let mut unique = HashSet::new();
            for h in seeds
                .iter()
                .filter(|h| h.kind == "code" && !h.symbol.is_empty())
            {
                if unique.insert((&h.root, &h.symbol)) {
                    targets.push((h.root.as_str(), h.symbol.as_str()));
                    if targets.len() == 3 {
                        break;
                    }
                }
            }
        } else {
            targets.extend(
                explicit
                    .iter()
                    .map(|(_, root, symbol)| (root.as_str(), symbol.as_str())),
            );
        }
        // This is a syntactic name edge within a project, not type resolution.
        // Ignore ambiguous definitions rather than linking unrelated call sites.
        let mut unique = db.prepare_cached("SELECT count(*) FROM (SELECT 1 FROM passages WHERE root=?1 AND symbol=?2 AND declaration_line BETWEEN start_line AND end_line LIMIT 2)")?;
        let mut callers = db.prepare_cached("SELECT p.id FROM passage_calls c JOIN passages p ON p.id=c.passage_id WHERE c.root=?1 AND c.name=?2 AND (?3=0 OR p.kind='test') AND (?4 IS NULL OR p.kind IN (SELECT value FROM json_each(?4))) ORDER BY p.path,p.start_line,p.id LIMIT 24")?;
        let mut result = HashMap::new();
        for (i, (root, symbol)) in targets.into_iter().enumerate() {
            if unique.query_row(params![root, symbol], |r| r.get::<_, usize>(0))? != 1 {
                continue;
            }
            let boost = if explicit.is_empty() {
                0.21 / (i + 1) as f64
            } else {
                1.0
            };
            for id in callers.query_map(
                params![root, symbol, self.intent == Intent::Tests, scope],
                |r| r.get::<_, i64>(0),
            )? {
                result.entry(id?).or_insert(boost);
            }
        }
        Ok(result)
    }
}
