use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use jiff::{SignedDuration, Timestamp};

const FIRST_WAIT: SignedDuration = SignedDuration::from_hours(1);
const LONGEST_WAIT: SignedDuration = SignedDuration::from_hours(24);

/// How the provider replied when it was asked about one id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// It answered, a refusal that a retry would meet again included.
    Answered,
    /// It was too busy to say anything about the id.
    Busy,
    /// It failed, for this id alone or for every one.
    Failed,
}

/// The ids of one kind a provider was asked about since the start: those it
/// answered for, and those set aside for a while because asking failed.
#[derive(Debug)]
pub struct Asked<Id> {
    answered: HashSet<Id>,
    set_aside: HashMap<Id, SetAside>,
}

#[derive(Debug)]
struct SetAside {
    wait: SignedDuration,
    until: Timestamp,
}

impl<Id> Default for Asked<Id> {
    fn default() -> Self {
        Self {
            answered: HashSet::new(),
            set_aside: HashMap::new(),
        }
    }
}

impl<Id> Asked<Id>
where
    Id: Eq + Hash,
{
    /// Whether `id` is to be asked about at `now`.
    pub fn is_due(&self, id: &Id, now: Timestamp) -> bool {
        !self.answered.contains(id)
            && self
                .set_aside
                .get(id)
                .is_none_or(|set_aside| set_aside.until <= now)
    }

    /// Note the `reply` about `id` at `now` and say whether to go on to the next
    /// id. An answered id is never due again; a failed one is due again after an
    /// hour, and after twice as long each further time, a day at most.
    pub fn goes_on_after(&mut self, reply: Reply, id: Id, now: Timestamp) -> bool {
        match reply {
            Reply::Answered => {
                self.set_aside.remove(&id);
                self.answered.insert(id);
            }
            Reply::Busy => {}
            Reply::Failed => {
                let wait = self
                    .set_aside
                    .get(&id)
                    .map_or(FIRST_WAIT, |before| (before.wait * 2).min(LONGEST_WAIT));
                let until = now + wait;
                self.set_aside.insert(id, SetAside { wait, until });
            }
        }
        matches!(reply, Reply::Answered)
    }
}
