//! Threshold-based cosine clustering (no HDBSCAN for the MVP).
//!
//! Greedy and incremental: each unassigned unit, oldest first, joins the
//! existing cluster whose centroid is most similar if that similarity reaches
//! the threshold, otherwise it starts a new cluster. Centroids are the mean of
//! L2-normalized member vectors, updated as units join.

use uuid::Uuid;

/// Cosine similarity; 0.0 for mismatched lengths or zero vectors.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na.sqrt() * nb.sqrt())
    }
}

pub fn normalized(v: &[f32]) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        v.to_vec()
    } else {
        v.iter().map(|x| x / norm).collect()
    }
}

/// Running sum of normalized member vectors. Its direction is the centroid
/// direction, which is all cosine needs.
struct Centroid {
    cluster_id: Uuid,
    sum: Vec<f32>,
}

impl Centroid {
    fn add(&mut self, v: &[f32]) {
        if self.sum.is_empty() {
            self.sum = normalized(v);
        } else if self.sum.len() == v.len() {
            for (s, x) in self.sum.iter_mut().zip(normalized(v)) {
                *s += x;
            }
        }
    }
}

/// Result of an assignment pass. Nothing is written until the caller commits it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Plan {
    /// `(evidence_id, cluster_id)`, in assignment order.
    pub assignments: Vec<(Uuid, Uuid)>,
    /// Clusters this pass creates.
    pub new_clusters: Vec<Uuid>,
    pub assigned_existing: usize,
}

/// `existing`: each current cluster with its members' vectors.
/// `unassigned`: `(evidence_id, vector)` in the order they should be placed.
pub fn assign(
    existing: Vec<(Uuid, Vec<Vec<f32>>)>,
    unassigned: &[(Uuid, Vec<f32>)],
    threshold: f32,
) -> Plan {
    let mut centroids: Vec<Centroid> = existing
        .into_iter()
        .map(|(cluster_id, members)| {
            let mut c = Centroid { cluster_id, sum: Vec::new() };
            for m in &members {
                c.add(m);
            }
            c
        })
        .collect();
    let existing_count = centroids.len();

    let mut plan = Plan::default();
    for (evidence_id, vector) in unassigned {
        let best = centroids
            .iter()
            .enumerate()
            .map(|(i, c)| (i, cosine(vector, &c.sum)))
            .filter(|(_, sim)| *sim >= threshold)
            // max_by keeps the last of equal elements; compare reversed index to keep the first.
            .max_by(|(ia, a), (ib, b)| a.total_cmp(b).then(ib.cmp(ia)));

        match best {
            Some((i, _)) => {
                centroids[i].add(vector);
                plan.assignments.push((*evidence_id, centroids[i].cluster_id));
                if i < existing_count {
                    plan.assigned_existing += 1;
                }
            }
            None => {
                let cluster_id = Uuid::new_v4();
                let mut c = Centroid { cluster_id, sum: Vec::new() };
                c.add(vector);
                centroids.push(c);
                plan.new_clusters.push(cluster_id);
                plan.assignments.push((*evidence_id, cluster_id));
            }
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> Uuid {
        Uuid::new_v4()
    }

    #[test]
    fn cosine_basics() {
        assert!((cosine(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert!((cosine(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-6);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 0.0]), 0.0);
    }

    #[test]
    fn similar_units_share_a_cluster_and_dissimilar_ones_do_not() {
        let (a, b, c) = (id(), id(), id());
        let plan = assign(
            Vec::new(),
            &[(a, vec![1.0, 0.05]), (b, vec![0.98, 0.1]), (c, vec![0.0, 1.0])],
            0.9,
        );
        assert_eq!(plan.new_clusters.len(), 2);
        assert_eq!(plan.assigned_existing, 0);
        let cluster_of = |e: Uuid| plan.assignments.iter().find(|(x, _)| *x == e).unwrap().1;
        assert_eq!(cluster_of(a), cluster_of(b));
        assert_ne!(cluster_of(a), cluster_of(c));
    }

    #[test]
    fn joins_existing_cluster_when_close_enough() {
        let existing = id();
        let unit = id();
        let plan = assign(vec![(existing, vec![vec![1.0, 0.0]])], &[(unit, vec![0.95, 0.05])], 0.9);
        assert_eq!(plan.assignments, vec![(unit, existing)]);
        assert!(plan.new_clusters.is_empty());
        assert_eq!(plan.assigned_existing, 1);
    }

    #[test]
    fn picks_the_most_similar_cluster() {
        let (near, far, unit) = (id(), id(), id());
        let plan = assign(
            vec![(far, vec![vec![0.8, 0.6]]), (near, vec![vec![1.0, 0.0]])],
            &[(unit, vec![0.99, 0.01])],
            0.5,
        );
        assert_eq!(plan.assignments, vec![(unit, near)]);
    }

    #[test]
    fn below_threshold_starts_a_new_cluster() {
        let (existing, unit) = (id(), id());
        let plan = assign(vec![(existing, vec![vec![1.0, 0.0]])], &[(unit, vec![0.6, 0.8])], 0.9);
        assert_eq!(plan.new_clusters.len(), 1);
        assert_eq!(plan.assignments[0].1, plan.new_clusters[0]);
    }
}
