//! The graph of shared operations a block's equations come down to.
//!
//! Identical operations are one node, so a value used in ten places is
//! computed (and reasoned about) once. Nodes only ever refer to earlier
//! nodes, which makes the graph acyclic by construction and every walk
//! over it a single pass.

use std::collections::HashMap;

/// A node: its index in [`Dag::nodes`].
pub type Id = u32;

/// One operation. Reals are `f64`; a node that is a condition is either
/// true or false and is never mixed with reals ([`Dag::is_condition`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Node {
    /// A number.
    Num(f64),
    /// `true` or `false`.
    Truth(bool),
    /// The block's k-th input.
    Input(u32),
    /// The block's k-th parameter.
    Param(u32),
    /// The block's k-th state, as it was before this step.
    State(u32),
    Add(Id, Id),
    Sub(Id, Id),
    Mul(Id, Id),
    Div(Id, Id),
    Min(Id, Id),
    Max(Id, Id),
    Neg(Id),
    Abs(Id),
    Sqrt(Id),
    Floor(Id),
    Sin(Id),
    Cos(Id),
    Tanh(Id),
    Exp(Id),
    Ln(Id),
    /// `atan2(y, x)`.
    Atan2(Id, Id),
    /// `a < b`.
    Lt(Id, Id),
    /// `a <= b`.
    Le(Id, Id),
    /// `a == b`.
    Eq(Id, Id),
    And(Id, Id),
    Or(Id, Id),
    Not(Id),
    /// The second if the first holds, else the third.
    Ite(Id, Id, Id),
}

impl Node {
    /// The nodes this one reads.
    #[must_use]
    pub fn operands(self) -> ([Id; 3], usize) {
        match self {
            Self::Num(_) | Self::Truth(_) | Self::Input(_) | Self::Param(_) | Self::State(_) => {
                ([0; 3], 0)
            }
            Self::Neg(a)
            | Self::Abs(a)
            | Self::Sqrt(a)
            | Self::Floor(a)
            | Self::Sin(a)
            | Self::Cos(a)
            | Self::Tanh(a)
            | Self::Exp(a)
            | Self::Ln(a)
            | Self::Not(a) => ([a, 0, 0], 1),
            Self::Add(a, b)
            | Self::Sub(a, b)
            | Self::Mul(a, b)
            | Self::Div(a, b)
            | Self::Min(a, b)
            | Self::Max(a, b)
            | Self::Atan2(a, b)
            | Self::Lt(a, b)
            | Self::Le(a, b)
            | Self::Eq(a, b)
            | Self::And(a, b)
            | Self::Or(a, b) => ([a, b, 0], 2),
            Self::Ite(c, a, b) => ([c, a, b], 3),
        }
    }

    /// The same operation on other nodes.
    #[must_use]
    pub fn with(self, f: impl Fn(Id) -> Id) -> Self {
        match self {
            Self::Num(_) | Self::Truth(_) | Self::Input(_) | Self::Param(_) | Self::State(_) => {
                self
            }
            Self::Neg(a) => Self::Neg(f(a)),
            Self::Abs(a) => Self::Abs(f(a)),
            Self::Sqrt(a) => Self::Sqrt(f(a)),
            Self::Floor(a) => Self::Floor(f(a)),
            Self::Sin(a) => Self::Sin(f(a)),
            Self::Cos(a) => Self::Cos(f(a)),
            Self::Tanh(a) => Self::Tanh(f(a)),
            Self::Exp(a) => Self::Exp(f(a)),
            Self::Ln(a) => Self::Ln(f(a)),
            Self::Not(a) => Self::Not(f(a)),
            Self::Add(a, b) => Self::Add(f(a), f(b)),
            Self::Sub(a, b) => Self::Sub(f(a), f(b)),
            Self::Mul(a, b) => Self::Mul(f(a), f(b)),
            Self::Div(a, b) => Self::Div(f(a), f(b)),
            Self::Min(a, b) => Self::Min(f(a), f(b)),
            Self::Max(a, b) => Self::Max(f(a), f(b)),
            Self::Atan2(a, b) => Self::Atan2(f(a), f(b)),
            Self::Lt(a, b) => Self::Lt(f(a), f(b)),
            Self::Le(a, b) => Self::Le(f(a), f(b)),
            Self::Eq(a, b) => Self::Eq(f(a), f(b)),
            Self::And(a, b) => Self::And(f(a), f(b)),
            Self::Or(a, b) => Self::Or(f(a), f(b)),
            Self::Ite(c, a, b) => Self::Ite(f(c), f(a), f(b)),
        }
    }

