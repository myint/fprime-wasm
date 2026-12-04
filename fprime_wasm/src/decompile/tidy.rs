//! Turn the executor's output into code a person would write.
//!
//! The executor emits one labeled block per Wasm block and a `break` per branch, which is
//! faithful and unreadable. These passes rewrite `if c { break 'b } rest` into
//! `if !c { rest }`, drop blocks nothing breaks out of, and remove the stores and
//! temporaries that only fed values the executor already folded.

use super::ast::*;
use super::module::{BinOp, Ty};
use super::sym::{self, BufId, CallId, S, Sym, VarId};
use std::collections::{HashMap, HashSet};

/// Replace each [`Stmt::Edge`] with the assignments it carries.
pub fn expand_edges(body: &mut Vec<Stmt>, edges: &[Vec<Stmt>]) {
    let mut out = Vec::with_capacity(body.len());
    for mut stmt in body.drain(..) {
        if let Stmt::Edge(e) = stmt {
            let mut carried = edges[e].clone();
            expand_edges(&mut carried, edges);
            out.extend(carried);
            continue;
        }
        for child in stmt.children_mut() {
            expand_edges(child, edges);
        }
        out.push(stmt);
    }
    *body = out;
}

/// Whether `a` and `b` are the same statements, comparing values with [`sym::equal`]:
/// spelling them out (`Debug`) or `==` would take time exponential in how often a value
/// reuses another.
fn same_stmts(a: &[Stmt], b: &[Stmt]) -> bool {
    fn values(a: &[S], b: &[S]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| sym::equal(x, y))
    }
    fn place(a: &Place, b: &Place) -> bool {
        match (a, b) {
            (Place::Dyn(p, o), Place::Dyn(q, n)) => o == n && sym::equal(p, q),
            (Place::Dyn(..), _) | (_, Place::Dyn(..)) => false,
            _ => a == b,
        }
    }
    fn stmt(a: &Stmt, b: &Stmt) -> bool {
        use Stmt::*;
        match (a, b) {
            (Let(v, x), Let(w, y)) | (Assign(v, x), Assign(w, y)) => v == w && sym::equal(x, y),
            (Load(v, p, k), Load(w, q, j)) => v == w && k == j && place(p, q),
            (Store(p, t, n, x), Store(q, u, m, y)) => {
                t == u && n == m && place(p, q) && sym::equal(x, y)
            }
            (Host(c), Host(d)) => c == d,
            (If(c, x1, x2), If(d, y1, y2)) => {
                sym::equal(c, d) && same_stmts(x1, y1) && same_stmts(x2, y2)
            }
            (Block(l, x), Block(m, y)) | (Loop(l, x), Loop(m, y)) => l == m && same_stmts(x, y),
            (For(l, v, c, x), For(m, w, d, y)) => l == m && v == w && c == d && same_stmts(x, y),
            (Break(l), Break(m)) | (Continue(l), Continue(m)) => l == m,
            (Return(x), Return(y)) => values(x, y),
            (Panic(x), Panic(y)) => x == y,
            (Exit(x), Exit(y)) => sym::equal(x, y),
            (Trap(x), Trap(y)) => x == y,
            (Edge(x), Edge(y)) => x == y,
            (Match(c, x, xd), Match(d, y, yd)) => {
                sym::equal(c, d)
                    && x.len() == y.len()
                    && x.iter()
                        .zip(y)
                        .all(|((k, xs), (j, ys))| k == j && same_stmts(xs, ys))
                    && same_stmts(xd, yd)
            }
            (Call(f, x, v), Call(g, y, w)) => f == g && v == w && values(x, y),
            (GlobalSet(g, x), GlobalSet(h, y)) => g == h && sym::equal(x, y),
            (Intrinsic(v, n, x), Intrinsic(w, m, y)) => v == w && n == m && values(x, y),
            _ => false,
        }
    }
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| stmt(x, y))
}

/// `memory` is the linear memory the module declares, in bytes: a store past it traps,
/// which is something the sequence does, not a value to fold away.
pub fn tidy(body: &mut Vec<Stmt>, calls: &[HostCall], vars: &mut Vec<Var>, memory: u64) {
    for _ in 0..8 {
        let before = body.clone();
        simplify(body);
        // Returning from inside a loop that ends the function is leaving the loop.
        if let Some(Stmt::Loop(l, looped)) = body.last_mut() {
            let l = *l;
            returns_to_breaks(looped, l);
        }
        dead_stores(body, calls, memory);
        dead_vars(body, calls);
        if same_stmts(body, &before) {
            break;
        }
    }
    // Only once nothing else would turn those breaks into an `else`.
    tail_returns(body);
    flag_early_exits(body, calls, vars);
    let refs = refs(body, calls);
    counted_loops(body, calls, vars, &refs);
    test_first(body);
    finish_loops(body);
    // `return;` at the very end of a function says nothing.
    while matches!(body.last(), Some(Stmt::Return(r)) if r.is_empty()) {
        body.pop();
    }
}

/// A Rust `loop` repeats at its end: drop the `continue` that says so.
fn finish_loops(stmts: &mut [Stmt]) {
    for stmt in stmts {
        if let Stmt::Loop(label, inner) = stmt {
            strip_tail(inner, *label, true);
        }
        for child in stmt.children_mut() {
            finish_loops(child);
        }
    }
}

