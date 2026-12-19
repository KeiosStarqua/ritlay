use crate::domain::{RefKind, RefRelation, SyncAction, SyncMode};

/// Pure per-ref planner. `relation` is only meaningful when both sides exist
/// and the ref is a branch; tags pass `RefRelation::Diverged` when they differ.
pub fn plan_ref(relation: RefRelation, mode: SyncMode) -> SyncAction {
    use RefRelation::*;
    use SyncAction::*;
    use SyncMode::*;

    match (relation, mode) {
        (_, Disabled) => Skip,
        (Equal, _) => Skip,
        (LeftAhead | LeftOnly, Bidirectional) => PushLeftToRight,
        (LeftAhead | LeftOnly, PushOnly) => PushLeftToRight,
        (RightAhead | RightOnly, Bidirectional) => PushRightToLeft,
        (RightAhead | RightOnly, PullOnly) => PushRightToLeft,
        (Diverged, _) => CreateConflict,
        _ => RequiresReview,
    }
}

/// Three-way reconciliation against the last successfully synced OID.
/// Never allows automatic deletion of a ref.
pub fn plan_three_way(
    kind: RefKind,
    last_synced: Option<&str>,
    left: Option<&str>,
    right: Option<&str>,
    relation: RefRelation,
    mode: SyncMode,
) -> SyncAction {
    if mode == SyncMode::Disabled {
        return SyncAction::Skip;
    }
    match (left, right) {
        (None, None) => SyncAction::Skip,
        (Some(l), Some(r)) => {
            if l == r {
                SyncAction::Skip
            } else if kind == RefKind::Tag {
                SyncAction::CreateConflict
            } else {
                plan_ref(relation, mode)
            }
        }
        (None, Some(r)) => match last_synced {
            Some(ls) if ls == r => SyncAction::RequiresReview,
            Some(_) => SyncAction::CreateConflict,
            None => plan_ref(RefRelation::RightOnly, mode),
        },
        (Some(l), None) => match last_synced {
            Some(ls) if ls == l => SyncAction::RequiresReview,
            Some(_) => SyncAction::CreateConflict,
            None => plan_ref(RefRelation::LeftOnly, mode),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_skips() {
        assert_eq!(
            plan_ref(RefRelation::Equal, SyncMode::Bidirectional),
            SyncAction::Skip
        );
    }

    #[test]
    fn bidirectional_pushes_both_directions() {
        assert_eq!(
            plan_ref(RefRelation::LeftAhead, SyncMode::Bidirectional),
            SyncAction::PushLeftToRight
        );
        assert_eq!(
            plan_ref(RefRelation::RightAhead, SyncMode::Bidirectional),
            SyncAction::PushRightToLeft
        );
    }

    #[test]
    fn direction_restricted_modes() {
        assert_eq!(
            plan_ref(RefRelation::RightAhead, SyncMode::PushOnly),
            SyncAction::RequiresReview
        );
        assert_eq!(
            plan_ref(RefRelation::LeftAhead, SyncMode::PullOnly),
            SyncAction::RequiresReview
        );
        assert_eq!(
            plan_ref(RefRelation::LeftAhead, SyncMode::PushOnly),
            SyncAction::PushLeftToRight
        );
    }

    #[test]
    fn diverged_and_disabled() {
        assert_eq!(
            plan_ref(RefRelation::Diverged, SyncMode::Bidirectional),
            SyncAction::CreateConflict
        );
        assert_eq!(
            plan_ref(RefRelation::LeftAhead, SyncMode::Disabled),
            SyncAction::Skip
        );
    }

    #[test]
    fn new_branch_creation_follows_mode() {
        assert_eq!(
            plan_three_way(
                RefKind::Branch,
                None,
                Some("a"),
                None,
                RefRelation::LeftOnly,
                SyncMode::Bidirectional
            ),
            SyncAction::PushLeftToRight
        );
        assert_eq!(
            plan_three_way(
                RefKind::Branch,
                None,
                None,
                Some("b"),
                RefRelation::RightOnly,
                SyncMode::PushOnly
            ),
            SyncAction::RequiresReview
        );
    }

    #[test]
    fn deleted_ref_requires_review_never_auto_deletes() {
        assert_eq!(
            plan_three_way(
                RefKind::Branch,
                Some("a"),
                None,
                Some("a"),
                RefRelation::Diverged,
                SyncMode::Bidirectional
            ),
            SyncAction::RequiresReview
        );
        assert_eq!(
            plan_three_way(
                RefKind::Branch,
                Some("a"),
                None,
                Some("b"),
                RefRelation::Diverged,
                SyncMode::Bidirectional
            ),
            SyncAction::CreateConflict
        );
    }

    #[test]
    fn modified_tag_conflicts() {
        assert_eq!(
            plan_three_way(
                RefKind::Tag,
                Some("a"),
                Some("b"),
                Some("c"),
                RefRelation::Equal,
                SyncMode::Bidirectional
            ),
            SyncAction::CreateConflict
        );
    }

    #[test]
    fn fast_forward_from_snapshot() {
        assert_eq!(
            plan_three_way(
                RefKind::Branch,
                Some("a"),
                Some("b"),
                Some("a"),
                RefRelation::LeftAhead,
                SyncMode::Bidirectional
            ),
            SyncAction::PushLeftToRight
        );
    }
}
