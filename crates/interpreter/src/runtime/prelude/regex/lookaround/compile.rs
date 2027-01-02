//! From a translated pattern to the programs of the matcher.

use regex_syntax::ast::{self, Ast, GroupKind};
use regex_syntax::hir::{self, Class, Hir, HirKind};

use super::vm::{Direction, Inst, Program};
use super::{Lookaround, LookaroundKind, LookaroundNames, LookaroundRegex, passed_slot};
use crate::runtime::prelude::regex::engine::{FlagSet, TranslateError};

/// How many parts of a pattern compiling may visit. A part that adds nothing to
/// a program, such as `(?=a)*`, takes time without growing the size, and a
/// counted repetition visits it again for every round.
const VISIT_LIMIT: usize = 1 << 20;

pub(super) fn compile(
    pattern: &str,
    flags: FlagSet,
    names: &LookaroundNames,
    size_limit: usize,
) -> Result<LookaroundRegex, TranslateError> {
    // The parser's own rendering shows the translated pattern, where a
    // lookaround has another spelling.
    let invalid =
        |error: &dyn std::fmt::Display| invalid_pattern(format!("regex parse error: {error}"));
    let ast = ast::parse::Parser::new()
        .parse(pattern)
        .map_err(|error| invalid(error.kind()))?;
    let roles = Roles::read(&ast, names, flags)?;
    let hir = hir::translate::TranslatorBuilder::new()
        .case_insensitive(flags.has(FlagSet::I))
        .multi_line(flags.has(FlagSet::M))
        .dot_matches_new_line(flags.has(FlagSet::S))
        .build()
        .translate(pattern, &ast)
        .map_err(|error| invalid(error.kind()))?;

    let mut compiler = Compiler {
        roles: &roles.by_capture,
        group_count: roles.groups.len(),
        compiled: vec![None; roles.by_capture.len()],
        lookarounds: Vec::new(),
        visits: 0,
        size: 0,
        size_limit,
    };
    let mut main = Program::new(Direction::Forward);
    compiler.push(&mut main, Inst::Save(0))?;
    compiler.emit(&mut main, &hir)?;
    compiler.push(&mut main, Inst::Save(1))?;
    compiler.push(&mut main, Inst::Match)?;
    Ok(LookaroundRegex {
        main,
        size: compiler.size,
        lookarounds: compiler.lookarounds,
        groups: roles.groups,
    })
}

/// What a capture of the translated pattern is in the JavaScript pattern.
#[derive(Clone, Copy)]
enum Role {
    /// A capturing group, by its number.
    Group(usize),
    Lookaround(LookaroundKind),
}

struct Roles {
    /// By capture index, from 1: the parser numbers captures in order.
    by_capture: Vec<Role>,
    groups: Vec<Option<String>>,
}

impl Roles {
    fn read(ast: &Ast, names: &LookaroundNames, flags: FlagSet) -> Result<Self, TranslateError> {
        ast::visit(
            ast,
            RoleVisitor {
                names,
                flags,
                roles: Roles {
                    by_capture: Vec::new(),
                    groups: Vec::new(),
                },
            },
        )
    }
}

struct RoleVisitor<'a> {
    names: &'a LookaroundNames,
    flags: FlagSet,
    roles: Roles,
}

impl RoleVisitor<'_> {
    /// JavaScript repeats a lookahead only without `u`, and never a lookbehind.
    fn check_repeated(&self, repeated: &Ast) -> Result<(), TranslateError> {
        let Ast::Group(group) = repeated else {
            return Ok(());
        };
        let GroupKind::CaptureName { name, .. } = &group.kind else {
            return Ok(());
        };
        match self.names.get(&name.name) {
            Some(kind) if kind.behind => Err(invalid_pattern(
                "a lookbehind can't be repeated; remove the quantifier after it",
            )),
            Some(_) if self.flags.has(FlagSet::U) => Err(invalid_pattern(
                "a lookahead can't be repeated under the `u` flag; remove the quantifier after it",
            )),
            _ => Ok(()),
        }
    }
}

impl ast::Visitor for RoleVisitor<'_> {
    type Output = Roles;
    type Err = TranslateError;

    fn finish(self) -> Result<Roles, TranslateError> {
        Ok(self.roles)
    }

    fn visit_pre(&mut self, ast: &Ast) -> Result<(), TranslateError> {
        let name = match ast {
            Ast::Repetition(repetition) => return self.check_repeated(&repetition.ast),
            Ast::Group(group) => match &group.kind {
                GroupKind::CaptureIndex(_) => None,
                GroupKind::CaptureName { name, .. } => Some(name.name.clone()),
                GroupKind::NonCapturing(_) => return Ok(()),
            },
            _ => return Ok(()),
        };
        let role = if let Some(kind) = name.as_ref().and_then(|name| self.names.get(name)) {
            Role::Lookaround(*kind)
        } else {
            self.roles.groups.push(name);
            Role::Group(self.roles.groups.len())
        };
        self.roles.by_capture.push(role);
        Ok(())
    }
}