/// `stmts` ends the function, so leaving a block at its end is returning: write
/// `break 'b` as `return`, and the block goes. A `return;` at the end says nothing.
fn tail_returns(stmts: &mut Vec<Stmt>) {
    while matches!(stmts.last(), Some(Stmt::Return(r)) if r.is_empty()) {
        stmts.pop();
    }
    match stmts.last_mut() {
        Some(Stmt::Block(label, inner)) => {
            let label = *label;
            let mut inner = std::mem::take(inner);
            breaks_to_returns(&mut inner, label);
            stmts.pop();
            stmts.extend(inner);
            tail_returns(stmts);
        }
        Some(Stmt::If(_, a, b)) => {
            tail_returns(a);
            tail_returns(b);
            // An `if` that was only `return`s does nothing, as in [`simplify`]. A host
            // call its condition reads is a statement of its own, and stays.
            if a.is_empty() && b.is_empty() {
                stmts.pop();
                tail_returns(stmts);
            }
        }
        Some(Stmt::Match(_, arms, default)) => {
            for (_, arm) in arms {
                tail_returns(arm);
            }
            tail_returns(default);
        }
        _ => {}
    }
    tail_guards(stmts);
}

/// In `stmts` that end the function, `if c { …; return } rest` is
/// `if c { … } else { rest }`, as [`hoist_else`] does for a `break`; and
/// `if c { return } rest` is `if !c { rest }`, joined by `&&` to an `if` that is all of
/// `rest`.
fn tail_guards(stmts: &mut Vec<Stmt>) {
    for i in (0..stmts.len().saturating_sub(1)).rev() {
        let Stmt::If(_, then, els) = &stmts[i] else {
            continue;
        };
        if !els.is_empty() || !matches!(then.last(), Some(Stmt::Return(r)) if r.is_empty()) {
            continue;
        }
        let rest: Vec<Stmt> = stmts.drain(i + 1..).collect();
        let Some(Stmt::If(c, mut then, _)) = stmts.pop() else {
            unreachable!("checked above")
        };
        then.pop();
        stmts.push(if !then.is_empty() {
            Stmt::If(c, then, rest)
        } else if let [Stmt::If(c2, inner, e2)] = rest.as_slice()
            && e2.is_empty()
            && let Some(both) = sym::and_then(sym::eqz(c.clone()), c2.clone())
        {
            Stmt::If(both, inner.clone(), vec![])
        } else {
            Stmt::If(sym::eqz(c), rest, vec![])
        });
    }
}

/// A block left only from inside one loop in it, `'b: { pre; loop { ..break 'b.. } tail }`,
/// is the loop setting a flag: `pre; let mut found = false; loop { ..found = true; break..
/// } if !found { tail }`. That is how a person writes "skip `tail` if the loop found
/// something", as Rust's loops have no `else`.
fn flag_early_exits(stmts: &mut Vec<Stmt>, calls: &[HostCall], vars: &mut Vec<Var>) {
    for stmt in stmts.iter_mut() {
        for child in stmt.children_mut() {
            flag_early_exits(child, calls, vars);
        }
    }
    let mut i = 0;
    while i < stmts.len() {
        let Stmt::Block(b, body) = &stmts[i] else {
            i += 1;
            continue;
        };
        let b = *b;
        let leaving: Vec<usize> = (0..body.len())
            .filter(|&j| mentions_label(std::slice::from_ref(&body[j]), b))
            .collect();
        let [j] = leaving[..] else {
            i += 1;
            continue;
        };
        // A `break 'b` that carries values into the merge after the block (assignments
        // right before it, as the tail's end has too) stays: Rust cannot see that the
        // flag being set means the variable was, and rejects the read as possibly
        // uninitialised.
        if !matches!(body[j], Stmt::Loop(..))
            || j + 1 == body.len()
            || carries(&body[j], b)
            || reads_loop_result(body, j, calls)
        {
            i += 1;
            continue;
        }
        let Stmt::Block(_, mut body) = stmts.remove(i) else {
            unreachable!("checked above")
        };
        let tail: Vec<Stmt> = body.drain(j + 1..).collect();
        let Some(Stmt::Loop(l, mut looped)) = body.pop() else {
            unreachable!("checked above")
        };
        let flag = vars.len();
        vars.push(Var {
            ty: Ty::I32,
            kind: VarKind::Flag,
        });
        set_and_break(&mut looped, b, flag, l);
        let read = sym::eqz(std::rc::Rc::new(Sym::Var(flag, Ty::I32)));
        // Ahead of the assignments that start the loop, which [`counted_loops`] reads
        // as its counter's first value.
        let at = body.len()
            - body
                .iter()
                .rev()
                .take_while(|s| matches!(s, Stmt::Assign(..)))
                .count();
        body.insert(at, Stmt::Let(flag, sym::i32c(0)));
        body.push(Stmt::Loop(l, looped));
        body.push(Stmt::If(read, tail, vec![]));
        let n = body.len();
        stmts.splice(i..i, body);
        i += n;
    }
}

/// Whether the statements after the loop `body[j]` read something the loop binds (a
/// variable, a host call's result) and nothing ahead of it in `body` does. Only the
/// loop's normal exit is sure to have bound it, and once the early exits reach those
/// statements too, past a flag, Rust rejects the read as possibly uninitialised.
fn reads_loop_result(body: &[Stmt], j: usize, calls: &[HostCall]) -> bool {
    let before: HashSet<Bound> = bound_in(&body[..j], calls).into_iter().collect();
    let read = refs(&body[j + 1..], calls);
    bound_in(std::slice::from_ref(&body[j]), calls)
        .iter()
        .any(|b| !before.contains(b) && read.contains_key(b))
}

