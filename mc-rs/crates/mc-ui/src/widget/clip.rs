//! Cutting geometry to a horizontal band of the screen: the arithmetic behind
//! [`DrawList::push_clip_y`](super::DrawList::push_clip_y).
//!
//! Vanilla's `GuiSlot` hides the rows that scrolled out of its viewport under two opaque dirt
//! bands. A list drawn over the world has no such bands, so the rows are cut at the viewport's
//! edges instead, on the CPU, before the triangles reach the GPU. Every attribute a vertex
//! carries (position, texture coordinate, colour and depth) is interpolated linearly to the cut,
//! which is what the rasteriser would have produced at that point: the part of a row that is left
//! looks exactly as it did before the cut.

use super::draw::UiVertex;

/// A vertex being cut, with the depth the draw list keeps beside it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ClipVertex {
    pub vertex: UiVertex,
    pub depth: f32,
}

/// Where a piece of geometry lies against a band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Placement {
    /// Every vertex is inside: store it as it is.
    Inside,
    /// Nothing of it is left.
    Outside,
    /// It crosses an edge of the band and has to be cut.
    Across,
}

/// Where geometry whose vertices are at the heights `ys` lies against `(top, bottom)`.
///
/// A piece that only touches an edge from outside has no area left inside and is
/// [`Placement::Outside`].
pub(crate) fn placement(ys: impl IntoIterator<Item = f32>, (top, bottom): (f32, f32)) -> Placement {
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for y in ys {
        low = low.min(y);
        high = high.max(y);
    }
    if low >= top && high <= bottom {
        Placement::Inside
    } else if high <= top || low >= bottom {
        Placement::Outside
    } else {
        Placement::Across
    }
}

/// `a` to `b` at `t`, and exactly `a` when the two are equal, so that a flat attribute (a solid
/// colour, a texture coordinate along the cut, the merged-solid sentinel) comes through bit for
/// bit.
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    if a == b {
        a
    } else {
        a + (b - a) * t
    }
}

/// The point at height `y` on the edge from `a` to `b`, whose heights differ and lie either side
/// of `y` (or on it).
fn vertex_at(a: &UiVertex, b: &UiVertex, y: f32) -> (UiVertex, f32) {
    let t = (y - a.pos[1]) / (b.pos[1] - a.pos[1]);
    let vertex = UiVertex {
        pos: [lerp(a.pos[0], b.pos[0], t), y],
        uv: [lerp(a.uv[0], b.uv[0], t), lerp(a.uv[1], b.uv[1], t)],
        color: [
            lerp(a.color[0], b.color[0], t),
            lerp(a.color[1], b.color[1], t),
            lerp(a.color[2], b.color[2], t),
            lerp(a.color[3], b.color[3], t),
        ],
    };
    (vertex, t)
}

/// [`vertex_at`] for a vertex with its depth.
fn clip_vertex_at(a: &ClipVertex, b: &ClipVertex, y: f32) -> ClipVertex {
    let (vertex, t) = vertex_at(&a.vertex, &b.vertex, y);
    ClipVertex {
        vertex,
        depth: lerp(a.depth, b.depth, t),
    }
}

/// The six vertices of one quad, in [`DrawList`](super::DrawList)'s order (top-left,
/// bottom-left, top-right, bottom-left, bottom-right, top-right), cut to `band` and still six
/// vertices in that order; `None` when the quad is not of that shape.
///
/// The shape asked for is a quad whose top and bottom edges are horizontal: a rectangle, a
/// sheared (italic) glyph, a flipped blit. Its two sides are cut where they cross the band, so
/// the result is the same quad with its top and bottom moved: the same two triangles, the same
/// winding, and (for the affine texture and colour of every such quad the UI draws) the same
/// picture where it is left, which keeps it recognisable to the fractional-scale rebuild.
/// Call it only for a quad that [`placement`] found [`Placement::Across`].
pub(crate) fn clip_quad(v: &[UiVertex; 6], (top, bottom): (f32, f32)) -> Option<[UiVertex; 6]> {
    let (a, b, c, d) = (v[0], v[1], v[2], v[4]);
    if v[3] != b || v[5] != c || a.pos[1] != c.pos[1] || b.pos[1] != d.pos[1] {
        return None;
    }
    if a.pos[1] == b.pos[1] {
        return None;
    }
    // Both ends of one side, moved along it into the band.
    let side = |near: UiVertex, far: UiVertex| {
        let move_to = |from: UiVertex, toward: UiVertex| {
            let y = from.pos[1].clamp(top, bottom);
            if y == from.pos[1] {
                from
            } else {
                vertex_at(&from, &toward, y).0
            }
        };
        (move_to(near, far), move_to(far, near))
    };
    let (a, b) = side(a, b);
    let (c, d) = side(c, d);
    Some([a, b, c, b, d, c])
}