    /// A key that is equal exactly for identical operations (numbers by
    /// bit pattern, so `-0` and `+0` stay apart).
    fn key(self) -> (core::mem::Discriminant<Self>, u64, [Id; 3]) {
        let (ids, _) = self.operands();
        let payload = match self {
            Self::Num(v) => v.to_bits(),
            Self::Truth(b) => u64::from(b),
            Self::Input(k) | Self::Param(k) | Self::State(k) => u64::from(k),
            _ => 0,
        };
        (core::mem::discriminant(&self), payload, ids)
    }
}

/// The operations of one block.
#[derive(Debug, Clone, Default)]
pub struct Dag {
    nodes: Vec<Node>,
    /// Whether each node is a condition (see [`Dag::is_condition`]).
    conditions: Vec<bool>,
    seen: HashMap<(core::mem::Discriminant<Node>, u64, [Id; 3]), Id>,
}

impl PartialEq for Dag {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes
    }
}

impl Dag {
    /// An empty graph.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every node, operands before the nodes that read them.
    #[must_use]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// The operation of `id`.
    #[must_use]
    pub fn node(&self, id: Id) -> Node {
        self.nodes[id as usize]
    }

    /// The node of an operation, reusing an identical one.
    pub fn add(&mut self, node: Node) -> Id {
        let key = node.key();
        if let Some(&id) = self.seen.get(&key) {
            return id;
        }
        let id = self.nodes.len() as Id;
        let condition = match node {
            Node::Truth(_)
            | Node::Lt(..)
            | Node::Le(..)
            | Node::Eq(..)
            | Node::And(..)
            | Node::Or(..)
            | Node::Not(_) => true,
            Node::Ite(_, a, _) => self.is_condition(a),
            _ => false,
        };
        self.nodes.push(node);
        self.conditions.push(condition);
        self.seen.insert(key, id);
        id
    }

    /// A number.
    pub fn num(&mut self, v: f64) -> Id {
        self.add(Node::Num(v))
    }

    /// A fixed condition.
    pub fn truth(&mut self, b: bool) -> Id {
        self.add(Node::Truth(b))
    }

    /// `a and b`, dropping a fixed side.
    pub fn and(&mut self, a: Id, b: Id) -> Id {
        match (self.node(a), self.node(b)) {
            (Node::Truth(true), _) | (_, Node::Truth(false)) => b,
            (_, Node::Truth(true)) | (Node::Truth(false), _) => a,
            _ => self.add(Node::And(a, b)),
        }
    }

    /// `a or b`, dropping a fixed side.
    pub fn or(&mut self, a: Id, b: Id) -> Id {
        match (self.node(a), self.node(b)) {
            (Node::Truth(false), _) | (_, Node::Truth(true)) => b,
            (_, Node::Truth(false)) | (Node::Truth(true), _) => a,
            _ => self.add(Node::Or(a, b)),
        }
    }

    /// `not a`.
    pub fn not(&mut self, a: Id) -> Id {
        match self.node(a) {
            Node::Truth(b) => self.truth(!b),
            Node::Not(inner) => inner,
            _ => self.add(Node::Not(a)),
        }
    }

    /// Whether `v` is an ordinary number: neither infinite nor undefined.
    pub fn finite(&mut self, v: Id) -> Id {
        let d = self.add(Node::Sub(v, v));
        let zero = self.num(0.0);
        self.add(Node::Eq(d, zero))
    }

    /// `lo <= x and x <= hi`.
    pub fn in_range(&mut self, x: Id, (lo, hi): (f64, f64)) -> Id {
        let (lo, hi) = (self.num(lo), self.num(hi));
        let above = self.add(Node::Le(lo, x));
        let below = self.add(Node::Le(x, hi));
        self.and(above, below)
    }

