//! The matcher: threads in order of preference that read the input together,
//! at most one per instruction and position.

use regex_syntax::hir::Look;

use super::Host;
use crate::runtime::fuel;
use crate::runtime::host::fatal_host_error;

/// How many instructions run between two charges.
const CHARGE_INTERVAL: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Forward,
    Backward,
}

/// Every instruction but `Jump` and `Split` continues at the next one.
#[derive(Debug, Clone, Copy)]
pub(super) enum Inst {
    Char(char),
    /// A character in the ranges of a class, by its index.
    Class(usize),
    Assert(Look),
    /// The lookaround of this index holds here.
    Lookaround(usize),
    /// Record the position in a slot.
    Save(usize),
    Jump(usize),
    /// Two ways to go on, the preferred one first.
    Split {
        first: usize,
        second: usize,
    },
    Match,
}

/// The compiler ends a program with its only `Match` and sets every target
/// inside it, so an instruction index is always in range.
#[derive(Debug)]
pub(super) struct Program {
    pub direction: Direction,
    insts: Vec<Inst>,
    /// Each class's ranges, sorted and apart.
    classes: Vec<Vec<(char, char)>>,
}

impl Program {
    pub(super) fn new(direction: Direction) -> Self {
        Self {
            direction,
            insts: Vec::new(),
            classes: Vec::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.insts.len()
    }

    pub(super) fn push(&mut self, inst: Inst) {
        self.insts.push(inst);
    }

    pub(super) fn set(&mut self, at: usize, inst: Inst) {
        self.insts[at] = inst;
    }

    pub(super) fn add_class(&mut self, ranges: Vec<(char, char)>) -> usize {
        self.classes.push(ranges);
        self.classes.len() - 1
    }

    /// Whether the instruction reads `c`.
    fn reads(&self, pc: usize, c: char) -> bool {
        match self.insts[pc] {
            Inst::Char(expected) => c == expected,
            Inst::Class(class) => {
                let ranges = &self.classes[class];
                let after = ranges.partition_point(|(start, _)| *start <= c);
                after > 0 && c <= ranges[after - 1].1
            }
            _ => false,
        }
    }

    /// The character read at `position`, and the position past it.
    fn next(&self, text: &str, position: usize) -> Option<(char, usize)> {
        match self.direction {
            Direction::Forward => {
                let c = char_after(text, position)?;
                Some((c, position + c.len_utf8()))
            }
            Direction::Backward => {
                let c = char_before(text, position)?;
                Some((c, position - c.len_utf8()))
            }
        }
    }
}

/// One bit for each position of an input, from 0 to its length.
#[derive(Debug)]
pub(super) struct Bits(Vec<u64>);

impl Bits {
    pub(super) fn bytes(len: usize) -> usize {
        (len / 64 + 1) * size_of::<u64>()
    }

    fn new(len: usize) -> Self {
        Self(vec![0; len / 64 + 1])
    }

    fn set(&mut self, position: usize) {
        self.0[position / 64] |= 1 << (position % 64);
    }

    fn get(&self, position: usize) -> bool {
        self.0[position / 64] & (1 << (position % 64)) != 0
    }

    pub(super) fn invert(&mut self) {
        self.0.iter_mut().for_each(|word| *word = !*word);
    }
}

/// A recorded position, or none. Inputs are far shorter than `u32::MAX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Slot(u32);

impl Slot {
    const NONE: Self = Self(u32::MAX);

