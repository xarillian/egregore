//! Tells the agents that were asked to stop to continue, once the daemon polls again.

use crate::daemon::effect::{Intent, MessagePurpose};
use crate::daemon::slots::Slots;
use crate::daemon::stall::LabelledAgent;
use crate::daemon::world::WorldView;

use super::Reconciler;

/// Tells each agent with an open stop request to continue, once it has a slot, unless the operator paused its issue.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResumeStopped;

impl Reconciler for ResumeStopped {
    fn name(&self) -> &'static str {
        "resume stopped agents"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        world
            .active_terminals()
            .filter(|terminal| world.has_stop_request(terminal) && !world.is_paused_agent(terminal))
            .filter_map(|terminal| Some((terminal, LabelledAgent::read(terminal)?)))
            .map(|(terminal, agent)| slots.deliver(world, terminal, MessagePurpose::Continue(Box::new(agent))))
            .collect()
    }
}