/// Whether a `break 'to` in `stmt` has assignments to a merge variable right before it.
fn carries(stmt: &Stmt, to: LabelId) -> bool {
    stmt.children().iter().any(|list| {
        list.iter().enumerate().any(|(k, s)| {
            matches!(s, Stmt::Break(l) if *l == to)
                && list[..k]
                    .iter()
                    .rev()
                    .take_while(|p| matches!(p, Stmt::Assign(..) | Stmt::Let(..)))
                    .any(|p| matches!(p, Stmt::Assign(..)))
        }) || list.iter().any(|s| carries(s, to))
    })
}

/// Every `break 'from` in `stmts` as `flag = 1; break 'to`.
fn set_and_break(stmts: &mut Vec<Stmt>, from: LabelId, flag: VarId, to: LabelId) {
    let mut out = Vec::with_capacity(stmts.len());
    for mut stmt in stmts.drain(..) {
        if let Stmt::Break(l) = stmt
            && l == from
        {
            out.push(Stmt::Assign(flag, sym::i32c(1)));
            out.push(Stmt::Break(to));
            continue;
        }
        for child in stmt.children_mut() {
            set_and_break(child, from, flag, to);
        }
        out.push(stmt);
    }
    *stmts = out;
}

/// Every `break 'from` in `stmts` as `return;`.
fn breaks_to_returns(stmts: &mut [Stmt], from: LabelId) {
    for stmt in stmts {
        if let Stmt::Break(l) = stmt
            && *l == from
        {
            *stmt = Stmt::Return(vec![]);
        }
        for child in stmt.children_mut() {
            breaks_to_returns(child, from);
        }
    }
}

/// Every `return;` in `stmts` as `break 'to`.
fn returns_to_breaks(stmts: &mut [Stmt], to: LabelId) {
    for stmt in stmts {
        if let Stmt::Return(values) = stmt
            && values.is_empty()
        {
            *stmt = Stmt::Break(to);
        }
        for child in stmt.children_mut() {
            returns_to_breaks(child, to);
        }
    }
}

/// Every `break 'from` in `stmts` as `break 'to`.
fn retarget(stmts: &mut [Stmt], from: LabelId, to: LabelId) {
    for stmt in stmts {
        if let Stmt::Break(l) = stmt
            && *l == from
        {
            *l = to;
        }
        for child in stmt.children_mut() {
            retarget(child, from, to);
        }
    }
}

/// How often each variable is read or assigned.
fn var_refs(body: &[Stmt], calls: &[HostCall]) -> HashMap<VarId, usize> {
    let mut refs = var_uses(body, calls);
    walk(body, &mut |stmt| {
        if let Stmt::Assign(v, _) = stmt {
            *refs.entry(*v).or_default() += 1;
        }
    });
    refs
}

/// Something a statement binds and others read: a variable, or what a host call returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Bound {
    Var(VarId),
    Status(CallId),
    Buf(BufId),
}

/// How often each binding is read, or (a variable) assigned.
pub fn refs(stmts: &[Stmt], calls: &[HostCall]) -> HashMap<Bound, usize> {
    let mut refs: HashMap<Bound, usize> = HashMap::new();
    walk(stmts, &mut |stmt| {
        if let Stmt::Assign(v, _) = stmt {
            *refs.entry(Bound::Var(*v)).or_default() += 1;
        }
        values(stmt, calls, &mut |s| {
            s.walk_counted(&mut |x, n| {
                let bound = match x {
                    Sym::Var(v, _) => Bound::Var(*v),
                    Sym::Status(c) => Bound::Status(*c),
                    Sym::Value(b, ..) | Sym::Raw(b, ..) => Bound::Buf(*b),
                    _ => return,
                };
                let r = refs.entry(bound).or_default();
                *r = r.saturating_add(n);
            })
        });
    });
    refs
}

/// Everything `stmts` binds.
fn bound_in(stmts: &[Stmt], calls: &[HostCall]) -> Vec<Bound> {
    let mut out = Vec::new();
    walk(stmts, &mut |stmt| match stmt {
        Stmt::Assign(v, _) | Stmt::Let(v, _) | Stmt::Load(v, ..) | Stmt::Intrinsic(Some(v), ..) => {
            out.push(Bound::Var(*v))
        }
        Stmt::Call(_, _, results) => out.extend(results.iter().map(|v| Bound::Var(*v))),
        Stmt::Host(c) => {
            out.push(Bound::Status(*c));
            match &calls[*c].kind {
                HostKind::Telemetry { value, time, .. } => {
                    out.extend([Bound::Buf(*value), Bound::Buf(*time)])
                }
                HostKind::Parameter { value, .. } | HostKind::Time(value) => {
                    out.push(Bound::Buf(*value))
                }
                HostKind::SerialRecv { data, .. } => out.push(Bound::Buf(*data)),
                _ => {}
            }
        }
        _ => {}
    });
    out
}

/// Iterations a counted loop is run for, at most, to find what its counter takes.
const MAX_TRIPS: i64 = 1 << 20;

