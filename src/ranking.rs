use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::catalog::Photo;

#[derive(Default, Deserialize, Serialize)]
pub struct Ranking {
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

impl PhotoKey {
    fn id<'a>(&self, photos: &HashMap<&str, &'a Photo>) -> Option<&'a str> {
        let photo = photos.get(self.path.as_str())?;
        (photo.content_blake3 == self.content_blake3).then_some(photo.id.as_str())
    }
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
    pub fn view(&self, photos: &[&Photo]) -> RankingView {
        self.replay(photos).0
    }

    pub fn apply(&mut self, photos: &[&Photo], action: RankAction) -> Option<RankingView> {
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
        let by_path: HashMap<_, _> = photos
            .iter()
            .map(|&photo| (photo.path.as_str(), photo))
            .collect();
        let mut preferences = HashMap::new();
        let mut last_active_vote = None;
        for (index, vote) in self.votes.iter().enumerate() {
            if let Some((winner, loser)) = vote.winner.id(&by_path).zip(vote.loser.id(&by_path)) {
                preferences.insert((winner, loser), true);
                preferences.insert((loser, winner), false);
                last_active_vote = Some(index);
            }
        }
        let (order, pair) =
            bisect_order(photos.iter().map(|photo| photo.id.as_str()), &preferences);
        (
            RankingView {
                revision: self.revision,
                order: order.into_iter().map(str::to_owned).collect(),
                total: photos.len(),
                pair,
                can_undo: last_active_vote.is_some(),
            },
            last_active_vote,
        )
    }
}

fn bisect_order<'a>(
    ids: impl Iterator<Item = &'a str>,
    preferences: &HashMap<(&str, &str), bool>,
) -> (Vec<&'a str>, Option<Match>) {
    let mut order: Vec<&str> = Vec::new();
    for challenger in ids {
        // The first unknown comparison pauses the insertion. Replaying recorded votes
        // reconstructs the same interval after loading or skipping retired photos.
        let mut low = 0;
        let mut high = order.len();
        while low < high {
            let middle = low + (high - low) / 2;
            let incumbent = order[middle];
            match preferences.get(&(challenger, incumbent)) {
                Some(true) => high = middle,
                Some(false) => low = middle + 1,
                None => {
                    return (
                        order,
                        Some(Match {
                            left: incumbent.to_owned(),
                            right: challenger.to_owned(),
                        }),
                    );
                }
            }
        }
        order.insert(low, challenger);
    }
    (order, None)
}
