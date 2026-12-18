//! Split-pane tree, independent of any UI toolkit (so it can be unit-tested).
//!
//! A tree node is either a leaf `(key, item)` or a binary split. The app instantiates it with
//! `K = EntityId` and `L = Entity<TerminalView>`.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Axis {
    /// Panes side by side (divider is vertical).
    Horizontal,
    /// Panes stacked (divider is horizontal).
    Vertical,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let (x0, y0) = (self.x.min(o.x), self.y.min(o.y));
        let (x1, y1) = ((self.x + self.w).max(o.x + o.w), (self.y + self.h).max(o.y + o.h));
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }
    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

pub const MIN_RATIO: f32 = 0.08;

pub enum Node<K, L> {
    Leaf(K, L),
    Split(Box<Split<K, L>>),
}

pub struct Split<K, L> {
    pub axis: Axis,
    /// Share of the container given to `a` (0..1).
    pub ratio: f32,
    pub a: Node<K, L>,
    pub b: Node<K, L>,
}

impl<K: Copy + PartialEq, L: Clone> Node<K, L> {
    pub fn leaf(key: K, item: L) -> Self {
        Node::Leaf(key, item)
    }

    /// Leaves in visual order (left→right / top→bottom).
    pub fn leaves(&self) -> Vec<(K, &L)> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect<'a>(&'a self, out: &mut Vec<(K, &'a L)>) {
        match self {
            Node::Leaf(k, l) => out.push((*k, l)),
            Node::Split(s) => {
                s.a.collect(out);
                s.b.collect(out);
            }
        }
    }

    pub fn contains(&self, key: K) -> bool {
        match self {
            Node::Leaf(k, _) => *k == key,
            Node::Split(s) => s.a.contains(key) || s.b.contains(key),
        }
    }

    /// Replaces leaf `target` by a 50/50 split `[old | new]`. Returns `false` if not found.
    pub fn split_leaf(&mut self, target: K, axis: Axis, new_key: K, new_item: L) -> bool {
        match self {
            Node::Leaf(k, l) => {
                if *k != target {
                    return false;
                }
                let old = Node::Leaf(*k, l.clone());
                *self = Node::Split(Box::new(Split { axis, ratio: 0.5, a: old, b: Node::Leaf(new_key, new_item) }));
                true
            }
            Node::Split(s) => {
                if s.a.contains(target) {
                    s.a.split_leaf(target, axis, new_key, new_item)
                } else {
                    s.b.split_leaf(target, axis, new_key, new_item)
                }
            }
        }
    }

    fn leaf_count(&self) -> usize {
        match self {
            Node::Leaf(..) => 1,
            Node::Split(s) => s.a.leaf_count() + s.b.leaf_count(),
        }
    }

    fn leaf_index(&self, key: K) -> Option<usize> {
        self.leaves().iter().position(|(k, _)| *k == key)
    }

    /// `n`-th leaf in visual order.
    fn nth_leaf_mut(&mut self, n: usize) -> Option<(&mut K, &mut L)> {
        match self {
            Node::Leaf(k, l) => (n == 0).then_some((k, l)),
            Node::Split(s) => {
                let na = s.a.leaf_count();
                if n < na {
                    s.a.nth_leaf_mut(n)
                } else {
                    s.b.nth_leaf_mut(n - na)
                }
            }
        }
    }

    /// Exchanges the positions of two leaves. `false` if either is missing or they are equal.
    pub fn swap_leaves(&mut self, a: K, b: K) -> bool {
        if a == b {
            return false;
        }
        let (Some(ia), Some(ib)) = (self.leaf_index(a), self.leaf_index(b)) else { return false };
        let item_a = self.nth_leaf_mut(ia).map(|(_, l)| l.clone());
        let item_b = self.nth_leaf_mut(ib).map(|(_, l)| l.clone());
        let (Some(item_a), Some(item_b)) = (item_a, item_b) else { return false };
        if let Some((k, l)) = self.nth_leaf_mut(ia) {
            *k = b;
            *l = item_b;
        }
        if let Some((k, l)) = self.nth_leaf_mut(ib) {
            *k = a;
            *l = item_a;
        }
        true
    }

