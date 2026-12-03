//! Deterministic leader clustering over a single committed root and model.
use crate::{PassageKind, evidence};
use laravel::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fmt,
    io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write},
    path::Path,
};

#[derive(Deserialize, Serialize)]
struct Citation {
    handle: String,
    path: String,
    start_line: usize,
    end_line: usize,
    kind: String,
    source_sha256: String,
    start_byte: Option<i64>,
    end_byte: Option<i64>,
}

impl fmt::Display for Citation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}-{}  {}",
            self.path, self.start_line, self.end_line, self.handle
        )
    }
}

#[derive(Serialize)]
struct Representative {
    handle: String,
    text: String,
}

#[derive(Serialize)]
struct Group {
    representative: Representative,
    members: Vec<Citation>,
}

struct Candidate {
    direction: Vec<f64>,
    remaining_energy: Vec<f64>,
    ordinal: usize,
    group: Group,
}

#[derive(Deserialize, Serialize)]
struct IndexedPassage {
    citation: Citation,
    text: String,
    vector: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Clusters {
    root: String,
    model: String,
    snapshot: crate::registered_root::Snapshot,
    threshold: f64,
    groups: Vec<Group>,
    unassigned: Vec<Citation>,
}

impl fmt::Display for Clusters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} groups, {} unassigned",
            self.groups.len(),
            self.unassigned.len()
        )?;
        for (i, group) in self.groups.iter().enumerate() {
            writeln!(f, "\nGroup {} ({} passages)", i + 1, group.members.len())?;
            writeln!(f, "{}", group.representative.text.trim_end())?;
            for member in &group.members {
                writeln!(f, "  {member}")?;
            }
        }
        if !self.unassigned.is_empty() {
            writeln!(f, "\nUnassigned")?;
            for member in &self.unassigned {
                writeln!(f, "  {member}")?;
            }
        }
        Ok(())
    }
}

// Component ratios retain the direction and sign without normalization roundoff.
// PostgreSQL vectors store f32 components, represented exactly by these f64 values.
fn direction_key(vector: &[f64], scale: f64) -> Vec<u64> {
    vector
        .iter()
        .map(|x| {
            let ratio = x / scale;
            if ratio == 0.0 { 0 } else { ratio.to_bits() }
        })
        .collect()
}

const DOT_BLOCK: usize = 32;

fn remaining_energy(direction: &[f64]) -> Vec<f64> {
    let mut remaining: Vec<_> = direction
        .chunks(DOT_BLOCK)
        .map(|block| block.iter().map(|x| x * x).sum::<f64>())
        .collect();
    remaining.push(0.0);
    for i in (0..remaining.len() - 1).rev() {
        remaining[i] += remaining[i + 1];
    }
    remaining
}

fn closest(
    candidates: &[Candidate],
    direction: &[f64],
    remaining: &[f64],
    threshold: f64,
) -> Option<usize> {
    // Near one, comparing the squared distance avoids losing the small
    // difference from an exact match to rounding in the normalized dot product.
    if threshold >= 0.99 {
        let limit = 2.0 * (1.0 - threshold);
        let mut best = None;
        let mut best_distance = f64::INFINITY;
        'next: for (index, candidate) in candidates.iter().enumerate() {
            let mut distance = 0.0;
            for (a, b) in direction.iter().zip(&candidate.direction) {
                distance += (a - b) * (a - b);
                if distance > limit || distance >= best_distance {
                    continue 'next;
                }
            }
            best = Some(index);
            best_distance = distance;
        }
        return best;
    }
    let mut best = None;
    let mut best_score = f64::NEG_INFINITY;
    'candidate: for (index, candidate) in candidates.iter().enumerate() {
        let cutoff = threshold.max(best_score);
        let mut score = 0.0;
        for (block, (a, b)) in direction
            .chunks(DOT_BLOCK)
            .zip(candidate.direction.chunks(DOT_BLOCK))
            .enumerate()
        {
            score += a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
            let upper =
                score + (remaining[block + 1] * candidate.remaining_energy[block + 1]).sqrt();
            // A conservative margin applies only to pruning. Eligibility below
            // uses the requested threshold without extending it.
            if upper + 1e-12 < cutoff {
                continue 'candidate;
            }
        }
        if score >= threshold && score > best_score {
            best = Some(index);
            best_score = score;
        }
    }
    best
}