    /// Whether `id` is a condition rather than a number.
    #[must_use]
    pub fn is_condition(&self, id: Id) -> bool {
        self.conditions[id as usize]
    }

    /// A condition as a number, 1 or 0; a number as it is.
    pub fn as_number(&mut self, id: Id) -> Id {
        if !self.is_condition(id) {
            return id;
        }
        let (one, zero) = (self.num(1.0), self.num(0.0));
        self.add(Node::Ite(id, one, zero))
    }

    /// `roots` with leaves replaced: where `swap` gives a node for an
    /// input, state or parameter, that node stands in its place. The
    /// replacements themselves are not rewritten.
    pub fn substitute(&mut self, roots: &[Id], swap: impl Fn(Node) -> Option<Id>) -> Vec<Id> {
        let need = self.cone(roots);
        let mut at: Vec<Id> = (0..need.len() as Id).collect();
        for i in 0..need.len() {
            if need[i] {
                let node = self.nodes[i];
                at[i] = match swap(node) {
                    Some(id) => id,
                    None => self.add(node.with(|o| at[o as usize])),
                };
            }
        }
        roots.iter().map(|&r| at[r as usize]).collect()
    }

    /// Which nodes `roots` need, themselves included.
    #[must_use]
    pub fn cone(&self, roots: &[Id]) -> Vec<bool> {
        let mut need = vec![false; self.nodes.len()];
        for &r in roots {
            need[r as usize] = true;
        }
        for i in (0..self.nodes.len()).rev() {
            if need[i] {
                let (ids, n) = self.nodes[i].operands();
                for &o in &ids[..n] {
                    need[o as usize] = true;
                }
            }
        }
        need
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_operations_are_one_node() {
        let mut d = Dag::new();
        let x = d.add(Node::Input(0));
        let y = d.add(Node::Input(1));
        let a = d.add(Node::Add(x, y));
        assert_eq!(a, d.add(Node::Add(x, y)));
        assert_ne!(a, d.add(Node::Add(y, x)));
        assert_ne!(a, d.add(Node::Mul(x, y)));
        assert_ne!(d.num(0.0), d.num(-0.0));
        assert_ne!(d.add(Node::Param(0)), x);
    }

    #[test]
    fn fixed_conditions_fold() {
        let mut d = Dag::new();
        let x = d.add(Node::Input(0));
        let c = d.add(Node::Lt(x, x));
        let (t, f) = (d.truth(true), d.truth(false));
        assert_eq!(d.and(t, c), c);
        assert_eq!(d.and(c, f), f);
        assert_eq!(d.or(f, c), c);
        assert_eq!(d.or(c, t), t);
        let n = d.not(c);
        assert_eq!(d.not(n), c);
        assert_eq!(d.not(t), f);
    }

    #[test]
    fn substitution_replaces_leaves_and_shares_the_rest() {
        let mut d = Dag::new();
        let (x, s) = (d.add(Node::Input(0)), d.add(Node::State(0)));
        let sum = d.add(Node::Add(x, s));
        let low = d.add(Node::Lt(sum, x));
        let two = d.num(2.0);
        let got = d.substitute(&[low], |n| (n == Node::State(0)).then_some(two));
        let want_sum = d.add(Node::Add(x, two));
        assert_eq!(d.node(got[0]), Node::Lt(want_sum, x));
        assert_eq!(d.substitute(&[low], |_| None), [low]);
        let n = d.as_number(low);
        assert!(!d.is_condition(n));
        assert_eq!(d.as_number(x), x);
    }

    #[test]
    fn a_cone_is_what_the_roots_need() {
        let mut d = Dag::new();
        let x = d.add(Node::Input(0));
        let y = d.add(Node::Input(1));
        let a = d.add(Node::Neg(x));
        let b = d.add(Node::Neg(y));
        let cone = d.cone(&[a]);
        assert!(cone[a as usize] && cone[x as usize]);
        assert!(!cone[b as usize] && !cone[y as usize]);
    }
}