/// Find the loops LLVM compiled from a `for` over a range, and write them as one.
///
/// A range loop arrives tested at the bottom, with its counter rewritten however LLVM
/// liked (`for _ in 0..5` counts down from 5):
///
/// ```text
/// v = a; loop { body; if c(v) { v = next(v); continue } break }
/// ```
///
/// When `c` and `next` depend on `v` alone, running them from `a` gives every value the
/// counter takes. If those step evenly and nothing but the loop touches `v`, the loop
/// is `for v in …`, whatever `c` and `next` were spelled as.
fn counted_loops(
    stmts: &mut Vec<Stmt>,
    calls: &[HostCall],
    vars: &[Var],
    refs: &HashMap<Bound, usize>,
) {
    for stmt in stmts.iter_mut() {
        for child in stmt.children_mut() {
            counted_loops(child, calls, vars, refs);
        }
    }
    let mut i = 0;
    while i < stmts.len() {
        if let Some((init, var, counted)) = counted_loop(stmts, i, calls, vars, refs) {
            let Stmt::Loop(label, mut inner) = stmts.remove(i) else {
                unreachable!("checked to be a loop")
            };
            // The test and the step: the range says both now.
            inner.truncate(inner.len() - 2);
            stmts.insert(i, Stmt::For(label, var, counted, inner));
            stmts.remove(init);
            continue;
        }
        i += 1;
    }
}

/// The loop at `stmts[i]` as a counted one: where its counter is set, the counter, and
/// the values it takes.
fn counted_loop(
    stmts: &[Stmt],
    i: usize,
    calls: &[HostCall],
    vars: &[Var],
    refs: &HashMap<Bound, usize>,
) -> Option<(usize, VarId, Counted)> {
    let Stmt::Loop(label, inner) = &stmts[i] else {
        return None;
    };
    let [body @ .., Stmt::If(cond, then, els), Stmt::Break(out)] = inner.as_slice() else {
        return None;
    };
    if out != label || !els.is_empty() {
        return None;
    }
    let [temps @ .., Stmt::Assign(var, next), Stmt::Continue(again)] = then.as_slice() else {
        return None;
    };
    if again != label {
        return None;
    }
    let var = *var;
    // `let t0 = v0 + -1; v0 = t0;`: the step through temporaries.
    let mut next = next.clone();
    for stmt in temps.iter().rev() {
        let Stmt::Let(t, value) = stmt else {
            return None;
        };
        next = substitute_var(&next, *t, value);
    }
    // The body neither repeats the loop some other way nor changes the counter.
    let mut other = false;
    walk(body, &mut |s| match s {
        Stmt::Continue(l) => other |= l == label,
        Stmt::Assign(v, _) => other |= *v == var,
        _ => {}
    });
    if other {
        return None;
    }
    // Where the counter starts: a constant, with nothing between that and the loop
    // touching it.
    let mut init = None;
    for j in (0..i).rev() {
        if let Stmt::Assign(v, start) = &stmts[j]
            && *v == var
        {
            init = Some((j, start.clone()));
            break;
        }
        if var_refs(std::slice::from_ref(&stmts[j]), calls).contains_key(&var) {
            return None;
        }
    }
    let (init, start) = init?;
    start.as_i64()?;
    // Nothing outside the loop reads the counter: it is gone once the loop is a `for`.
    let local = self::refs(&stmts[init..=i], calls);
    if refs.get(&Bound::Var(var)) != local.get(&Bound::Var(var)) {
        return None;
    }
    // Nor anything else the body binds: Rust holds that a `for` may not run at all, so
    // a binding the body assigns would be possibly-uninitialised after it, where the
    // bottom-tested loop always ran once. A flag is set before the loop.
    if bound_in(body, calls).iter().any(|b| {
        refs.get(b) != local.get(b) && !matches!(b, Bound::Var(v) if vars[*v].kind == VarKind::Flag)
    }) {
        return None;
    }
    let depends_on_var_alone = |s: &S| {
        !s.any(&|x| match x {
            Sym::Var(v, _) => *v != var,
            Sym::I32(_) | Sym::I64(_) => false,
            Sym::Un(..) | Sym::Bin(..) | Sym::Select(..) | Sym::Bswap(..) => false,
            _ => true,
        })
    };
    if !depends_on_var_alone(cond) || !depends_on_var_alone(&next) {
        return None;
    }

    let mut current = start;
    let first = current.as_i64()?;
    let mut last = first;
    let mut step = None;
    let mut trips = 1;
    loop {
        let go = substitute_var(cond, var, &current).as_i64()?;
        if go == 0 {
            break;
        }
        current = substitute_var(&next, var, &current);
        let value = current.as_i64()?;
        let delta = value.checked_sub(last)?;
        if delta == 0 || *step.get_or_insert(delta) != delta {
            return None;
        }
        last = value;
        trips += 1;
        if trips > MAX_TRIPS {
            return None;
        }
    }
    // A loop that never repeats is not a range worth the name. `step_by` takes a
    // `usize`, 32 bits on the target, and the trip count must fit too.
    let step = step?;
    if step.unsigned_abs() > u64::from(u32::MAX) || last.checked_sub(first).is_none() {
        return None;
    }
    Some((init, var, Counted { first, last, step }))
}