struct Compiler<'a> {
    roles: &'a [Role],
    group_count: usize,
    /// The index in `lookarounds` of each capture compiled as one. A counted
    /// repetition emits its body many times, and its lookarounds only once.
    compiled: Vec<Option<usize>>,
    lookarounds: Vec<Lookaround>,
    visits: usize,
    size: usize,
    size_limit: usize,
}

impl Compiler<'_> {
    /// Recursion is bounded by the nesting limit of the parser.
    fn emit(&mut self, program: &mut Program, hir: &Hir) -> Result<(), TranslateError> {
        self.visit()?;
        match hir.kind() {
            HirKind::Empty => Ok(()),
            HirKind::Literal(literal) => {
                let text = std::str::from_utf8(&literal.0).map_err(invalid_pattern)?;
                let mut chars: Vec<char> = text.chars().collect();
                if program.direction == Direction::Backward {
                    chars.reverse();
                }
                chars
                    .into_iter()
                    .try_for_each(|c| self.push(program, Inst::Char(c)))
            }
            HirKind::Class(class) => self.emit_class(program, class),
            HirKind::Look(look) => self.push(program, Inst::Assert(*look)),
            HirKind::Repetition(repetition) => self.emit_repetition(program, repetition),
            HirKind::Capture(capture) => self.emit_capture(program, capture),
            HirKind::Concat(parts) => match program.direction {
                Direction::Forward => parts.iter().try_for_each(|part| self.emit(program, part)),
                Direction::Backward => parts
                    .iter()
                    .rev()
                    .try_for_each(|part| self.emit(program, part)),
            },
            HirKind::Alternation(branches) => self.emit_alternation(program, branches),
        }
    }

    fn emit_class(&mut self, program: &mut Program, class: &Class) -> Result<(), TranslateError> {
        let ranges: Vec<(char, char)> = match class {
            Class::Unicode(class) => class.iter().map(|r| (r.start(), r.end())).collect(),
            // The parser keeps byte classes to ASCII, as every match is UTF-8.
            Class::Bytes(class) => class
                .iter()
                .map(|r| (char::from(r.start()), char::from(r.end())))
                .collect(),
        };
        self.grow(size_of_val(ranges.as_slice()))?;
        let class = program.add_class(ranges);
        self.push(program, Inst::Class(class))
    }

    fn emit_repetition(
        &mut self,
        program: &mut Program,
        repetition: &hir::Repetition,
    ) -> Result<(), TranslateError> {
        let body = &repetition.sub;
        if self.always_empty(body)? {
            // One required round decides them all, and JavaScript drops an
            // optional round that reads nothing, with its captures.
            return match repetition.min {
                0 => Ok(()),
                _ => self.emit(program, body),
            };
        }
        let Some(max) = repetition.max else {
            return self.emit_unbounded(program, repetition);
        };
        for _ in 0..repetition.min {
            self.emit(program, body)?;
        }
        let mut exits = Vec::new();
        for _ in repetition.min..max {
            exits.push(self.push_split(program)?);
            self.emit(program, body)?;
        }
        let end = program.len();
        for exit in exits {
            program.set(exit, split(repetition.greedy, exit + 1, end));
        }
        Ok(())
    }

    /// `x{n,}`: the last required round loops. `x*` is `(x+)?`, which keeps the
    /// order of preference when `x` can match nothing.
    fn emit_unbounded(
        &mut self,
        program: &mut Program,
        repetition: &hir::Repetition,
    ) -> Result<(), TranslateError> {
        for _ in 1..repetition.min {
            self.emit(program, &repetition.sub)?;
        }
        let skip = match repetition.min {
            0 => Some(self.push_split(program)?),
            _ => None,
        };
        let round = program.len();
        self.emit(program, &repetition.sub)?;
        let again = self.push_split(program)?;
        let end = program.len();
        program.set(again, split(repetition.greedy, round, end));
        if let Some(skip) = skip {
            program.set(skip, split(repetition.greedy, round, end));
        }
        Ok(())
    }

    fn emit_alternation(
        &mut self,
        program: &mut Program,
        branches: &[Hir],
    ) -> Result<(), TranslateError> {
        let Some((last, others)) = branches.split_last() else {
            return Ok(());
        };
        let mut exits = Vec::new();
        for branch in others {
            let choice = self.push_split(program)?;
            self.emit(program, branch)?;
            exits.push(program.len());
            self.push(program, Inst::Jump(0))?;
            program.set(choice, split(true, choice + 1, program.len()));
        }
        self.emit(program, last)?;
        for exit in exits {
            program.set(exit, Inst::Jump(program.len()));
        }
        Ok(())
    }

    fn emit_capture(
        &mut self,
        program: &mut Program,
        capture: &hir::Capture,
    ) -> Result<(), TranslateError> {
        match self.role(capture) {
            Role::Group(number) => {
                let (first, second) = match program.direction {
                    Direction::Forward => (2 * number, 2 * number + 1),
                    Direction::Backward => (2 * number + 1, 2 * number),
                };
                self.push(program, Inst::Save(first))?;
                self.emit(program, &capture.sub)?;
                self.push(program, Inst::Save(second))
            }
            Role::Lookaround(kind) => {
                let index = self.lookaround(capture, kind)?;
                self.push(program, Inst::Lookaround(index))?;
                match self.lookarounds[index].captures {
                    Some(_) => self.push(program, Inst::Save(passed_slot(self.group_count, index))),
                    None => Ok(()),
                }
            }
        }
    }

    fn lookaround(
        &mut self,
        capture: &hir::Capture,
        kind: LookaroundKind,
    ) -> Result<usize, TranslateError> {
        let slot = capture.index as usize - 1;
        if let Some(index) = self.compiled[slot] {
            return Ok(index);
        }
        let (toward, away) = if kind.behind {
            (Direction::Forward, Direction::Backward)
        } else {
            (Direction::Backward, Direction::Forward)
        };
        let scan = self.body(&capture.sub, toward)?;
        let captures = if !kind.negative && self.sets_captures(&capture.sub)? {
            Some(self.body(&capture.sub, away)?)
        } else {
            None
        };
        let index = self.lookarounds.len();
        self.lookarounds.push(Lookaround {
            negative: kind.negative,
            scan,
            captures,
        });
        self.compiled[slot] = Some(index);
        Ok(index)
    }

    fn body(&mut self, hir: &Hir, direction: Direction) -> Result<Program, TranslateError> {
        let mut program = Program::new(direction);
        self.emit(&mut program, hir)?;
        self.push(&mut program, Inst::Match)?;
        Ok(program)
    }

    /// Whether matching this can set a group: one in a negative lookaround
    /// never keeps what it matched.
    fn sets_captures(&mut self, hir: &Hir) -> Result<bool, TranslateError> {
        self.visit()?;
        if let HirKind::Capture(capture) = hir.kind() {
            match self.role(capture) {
                Role::Group(_) => return Ok(true),
                Role::Lookaround(kind) if kind.negative => return Ok(false),
                Role::Lookaround(_) => {}
            }
        }
        for sub in hir.kind().subs() {
            if self.sets_captures(sub)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether this only ever matches the empty string. The parser's own
    /// answer counts a lookaround's body as text.
    fn always_empty(&mut self, hir: &Hir) -> Result<bool, TranslateError> {
        self.visit()?;
        match hir.kind() {
            HirKind::Empty | HirKind::Look(_) => return Ok(true),
            HirKind::Literal(_) | HirKind::Class(_) => return Ok(false),
            HirKind::Capture(capture) if matches!(self.role(capture), Role::Lookaround(_)) => {
                return Ok(true);
            }
            _ => {}
        }
        for sub in hir.kind().subs() {
            if !self.always_empty(sub)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The parser numbers the captures of the tree from 1, in the order
    /// `RoleVisitor` read them from the same tree.
    fn role(&self, capture: &hir::Capture) -> Role {
        self.roles[capture.index as usize - 1]
    }

    /// Add a choice whose targets are set once they are known.
    fn push_split(&mut self, program: &mut Program) -> Result<usize, TranslateError> {
        let at = program.len();
        self.push(program, split(true, 0, 0))?;
        Ok(at)
    }

    fn push(&mut self, program: &mut Program, inst: Inst) -> Result<(), TranslateError> {
        self.grow(size_of::<Inst>())?;
        program.push(inst);
        Ok(())
    }

    fn visit(&mut self) -> Result<(), TranslateError> {
        self.visits += 1;
        if self.visits > VISIT_LIMIT {
            return Err(invalid_pattern("the pattern takes too long to compile"));
        }
        Ok(())
    }

    /// Counted repetitions multiply, so the size is checked as it grows.
    fn grow(&mut self, bytes: usize) -> Result<(), TranslateError> {
        self.size = self.size.saturating_add(bytes);
        if self.size > self.size_limit {
            return Err(invalid_pattern(format!(
                "compiled regex exceeds size limit of {} bytes",
                self.size_limit
            )));
        }
        Ok(())
    }
}

fn split(greedy: bool, into: usize, past: usize) -> Inst {
    let (first, second) = if greedy { (into, past) } else { (past, into) };
    Inst::Split { first, second }
}

fn invalid_pattern(message: impl std::fmt::Display) -> TranslateError {
    TranslateError::InvalidPattern(message.to_string())
}