fn group_snapshot(
    reader: impl BufRead,
    threshold: f64,
) -> anyhow::Result<(Vec<Group>, Vec<Citation>)> {
    let mut candidates = Vec::<Candidate>::new();
    let mut exact = HashMap::<Vec<u64>, usize>::new();
    let mut unassigned = Vec::new();
    for (ordinal, line) in reader.lines().enumerate() {
        let IndexedPassage {
            citation,
            text,
            vector,
        } = serde_json::from_str(&line?)?;
        let vector: Vec<f32> = vector
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let mut direction: Vec<_> = vector.into_iter().map(f64::from).collect();
        let scale = direction.iter().map(|x| x.abs()).fold(0.0, f64::max);
        if scale == 0.0 {
            unassigned.push((ordinal, citation));
            continue;
        }
        anyhow::ensure!(
            direction.iter().all(|x| x.is_finite()),
            "indexed vector contains a nonfinite component"
        );
        let (best, remaining) = if threshold == 1.0 {
            let key = direction_key(&direction, scale);
            let index = *exact.entry(key).or_insert(candidates.len());
            let best = (index < candidates.len()).then_some(index);
            // Exact matching keeps the direction only in the lookup key.
            direction = Vec::new();
            (best, Vec::new())
        } else {
            let norm = direction.iter().map(|x| x * x).sum::<f64>().sqrt();
            for x in &mut direction {
                *x /= norm;
            }
            let remaining = remaining_energy(&direction);
            let best = closest(&candidates, &direction, &remaining, threshold);
            (best, remaining)
        };
        if let Some(index) = best {
            candidates[index].group.members.push(citation);
        } else {
            candidates.push(Candidate {
                direction,
                remaining_energy: remaining,
                ordinal,
                group: Group {
                    representative: Representative {
                        handle: citation.handle.clone(),
                        text,
                    },
                    members: vec![citation],
                },
            });
        }
    }
    let mut groups = Vec::new();
    for candidate in candidates {
        if candidate.group.members.len() == 1 {
            unassigned.push((
                candidate.ordinal,
                candidate.group.members.into_iter().next().unwrap(),
            ));
        } else {
            groups.push(candidate.group);
        }
    }
    unassigned.sort_by_key(|(ordinal, _)| *ordinal);
    Ok((
        groups,
        unassigned
            .into_iter()
            .map(|(_, citation)| citation)
            .collect(),
    ))
}

