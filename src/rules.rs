//! The shader rules of the wallpaper format, checked on naga's syntax tree.
//!
//! These rules are also what keeps a wallpaper from hanging the GPU: every loop
//! is played through here, and the total work per pixel is limited.

use naga::{
    AddressSpace, BinaryOperator, Binding, Block, BuiltIn, Expression, Function, Handle, Literal,
    LocalVariable, Module, ScalarKind, ShaderStage, Span, Statement, TypeInner, VectorSize,
};

use crate::wallpaper::{Problem, WGSL_FILE};

const MAX_ITERATIONS: u32 = 32;
/// Upper limit for the operations of one pixel, with all calls and loops written
/// out. The Windows shader compiler does exactly that, so without a limit a tiny
/// file could keep it busy for hours. The examples stay far below.
pub const MAX_WORK: u64 = 50_000;
/// Largest variable in bytes.
const MAX_TYPE_SIZE: u32 = 16 * 1024;

const KEEP: &str = "Keep the Driftwall struct, the binding and the fs_main signature exactly as in the wallpaper prompt.";
const LOOP_FORM: &str = "Write the loop as for (var i = 0; i < 8; i++) { ... } with fixed numbers, and do not change i inside.";

pub fn check(module: &Module, source: &str) -> Vec<Problem> {
    let mut c = Checker {
        module,
        source,
        problems: Vec::new(),
    };
    c.interface();
    c.sizes();
    c.functions();
    c.problems
}

/// Operations per pixel, counted like for `MAX_WORK`.
#[cfg(test)]
pub fn work(module: &Module, source: &str) -> u64 {
    let mut c = Checker {
        module,
        source,
        problems: Vec::new(),
    };
    c.functions().work
}

/// What one call of a function costs.
#[derive(Clone, Copy, Default)]
struct Cost {
    iterations: u32,
    work: u64,
}

impl Cost {
    fn add(self, other: Cost) -> Cost {
        Cost {
            iterations: self.iterations.saturating_add(other.iterations),
            work: self.work.saturating_add(other.work),
        }
    }

    fn max(self, other: Cost) -> Cost {
        Cost {
            iterations: self.iterations.max(other.iterations),
            // Both sides of a branch are compiled.
            work: self.work.saturating_add(other.work),
        }
    }
}

struct Checker<'a> {
    module: &'a Module,
    source: &'a str,
    problems: Vec<Problem>,
}

