//! Token ID compatibility with sugarme/tokenizer v0.3.0 and Go sem v1.4.0.
//! Keep these rules local to the framed potion-base-32M entry point.
mod go_sort;

use super::FastWordPiece;
use std::borrow::Cow;
use unicode_categories::UnicodeCategories;

const SPECIAL: [&str; 5] = ["[PAD]", "[UNK]", "[CLS]", "[SEP]", "[MASK]"];

#[derive(Clone, Copy)]
struct Hit {
    start: usize,
    id: u8,
}

fn sanitized_out(c: char) -> bool {
    (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
        || matches!(c, '\u{fffd}' | '\u{feff}' | '\u{fdd0}'..='\u{fdef}')
        || c as u32 & 0xffff >= 0xfffe
}

// Look only far enough to recognize one of the five literal spellings. Removed
// control characters may occur inside a literal. Ordinary brackets in code
// can then take the same bounded path as prose.
fn starts_literal(text: &str) -> bool {
    let mut spelling = [0u8; 6];
    for (i, ch) in text
        .chars()
        .filter(|&c| !sanitized_out(c))
        .take(6)
        .enumerate()
    {
        if !ch.is_ascii() {
            return false;
        }
        spelling[i] = ch as u8;
        if ch == ']' {
            return SPECIAL.iter().any(|s| s.as_bytes() == &spelling[..=i]);
        }
    }
    false
}

// Go's pre-tokenizer uses regexp \s and its BERT normalizer pads CJK characters.
fn isolated(c: char) -> bool {
    c.is_ascii_punctuation()
        || (!c.is_ascii()
            && (c.is_punctuation()
                || matches!(c as u32,
        0x4e00..=0x9fff | 0x3400..=0x4dbf | 0xf900..=0xfaff |
        0x20000..=0x2a6df | 0x2a700..=0x2b73f | 0x2b740..=0x2b81f |
        0x2b820..=0x2ceaf | 0x2f800..=0x2fa1f)))
}

// The compatibility tokenizer orders literal hits across the complete input.
pub(crate) fn contains_literal(text: &str) -> bool {
    text.match_indices('[')
        .any(|(at, _)| starts_literal(&text[at..]))
}

impl FastWordPiece {
    pub(crate) fn sem_ids(&self, text: &str, start: u32, end: u32, limit: usize) -> Vec<u32> {
        let mut ids = Vec::with_capacity(32.min(limit));
        if limit == 0 {
            return ids;
        }
        ids.push(start);
        if let Some(tail) = self.sem_span(text, &mut ids, limit, true) {
            self.sem_added(tail, &mut ids, limit);
        }
        if ids.len() < limit {
            ids.push(end);
        }
        ids.truncate(limit);
        ids
    }

    // Detect the first possible literal while consuming words. Plain documents
    // never need to inspect the suffix once the framed ID budget is exhausted.
    fn sem_span<'a>(
        &self,
        text: &'a str,
        ids: &mut Vec<u32>,
        limit: usize,
        detect_added: bool,
    ) -> Option<&'a str> {
        let mut word = String::new();
        for (at, c) in text.char_indices() {
            if ids.len() >= limit {
                return None;
            }
            if c == ' ' || matches!(c, '\t' | '\r' | '\n') || isolated(c) {
                if !word.is_empty() {
                    self.word_to_ids(&word, ids);
                    word.clear();
                    if ids.len() >= limit {
                        return None;
                    }
                }
                if c == '[' && detect_added && starts_literal(&text[at..]) {
                    return Some(&text[at..]);
                }
                if !c.is_ascii_whitespace() {
                    self.word_to_ids(&text[at..at + c.len_utf8()], ids);
                }
            } else if !sanitized_out(c) && (c.is_ascii() || !c.is_other_format()) {
                // Only the first max+1 scalars can affect WordPiece's overlong
                // word decision. Four bytes per scalar bounds this scratch space.
                if word.len() <= self.max_input_chars_per_word.saturating_mul(4) {
                    word.push(if c.is_ascii() {
                        c.to_ascii_lowercase()
                    } else {
                        // Go uses Unicode simple lowercase (not full case expansion).
                        c.to_lowercase().next().unwrap_or(c)
                    });
                }
            }
        }
        if ids.len() < limit && !word.is_empty() {
            self.word_to_ids(&word, ids);
        }
        None
    }

    fn sem_added(&self, tail: &str, ids: &mut Vec<u32>, limit: usize) {
        // Go sanitizes before looking for literal tokens. Its unstable sort by
        // vocabulary ID can let a late literal suppress an earlier one.
        let text = if tail.chars().any(sanitized_out) {
            Cow::Owned(
                tail.chars()
                    .filter(|&c| !sanitized_out(c))
                    .collect::<String>(),
            )
        } else {
            Cow::Borrowed(tail)
        };
        let mut hits: Vec<_> = text
            .match_indices('[')
            .filter_map(|(start, _)| {
                let id = SPECIAL
                    .iter()
                    .position(|token| text[start..].starts_with(token))?;
                Some(Hit {
                    start,
                    id: id as u8,
                })
            })
            .collect();
        go_sort::by_id(&mut hits);
        let mut from = 0;
        for Hit { start, id } in hits {
            if start < from {
                continue;
            }
            self.sem_span(&text[from..start], ids, limit, false);
            if ids.len() >= limit {
                return;
            }
            ids.push(u32::from(id));
            from = start + SPECIAL[usize::from(id)].len();
            if ids.len() == limit {
                return;
            }
        }
        self.sem_span(&text[from..], ids, limit, false);
    }
}
