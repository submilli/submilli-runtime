//! Lookahead and lookbehind, which the `regex` crate doesn't run.
//!
//! A pattern with a lookaround is parsed by `regex-syntax`, as the crate parses
//! every other pattern, and runs on the matcher here instead. It doesn't
//! backtrack. Whether a lookaround holds depends only on the position, so each
//! one is first decided for every position of the input, in one pass over it
//! ([`LookaroundRegex::positions`]). The pattern itself then runs as a set of
//! threads that advance together, and a lookaround is a table lookup. The work
//! is at most the program size times the input length.

mod cache;
mod compile;
mod vm;

use std::collections::BTreeMap;

use crate::runtime::StoreData;
use crate::runtime::fuel::{self, Rate};
use crate::runtime::limits::HostBytes;
use wasmtime::{AsContextMut, Caller};

use super::engine::{ExecSnapshot, FlagSet, TranslateError};
use vm::{Bits, Program, Slots, Start};

pub(super) use cache::PositionsCache;

/// The slots of the whole match's bounds, which are the first ones.
const MATCH_SLOTS: usize = 2;

/// Which lookaround a group of the translated pattern stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LookaroundKind {
    pub behind: bool,
    pub negative: bool,
}

/// The lookarounds of a translated pattern, by the name of the group that
/// stands for each.
pub(super) type LookaroundNames = BTreeMap<String, LookaroundKind>;

/// A compiled pattern that has lookarounds.
#[derive(Debug)]
pub(crate) struct LookaroundRegex {
    main: Program,
    /// A lookaround inside another comes before it.
    lookarounds: Vec<Lookaround>,
    /// The name of each capturing group, from group 1.
    groups: Vec<Option<String>>,
    size: usize,
}

#[derive(Debug)]
struct Lookaround {
    negative: bool,
    /// Finds the positions where the body matches. It reads the input toward
    /// the lookaround's position, so that one pass decides every position.
    scan: Program,
    /// Finds the body's captures at one position, reading away from it. `None`
    /// when the body sets none.
    captures: Option<Program>,
}

/// Where each lookaround of a pattern holds in one input.
pub(super) struct Positions {
    holds: Vec<Bits>,
    charge: HostBytes,
}

/// What the matcher needs from the run it works for.
pub(super) trait Host {
    /// Charges for work, and stops a run that is out of fuel or time.
    fn charge(&mut self, rate: Rate, units: u64) -> wasmtime::Result<()>;
    /// Admits working memory before it is allocated.
    fn reserve(&mut self, bytes: u64) -> wasmtime::Result<HostBytes>;
}

impl Host for Caller<'_, StoreData> {
    fn charge(&mut self, rate: Rate, units: u64) -> wasmtime::Result<()> {
        fuel::charge(&mut *self, rate, units)?;
        self.as_context_mut().check_epoch_deadline()
    }

    fn reserve(&mut self, bytes: u64) -> wasmtime::Result<HostBytes> {
        Ok(HostBytes::new(&self.data().tenant_limits, bytes)?)
    }
}

impl LookaroundRegex {
    /// Compile a translated pattern.
    pub(super) fn new(
        pattern: &str,
        flags: FlagSet,
        lookarounds: &LookaroundNames,
        size_limit: usize,
    ) -> Result<Self, TranslateError> {
        compile::compile(pattern, flags, lookarounds, size_limit)
    }

    /// The bytes its programs take.
    pub(super) fn size(&self) -> usize {
        self.size
    }

    /// The capturing groups, with the whole match as group 0.
    pub(super) fn captures_len(&self) -> usize {
        self.groups.len() + 1
    }

    pub(super) fn has_named_groups(&self) -> bool {
        self.groups.iter().any(Option::is_some)
    }