/// `s` with variable `var` (of whatever type) replaced by `to`.
fn substitute_var(s: &S, var: VarId, to: &S) -> S {
    let mut found = None;
    s.walk(&mut |x| {
        if let Sym::Var(v, _) = x
            && *v == var
        {
            found = Some(x.clone());
        }
    });
    match found {
        Some(from) => s.substitute(&from, to),
        None => s.clone(),
    }
}

/// A loop that still tests at the bottom, `body; if c { step; continue } break`, as the
/// loop a person writes: `body; if !c { break } step`.
fn test_first(stmts: &mut [Stmt]) {
    for stmt in stmts.iter_mut() {
        for child in stmt.children_mut() {
            test_first(child);
        }
        let Stmt::Loop(label, inner) = stmt else {
            continue;
        };
        let label = *label;
        let n = inner.len();
        let tail = match &inner[..] {
            [.., Stmt::If(_, then, els), Stmt::Break(out)] => {
                *out == label
                    && els.is_empty()
                    && matches!(then.last(), Some(Stmt::Continue(l)) if *l == label)
            }
            _ => false,
        };
        if !tail {
            continue;
        }
        inner.pop();
        let Some(Stmt::If(c, then, _)) = inner.pop() else {
            unreachable!("checked above")
        };
        debug_assert_eq!(inner.len(), n - 2);
        inner.push(Stmt::If(sym::eqz(c), vec![Stmt::Break(label)], vec![]));
        inner.extend(then);
    }
}

fn mentions_label(stmts: &[Stmt], label: LabelId) -> bool {
    stmts.iter().any(|s| match s {
        Stmt::Break(l) | Stmt::Continue(l) => *l == label,
        other => other.children().iter().any(|c| mentions_label(c, label)),
    })
}

fn continues(stmts: &[Stmt], label: LabelId) -> bool {
    stmts.iter().any(|s| match s {
        Stmt::Continue(l) => *l == label,
        other => other.children().iter().any(|c| continues(c, label)),
    })
}

/// Remove `break 'label` where it is the last thing before the end of the labeled body
/// anyway.
fn strip_tail(stmts: &mut Vec<Stmt>, label: LabelId, continuing: bool) {
    let target = |s: &Stmt| match s {
        Stmt::Break(l) => !continuing && *l == label,
        Stmt::Continue(l) => continuing && *l == label,
        _ => false,
    };
    if stmts.last().is_some_and(target) {
        stmts.pop();
        return;
    }
    if let Some(last) = stmts.last_mut() {
        match last {
            Stmt::If(_, a, b) => {
                strip_tail(a, label, continuing);
                strip_tail(b, label, continuing);
            }
            Stmt::Block(_, body) => strip_tail(body, label, continuing),
            Stmt::Match(_, arms, default) => {
                for (_, arm) in arms {
                    strip_tail(arm, label, continuing);
                }
                strip_tail(default, label, continuing);
            }
            _ => {}
        }
    }
}

fn ends_with_break(stmts: &[Stmt], label: LabelId) -> bool {
    matches!(stmts.last(), Some(Stmt::Break(l)) if *l == label)
}

/// [`hoist_else`] here and in the arms of a trailing `if`, which end where the
/// labeled body ends.
fn hoist_tail(body: &mut Vec<Stmt>, label: LabelId) -> bool {
    let mut changed = hoist_else(body, label);
    if let Some(Stmt::If(_, a, b)) = body.last_mut() {
        changed |= hoist_tail(a, label);
        changed |= hoist_tail(b, label);
    }
    changed
}

/// `if c { …; break 'l } rest` inside `'l` is `if c { … } else { rest }`.
fn hoist_else(body: &mut Vec<Stmt>, label: LabelId) -> bool {
    for i in 0..body.len() {
        if i + 1 >= body.len() {
            break;
        }
        let Stmt::If(_, then, els) = &body[i] else {
            continue;
        };
        if !els.is_empty() || !ends_with_break(then, label) {
            continue;
        }
        let rest: Vec<Stmt> = body.drain(i + 1..).collect();
        let Stmt::If(c, mut then, _) = body.pop().expect("the if") else {
            unreachable!()
        };
        then.pop();
        body.push(if then.is_empty() {
            Stmt::If(sym::eqz(c), rest, vec![])
        } else {
            Stmt::If(c, then, rest)
        });
        return true;
    }
    false
}

fn simplify(body: &mut Vec<Stmt>) {
    simplify_list(body, false);
}