    pub(super) fn position(self) -> Option<usize> {
        (self != Self::NONE).then_some(self.0 as usize)
    }
}

pub(super) type Slots = Vec<Slot>;

/// The threads at one position, in order of preference: where each one reads
/// next, and its slots.
struct Threads {
    pcs: Vec<usize>,
    slots: Slots,
}

impl Threads {
    fn new() -> Self {
        Self {
            pcs: Vec::new(),
            slots: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.pcs.clear();
        self.slots.clear();
    }

    fn slots_of(&self, thread: usize, count: usize) -> &[Slot] {
        &self.slots[thread * count..(thread + 1) * count]
    }
}

enum Step {
    Follow(usize),
    /// Put a slot back before the less preferred way goes on.
    Restore(usize, Slot),
}

struct Machine<'a> {
    program: &'a Program,
    text: &'a str,
    /// Where each lookaround the program uses holds.
    holds: &'a [Bits],
    host: &'a mut dyn Host,
    slot_count: usize,
    /// One past the last position each instruction was reached at. Positions
    /// only move one way, so one mark is enough.
    reached: Vec<usize>,
    /// The slots of the thread being followed.
    current: Slots,
    stack: Vec<Step>,
    uncharged: u64,
    _memory: crate::runtime::limits::HostBytes,
}

/// Where a match may start.
#[derive(Clone, Copy)]
pub(super) enum Start {
    AtOrAfter(usize),
    Exactly(usize),
}

/// The first match, as the first `slot_count` slots.
pub(super) fn search(
    program: &Program,
    host: &mut dyn Host,
    text: &str,
    holds: &[Bits],
    start: Start,
    slot_count: usize,
) -> wasmtime::Result<Option<Slots>> {
    let mut machine = Machine::new(program, host, text, holds, slot_count)?;
    let mut threads = Threads::new();
    let mut next_threads = Threads::new();
    let mut matched: Option<Slots> = None;
    let (Start::AtOrAfter(mut position) | Start::Exactly(mut position)) = start;
    let mut may_start = true;
    loop {
        if may_start {
            machine.clear_current();
            machine.follow(&mut threads, 0, position)?;
            may_start = matches!(start, Start::AtOrAfter(_));
        }
        if threads.pcs.is_empty() && !may_start {
            break;
        }
        let next = program.next(text, position);
        for (thread, &pc) in threads.pcs.iter().enumerate() {
            machine.tick()?;
            let slots = threads.slots_of(thread, slot_count);
            if matches!(program.insts[pc], Inst::Match) {
                // The threads after this one are less preferred.
                matched = Some(slots.to_vec());
                may_start = false;
                break;
            }
            if let Some((c, after)) = next
                && program.reads(pc, c)
            {
                machine.current.copy_from_slice(slots);
                machine.follow(&mut next_threads, pc + 1, after)?;
            }
        }
        let Some((_, after)) = next else {
            break;
        };
        std::mem::swap(&mut threads, &mut next_threads);
        next_threads.clear();
        position = after;
    }
    machine.charge()?;
    Ok(matched)
}

/// Every position the program reaches its end at, starting from any position.
pub(super) fn scan(
    program: &Program,
    host: &mut dyn Host,
    text: &str,
    holds: &[Bits],
) -> wasmtime::Result<Bits> {
    let mut machine = Machine::new(program, host, text, holds, 0)?;
    let mut ends = Bits::new(text.len());
    let mut threads = Threads::new();
    let mut next_threads = Threads::new();
    let mut position = match program.direction {
        Direction::Forward => 0,
        Direction::Backward => text.len(),
    };
    loop {
        machine.follow(&mut threads, 0, position)?;
        if machine.reached_end(position) {
            ends.set(position);
        }
        let Some((c, after)) = program.next(text, position) else {
            break;
        };
        for &pc in &threads.pcs {
            machine.tick()?;
            if program.reads(pc, c) {
                machine.follow(&mut next_threads, pc + 1, after)?;
            }
        }
        std::mem::swap(&mut threads, &mut next_threads);
        next_threads.clear();
        position = after;
    }
    machine.charge()?;
    Ok(ends)
}

impl<'a> Machine<'a> {
    fn new(
        program: &'a Program,
        host: &'a mut dyn Host,
        text: &'a str,
        holds: &'a [Bits],
        slot_count: usize,
    ) -> wasmtime::Result<Self> {
        if text.len() >= u32::MAX as usize {
            return Err(fatal_host_error("RegExp input too large"));
        }
        // At most: a mark, two threads and two steps for each instruction.
        let thread = size_of::<usize>() + slot_count * size_of::<Slot>();
        let per_inst = size_of::<usize>() + 2 * thread + 2 * size_of::<Step>();
        // The slots being followed, and those of the match.
        let slots = (2 * slot_count * size_of::<Slot>()) as u64;
        let threads = (program.len() as u64).saturating_mul(per_inst as u64);
        let memory = host.reserve(threads.saturating_add(slots))?;
        let insts = size_of_val(program.insts.as_slice()) as u64;
        host.charge(fuel::COPY, insts.saturating_add(slots))?;
        Ok(Self {
            program,
            text,
            holds,
            host,
            slot_count,
            reached: vec![0; program.len()],
            current: vec![Slot::NONE; slot_count],
            stack: Vec::new(),
            uncharged: 0,
            _memory: memory,
        })
    }