/// Room for a triangle cut by two parallel lines: at most five corners.
const MOST_CORNERS: usize = 8;

/// A convex polygon of at most [`MOST_CORNERS`] corners, in order.
#[derive(Clone, Copy)]
struct Polygon {
    corners: [ClipVertex; MOST_CORNERS],
    len: usize,
}

impl Polygon {
    fn push(&mut self, corner: ClipVertex) {
        // A convex polygon gains at most one corner per cut, so this always has room.
        if let Some(slot) = self.corners.get_mut(self.len) {
            *slot = corner;
            self.len += 1;
        }
    }

    /// The part of this polygon on the kept side of the line at height `y`: one
    /// Sutherland-Hodgman step, which keeps the corners' order and so the winding.
    fn cut(&self, y: f32, keep: impl Fn(f32) -> bool) -> Polygon {
        let mut out = Polygon {
            corners: self.corners,
            len: 0,
        };
        for i in 0..self.len {
            let current = self.corners[i];
            let previous = self.corners[(i + self.len - 1) % self.len];
            let current_kept = keep(current.vertex.pos[1]);
            if current_kept != keep(previous.vertex.pos[1]) {
                out.push(clip_vertex_at(&previous, &current, y));
            }
            if current_kept {
                out.push(current);
            }
        }
        out
    }
}