/// [`simplify`], where `looped` says `body` is a loop's: the code after a `match` there
/// is the loop's step and test, which `test_first`, `counted_loops` and render's `while`
/// look for at the end of the body, so it stays out of the `match`.
fn simplify_list(body: &mut Vec<Stmt>, looped: bool) {
    let mut out: Vec<Stmt> = Vec::with_capacity(body.len());
    for stmt in body.drain(..) {
        if out.last().is_some_and(Stmt::diverges) {
            // Unreachable.
            break;
        }
        match stmt {
            Stmt::Block(label, mut inner) => {
                simplify(&mut inner);
                // Leaving a loop that ends the block is leaving the block: say so of the
                // loop, and the block may go.
                if let Some(Stmt::Loop(l, looped)) = inner.last_mut() {
                    let l = *l;
                    retarget(looped, label, l);
                }
                loop {
                    strip_tail(&mut inner, label, false);
                    let sunk = sink_blocks(&mut inner, label);
                    if !hoist_tail(&mut inner, label) && !sunk {
                        break;
                    }
                    simplify(&mut inner);
                }
                if mentions_label(&inner, label) {
                    out.push(Stmt::Block(label, inner));
                } else {
                    out.extend(inner);
                }
            }
            Stmt::Loop(label, mut inner) => {
                simplify_list(&mut inner, true);
                // The trailing `continue` stays until [`finish_loops`]: it is what says
                // this repeats.
                if continues(&inner, label) {
                    out.push(Stmt::Loop(label, inner));
                } else {
                    // Never repeats: a block, which may simplify further.
                    let mut block = vec![Stmt::Block(label, inner)];
                    simplify(&mut block);
                    out.extend(block);
                }
            }
            Stmt::If(c, mut a, mut b) => {
                simplify(&mut a);
                simplify(&mut b);
                if a.is_empty() && b.is_empty() {
                    continue;
                }
                if a.is_empty() {
                    out.push(Stmt::If(sym::eqz(c), b, a));
                } else if b.is_empty()
                    && let [Stmt::If(c2, inner, e2)] = a.as_slice()
                    && e2.is_empty()
                    && let Some(both) = sym::and_then(c.clone(), c2.clone())
                {
                    // `if a { if b { x } }` is `if a && b { x }`.
                    out.push(Stmt::If(both, inner.clone(), vec![]));
                } else {
                    out.push(Stmt::If(c, a, b));
                }
            }
            Stmt::Match(s, arms, mut default) => {
                let arms = arms
                    .into_iter()
                    .map(|(cases, mut arm)| {
                        simplify(&mut arm);
                        (cases, arm)
                    })
                    .collect();
                simplify(&mut default);
                out.push(Stmt::Match(s, arms, default));
            }
            Stmt::Assign(v, value) if *value == Sym::Var(v, value.ty()) => {}
            other => out.push(other),
        }
    }
    if !looped {
        sink_into_default(&mut out);
    }
    *body = out;
}

/// Whether control can run off the end of `stmts`. Conservative: `true` unless the
/// last statement, or every way through it, jumps.
fn falls_through(stmts: &[Stmt]) -> bool {
    match stmts.last() {
        None => true,
        Some(s) if s.diverges() => false,
        Some(Stmt::If(_, a, b)) => falls_through(a) || falls_through(b),
        Some(Stmt::Match(_, arms, default)) => {
            arms.iter().any(|(_, a)| falls_through(a)) || falls_through(default)
        }
        _ => true,
    }
}

/// How often `stmts` break out to `label`, and whether any of them is inside a loop.
fn breaks_to(stmts: &[Stmt], label: LabelId, in_loop: bool, n: &mut usize, looped: &mut bool) {
    for stmt in stmts {
        if let Stmt::Break(l) = stmt
            && *l == label
        {
            *n += 1;
            *looped |= in_loop;
        }
        let deeper = in_loop || matches!(stmt, Stmt::Loop(..) | Stmt::For(..));
        for child in stmt.children() {
            breaks_to(child, label, deeper, n, looped);
        }
    }
}

/// `'c: { ..break 'c.. } rest`, inside block `'parent` where `rest` runs to its end, with
/// one `break 'c` and an end of `'c` that is never reached: `rest` belongs where that
/// `break` is, and `'c` goes. This is how a `match` arrives, a jump table out of
/// nested blocks with each arm's code after its block.
fn sink_blocks(stmts: &mut Vec<Stmt>, parent: LabelId) -> bool {
    let mut changed = false;
    let mut i = 0;
    while i + 1 < stmts.len() {
        let Stmt::Block(c, inner) = &stmts[i] else {
            i += 1;
            continue;
        };
        let c = *c;
        let (mut n, mut looped) = (0, false);
        breaks_to(inner, c, false, &mut n, &mut looped);
        // Not into a loop: the code would repeat with it, read as though it did.
        if n != 1 || looped || falls_through(inner) {
            i += 1;
            continue;
        }
        let mut rest: Vec<Stmt> = stmts.drain(i + 1..).collect();
        if falls_through(&rest) {
            // Running off the end of `rest` was leaving `'parent`.
            rest.push(Stmt::Break(parent));
        }
        let Some(Stmt::Block(_, mut inner)) = stmts.pop() else {
            unreachable!("checked above")
        };
        let mut rest = Some(rest);
        replace_break(&mut inner, c, &mut rest);
        debug_assert!(rest.is_none(), "the one `break 'c`");
        stmts.extend(inner);
        changed = true;
    }
    changed
}

/// The `break 'label` in `stmts` as `with`, taken.
fn replace_break(stmts: &mut Vec<Stmt>, label: LabelId, with: &mut Option<Vec<Stmt>>) {
    let mut out = Vec::with_capacity(stmts.len());
    for mut stmt in stmts.drain(..) {
        if let Stmt::Break(l) = stmt
            && l == label
            && let Some(code) = with.take()
        {
            out.extend(code);
            continue;
        }
        for child in stmt.children_mut() {
            replace_break(child, label, with);
        }
        out.push(stmt);
    }
    *stmts = out;
}