    /// Flips the orientation of the split that directly contains leaf `key`.
    pub fn toggle_parent_axis(&mut self, key: K) -> bool {
        match self {
            Node::Leaf(..) => false,
            Node::Split(s) => {
                let direct = matches!(&s.a, Node::Leaf(k, _) if *k == key) || matches!(&s.b, Node::Leaf(k, _) if *k == key);
                if direct {
                    s.axis = match s.axis {
                        Axis::Horizontal => Axis::Vertical,
                        Axis::Vertical => Axis::Horizontal,
                    };
                    true
                } else {
                    s.a.toggle_parent_axis(key) || s.b.toggle_parent_axis(key)
                }
            }
        }
    }

    /// Rebuilds the tree with every leaf transformed (e.g. when moving panes to a new window).
    pub fn map_leaves<K2, L2>(self, f: &mut impl FnMut(K, L) -> (K2, L2)) -> Node<K2, L2> {
        match self {
            Node::Leaf(k, l) => {
                let (k2, l2) = f(k, l);
                Node::Leaf(k2, l2)
            }
            Node::Split(s) => {
                let Split { axis, ratio, a, b } = *s;
                let a = a.map_leaves(f);
                let b = b.map_leaves(f);
                Node::Split(Box::new(Split { axis, ratio, a, b }))
            }
        }
    }

    /// Like [`Node::remove`] but hands back the removed leaf instead of dropping it.
    /// If `key` is absent the tree is returned unchanged and the second value is `None`.
    pub fn take_leaf(self, key: K) -> (Option<Self>, Option<(K, L)>) {
        match self {
            Node::Leaf(k, l) => {
                if k == key {
                    (None, Some((k, l)))
                } else {
                    (Some(Node::Leaf(k, l)), None)
                }
            }
            Node::Split(s) => {
                let Split { axis, ratio, a, b } = *s;
                let (ra, ta) = a.take_leaf(key);
                if ta.is_some() {
                    let rest = match ra {
                        Some(a) => Node::Split(Box::new(Split { axis, ratio, a, b })),
                        None => b,
                    };
                    return (Some(rest), ta);
                }
                let a = ra.expect("untouched subtree is returned");
                let (rb, tb) = b.take_leaf(key);
                let rest = match rb {
                    Some(b) => Node::Split(Box::new(Split { axis, ratio, a, b })),
                    None => a,
                };
                (Some(rest), tb)
            }
        }
    }

    /// Removes a leaf; its sibling takes the parent's place. `None` when the tree becomes empty.
    pub fn remove(self, key: K) -> Option<Self> {
        match self {
            Node::Leaf(k, l) => (k != key).then_some(Node::Leaf(k, l)),
            Node::Split(s) => {
                let Split { axis, ratio, a, b } = *s;
                match (a.remove(key), b.remove(key)) {
                    (Some(a), Some(b)) => Some(Node::Split(Box::new(Split { axis, ratio, a, b }))),
                    (Some(x), None) | (None, Some(x)) => Some(x),
                    (None, None) => None,
                }
            }
        }
    }

    /// Follows a path of `false = a`, `true = b` choices.
    pub fn node_at(&self, path: &[bool]) -> Option<&Self> {
        match (path.split_first(), self) {
            (None, n) => Some(n),
            (Some((&second, rest)), Node::Split(s)) => (if second { &s.b } else { &s.a }).node_at(rest),
            _ => None,
        }
    }

    pub fn split_at_mut(&mut self, path: &[bool]) -> Option<&mut Split<K, L>> {
        match (path.split_first(), self) {
            (None, Node::Split(s)) => Some(s),
            (Some((&second, rest)), Node::Split(s)) => (if second { &mut s.b } else { &mut s.a }).split_at_mut(rest),
            _ => None,
        }
    }