impl Checker<'_> {
    fn report(&mut self, span: Span, message: impl Into<String>, fix: &str) {
        let at = span.location(self.source);
        self.problems.push(Problem {
            column: at.line_position,
            ..Problem::new(WGSL_FILE, at.line_number, message, fix)
        });
    }

    fn report_at_text(&mut self, text: &str, message: impl Into<String>, fix: &str) {
        let start = self.source.find(text).unwrap_or(0) as u32;
        self.report(Span::new(start, start), message, fix);
    }

    /// Struct, binding and entry point must be the documented ones.
    fn interface(&mut self) {
        let module = self.module;
        let mut inputs = 0;
        for (handle, global) in module.global_variables.iter() {
            let span = module.global_variables.get_span(handle);
            match (&global.binding, global.space) {
                (None, AddressSpace::Private) => {}
                (Some(b), AddressSpace::Uniform) if (b.group, b.binding) == (0, 0) => {
                    inputs += 1;
                    if !self.is_input_struct(global.ty) {
                        self.report(span, "the Driftwall struct was changed", KEEP);
                    }
                }
                _ => self.report(
                    span,
                    "only @group(0) @binding(0) var<uniform> dw: Driftwall may be used as input",
                    "Remove this variable. Textures, buffers and extra bindings are not available.",
                ),
            }
        }
        if inputs == 0 {
            self.report_at_text("@fragment", "the Driftwall input is missing", KEEP);
        }
        for (handle, _) in module.overrides.iter() {
            let span = module.overrides.get_span(handle);
            self.report(
                span,
                "override values are not available",
                "Use const instead.",
            );
        }

        for entry in &module.entry_points {
            if entry.stage != ShaderStage::Fragment || entry.name != "fs_main" {
                self.report_at_text(
                    &format!("fn {}", entry.name),
                    format!("{} is not a valid entry point", entry.name),
                    "Use only @fragment fn fs_main. Driftwall supplies the vertex shader.",
                );
            }
        }
        match module.entry_points.iter().find(|e| e.name == "fs_main") {
            None => self.report_at_text("@fragment", "the entry point fs_main is missing", KEEP),
            Some(e) => {
                let f = &e.function;
                let position = matches!(f.arguments.as_slice(), [a]
                    if matches!(a.binding, Some(Binding::BuiltIn(BuiltIn::Position { .. })))
                        && self.is_vec4f(a.ty));
                let color = f.result.as_ref().is_some_and(|r| {
                    matches!(r.binding, Some(Binding::Location { location: 0, .. }))
                        && self.is_vec4f(r.ty)
                });
                if !position || !color || e.early_depth_test.is_some() {
                    self.report_at_text("fn fs_main", "the fs_main signature was changed", KEEP);
                }
            }
        }
    }

    fn is_vec4f(&self, ty: Handle<naga::Type>) -> bool {
        vector_size(&self.module.types[ty].inner) == Some(4)
    }

    fn is_input_struct(&self, ty: Handle<naga::Type>) -> bool {
        // Name and number of f32 values.
        const MEMBERS: [(&str, u32); 8] = [
            ("resolution", 2),
            ("mouse", 2),
            ("time", 1),
            ("pad0", 1),
            ("pad1", 2),
            ("color1", 4),
            ("color2", 4),
            ("color3", 4),
        ];
        let ty = &self.module.types[ty];
        let TypeInner::Struct { members, span } = &ty.inner else {
            return false;
        };
        *span == 80
            && ty.name.as_deref() == Some("Driftwall")
            && members.len() == MEMBERS.len()
            && members.iter().zip(MEMBERS).all(|(m, (name, size))| {
                m.name.as_deref() == Some(name)
                    && vector_size(&self.module.types[m.ty].inner) == Some(size)
            })
    }

    fn sizes(&mut self) {
        for (handle, ty) in self.module.types.iter() {
            let size = ty.inner.try_size(self.module.to_ctx());
            if size.is_none_or(|s| s > MAX_TYPE_SIZE) {
                self.report(
                    self.module.types.get_span(handle),
                    format!("this type is larger than {} KB", MAX_TYPE_SIZE / 1024),
                    "Use a smaller array.",
                );
            }
        }
    }

    /// Returns the cost of the entry point.
    fn functions(&mut self) -> Cost {
        // naga stores functions in call order, so the cost of a callee is known.
        let mut costs: Vec<Cost> = Vec::new();
        for (handle, function) in self.module.functions.iter() {
            let span = self.module.functions.get_span(handle);
            let cost = self.function(function, span, &costs);
            costs.push(cost);
        }
        let start = self.source.find("fn fs_main").unwrap_or(0) as u32;
        let mut total = Cost::default();
        for entry in &self.module.entry_points {
            total = self.function(&entry.function, Span::new(start, start), &costs);
        }
        total
    }

    fn function(&mut self, f: &Function, span: Span, costs: &[Cost]) -> Cost {
        let before = self.problems.len();
        let cost = self.block(f, &f.body, false, costs);
        let name = f.name.as_deref().unwrap_or("fs_main");
        // The first function above a limit is reported, its callers would only repeat it.
        if cost.iterations > MAX_ITERATIONS && self.problems.len() == before {
            self.report(
                span,
                format!(
                    "{name} runs {} loop iterations per pixel, the limit is {MAX_ITERATIONS} in total",
                    cost.iterations
                ),
                "Use fewer iterations, or combine loops.",
            );
        } else if cost.work > MAX_WORK && self.problems.len() == before {
            self.report(
                span,
                format!(
                    "{name} is too complex: about {} operations per pixel",
                    cost.work
                ),
                "Simplify it. Call helper functions less often and store results in let.",
            );
        } else {
            return cost;
        }
        Cost::default()
    }

    fn block(&mut self, f: &Function, block: &Block, in_loop: bool, costs: &[Cost]) -> Cost {
        let mut total = Cost::default();
        for (statement, &span) in block.span_iter() {
            total.work = total.work.saturating_add(1);
            total = total.add(match statement {
                Statement::Emit(range) => Cost {
                    iterations: 0,
                    work: range.clone().count() as u64,
                },
                Statement::Block(b) => self.block(f, b, in_loop, costs),
                Statement::If { accept, reject, .. } => {
                    let accept = self.block(f, accept, in_loop, costs);
                    accept.max(self.block(f, reject, in_loop, costs))
                }
                // Cases can fall through, so they simply add up.
                Statement::Switch { cases, .. } => {
                    cases.iter().fold(Cost::default(), |sum, case| {
                        sum.add(self.block(f, &case.body, in_loop, costs))
                    })
                }
                Statement::Call { function, .. } => {
                    let cost = costs.get(function.index()).copied().unwrap_or_default();
                    if in_loop && cost.iterations > 0 {
                        self.report(
                            span,
                            "this function contains a loop and is called inside a loop",
                            "Nested loops are not allowed. Move one of the loops out.",
                        );
                    }
                    cost
                }
                Statement::Loop {
                    body,
                    continuing,
                    break_if,
                } => {
                    if in_loop {
                        self.report(
                            span,
                            "nested loops are not allowed",
                            "Use a single loop, or write the inner steps out.",
                        );
                    }
                    let inside = self
                        .block(f, body, true, costs)
                        .add(self.block(f, continuing, true, costs));
                    let rounds = match break_if {
                        None => self.rounds(f, body, continuing),
                        Some(_) => None,
                    };
                    match rounds {
                        Some(n) if n <= MAX_ITERATIONS => Cost {
                            iterations: n,
                            work: inside.work.saturating_mul(n.into()),
                        },
                        Some(_) => {
                            self.report(
                                span,
                                format!("this loop runs more than {MAX_ITERATIONS} times"),
                                "Use at most 32 iterations per pixel in total.",
                            );
                            Cost::default()
                        }
                        None => {
                            self.report(span, "this loop has no fixed limit", LOOP_FORM);
                            Cost::default()
                        }
                    }
                }
                _ => Cost::default(),
            });
        }
        total
    }

    /// Plays a `for` loop through. `None` when its number of rounds is not fixed.
    ///
    /// naga turns `for (var i = 0; i < 4; i++) { body }` into a counter with a
    /// constant start value and `loop { if i < 4 {} else { break } body continuing { i = i + 1 } }`.
    fn rounds(&self, f: &Function, body: &Block, continuing: &Block) -> Option<u32> {
        let mut first = body.iter().filter(|s| !matches!(s, Statement::Emit(_)));
        let Statement::If {
            condition,
            accept,
            reject,
        } = first.next()?
        else {
            return None;
        };
        if !accept.is_empty() || !matches!(reject.first(), Some(Statement::Break)) {
            return None;
        }
        let (compare, counter, limit) = self.counter_and_number(f, *condition)?;

        let mut update = continuing
            .iter()
            .filter(|s| !matches!(s, Statement::Emit(_)));
        let (Some(Statement::Store { pointer, value }), None) = (update.next(), update.next())
        else {
            return None;
        };
        let (change, updated, step) = self.counter_and_number(f, *value)?;
        if local(f, *pointer) != Some(counter) || updated != counter {
            return None;
        }
        // Nothing else may touch the counter.
        if writes(f, &f.body, counter) != 1 {
            return None;
        }

        let mut i = self.number(
            f.expressions
                .try_get(f.local_variables[counter].init?)
                .ok()?,
        )?;
        let mut n = 0;
        loop {
            let goes_on = match compare {
                BinaryOperator::Less => i < limit,
                BinaryOperator::LessEqual => i <= limit,
                BinaryOperator::Greater => i > limit,
                BinaryOperator::GreaterEqual => i >= limit,
                BinaryOperator::NotEqual => i != limit,
                _ => return None,
            };
            if !goes_on || n > MAX_ITERATIONS {
                return Some(n);
            }
            i = match change {
                BinaryOperator::Add => i.add(step)?,
                BinaryOperator::Subtract => i.sub(step)?,
                _ => return None,
            };
            n += 1;
        }
    }

    /// Splits `i < 4` or `i + 1` into operator, variable and number.
    fn counter_and_number(
        &self,
        f: &Function,
        e: Handle<Expression>,
    ) -> Option<(BinaryOperator, Handle<LocalVariable>, Number)> {
        let Expression::Binary { op, left, right } = f.expressions[e] else {
            return None;
        };
        let Expression::Load { pointer } = f.expressions[left] else {
            return None;
        };
        Some((op, local(f, pointer)?, self.number(&f.expressions[right])?))
    }

    fn number(&self, e: &Expression) -> Option<Number> {
        match *e {
            Expression::Literal(Literal::I32(v)) => Some(Number::I32(v)),
            Expression::Literal(Literal::U32(v)) => Some(Number::U32(v)),
            Expression::Literal(Literal::F32(v)) => Some(Number::F32(v)),
            Expression::Constant(c) => {
                let init = self.module.constants[c].init;
                match self.module.global_expressions[init] {
                    // A constant cannot refer to itself, but one step is all we need.
                    Expression::Constant(_) => None,
                    ref e => self.number(e),
                }
            }
            _ => None,
        }
    }
}