/// `match s { arms }` followed by `rest`, where every arm but one jumps: `rest` runs
/// only after that one, so it belongs at that arm's end, as [`hoist_else`] does for an
/// `if`.
fn sink_into_default(stmts: &mut Vec<Stmt>) {
    for i in 0..stmts.len().saturating_sub(1) {
        let Stmt::Match(_, arms, default) = &stmts[i] else {
            continue;
        };
        let open: Vec<usize> = arms
            .iter()
            .map(|(_, a)| a)
            .chain([default])
            .enumerate()
            .filter(|(_, a)| falls_through(a))
            .map(|(k, _)| k)
            .collect();
        let [k] = open[..] else {
            continue;
        };
        let rest: Vec<Stmt> = stmts.drain(i + 1..).collect();
        let Stmt::Match(_, arms, default) = &mut stmts[i] else {
            unreachable!("checked above")
        };
        match arms.get_mut(k) {
            Some((_, arm)) => arm.extend(rest),
            None => default.extend(rest),
        }
        return;
    }
}

// ---------------------------------------------------------------------------------------
// Visiting values

/// Every value a statement uses directly (not those of nested statements).
pub fn values(stmt: &Stmt, calls: &[HostCall], f: &mut dyn FnMut(&S)) {
    match stmt {
        Stmt::Let(_, v) | Stmt::Assign(_, v) | Stmt::Exit(v) | Stmt::GlobalSet(_, v) => f(v),
        Stmt::Load(_, place, _) => place_values(place, f),
        Stmt::Store(place, _, _, v) => {
            place_values(place, f);
            f(v);
        }
        Stmt::If(c, ..) | Stmt::Match(c, ..) => f(c),
        Stmt::Return(vs) | Stmt::Call(_, vs, _) | Stmt::Intrinsic(_, _, vs) => {
            vs.iter().for_each(&mut *f)
        }
        Stmt::Host(c) => host_values(&calls[*c].kind, f),
        _ => {}
    }
}

fn place_values(place: &Place, f: &mut dyn FnMut(&S)) {
    if let Place::Dyn(p, _) = place {
        f(p);
    }
}

pub fn host_values(kind: &HostKind, f: &mut dyn FnMut(&S)) {
    fn arg(a: &Arg, f: &mut dyn FnMut(&S)) {
        match a {
            Arg::Lit(_) | Arg::Str(_) | Arg::Enum(..) => {}
            Arg::Sym(s, _) => f(s),
            Arg::Array(items) => items.iter().for_each(|i| arg(i, f)),
            Arg::Struct(_, fields) => fields.iter().for_each(|(_, i)| arg(i, f)),
            Arg::Cond(c, a, b) => {
                f(c);
                arg(a, f);
                arg(b, f);
            }
        }
    }
    match kind {
        HostKind::Command { args, .. } => args.iter().for_each(|a| arg(a, f)),
        HostKind::RawCommand(bytes) => bytes.iter().for_each(&mut *f),
        HostKind::Sleep { us, .. } => f(us),
        HostKind::SerialSend { port, value, .. } => {
            f(port);
            value.iter().for_each(&mut *f);
        }
        HostKind::SerialRecv { port, .. } => f(port),
        HostKind::Raw { args, .. } => args.iter().for_each(&mut *f),
        _ => {}
    }
}

pub fn walk(stmts: &[Stmt], f: &mut dyn FnMut(&Stmt)) {
    for s in stmts {
        f(s);
        for child in s.children() {
            walk(child, f);
        }
    }
}

