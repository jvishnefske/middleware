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

    /// Whether `id` is a condition rather than a number.
    #[must_use]
    pub fn is_condition(&self, id: Id) -> bool {
        self.conditions[id as usize]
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