/// `triangle` cut to `(top, bottom)` and fanned back into triangles that keep its winding,
/// appended to `out` (nothing when no area of it is left).
pub(crate) fn clip_triangle(
    triangle: [ClipVertex; 3],
    (top, bottom): (f32, f32),
    out: &mut Vec<ClipVertex>,
) {
    let mut whole = Polygon {
        corners: [triangle[0]; MOST_CORNERS],
        len: 0,
    };
    for corner in triangle {
        whole.push(corner);
    }
    let left = whole.cut(top, |y| y >= top).cut(bottom, |y| y <= bottom);
    for i in 1..left.len.saturating_sub(1) {
        out.extend([left.corners[0], left.corners[i], left.corners[i + 1]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vertex(x: f32, y: f32, u: f32, v: f32, alpha: f32) -> UiVertex {
        UiVertex {
            pos: [x, y],
            uv: [u, v],
            color: [1.0, 0.5, 0.25, alpha],
        }
    }

    fn with_depth(vertex: UiVertex, depth: f32) -> ClipVertex {
        ClipVertex { vertex, depth }
    }

    /// Twice the signed area: the sign is the winding.
    fn twice_area(t: &[ClipVertex]) -> f32 {
        let [a, b, c] = [t[0].vertex.pos, t[1].vertex.pos, t[2].vertex.pos];
        (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])
    }

    #[test]
    fn placement_tells_inside_outside_and_across_apart() {
        let band = (10.0, 20.0);
        assert_eq!(placement([10.0, 20.0, 15.0], band), Placement::Inside);
        assert_eq!(placement([0.0, 10.0], band), Placement::Outside);
        assert_eq!(placement([20.0, 30.0], band), Placement::Outside);
        assert_eq!(placement([5.0, 12.0], band), Placement::Across);
        assert_eq!(placement([5.0, 25.0], band), Placement::Across);
    }

    #[test]
    fn a_quad_keeps_its_shape_and_its_picture_where_it_is_cut() {
        // A 10x20 rectangle from y = 0 to y = 20, texture v from 0 to 1, fading from opaque to
        // clear downwards, cut to the band 5..15.
        let (tl, bl) = (
            vertex(0.0, 0.0, 0.0, 0.0, 1.0),
            vertex(0.0, 20.0, 0.0, 1.0, 0.0),
        );
        let (tr, br) = (
            vertex(10.0, 0.0, 1.0, 0.0, 1.0),
            vertex(10.0, 20.0, 1.0, 1.0, 0.0),
        );
        let cut = clip_quad(&[tl, bl, tr, bl, br, tr], (5.0, 15.0)).expect("a rectangle");
        assert_eq!(cut[0], vertex(0.0, 5.0, 0.0, 0.25, 0.75));
        assert_eq!(cut[1], vertex(0.0, 15.0, 0.0, 0.75, 0.25));
        assert_eq!(cut[2], vertex(10.0, 5.0, 1.0, 0.25, 0.75));
        assert_eq!(cut[4], vertex(10.0, 15.0, 1.0, 0.75, 0.25));
        assert_eq!(
            (cut[3], cut[5]),
            (cut[1], cut[2]),
            "the quad's own vertex order"
        );
    }

    #[test]
    fn a_sheared_glyph_is_cut_along_its_slanted_sides() {
        // An italic glyph: the top is one pixel right of the bottom.
        let (tl, bl) = (
            vertex(1.0, 0.0, 0.0, 0.0, 1.0),
            vertex(0.0, 8.0, 0.0, 1.0, 1.0),
        );
        let (tr, br) = (
            vertex(6.0, 0.0, 1.0, 0.0, 1.0),
            vertex(5.0, 8.0, 1.0, 1.0, 1.0),
        );
        let cut = clip_quad(&[tl, bl, tr, bl, br, tr], (2.0, 100.0)).expect("a sheared quad");
        assert_eq!(cut[0].pos, [0.75, 2.0]);
        assert_eq!(cut[2].pos, [5.75, 2.0]);
        assert_eq!(cut[0].uv, [0.0, 0.25]);
        assert_eq!(
            (cut[1], cut[4]),
            (bl, br),
            "the corners inside stay as they were"
        );
    }

    #[test]
    fn a_quad_that_is_not_flat_topped_is_left_to_the_triangles() {
        let a = vertex(0.0, 0.0, 0.0, 0.0, 1.0);
        let b = vertex(0.0, 10.0, 0.0, 1.0, 1.0);
        let c = vertex(10.0, 3.0, 1.0, 0.0, 1.0);
        let d = vertex(10.0, 10.0, 1.0, 1.0, 1.0);
        assert_eq!(clip_quad(&[a, b, c, b, d, c], (5.0, 15.0)), None);
    }

    #[test]
    fn a_triangle_through_both_edges_becomes_three_with_its_winding_and_depth() {
        let triangle = [
            with_depth(vertex(0.0, 0.0, 0.0, 0.0, 1.0), 0.0),
            with_depth(vertex(0.0, 30.0, 0.0, 1.0, 1.0), 0.3),
            with_depth(vertex(30.0, 15.0, 1.0, 0.5, 1.0), 0.6),
        ];
        let winding = twice_area(&triangle).signum();
        let mut out = Vec::new();
        clip_triangle(triangle, (10.0, 20.0), &mut out);
        assert_eq!(out.len(), 9, "a five-cornered polygon, fanned");
        for t in out.chunks_exact(3) {
            assert_eq!(twice_area(t).signum(), winding);
            for c in t {
                assert!((10.0..=20.0).contains(&c.vertex.pos[1]), "{c:?}");
            }
        }
        // The left side's two cuts carry its depth and texture at a third and two thirds.
        assert!(out.iter().any(|c| c.vertex.pos == [0.0, 10.0]
            && (c.depth - 0.1).abs() < 1e-6
            && (c.vertex.uv[1] - 1.0 / 3.0).abs() < 1e-6));
        assert!(out.iter().any(|c| c.vertex.pos == [0.0, 20.0]
            && (c.depth - 0.2).abs() < 1e-6
            && (c.vertex.uv[1] - 2.0 / 3.0).abs() < 1e-6));
        let area: f32 = out.chunks_exact(3).map(|t| twice_area(t).abs() / 2.0).sum();
        // The strip 10..20 of the triangle: its full area minus the two corner triangles.
        let full = 30.0 * 30.0 / 2.0;
        let corner = |h: f32| full * (h / 15.0) * (h / 15.0) / 2.0;
        assert!((area - (full - 2.0 * corner(10.0))).abs() < 1e-3, "{area}");
    }

    #[test]
    fn a_triangle_with_no_area_inside_leaves_nothing() {
        let triangle = [
            with_depth(vertex(0.0, 0.0, 0.0, 0.0, 1.0), 0.0),
            with_depth(vertex(0.0, 10.0, 0.0, 1.0, 1.0), 0.0),
            with_depth(vertex(10.0, 10.0, 1.0, 1.0, 1.0), 0.0),
        ];
        let mut out = Vec::new();
        clip_triangle(triangle, (10.0, 20.0), &mut out);
        assert!(
            out.chunks_exact(3).all(|t| twice_area(t) == 0.0),
            "only the edge on the line is left: {out:?}"
        );
    }
}