pub(crate) async fn cluster(
    model: &str,
    root: &Path,
    kinds: &[PassageKind],
    threshold: f64,
) -> Result<Clusters> {
    crate::require!(
        (0.0..=1.0).contains(&threshold),
        "threshold must be between 0 and 1"
    );
    let model_name = model.to_owned();
    let mut tx = evidence::snapshot().await?;
    let root = crate::registered_root::resolve(&mut tx, model, root).await?;
    let metadata = crate::registered_root::status_in(&mut tx, model, Path::new(&root)).await?;
    let filter = kinds
        .iter()
        .map(|kind| kind.name())
        .collect::<Vec<_>>()
        .join(",");
    let mut batches = evidence::RowBatches::open(
        &mut tx,
        model,
        "SELECT p.id,p.path,p.start_line,p.end_line,p.kind,p.text,p.embedding::text,f.source_sha256,p.start_byte,p.end_byte FROM {passages} p
         JOIN files f ON f.model=$3 AND f.path=p.path AND f.root=p.root
         WHERE p.root=$1 AND ($2='' OR p.kind=ANY(string_to_array($2,',')))
         ORDER BY p.path,p.start_line,p.end_line,p.id",
        &[root.as_str().into(), filter.as_str().into(), model.into()],
    )
    .await?;
    // Spool the committed rows so comparisons cannot prolong the database snapshot.
    // Only one fetched batch and the buffered file writes are resident here.
    let mut snapshot = BufWriter::new(tempfile::spooled_tempfile(4 * 1024 * 1024));
    loop {
        let rows = batches.next(&mut tx).await?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let path: String = row.try_get(1)?;
            let start_line = evidence::number(&row, 2)?;
            let end_line = evidence::number(&row, 3)?;
            let text: String = row.try_get(5)?;
            let citation = Citation {
                handle: evidence::handle(row.try_get(0)?, &path, start_line, end_line, &text),
                path,
                start_line,
                end_line,
                kind: row.try_get(4)?,
                source_sha256: row.try_get(7)?,
                start_byte: row.try_get(8)?,
                end_byte: row.try_get(9)?,
            };
            let vector = row.try_get(6)?;
            serde_json::to_writer(
                &mut snapshot,
                &IndexedPassage {
                    citation,
                    text,
                    vector,
                },
            )?;
            snapshot.write_all(b"\n")?;
        }
    }
    snapshot.flush()?;
    tx.commit().await?;
    let mut snapshot = snapshot.into_inner().map_err(|error| error.into_error())?;
    snapshot.seek(SeekFrom::Start(0))?;
    Ok(tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let (groups, unassigned) = group_snapshot(BufReader::new(snapshot), threshold)?;
        Ok(Clusters {
            root,
            model: model_name,
            snapshot: metadata,
            threshold,
            groups,
            unassigned,
        })
    })
    .await??)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn grouped(vectors: Vec<Vec<f32>>, threshold: f64) -> (Vec<Group>, Vec<Citation>) {
        let mut bytes = Vec::new();
        for (i, vector) in vectors.into_iter().enumerate() {
            let passage = IndexedPassage {
                citation: Citation {
                    handle: i.to_string(),
                    path: format!("{i}.txt"),
                    start_line: 1,
                    end_line: 1,
                    kind: "note".into(),
                    source_sha256: String::new(),
                    start_byte: None,
                    end_byte: None,
                },
                text: format!("passage {i}"),
                vector: Some(serde_json::to_string(&vector).unwrap()),
            };
            serde_json::to_writer(&mut bytes, &passage).unwrap();
            bytes.push(b'\n');
        }
        group_snapshot(Cursor::new(bytes), threshold).unwrap()
    }

    #[test]
    fn exact_threshold_preserves_positive_scaling_and_separates_nearby_or_opposite_directions() {
        let (groups, unassigned) = grouped(
            vec![
                vec![1.0, 0.0],
                vec![1.0, 0.000001],
                vec![2.0, -0.0],
                vec![-1.0, 0.0],
                vec![-2.0, 0.0],
                vec![3.0, 4.0],
                vec![6.0, 8.0],
            ],
            1.0,
        );
        let handles: Vec<Vec<_>> = groups
            .iter()
            .map(|group| {
                group
                    .members
                    .iter()
                    .map(|citation| citation.handle.as_str())
                    .collect()
            })
            .collect();
        assert_eq!(
            handles,
            vec![vec!["0", "2"], vec!["3", "4"], vec!["5", "6"]]
        );
        assert_eq!(unassigned.len(), 1);
        assert_eq!(unassigned[0].handle, "1");
    }

    #[test]
    fn lower_threshold_is_strict_and_selects_closest_then_earliest_representative() {
        let (groups, _) = grouped(vec![vec![1.0, 0.0], vec![1.0, 0.000001]], 0.99999999999975);
        assert!(groups.is_empty());
        let (identical, _) = grouped(vec![vec![1.0; 512], vec![1.0; 512]], 1.0_f64.next_down());
        assert_eq!(identical.len(), 1);
        let (groups, unassigned) = grouped(
            vec![
                vec![1.0, 0.0],
                vec![0.0, 1.0],
                vec![0.6, 0.8],
                vec![1.0, 1.0],
            ],
            0.7,
        );
        assert!(unassigned.is_empty());
        assert_eq!(
            groups[0]
                .members
                .iter()
                .map(|m| m.handle.as_str())
                .collect::<Vec<_>>(),
            vec!["0", "3"]
        );
        assert_eq!(
            groups[1]
                .members
                .iter()
                .map(|m| m.handle.as_str())
                .collect::<Vec<_>>(),
            vec!["1", "2"]
        );
    }

    #[test]
    fn zero_missing_and_singleton_citations_keep_source_order() {
        let (groups, unassigned) = grouped(
            vec![
                vec![0.0, 0.0],
                vec![1.0, 0.0],
                Vec::new(),
                vec![0.0, 1.0],
                vec![0.0, 2.0],
            ],
            0.75,
        );
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].members.len(), 2);
        assert_eq!(
            unassigned
                .iter()
                .map(|m| m.handle.as_str())
                .collect::<Vec<_>>(),
            vec!["0", "1", "2"]
        );
    }

    #[test]
    fn exact_threshold_handles_many_unique_directions_and_missing_vectors() {
        let mut vectors = vec![Vec::new(); 1000];
        vectors.extend((1..10001).map(|i| vec![1.0, i as f32]));
        vectors.push(vec![2.0, 20000.0]);
        let (groups, unassigned) = grouped(vectors, 1.0);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].members[0].handle, "10999");
        assert_eq!(groups[0].members[1].handle, "11000");
        assert_eq!(unassigned.len(), 10999);
    }

    #[test]
    fn pruning_preserves_the_winner_when_signal_is_in_later_blocks() {
        let mut a = vec![0.0; 128];
        let mut b = a.clone();
        let mut query = a.clone();
        a[0] = 1.0;
        b[127] = 1.0;
        query[0] = 0.6;
        query[127] = 0.8;
        let (groups, unassigned) = grouped(vec![a, b, query], 0.75);
        assert_eq!(unassigned.len(), 1);
        assert_eq!(unassigned[0].handle, "0");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].members[0].handle, "1");
        assert_eq!(groups[0].members[1].handle, "2");
    }
}
