//! The ways the tests of a script may come out, and which of them reach a
//! command.

/// The most worlds one set lists before they are merged.
const MAX_WORLDS: usize = 8;
/// The most decisions one world names.
const MAX_DECISIONS: usize = 64;
/// The bits of a decision that only passes or fails.
const EITHER: u32 = 0b11;

/// What one decision may have come to: one bit per outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Outcomes {
    /// Each run of a test has a number of its own.
    decision: u32,
    bits: u32,
    all: u32,
}

impl Outcomes {
    pub(super) fn passed(decision: u32) -> Self {
        Self::of(decision, 0b01, EITHER)
    }

    pub(super) fn failed(decision: u32) -> Self {
        Self::of(decision, 0b10, EITHER)
    }

    /// Those of `bits`, for a decision with the outcomes `all`.
    pub(super) fn of(decision: u32, bits: u32, all: u32) -> Self {
        Self {
            decision,
            bits,
            all,
        }
    }
}

/// The decisions that must have come out a certain way, by their number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct World(Vec<Outcomes>);

impl World {
    /// Both at once, or `None` when they cannot meet.
    fn and(&self, other: &World) -> Option<World> {
        let mut out = Vec::with_capacity(self.0.len() + other.0.len());
        let (mut left, mut right) = (self.0.iter().peekable(), other.0.iter().peekable());
        loop {
            let next = match (left.peek(), right.peek()) {
                (Some(a), Some(b)) if a.decision == b.decision => {
                    let both = Outcomes {
                        bits: a.bits & b.bits,
                        ..**a
                    };
                    left.next();
                    right.next();
                    if both.bits == 0 {
                        return None;
                    }
                    both
                }
                (Some(a), Some(b)) if a.decision > b.decision => *right.next()?,
                (Some(_), _) => *left.next()?,
                (None, Some(_)) => *right.next()?,
                (None, None) => break,
            };
            out.push(next);
        }
        let surplus = out.len().saturating_sub(MAX_DECISIONS);
        out.drain(..surplus);
        Some(World(out))
    }

    /// One world that is just both, when they differ in one decision at most.
    fn merged(&self, other: &World) -> Option<World> {
        if self.holds(other) {
            return Some(self.clone());
        }
        if other.holds(self) {
            return Some(other.clone());
        }
        if self.0.len() != other.0.len() {
            return None;
        }
        let mut out = self.clone();
        let mut differs = None;
        for (at, (a, b)) in self.0.iter().zip(&other.0).enumerate() {
            if a.decision != b.decision || a != b && differs.is_some() {
                return None;
            }
            if a != b {
                differs = Some(at);
            }
        }
        let at = differs?;
        out.0[at].bits |= other.0[at].bits;
        if out.0[at].bits == out.0[at].all {
            out.0.remove(at);
        }
        Some(out)
    }

    /// True when `other` lies in this world.
    fn holds(&self, other: &World) -> bool {
        self.0.iter().all(|a| {
            let found = other.0.binary_search_by_key(&a.decision, |b| b.decision);
            found.is_ok_and(|at| other.0[at].bits & !a.bits == 0)
        })
    }

    /// A world that holds both, and maybe more.
    fn around(&self, other: &World) -> World {
        let both = self.0.iter().filter_map(|a| {
            let at = other.0.binary_search_by_key(&a.decision, |b| b.decision);
            let bits = a.bits | other.0[at.ok()?].bits;
            (bits != a.all).then_some(Outcomes { bits, ..*a })
        });
        World(both.collect())
    }
}

/// A set of worlds. INVARIANT: It may hold too many, and never too few, so a
/// value that may still be there is never lost.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Worlds(Vec<World>);

impl Default for Worlds {
    fn default() -> Self {
        Self::always()
    }
}

impl Worlds {
    pub(super) fn always() -> Self {
        Self(vec![World::default()])
    }

    pub(super) fn never() -> Self {
        Self(Vec::new())
    }

    pub(super) fn is_never(&self) -> bool {
        self.0.is_empty()
    }

    /// Those of this set where `outcomes` came out.
    pub(super) fn with(&self, outcomes: Outcomes) -> Self {
        self.and(&Self(vec![World(vec![outcomes])]))
    }

    pub(super) fn and(&self, other: &Self) -> Self {
        let mut out = Self::never();
        for a in &self.0 {
            for world in other.0.iter().filter_map(|b| a.and(b)) {
                out.add(world);
            }
        }
        out
    }

    pub(super) fn or(mut self, other: &Self) -> Self {
        self.extend(other);
        self
    }

    pub(super) fn extend(&mut self, other: &Self) {
        for world in &other.0 {
            self.add(world.clone());
        }
    }

    fn add(&mut self, mut world: World) {
        let merges = |world: &World, all: &[World]| {
            let found = all.iter().enumerate();
            let mut found = found.filter_map(|(at, known)| Some((at, known.merged(world)?)));
            found.next()
        };
        while let Some((at, merged)) = merges(&world, &self.0) {
            self.0.swap_remove(at);
            world = merged;
        }
        self.0.push(world);
        if self.0.len() > MAX_WORLDS {
            let around = self.0.drain(..).reduce(|a, b| a.around(&b));
            self.0.extend(around);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passed(decision: u32) -> Worlds {
        Worlds::always().with(Outcomes::passed(decision))
    }

    fn failed(decision: u32) -> Worlds {
        Worlds::always().with(Outcomes::failed(decision))
    }

    #[test]
    fn the_two_outcomes_of_a_test_never_meet_and_make_a_whole() {
        assert!(passed(1).and(&failed(1)).is_never());
        assert!(!passed(1).and(&failed(2)).is_never());
        assert_eq!(passed(1).or(&failed(1)), Worlds::always());
        let chain = passed(1).and(&passed(2));
        let rest = failed(1).or(&passed(1).and(&failed(2)));
        assert_eq!(chain.or(&rest), Worlds::always());
    }

    #[test]
    fn many_worlds_merge_into_one_that_holds_them_all() {
        let many = (0..20).fold(Worlds::never(), |all, n| all.or(&passed(n)));
        assert!((0..20).all(|n| !many.and(&passed(n)).is_never()));
        assert!(many.0.len() <= MAX_WORLDS);
        let deep = (0..200).fold(Worlds::always(), |all, n| all.and(&passed(n)));
        assert_eq!(deep.0[0].0.len(), MAX_DECISIONS);
        assert!(deep.and(&failed(199)).is_never());
    }
}
