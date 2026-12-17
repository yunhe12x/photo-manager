use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::catalog::Photo;

#[derive(Default, Deserialize, Serialize)]
pub struct Ranking {
    #[serde(default)]
    by_content: bool,
    revision: u64,
    votes: Vec<Vote>,
}

#[derive(Deserialize, Serialize)]
struct Vote {
    winner: PhotoKey,
    loser: PhotoKey,
}

#[derive(Deserialize, Serialize)]
struct PhotoKey {
    path: String,
    content_blake3: String,
}

impl From<&Photo> for PhotoKey {
    fn from(photo: &Photo) -> Self {
        Self {
            path: photo.path.clone(),
            content_blake3: photo.content_blake3.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct Match {
    pub left: String,
    pub right: String,
}

#[derive(Serialize)]
pub struct RankingView {
    pub revision: u64,
    pub order: Vec<String>,
    pub total: usize,
    pub pair: Option<Match>,
    pub can_undo: bool,
    pub comparisons: usize,
    pub worst_case: usize,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RankAction {
    Compare {
        revision: u64,
        left: String,
        right: String,
        winner: String,
    },
    Undo {
        revision: u64,
    },
}

impl Ranking {
    pub fn follow_moves(&mut self, moves: &HashMap<&str, &Photo>) {
        for vote in &mut self.votes {
            for key in [&mut vote.winner, &mut vote.loser] {
                if let Some(p) = moves.get(key.path.as_str())
                    && p.content_blake3 == key.content_blake3
                {
                    key.path.clone_from(&p.path);
                }
            }
        }
    }

    pub fn view(&self, photos: &[&Photo]) -> RankingView {
        self.replay(photos).0
    }

    pub fn apply(
        &mut self,
        photos: &[&Photo],
        action: RankAction,
        by_content: bool,
    ) -> Option<RankingView> {
        self.by_content = by_content;
        let (state, last_active_vote) = self.replay(photos);
        let next_revision = self.revision.checked_add(1)?;
        match action {
            RankAction::Compare {
                revision,
                left,
                right,
                winner,
            } => {
                let pair = state.pair?;
                if revision != state.revision || left != pair.left || right != pair.right {
                    return None;
                }
                let (winner, loser) = if winner == left {
                    (left, right)
                } else if winner == right {
                    (right, left)
                } else {
                    return None;
                };
                let find = |id: &str| photos.iter().copied().find(|photo| photo.id == id);
                self.votes.push(Vote {
                    winner: find(&winner)?.into(),
                    loser: find(&loser)?.into(),
                });
            }
            RankAction::Undo { revision } => {
                if revision != state.revision {
                    return None;
                }
                self.votes.remove(last_active_vote?);
            }
        }
        self.revision = next_revision;
        Some(self.view(photos))
    }

    fn replay(&self, photos: &[&Photo]) -> (RankingView, Option<usize>) {
        // Keep rejected intermediates in the graph. A > B > C still proves A > C
        // when B is hidden. A replaced file gets a different graph node.
        let mut nodes = HashMap::new();
        let mut edges: Vec<Vec<usize>> = Vec::new();
        let mut node = |path, digest| {
            let path = if self.by_content { "" } else { path };
            *nodes.entry((path, digest)).or_insert_with(|| {
                edges.push(Vec::new());
                edges.len() - 1
            })
        };
        let active: Vec<_> = photos
            .iter()
            .map(|p| node(p.path.as_str(), p.content_blake3.as_str()))
            .collect();
        let links: Vec<_> = self
            .votes
            .iter()
            .map(|vote| {
                (
                    node(&vote.winner.path, &vote.winner.content_blake3),
                    node(&vote.loser.path, &vote.loser.content_blake3),
                )
            })
            .collect();
        let mut last_active_vote = None;
        for (index, (winner, loser)) in links.into_iter().enumerate() {
            // Old sessions might contain contradictions after a change of scope.
            if !reachable(&edges, loser, winner) {
                edges[winner].push(loser);
            }
            // All active nodes were interned before the historical votes.
            if winner < active.len() && loser < active.len() {
                last_active_vote = Some(index);
            }
        }

        let mut comparisons = 0;
        let order = merge_insert(&(0..photos.len()).collect::<Vec<_>>(), &mut |a, b| {
            if reachable(&edges, active[a], active[b]) {
                comparisons += 1;
                Ok(true)
            } else if reachable(&edges, active[b], active[a]) {
                comparisons += 1;
                Ok(false)
            } else {
                Err(Match {
                    left: photos[a].id.clone(),
                    right: photos[b].id.clone(),
                })
            }
        });
        let (order, pair) = match order {
            Ok(ids) => (
                ids.into_iter().map(|i| photos[i].id.clone()).collect(),
                None,
            ),
            Err(pair) => (vec![], Some(pair)),
        };
        (
            RankingView {
                revision: self.revision,
                order,
                total: photos.len(),
                pair,
                can_undo: last_active_vote.is_some(),
                comparisons,
                worst_case: bound(photos.len()),
            },
            last_active_vote,
        )
    }
}

fn reachable(edges: &[Vec<usize>], start: usize, goal: usize) -> bool {
    if edges[start].contains(&goal) || start == goal {
        return true;
    }
    if edges[start].is_empty() {
        return false;
    }
    let mut stack = vec![start];
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        for &next in &edges[id] {
            if next == goal {
                return true;
            }
            stack.push(next);
        }
    }
    false
}

// Sum ceil(log2(3k/4)), without floating point rounding.
fn bound(n: usize) -> usize {
    (1..=n).map(|k| (3 * k - 1).ilog2() as usize - 1).sum()
}

// Ford–Johnson. Recursively order the worse half, keeping the better
// partner of each element as a pending insertion with a known upper bound.
fn merge_insert<E>(
    ids: &[usize],
    better: &mut impl FnMut(usize, usize) -> Result<bool, E>,
) -> Result<Vec<usize>, E> {
    if ids.len() < 2 {
        return Ok(ids.to_vec());
    }
    let mut partners = HashMap::new();
    let mut worse = Vec::new();
    let (pairs, odd) = ids.as_chunks::<2>();
    for &[a, b] in pairs {
        let (best, other) = if better(a, b)? { (a, b) } else { (b, a) };
        partners.insert(other, best);
        worse.push(other);
    }
    let anchors = merge_insert(&worse, better)?;
    let mut chain = anchors.clone();
    chain.insert(0, partners[&anchors[0]]);
    let pending = ids.len().div_ceil(2);
    // Jacobsthal block ends 1,3,5,11,21... Descending within each block
    // keeps the search prefix at most 2^k - 1 even for odd group sizes.
    let (mut done, mut end) = (1, 3);
    while done < pending {
        for pos in (done..end.min(pending)).rev() {
            let (item, mut high) = if let Some(anchor) = anchors.get(pos) {
                (
                    partners[anchor],
                    chain.iter().position(|v| v == anchor).unwrap(),
                )
            } else {
                (odd[0], chain.len())
            };
            let mut low = 0;
            while low < high {
                let mid = low + (high - low) / 2;
                if better(chain[mid], item)? {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            chain.insert(low, item);
        }
        (done, end) = (end, end + 2 * done);
    }
    Ok(chain)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn permute(order: &mut [usize], offset: usize, max: &mut usize) {
        if offset < order.len() {
            for j in offset..order.len() {
                order.swap(offset, j);
                permute(order, offset + 1, max);
                order.swap(offset, j);
            }
            return;
        }
        let mut count = 0;
        let sorted = merge_insert(order, &mut |a, b| {
            count += 1;
            Ok::<_, ()>(a < b)
        })
        .unwrap();
        assert!(sorted.iter().copied().eq(0..order.len()));
        *max = (*max).max(count);
    }

    #[test]
    fn exhaustive_small_scenes() {
        for (n, expected) in [0, 0, 1, 3, 5, 7, 10, 13, 16].into_iter().enumerate() {
            let mut max = 0;
            permute(&mut (0..n).collect::<Vec<_>>(), 0, &mut max);
            assert_eq!(max, expected);
            assert_eq!(bound(n), expected);
        }
    }
}
