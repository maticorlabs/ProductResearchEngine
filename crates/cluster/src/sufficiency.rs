//! The two-source rule (CLAUDE.md §1, §3): a cluster may carry a conclusion
//! only if its evidence comes from at least two distinct source platforms.
//! Decided here, in Rust, from stored platforms; never by a model.

use std::collections::HashSet;

use evidence_core::{CrossSourceStatus, SourcePlatform};

pub fn cross_source_status(platforms: impl IntoIterator<Item = SourcePlatform>) -> CrossSourceStatus {
    let distinct: HashSet<SourcePlatform> = platforms.into_iter().collect();
    if distinct.len() >= 2 {
        CrossSourceStatus::Sufficient
    } else {
        CrossSourceStatus::InsufficientCrossSourceEvidence
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SourcePlatform::*;

    #[test]
    fn two_platforms_are_sufficient() {
        assert_eq!(cross_source_status([HackerNews, Reddit]), CrossSourceStatus::Sufficient);
        assert_eq!(cross_source_status([HackerNews, HackerNews, GitHubIssue]), CrossSourceStatus::Sufficient);
    }

    #[test]
    fn one_platform_is_insufficient_however_many_units() {
        assert_eq!(
            cross_source_status([HackerNews, HackerNews, HackerNews]),
            CrossSourceStatus::InsufficientCrossSourceEvidence
        );
        assert_eq!(cross_source_status([]), CrossSourceStatus::InsufficientCrossSourceEvidence);
    }

    #[test]
    fn insufficient_is_capped_at_point_three() {
        assert_eq!(CrossSourceStatus::InsufficientCrossSourceEvidence.confidence_cap(), 0.3);
    }
}
