//! Use the indexed command spelling to locate a declaration, then use the
//! remaining question words to choose a passage and its direct supporting calls.
use super::{
    HybridPassage, Intent, PassageScope, SourceQuery, content_terms, diagnostic, sort_hybrid,
};
use laravel::Result;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, serde::Serialize)]
pub struct Promotion {
    pub command: String,
    pub symbol: String,
    pub symptoms: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub called_from: Option<String>,
}

pub(super) struct Command<'a> {
    executable: &'a str,
    symbol: &'a str,
    symptoms: HashSet<String>,
}

fn command_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-')
}

impl<'a> Command<'a> {
    pub(super) fn parse(source: &SourceQuery<'a>) -> Option<Self> {
        if source.intent != Intent::General
            || !(source.terms.contains("why") || diagnostic::is_diagnostic(source))
            || ["usage", "example", "doc", "docs", "help", "tutorial"]
                .iter()
                .any(|s| source.terms.contains(*s))
        {
            return None;
        }
        let raw = source.raw;
        let lower = raw.to_ascii_lowercase();
        if ["how do i", "how to ", "how can i", "how should i"]
            .iter()
            .any(|s| lower.contains(s))
        {
            return None;
        }
        let quoted = raw.split('`').skip(1).step_by(2).find_map(|span| {
            let mut words = span.split_whitespace();
            let pair = (words.next()?, words.next()?);
            words.next().is_none().then_some(pair)
        });
        let (executable, symbol) = quoted.or_else(|| {
            let prefix = ["why does ", "why did ", "why is ", "why would "]
                .into_iter()
                .find(|prefix| lower.starts_with(prefix))?;
            let mut words = raw[prefix.len()..].split_whitespace();
            Some((
                words.next()?,
                words.next()?.trim_end_matches(['?', '.', ',']),
            ))
        })?;
        if ![executable, symbol]
            .iter()
            .all(|s| !s.is_empty() && s.chars().all(command_word))
        {
            return None;
        }
        let spelling = content_terms(&format!("{executable} {symbol}"));
        let symptoms = source
            .terms
            .difference(&spelling)
            .filter(|s| !matches!(s.as_str(), "why" | "would"))
            .cloned()
            .collect::<HashSet<_>>();
        (!symptoms.is_empty()).then_some(Self {
            executable,
            symbol,
            symptoms,
        })
    }

    fn witnessed(&self, text: &str) -> bool {
        // Require adjacent words with whitespace between them. A path or an
        // identifier containing the same two components is insufficient.
        text.match_indices(self.executable).any(|(i, exe)| {
            let rest = &text[i + exe.len()..];
            let next = rest.trim_start_matches([' ', '\t']);
            !text[..i].ends_with(command_word)
                && next.len() < rest.len()
                && next
                    .strip_prefix(self.symbol)
                    .is_some_and(|tail| !tail.starts_with(command_word))
        })
    }

