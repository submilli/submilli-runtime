//! Where the lookarounds of the regexes last run on one input hold. Deciding
//! that reads the whole input, so a loop over its matches must do it once.

use std::sync::{Arc, Weak};

use super::{LookaroundRegex, Positions};

/// Enough for a tokenizer that tries several regexes in turn.
const MAX_ENTRIES: usize = 16;

/// What the entries may hold before another one is decided: a cache must not
/// use up the memory of the run.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// The oldest entry comes first.
#[derive(Default)]
pub(in super::super) struct PositionsCache(Vec<(Weak<LookaroundRegex>, Arc<Positions>)>);

impl PositionsCache {
    pub(in super::super) fn get(&self, regex: &Arc<LookaroundRegex>) -> Option<Arc<Positions>> {
        let key = Arc::downgrade(regex);
        self.0
            .iter()
            .find(|(regex, _)| regex.ptr_eq(&key))
            .map(|(_, positions)| Arc::clone(positions))
    }

    /// Drop entries so that another one fits.
    pub(in super::super) fn make_room(&mut self) {
        self.0.retain(|(regex, _)| regex.strong_count() > 0);
        let mut bytes: u64 = self.0.iter().map(|(_, entry)| entry.charge.bytes()).sum();
        let mut dropped = 0;
        for (_, entry) in &self.0 {
            if self.0.len() - dropped < MAX_ENTRIES && bytes <= MAX_BYTES {
                break;
            }
            bytes -= entry.charge.bytes();
            dropped += 1;
        }
        self.0.drain(..dropped);
    }

    pub(in super::super) fn insert(
        &mut self,
        regex: &Arc<LookaroundRegex>,
        positions: Arc<Positions>,
    ) {
        self.0.push((Arc::downgrade(regex), positions));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Bits, HostBytes};
    use super::*;
    use crate::runtime::limits::TenantLimits;
    use crate::runtime::prelude::regex::engine::{Matcher, build_regex};

    fn regex() -> Arc<LookaroundRegex> {
        match build_regex("(?=a)", "").expect("compiles").0 {
            Matcher::Lookaround(regex) => regex,
            Matcher::Plain(_) => panic!("the pattern has a lookaround"),
        }
    }

    fn add(cache: &mut PositionsCache, regex: &Arc<LookaroundRegex>, bytes: u64) {
        let limits = TenantLimits::new(u64::MAX);
        let charge = HostBytes::new(&limits, bytes).expect("fits");
        let holds: Vec<Bits> = Vec::new();
        cache.make_room();
        cache.insert(regex, Arc::new(Positions { holds, charge }));
    }

    /// Which of `regexes` the cache still has.
    fn kept(cache: &PositionsCache, regexes: &[Arc<LookaroundRegex>]) -> Vec<usize> {
        (0..regexes.len())
            .filter(|index| cache.get(&regexes[*index]).is_some())
            .collect()
    }

    #[test]
    fn the_oldest_entry_goes_when_there_are_too_many() {
        let regexes: Vec<_> = (0..MAX_ENTRIES + 2).map(|_| regex()).collect();
        let mut cache = PositionsCache::default();
        for regex in &regexes {
            add(&mut cache, regex, 1);
        }
        assert_eq!(
            kept(&cache, &regexes),
            (2..MAX_ENTRIES + 2).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_oldest_entries_go_when_they_hold_too_much() {
        let regexes: Vec<_> = (0..4).map(|_| regex()).collect();
        let mut cache = PositionsCache::default();
        for regex in &regexes[..3] {
            add(&mut cache, regex, MAX_BYTES / 2);
        }
        assert_eq!(kept(&cache, &regexes), [0, 1, 2]);
        add(&mut cache, &regexes[3], MAX_BYTES * 2);
        assert_eq!(kept(&cache, &regexes), [1, 2, 3]);
        // One entry past the limit stays until the next one needs the room.
        add(&mut cache, &regexes[0], 1);
        assert_eq!(kept(&cache, &regexes), [0]);
    }

    #[test]
    fn the_entry_of_a_collected_regex_goes() {
        let (first, second) = (regex(), regex());
        let mut cache = PositionsCache::default();
        add(&mut cache, &first, 1);
        drop(first);
        add(&mut cache, &second, 1);
        assert_eq!(cache.0.len(), 1);
    }
}