fn retain_deep(stmts: &mut Vec<Stmt>, keep: &dyn Fn(&Stmt) -> bool) {
    stmts.retain(keep);
    for s in stmts.iter_mut() {
        for child in s.children_mut() {
            retain_deep(child, keep);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Dead code

/// A byte range of memory a statement reads or writes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Span {
    Abs(u32, u32),
    Frame(u32, i32, i32),
    /// Anywhere.
    Any,
}

impl Span {
    /// A pointer known only to be into frame `f` (`frames` tells) may reach any of it.
    fn of(place: &Place, bytes: u32, frames: &Frames) -> Span {
        match place {
            Place::Abs(a) => Span::Abs(*a, a.saturating_add(bytes)),
            Place::Frame(f, o) => Span::Frame(*f, *o, o.saturating_add(bytes as i32)),
            Place::Dyn(p, _) => match frames.of(p, 0) {
                Some(f) => Span::Frame(f, i32::MIN, i32::MAX),
                None => Span::Any,
            },
        }
    }

    fn overlaps(&self, other: &Span) -> bool {
        match (self, other) {
            (Span::Any, _) | (_, Span::Any) => true,
            (Span::Abs(a, b), Span::Abs(c, d)) => a < d && c < b,
            (Span::Frame(f, a, b), Span::Frame(g, c, d)) => f == g && a < d && c < b,
            _ => false,
        }
    }
}

/// Which frame a pointer points into, from the values the body binds its variables to:
/// what `exec` knew when it kept the access in one frame, recovered after the fact.
struct Frames {
    /// Each variable bound only by `let`s and assignments, and the values they give it.
    values: HashMap<VarId, Vec<S>>,
}

impl Frames {
    fn new(body: &[Stmt]) -> Frames {
        let mut values: HashMap<VarId, Vec<S>> = HashMap::new();
        let mut opaque: HashSet<VarId> = HashSet::new();
        walk(body, &mut |stmt| match stmt {
            Stmt::Let(v, value) | Stmt::Assign(v, value) => {
                values.entry(*v).or_default().push(value.clone())
            }
            Stmt::Load(v, ..) | Stmt::Intrinsic(Some(v), ..) | Stmt::For(_, v, ..) => {
                opaque.insert(*v);
            }
            Stmt::Call(_, _, results) => opaque.extend(results.iter().copied()),
            _ => {}
        });
        values.retain(|v, _| !opaque.contains(v));
        Frames { values }
    }

    fn of(&self, pointer: &Sym, depth: u32) -> Option<u32> {
        if depth > 8 {
            return None;
        }
        match pointer {
            Sym::Sp(f, _) => Some(*f),
            Sym::Bin(Ty::I32, BinOp::Add | BinOp::Sub, x, c) if c.is_const() => {
                self.of(x, depth + 1)
            }
            Sym::Select(_, a, b) => {
                let f = self.of(a, depth + 1)?;
                (self.of(b, depth + 1) == Some(f)).then_some(f)
            }
            Sym::Var(v, _) => {
                let (first, rest) = self.values.get(v)?.split_first()?;
                let f = self.of(first, depth + 1)?;
                rest.iter()
                    .all(|value| self.of(value, depth + 1) == Some(f))
                    .then_some(f)
            }
            _ => None,
        }
    }
}

/// Liveness over variables and memory together: a load is live if its variable is read
/// by something live, a store if a live load reads its bytes, and what a live statement
/// reads is live in turn. Everything else is what the executor already folded.
fn dead_stores(body: &mut Vec<Stmt>, calls: &[HostCall], memory: u64) {
    let mut live_vars: HashSet<VarId> = HashSet::new();
    let mut reads: Vec<Span> = Vec::new();
    let mut escaped: HashSet<u32> = HashSet::new();
    let frames = Frames::new(body);

    fn note(s: &S, vars: &mut HashSet<VarId>, escaped: &mut HashSet<u32>) -> bool {
        let mut grew = false;
        s.walk(&mut |v| match v {
            Sym::Var(id, _) => grew |= vars.insert(*id),
            Sym::Sp(f, _) => grew |= escaped.insert(*f),
            _ => {}
        });
        grew
    }

    // Roots: whatever is not a binding, a load or a store.
    walk(body, &mut |stmt| match stmt {
        Stmt::Let(..) | Stmt::Assign(..) | Stmt::Load(..) | Stmt::Store(..) => {}
        other => values(other, calls, &mut |s| {
            note(s, &mut live_vars, &mut escaped);
        }),
    });

    let store_live = |place: &Place, bytes: u32, reads: &[Span], escaped: &HashSet<u32>| {
        if let Place::Abs(a) = place
            && u64::from(*a) + u64::from(bytes) > memory
        {
            return true;
        }
        let span = Span::of(place, bytes, &frames);
        if let Span::Frame(f, ..) = span
            && escaped.contains(&f)
        {
            return true;
        }
        matches!(place, Place::Dyn(..)) || reads.iter().any(|r| r.overlaps(&span))
    };

    loop {
        let mut grew = false;
        walk(body, &mut |stmt| match stmt {
            Stmt::Let(v, value) | Stmt::Assign(v, value) if live_vars.contains(v) => {
                grew |= note(value, &mut live_vars, &mut escaped);
            }
            Stmt::Load(v, place, kind) if live_vars.contains(v) => {
                let span = Span::of(place, kind.bytes, &frames);
                if !reads.contains(&span) {
                    reads.push(span);
                    grew = true;
                }
                if let Place::Dyn(p, _) = place {
                    grew |= note(p, &mut live_vars, &mut escaped);
                }
            }
            Stmt::Store(place, _, bytes, value) if store_live(place, *bytes, &reads, &escaped) => {
                grew |= note(value, &mut live_vars, &mut escaped);
                if let Place::Dyn(p, _) = place {
                    grew |= note(p, &mut live_vars, &mut escaped);
                }
            }
            _ => {}
        });
        if !grew {
            break;
        }
    }

    retain_deep(body, &|stmt| match stmt {
        Stmt::Let(v, _) | Stmt::Assign(v, _) | Stmt::Load(v, ..) => live_vars.contains(v),
        Stmt::Store(place, _, bytes, _) => store_live(place, *bytes, &reads, &escaped),
        _ => true,
    });
}

/// Count how often each variable is read.
pub fn var_uses(body: &[Stmt], calls: &[HostCall]) -> HashMap<VarId, usize> {
    let mut uses: HashMap<VarId, usize> = HashMap::new();
    walk(body, &mut |stmt| {
        values(stmt, calls, &mut |s| {
            s.walk_counted(&mut |v, n| {
                if let Sym::Var(id, _) = v {
                    let u = uses.entry(*id).or_default();
                    *u = u.saturating_add(n);
                }
            })
        })
    });
    uses
}

/// Drop bindings and assignments of variables nothing reads.
fn dead_vars(body: &mut Vec<Stmt>, calls: &[HostCall]) {
    loop {
        let uses = var_uses(body, calls);
        let read = |v: &VarId| uses.get(v).copied().unwrap_or(0) > 0;
        let before = count(body);
        retain_deep(body, &|stmt| match stmt {
            Stmt::Let(v, _) | Stmt::Load(v, ..) | Stmt::Assign(v, _) => read(v),
            Stmt::Intrinsic(Some(v), "memory_size", _) => read(v),
            _ => true,
        });
        if count(body) == before {
            return;
        }
    }
}

fn count(body: &[Stmt]) -> usize {
    let mut n = 0;
    walk(body, &mut |_| n += 1);
    n
}