    pub(super) async fn promote(
        &self,
        scope: PassageScope<'_>,
        scored: &mut Vec<(f64, HybridPassage)>,
        lexical: f64,
        semantic: f64,
    ) -> Result<HashMap<i64, Promotion>> {
        let mut promotions = HashMap::new();
        let roots: BTreeSet<_> = scored
            .iter()
            .map(|(_, p)| p)
            .filter(|p| p.source_candidate && self.witnessed(&p.text))
            .map(|p| &p.root)
            .collect();
        if roots.is_empty() {
            return Ok(promotions);
        }

        let fields =
            "p.id,p.root,p.path,p.symbol,p.kind,p.start_line,p.end_line,p.declaration_line,
            p.signature,p.text,NULL::bigint AS lexical_rank,NULL::bigint AS semantic_rank,
            0::double precision AS relation,false AS heading_match,true AS source_candidate";
        let implementations = scope.query(format!("SELECT {fields} FROM eligible p
            WHERE root IN (SELECT jsonb_array_elements_text($4::jsonb)) AND symbol=$5 AND kind='code'
            AND declaration_line>0 ORDER BY path,start_line,id LIMIT 64"))?
            .bind(serde_json::to_string(&roots)?).bind(self.symbol).select_as().await?;
        let ranks: HashMap<_, _> = scored
            .iter()
            .map(|(_, p)| (p.id, (p.lexical_rank, p.semantic_rank)))
            .collect();
        let order = |passages: Vec<HybridPassage>| {
            let mut matches = Vec::new();
            for mut p in passages {
                let terms = content_terms(&p.text);
                let overlap = self.symptoms.intersection(&terms).count();
                if overlap == 0 {
                    continue;
                }
                (p.lexical_rank, p.semantic_rank) = ranks.get(&p.id).copied().unwrap_or_default();
                let reciprocal = |rank: Option<i64>| rank.map_or(0.0, |r| 60.0 / (60.0 + r as f64));
                // Coverage is a fraction like the two rank signals. Incidental
                // extra words in CLI help should not swamp both retrieval legs.
                let coverage = overlap as f64 / self.symptoms.len() as f64;
                // A rejecting guard is stronger evidence than matching words
                // in usage text or a continuation that only handles results.
                let guard = p.text.lines().any(|line| {
                    let line = line.trim_start();
                    line.starts_with("crate::require!(") || line.starts_with("ensure!(")
                });
                let score = (lexical + semantic) * (0.5 * coverage + if guard { 1.0 } else { 0.0 })
                    + lexical * reciprocal(p.lexical_rank)
                    + semantic * reciprocal(p.semantic_rank);
                matches.push((score, p));
            }
            sort_hybrid(&mut matches);
            matches
        };
        let Some(primary) = order(implementations).into_iter().next() else {
            return Ok(promotions);
        };
        let p = &primary.1;
        let model = if scope.table == "base_passages" {
            crate::MODEL
        } else {
            crate::CODE_MODEL
        };
        // Resolve call names across the root before restricting to this file.
        // Multiple chunks of one declaration count as a single target.
        let helpers = scope.query(format!(", called AS (
                SELECT name FROM passage_calls WHERE model=$4 AND root=$5 AND passage_id=$6 AND name<>$7
                ORDER BY name LIMIT 64
            ), local AS (
                SELECT d.symbol FROM called c JOIN eligible d ON d.symbol=c.name
                WHERE d.root=$5 AND d.kind='code' AND d.declaration_line>0
                GROUP BY d.symbol HAVING count(DISTINCT (d.path,d.declaration_line))=1 AND min(d.path)=$8
            )
            SELECT {fields} FROM eligible p JOIN local ON local.symbol=p.symbol
            WHERE p.root=$5 AND p.path=$8 AND p.kind='code' AND p.declaration_line>0
            ORDER BY p.start_line,p.id LIMIT 64"))?
            .bind(model).bind(&p.root).bind(p.id).bind(&p.symbol).bind(&p.path).select_as().await?;
        let caller = crate::evidence::handle(
            p.id,
            &p.path,
            p.start_line as usize,
            p.end_line as usize,
            &p.text,
        );
        let support = order(helpers);
        // An explicitly named failing command has a witnessed implementation.
        // Keep its implementation and two supporting excerpts together so a
        // wrapper cannot push the rejecting guard below the first three hits.
        let selected = std::iter::once((0, primary, None)).chain(
            support
                .into_iter()
                .take(2)
                .enumerate()
                .map(|(i, row)| (1 + i, row, Some(caller.clone()))),
        );
        for (slot, (score, passage), called_from) in selected {
            let old = scored.iter().position(|(_, p)| p.id == passage.id);
            if old.is_some_and(|i| i <= slot) {
                continue;
            }
            if let Some(i) = old {
                scored.remove(i);
            }
            let mut symptoms: Vec<_> = self
                .symptoms
                .intersection(&content_terms(&passage.text))
                .cloned()
                .collect();
            symptoms.sort();
            promotions.insert(
                passage.id,
                Promotion {
                    command: format!("{} {}", self.executable, self.symbol),
                    symbol: passage.symbol.clone(),
                    symptoms,
                    called_from,
                },
            );
            scored.insert(slot.min(scored.len()), (score, passage));
        }
        Ok(promotions)
    }
}