/// Counts exactly like the shader does. Overflow is refused, not wrapped.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
enum Number {
    I32(i32),
    U32(u32),
    F32(f32),
}

impl Number {
    fn add(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::I32(a), Self::I32(b)) => a.checked_add(b).map(Self::I32),
            (Self::U32(a), Self::U32(b)) => a.checked_add(b).map(Self::U32),
            (Self::F32(a), Self::F32(b)) => Some(Self::F32(a + b)),
            _ => None,
        }
    }

    fn sub(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::I32(a), Self::I32(b)) => a.checked_sub(b).map(Self::I32),
            (Self::U32(a), Self::U32(b)) => a.checked_sub(b).map(Self::U32),
            (Self::F32(a), Self::F32(b)) => Some(Self::F32(a - b)),
            _ => None,
        }
    }
}

/// Number of f32 values in a scalar or vector, `None` for every other type.
fn vector_size(inner: &TypeInner) -> Option<u32> {
    let (size, scalar) = match *inner {
        TypeInner::Scalar(s) => (1, s),
        TypeInner::Vector { size, scalar } => (
            match size {
                VectorSize::Bi => 2,
                VectorSize::Tri => 3,
                VectorSize::Quad => 4,
            },
            scalar,
        ),
        _ => return None,
    };
    (scalar.kind == ScalarKind::Float && scalar.width == 4).then_some(size)
}

fn local(f: &Function, pointer: Handle<Expression>) -> Option<Handle<LocalVariable>> {
    match f.expressions[pointer] {
        Expression::LocalVariable(v) => Some(v),
        _ => None,
    }
}

/// Counts statements that write to a variable, or could through a pointer.
fn writes(f: &Function, block: &Block, v: Handle<LocalVariable>) -> usize {
    let of = |b: &Block| writes(f, b, v);
    block
        .iter()
        .map(|s| match s {
            Statement::Store { pointer, .. } => (local(f, *pointer) == Some(v)) as usize,
            Statement::Call { arguments, .. } => arguments
                .iter()
                .filter(|a| local(f, **a) == Some(v))
                .count(),
            Statement::Block(b) => of(b),
            Statement::If { accept, reject, .. } => of(accept) + of(reject),
            Statement::Switch { cases, .. } => cases.iter().map(|c| of(&c.body)).sum(),
            Statement::Loop {
                body, continuing, ..
            } => of(body) + of(continuing),
            _ => 0,
        })
        .sum()
}