    /// Bounding rectangle of all leaves below this node.
    pub fn extent(&self, rect_of: &impl Fn(&L) -> Option<Rect>) -> Option<Rect> {
        match self {
            Node::Leaf(_, l) => rect_of(l),
            Node::Split(s) => match (s.a.extent(rect_of), s.b.extent(rect_of)) {
                (Some(a), Some(b)) => Some(a.union(&b)),
                (a, b) => a.or(b),
            },
        }
    }
}

/// Divider position → new ratio for a split whose children span `extent`.
pub fn ratio_from_drag(axis: Axis, extent: Rect, pointer: (f32, f32)) -> f32 {
    let r = match axis {
        Axis::Horizontal if extent.w > 0.0 => (pointer.0 - extent.x) / extent.w,
        Axis::Vertical if extent.h > 0.0 => (pointer.1 - extent.y) / extent.h,
        _ => 0.5,
    };
    r.clamp(MIN_RATIO, 1.0 - MIN_RATIO)
}

/// Directional pane focus: nearest pane whose center lies in `dir`, penalising off-axis drift.
pub fn pick_neighbor<K: Copy + PartialEq>(dir: Dir, current: K, panes: &[(K, Rect)]) -> Option<K> {
    let (_, cur) = panes.iter().find(|(k, _)| *k == current)?;
    let (cx, cy) = cur.center();
    panes
        .iter()
        .filter(|(k, _)| *k != current)
        .filter_map(|(k, r)| {
            let (x, y) = r.center();
            let (dx, dy) = (x - cx, y - cy);
            let (primary, ortho) = match dir {
                Dir::Left => (-dx, dy.abs()),
                Dir::Right => (dx, dy.abs()),
                Dir::Up => (-dy, dx.abs()),
                Dir::Down => (dy, dx.abs()),
            };
            (primary > 1.0).then_some((*k, primary + 2.0 * ortho))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(k, _)| k)
}

#[cfg(test)]
mod tests {
    use super::*;

    type T = Node<u32, &'static str>;

    fn keys(t: &T) -> Vec<u32> {
        t.leaves().into_iter().map(|(k, _)| k).collect()
    }

    fn sample() -> T {
        let mut t = T::leaf(1, "one");
        assert!(t.split_leaf(1, Axis::Horizontal, 2, "two"));
        assert!(t.split_leaf(2, Axis::Vertical, 3, "three"));
        t
    }

    #[test]
    fn split_builds_expected_tree_in_visual_order() {
        let t = sample();
        assert_eq!(keys(&t), vec![1, 2, 3]);
        assert!(t.contains(3) && !t.contains(9));
        // root is a horizontal split [1 | (2 / 3)]
        let Node::Split(root) = &t else { panic!() };
        assert_eq!(root.axis, Axis::Horizontal);
        let Node::Split(right) = &root.b else { panic!() };
        assert_eq!(right.axis, Axis::Vertical);
    }

    #[test]
    fn split_of_unknown_leaf_is_a_noop() {
        let mut t = sample();
        assert!(!t.split_leaf(42, Axis::Vertical, 5, "five"));
        assert_eq!(keys(&t), vec![1, 2, 3]);
    }

    #[test]
    fn remove_promotes_sibling() {
        let t = sample().remove(2).unwrap();
        assert_eq!(keys(&t), vec![1, 3]);
        let Node::Split(root) = &t else { panic!() };
        assert!(matches!(root.b, Node::Leaf(3, _)), "3 replaced the vertical split");
        let t = t.remove(1).unwrap();
        assert!(matches!(t, Node::Leaf(3, _)));
        assert!(t.remove(3).is_none(), "removing the last leaf empties the tree");
    }

    #[test]
    fn remove_unknown_changes_nothing() {
        let t = sample().remove(99).unwrap();
        assert_eq!(keys(&t), vec![1, 2, 3]);
    }

    #[test]
    fn paths_and_mutation() {
        let mut t = sample();
        assert!(matches!(t.node_at(&[true, false]), Some(Node::Leaf(2, _))));
        assert!(t.node_at(&[false, true]).is_none(), "cannot descend into a leaf");
        t.split_at_mut(&[true]).unwrap().ratio = 0.3;
        let Node::Split(root) = &t else { panic!() };
        let Node::Split(right) = &root.b else { panic!() };
        assert_eq!(right.ratio, 0.3);
        assert!(t.split_at_mut(&[false]).is_none(), "leaf is not a split");
    }

    #[test]
    fn take_leaf_extracts_without_dropping() {
        let (rest, taken) = sample().take_leaf(2);
        assert_eq!(taken, Some((2, "two")));
        assert_eq!(keys(&rest.unwrap()), vec![1, 3]);
        let (rest, taken) = sample().take_leaf(1);
        assert_eq!(taken, Some((1, "one")));
        assert_eq!(keys(&rest.unwrap()), vec![2, 3]);
        let (rest, taken) = sample().take_leaf(99);
        assert!(taken.is_none());
        assert_eq!(keys(&rest.unwrap()), vec![1, 2, 3], "unchanged when missing");
        let (rest, taken) = T::leaf(7, "solo").take_leaf(7);
        assert!(rest.is_none() && taken == Some((7, "solo")));
    }

    #[test]
    fn swap_toggle_and_map() {
        let mut t = sample(); // [1 | (2 / 3)]
        assert!(t.swap_leaves(1, 3));
        assert_eq!(keys(&t), vec![3, 2, 1]);
        let items: Vec<&str> = t.leaves().into_iter().map(|(_, l)| *l).collect();
        assert_eq!(items, vec!["three", "two", "one"], "items travel with their keys");
        assert!(!t.swap_leaves(1, 1));
        assert!(!t.swap_leaves(1, 99));

        // 2 and 1 now share the vertical split; flipping it makes them side by side
        assert!(t.toggle_parent_axis(1));
        let Node::Split(root) = &t else { panic!() };
        let Node::Split(right) = &root.b else { panic!() };
        assert_eq!(right.axis, Axis::Horizontal);
        assert!(!t.toggle_parent_axis(99));

        let mapped = t.map_leaves(&mut |k, l| (k as u64 * 10, l.len()));
        let ks: Vec<u64> = mapped.leaves().into_iter().map(|(k, _)| k).collect();
        assert_eq!(ks, vec![30, 20, 10]);
    }

    #[test]
    fn extent_and_drag_ratio() {
        let t = sample();
        let rect_of = |l: &&str| match *l {
            "one" => Some(Rect::new(0.0, 0.0, 400.0, 600.0)),
            "two" => Some(Rect::new(404.0, 0.0, 596.0, 300.0)),
            "three" => Some(Rect::new(404.0, 304.0, 596.0, 296.0)),
            _ => None,
        };
        let e = t.extent(&rect_of).unwrap();
        assert_eq!(e, Rect::new(0.0, 0.0, 1000.0, 600.0));
        assert!((ratio_from_drag(Axis::Horizontal, e, (250.0, 0.0)) - 0.25).abs() < 1e-6);
        assert_eq!(ratio_from_drag(Axis::Horizontal, e, (-50.0, 0.0)), MIN_RATIO);
        assert_eq!(ratio_from_drag(Axis::Vertical, e, (0.0, 9999.0)), 1.0 - MIN_RATIO);
    }

    #[test]
    fn directional_focus() {
        // layout: 1 on the left; 2 top-right; 3 bottom-right
        let panes = [
            (1u32, Rect::new(0.0, 0.0, 400.0, 600.0)),
            (2, Rect::new(404.0, 0.0, 596.0, 300.0)),
            (3, Rect::new(404.0, 304.0, 596.0, 296.0)),
        ];
        assert_eq!(pick_neighbor(Dir::Right, 1, &panes), Some(2), "ties go to the nearest/top one");
        assert_eq!(pick_neighbor(Dir::Down, 2, &panes), Some(3));
        assert_eq!(pick_neighbor(Dir::Up, 3, &panes), Some(2));
        assert_eq!(pick_neighbor(Dir::Left, 3, &panes), Some(1));
        assert_eq!(pick_neighbor(Dir::Left, 1, &panes), None);
        assert_eq!(pick_neighbor(Dir::Down, 3, &panes), None);
        assert_eq!(pick_neighbor(Dir::Left, 99, &panes), None);
    }
}