    /// Decide every lookaround at every position of `text`.
    pub(super) fn positions(&self, host: &mut dyn Host, text: &str) -> wasmtime::Result<Positions> {
        let bytes = (Bits::bytes(text.len()) as u64).saturating_mul(self.lookarounds.len() as u64);
        let charge = host.reserve(bytes)?;
        let mut holds: Vec<Bits> = Vec::with_capacity(self.lookarounds.len());
        for lookaround in &self.lookarounds {
            // The ones nested in this body are in `holds` already.
            let mut matches = vm::scan(&lookaround.scan, host, text, &holds)?;
            if lookaround.negative {
                matches.invert();
            }
            holds.push(matches);
        }
        Ok(Positions { holds, charge })
    }

    /// The bounds of the first match at or after `start`.
    pub(super) fn find(
        &self,
        host: &mut dyn Host,
        text: &str,
        positions: &Positions,
        start: usize,
    ) -> wasmtime::Result<Option<(usize, usize)>> {
        let start = Start::AtOrAfter(start);
        let slots = vm::search(&self.main, host, text, &positions.holds, start, MATCH_SLOTS)?;
        Ok(slots.and_then(|slots| span(&slots, 0)))
    }

    /// The first match at or after `start`, with its captures.
    pub(super) fn exec(
        &self,
        host: &mut dyn Host,
        text: &str,
        positions: &Positions,
        start: usize,
    ) -> wasmtime::Result<Option<ExecSnapshot>> {
        let holds = &positions.holds;
        let start = Start::AtOrAfter(start);
        let Some(mut slots) = vm::search(&self.main, host, text, holds, start, self.slot_count())?
        else {
            return Ok(None);
        };
        self.capture_in_lookarounds(host, text, holds, &mut slots)?;
        let Some((match_start, match_end)) = span(&slots, 0) else {
            return Ok(None);
        };
        let numbered: Vec<_> = (1..self.captures_len())
            .map(|group| span(&slots, group))
            .collect();
        let named = self
            .groups
            .iter()
            .zip(&numbered)
            .filter_map(|(name, span)| Some((name.clone()?, *span)))
            .collect();
        Ok(Some(ExecSnapshot {
            match_start,
            match_end,
            next_last_index: match_end,
            numbered,
            named,
        }))
    }

    /// Fill in the groups inside the lookarounds the match went through. The
    /// match recorded where it passed each of them, and the body matches there
    /// as it would have on its own.
    fn capture_in_lookarounds(
        &self,
        host: &mut dyn Host,
        text: &str,
        holds: &[Bits],
        slots: &mut Slots,
    ) -> wasmtime::Result<()> {
        // Outer ones first: they record where they passed the ones inside.
        for (index, lookaround) in self.lookarounds.iter().enumerate().rev() {
            let (Some(program), Some(at)) = (
                &lookaround.captures,
                slots[self.passed_slot(index)].position(),
            ) else {
                continue;
            };
            let at = Start::Exactly(at);
            let Some(body) = vm::search(program, host, text, holds, at, self.slot_count())? else {
                return Err(crate::runtime::host::fatal_host_error(
                    "RegExp: a lookaround has no match where it holds",
                ));
            };
            for (slot, found) in slots.iter_mut().zip(body) {
                if found.position().is_some() {
                    *slot = found;
                }
            }
        }
        Ok(())
    }

    fn slot_count(&self) -> usize {
        self.passed_slot(self.lookarounds.len())
    }

    /// The slot for where a match passed a lookaround, after those of the
    /// groups' bounds.
    fn passed_slot(&self, lookaround: usize) -> usize {
        passed_slot(self.groups.len(), lookaround)
    }
}

fn passed_slot(groups: usize, lookaround: usize) -> usize {
    2 * (groups + 1) + lookaround
}

fn span(slots: &Slots, group: usize) -> Option<(usize, usize)> {
    Some((
        slots[2 * group].position()?,
        slots[2 * group + 1].position()?,
    ))
}

/// The name the translated pattern gives the group that stands for a
/// lookaround. A group of a JavaScript pattern can't have it: `.` isn't valid
/// in a group name.
pub(super) fn group_name(lookaround: usize) -> String {
    format!("look.{lookaround}")
}

#[cfg(test)]
mod tests;
