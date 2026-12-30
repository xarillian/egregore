//! Answers the operator's mentions that no agent took.

use crate::daemon::effect::Intent;
use crate::daemon::mentions::mention_notices;
use crate::daemon::world::WorldView;

use super::Reconciler;

/// Replies once in the thread for each mentioned issue or pull request that no agent works on, saying whether the next
/// agent gets the reply.
#[derive(Debug, Clone, Copy, Default)]
pub struct MentionNotices;

impl Reconciler for MentionNotices {
    fn name(&self) -> &'static str {
        "mention notices"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        mention_notices(world).into_iter().map(Intent::post_mention_notice).collect()
    }
}
