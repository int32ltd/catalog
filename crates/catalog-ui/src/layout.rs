//! Force-directed graph layout (Fruchterman–Reingold), deterministic: the
//! starting positions come from a hash of each node's ref, so the same graph
//! comes out the same way every time. Nodes already placed keep their place
//! when the graph grows, and only move a little.

/// A position in layout units; the drawing scales them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    /// Horizontal.
    pub x: f64,
    /// Vertical.
    pub y: f64,
}

/// FNV-1a, for seeding positions from refs.
fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// A seeded starting point on a disc of radius `r`.
pub fn seed(r: &str, radius: f64) -> Point {
    let h = fnv(r);
    let angle = (h & 0xffff) as f64 / 65536.0 * std::f64::consts::TAU;
    let dist = ((h >> 16) & 0xffff) as f64 / 65536.0;
    Point {
        x: angle.cos() * dist.sqrt() * radius,
        y: angle.sin() * dist.sqrt() * radius,
    }
}

/// Lays out `n` nodes joined by `edges` (index pairs). `fixed[i]` gives a
/// node's current position when it has one; such nodes move at a tenth of
/// the speed of new ones. Returns one point per node.
pub fn layout(
    ids: &[String],
    edges: &[(usize, usize)],
    fixed: &[Option<Point>],
    steps: usize,
) -> Vec<Point> {
    let n = ids.len();
    if n == 0 {
        return Vec::new();
    }
    // Ideal edge length k; the area grows with the node count.
    let k = 90.0_f64;
    let radius = k * (n as f64).sqrt();
    let mut pos: Vec<Point> = (0..n)
        .map(|i| {
            fixed
                .get(i)
                .copied()
                .flatten()
                .unwrap_or_else(|| seed(&ids[i], radius))
        })
        .collect();
    let settled: Vec<bool> = (0..n)
        .map(|i| fixed.get(i).copied().flatten().is_some())
        .collect();
    let mut temperature = radius / 4.0;
    let cool = temperature / (steps.max(1) as f64 + 1.0);
    let mut disp = vec![Point { x: 0.0, y: 0.0 }; n];
    for _ in 0..steps {
        disp.iter_mut().for_each(|d| *d = Point { x: 0.0, y: 0.0 });
        // Repulsion between every pair: fine up to a few hundred nodes.
        for i in 0..n {
            for j in (i + 1)..n {
                let dx = pos[i].x - pos[j].x;
                let dy = pos[i].y - pos[j].y;
                let d2 = (dx * dx + dy * dy).max(0.01);
                let d = d2.sqrt();
                let f = k * k / d;
                let (ux, uy) = (dx / d, dy / d);
                disp[i].x += ux * f;
                disp[i].y += uy * f;
                disp[j].x -= ux * f;
                disp[j].y -= uy * f;
            }
        }
        // Attraction along edges.
        for &(a, b) in edges {
            if a == b || a >= n || b >= n {
                continue;
            }
            let dx = pos[a].x - pos[b].x;
            let dy = pos[a].y - pos[b].y;
            let d = (dx * dx + dy * dy).sqrt().max(0.01);
            let f = d * d / k;
            let (ux, uy) = (dx / d, dy / d);
            disp[a].x -= ux * f;
            disp[a].y -= uy * f;
            disp[b].x += ux * f;
            disp[b].y += uy * f;
        }
        // A weak pull to the centre keeps disconnected parts together.
        for i in 0..n {
            disp[i].x -= pos[i].x * 0.05;
            disp[i].y -= pos[i].y * 0.05;
        }
        for i in 0..n {
            let len = (disp[i].x * disp[i].x + disp[i].y * disp[i].y)
                .sqrt()
                .max(0.01);
            let limit = if settled[i] {
                temperature / 10.0
            } else {
                temperature
            };
            let step = len.min(limit);
            pos[i].x += disp[i].x / len * step;
            pos[i].y += disp[i].y / len * step;
        }
        temperature = (temperature - cool).max(1.0);
    }
    pos
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("component:c{i}")).collect()
    }

    #[test]
    fn the_same_graph_lays_out_the_same_way() {
        let ids = ids(12);
        let edges: Vec<_> = (1..12).map(|i| (0, i)).collect();
        let a = layout(&ids, &edges, &[], 200);
        let b = layout(&ids, &edges, &[], 200);
        assert_eq!(a, b);
    }

    #[test]
    fn connected_nodes_end_up_closer_than_unconnected_ones() {
        let ids = ids(4);
        let a = layout(&ids, &[(0, 1), (2, 3)], &[], 300);
        let d = |p: Point, q: Point| ((p.x - q.x).powi(2) + (p.y - q.y).powi(2)).sqrt();
        assert!(d(a[0], a[1]) < d(a[0], a[2]));
        assert!(d(a[2], a[3]) < d(a[1], a[3]));
        assert!(a.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
    }

    #[test]
    fn placed_nodes_barely_move_when_the_graph_grows() {
        let ids3 = ids(3);
        let first = layout(&ids3, &[(0, 1), (1, 2)], &[], 300);
        let ids4 = ids(4);
        let fixed: Vec<Option<Point>> = first.iter().copied().map(Some).chain([None]).collect();
        let second = layout(&ids4, &[(0, 1), (1, 2), (2, 3)], &fixed, 100);
        for i in 0..3 {
            let moved =
                ((first[i].x - second[i].x).powi(2) + (first[i].y - second[i].y).powi(2)).sqrt();
            assert!(moved < 120.0, "node {i} moved {moved}");
        }
    }
}
