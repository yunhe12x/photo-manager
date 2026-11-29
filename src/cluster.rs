use std::collections::{HashMap, HashSet};

use crate::catalog::{GroupMember, SceneGroup};
use crate::photo::IndexedPhoto;

pub const ALGORITHM: &str = "relative-scene-v1";
const CANDIDATES_PER_BUCKET: usize = 64;
const RECENT_ANCHORS: usize = 96;

pub fn group(photos: &[IndexedPhoto], threshold: f32, window_seconds: u32) -> Vec<SceneGroup> {
    let mut order: Vec<_> = (0..photos.len()).collect();
    order.sort_by_key(|&index| {
        let photo = &photos[index];
        (
            photo.descriptor.order_time_ms.unwrap_or(i64::MAX),
            photo.photo.path.as_str(),
        )
    });

    let window_ms = i64::from(window_seconds) * 1000;
    let mut groups: Vec<SceneGroup> = Vec::new();
    let mut anchors: Vec<usize> = Vec::new();
    let mut recommendations = Vec::new();
    let mut exact = HashMap::<&str, usize>::new();
    let mut timeline: Vec<(i64, usize)> = Vec::new();
    let mut buckets = HashMap::<u16, Vec<usize>>::new();
    let mut candidates = HashSet::new();

    for index in order {
        let photo = &photos[index];
        let keys = hash_keys(photo);
        let time = photo.descriptor.order_time_ms;
        let matching = if let Some(&group) = exact.get(photo.photo.content_blake3.as_str()) {
            Some((group, similarity(photo, &photos[anchors[group]])))
        } else {
            candidates.clear();
            for key in keys {
                if let Some(groups) = buckets.get(&key) {
                    candidates.extend(groups.iter().rev().take(CANDIDATES_PER_BUCKET).copied());
                }
            }
            if let Some(time) = time {
                let start = timeline.partition_point(|&(anchor_time, _)| {
                    anchor_time < time.saturating_sub(window_ms)
                });
                candidates.extend(
                    timeline[start..]
                        .iter()
                        .rev()
                        .take(RECENT_ANCHORS)
                        .map(|&(_, group)| group),
                );
            }
            candidates
                .iter()
                .filter_map(|&group| {
                    let anchor = &photos[anchors[group]];
                    let required =
                        required_score(threshold, time, anchor.descriptor.order_time_ms, window_ms);
                    let score = similarity(photo, anchor);
                    (score >= required).then_some((group, score))
                })
                .max_by(|(left_group, left_score), (right_group, right_score)| {
                    left_score
                        .total_cmp(right_score)
                        .then_with(|| right_group.cmp(left_group))
                })
        };
        let group_index = if let Some((group_index, score)) = matching {
            let group = &mut groups[group_index];
            group.members.push(GroupMember {
                photo_id: photo.photo.id.clone(),
                similarity_to_reference: (score * 10_000.0).round() / 10_000.0,
            });
            let quality = quality_rank(photo);
            if quality > recommendations[group_index] {
                group.recommended_id.clone_from(&photo.photo.id);
                recommendations[group_index] = quality;
            }
            group_index
        } else {
            let group_index = groups.len();
            for key in keys {
                buckets.entry(key).or_default().push(group_index);
            }
            if let Some(time) = time {
                timeline.push((time, group_index));
            }
            anchors.push(index);
            recommendations.push(quality_rank(photo));
            groups.push(SceneGroup {
                id: photo.photo.id.clone(),
                reference_id: photo.photo.id.clone(),
                recommended_id: photo.photo.id.clone(),
                members: vec![GroupMember {
                    photo_id: photo.photo.id.clone(),
                    similarity_to_reference: 1.0,
                }],
            });
            group_index
        };
        exact.insert(&photo.photo.content_blake3, group_index);
    }
    groups
}

fn hash_keys(photo: &IndexedPhoto) -> [u16; 16] {
    std::array::from_fn(|index| {
        let hash = if index < 8 {
            photo.descriptor.phash
        } else {
            photo.descriptor.dhash
        };
        let byte = (hash >> ((index % 8) * 8)) as u8;
        ((index as u16) << 8) | u16::from(byte)
    })
}

fn required_score(
    threshold: f32,
    photo: Option<i64>,
    reference: Option<i64>,
    window_ms: i64,
) -> f32 {
    if let Some((photo, reference)) = photo.zip(reference) {
        let gap = photo.abs_diff(reference) as f32;
        if window_ms > 0 && gap <= window_ms as f32 {
            return threshold - 0.05 * (1.0 - gap / window_ms as f32);
        }
        return (threshold + 0.045).min(1.0);
    }
    (threshold + 0.02).min(1.0)
}

fn similarity(photo: &IndexedPhoto, reference: &IndexedPhoto) -> f32 {
    if photo.photo.content_blake3 == reference.photo.content_blake3 {
        return 1.0;
    }
    let a_ratio = photo.photo.width as f32 / photo.photo.height as f32;
    let b_ratio = reference.photo.width as f32 / reference.photo.height as f32;
    let aspect = a_ratio.min(b_ratio) / a_ratio.max(b_ratio);
    if aspect < 0.72 {
        return 0.0;
    }

    let a = &photo.descriptor;
    let b = &reference.descriptor;
    let perceptual = 1.0 - (a.phash ^ b.phash).count_ones() as f32 / 64.0;
    let gradient = 1.0 - (a.dhash ^ b.dhash).count_ones() as f32 / 64.0;
    let color = dot(&a.color, &b.color).clamp(0.0, 1.0);
    let layout = layout_similarity(&a.layout, &b.layout);
    let visual = 0.34 * perceptual + 0.16 * gradient + 0.33 * layout + 0.17 * color;
    if visual < 0.57 || color < 0.42 {
        return visual.min(0.56);
    }
    let score = a
        .embedding
        .as_ref()
        .zip(b.embedding.as_ref())
        .map_or(visual, |(a, b)| {
            let embedding = dot(a, b).clamp(0.0, 1.0);
            0.69 * visual + 0.31 * embedding
        });
    (score * (0.94 + 0.06 * aspect)).clamp(0.0, 1.0)
}

fn layout_similarity(a: &[f32], b: &[f32]) -> f32 {
    let mean_a = a.iter().sum::<f32>() / a.len() as f32;
    let mean_b = b.iter().sum::<f32>() / b.len() as f32;
    let mut covariance = 0.0;
    let mut energy_a = 0.0;
    let mut energy_b = 0.0;
    let mut distance = 0.0;
    for (&a, &b) in a.iter().zip(b) {
        let centered_a = a - mean_a;
        let centered_b = b - mean_b;
        covariance += centered_a * centered_b;
        energy_a += centered_a * centered_a;
        energy_b += centered_b * centered_b;
        distance += (a - b).abs();
    }
    let absolute = (1.0 - distance / a.len() as f32 * 2.0).clamp(0.0, 1.0);
    let standard_deviation = (energy_a.min(energy_b) / a.len() as f32).sqrt();
    let contrast = (standard_deviation / 0.08).clamp(0.0, 1.0);
    let correlation = if contrast > 0.0 {
        (covariance / (energy_a * energy_b).sqrt()).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let structural = (correlation + 1.0) * 0.5;
    let weight = 0.8 * contrast;
    structural * weight + absolute * (1.0 - weight)
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

fn quality_rank(photo: &IndexedPhoto) -> f32 {
    photo.photo.sharpness * (1.0 - 0.65 * photo.photo.clipped_fraction)
}