    fn clear_current(&mut self) {
        self.current.fill(Slot::NONE);
        self.uncharged += self.slot_count as u64;
    }

    /// Whether the program's last instruction, its `Match`, was reached at
    /// `position`.
    fn reached_end(&self, position: usize) -> bool {
        self.reached.last() == Some(&(position + 1))
    }

    /// Add the threads that `current` becomes from `pc` without reading.
    fn follow(
        &mut self,
        threads: &mut Threads,
        pc: usize,
        position: usize,
    ) -> wasmtime::Result<()> {
        self.stack.push(Step::Follow(pc));
        while let Some(step) = self.stack.pop() {
            match step {
                Step::Follow(pc) => self.follow_one(threads, pc, position)?,
                Step::Restore(slot, previous) => self.current[slot] = previous,
            }
        }
        Ok(())
    }

    fn follow_one(
        &mut self,
        threads: &mut Threads,
        mut pc: usize,
        position: usize,
    ) -> wasmtime::Result<()> {
        loop {
            self.tick()?;
            // A more preferred thread got here first.
            if self.reached[pc] == position + 1 {
                return Ok(());
            }
            self.reached[pc] = position + 1;
            match self.program.insts[pc] {
                Inst::Jump(target) => {
                    pc = target;
                    continue;
                }
                Inst::Split { first, second } => {
                    self.stack.push(Step::Follow(second));
                    pc = first;
                    continue;
                }
                Inst::Save(slot) if slot < self.slot_count => {
                    self.stack.push(Step::Restore(slot, self.current[slot]));
                    // `new` checked that every position fits.
                    self.current[slot] = Slot(position as u32);
                }
                Inst::Save(_) => {}
                Inst::Assert(look) if !assertion_holds(look, self.text, position) => return Ok(()),
                Inst::Lookaround(index) if !self.holds[index].get(position) => return Ok(()),
                Inst::Assert(_) | Inst::Lookaround(_) => {}
                Inst::Char(_) | Inst::Class(_) | Inst::Match => {
                    threads.pcs.push(pc);
                    threads.slots.extend_from_slice(&self.current);
                    self.uncharged += self.slot_count as u64;
                    return Ok(());
                }
            }
            pc += 1;
        }
    }

    fn tick(&mut self) -> wasmtime::Result<()> {
        self.uncharged += 1;
        if self.uncharged >= CHARGE_INTERVAL {
            self.charge()?;
        }
        Ok(())
    }

    fn charge(&mut self) -> wasmtime::Result<()> {
        self.host
            .charge(fuel::SCAN, std::mem::take(&mut self.uncharged))
    }
}

fn assertion_holds(look: Look, text: &str, position: usize) -> bool {
    let before = char_before(text, position);
    let after = char_after(text, position);
    let ascii = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let unicode = |c: Option<char>| c.is_some_and(regex_syntax::is_word_character);
    match look {
        Look::Start => before.is_none(),
        Look::End => after.is_none(),
        Look::StartLF => matches!(before, None | Some('\n')),
        Look::EndLF => matches!(after, None | Some('\n')),
        Look::StartCRLF => match before {
            None | Some('\n') => true,
            Some('\r') => after != Some('\n'),
            _ => false,
        },
        Look::EndCRLF => match after {
            None | Some('\r') => true,
            Some('\n') => before != Some('\r'),
            _ => false,
        },
        Look::WordAscii => ascii(before) != ascii(after),
        Look::WordAsciiNegate => ascii(before) == ascii(after),
        Look::WordUnicode => unicode(before) != unicode(after),
        Look::WordUnicodeNegate => unicode(before) == unicode(after),
        Look::WordStartAscii => !ascii(before) && ascii(after),
        Look::WordEndAscii => ascii(before) && !ascii(after),
        Look::WordStartUnicode => !unicode(before) && unicode(after),
        Look::WordEndUnicode => unicode(before) && !unicode(after),
        Look::WordStartHalfAscii => !ascii(before),
        Look::WordEndHalfAscii => !ascii(after),
        Look::WordStartHalfUnicode => !unicode(before),
        Look::WordEndHalfUnicode => !unicode(after),
    }
}

fn char_after(text: &str, position: usize) -> Option<char> {
    text.get(position..)?.chars().next()
}

fn char_before(text: &str, position: usize) -> Option<char> {
    text.get(..position)?.chars().next_back()
}
