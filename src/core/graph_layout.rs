//! Deterministic commit-graph lane assignment.
//!
//! Commits are walked newest-first in topological + committer-time order.
//! `active` is the lane vector: `Some(oid)` means that column is reserved until
//! `oid` is placed. A column may be reserved as the commit's own lane or as a
//! passing merge rail. The UI paints [`LaneGlyph`]s; it does not re-solve the DAG.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;

/// 20-byte object id. Independent of libgit2 so layout tests stay pure.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Ord, PartialOrd)]
pub struct Oid(pub [u8; 20]);

impl Oid {
    pub const fn from_bytes(bytes: [u8; 20]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(40);
        for byte in &self.0 {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    pub fn short(&self) -> String {
        self.to_hex().chars().take(7).collect()
    }
}

impl std::fmt::Display for Oid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// One commit in the DAG. Parents are oldest-last only after [`layout`] sorts them
/// into walk order; input order of the slice itself does not matter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitNode {
    pub id: Oid,
    pub parents: Vec<Oid>,
    pub committer_time: i64,
}

/// A cubic elbow from this lane toward `lane`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurveLink {
    pub lane: usize,
    pub color_id: u32,
}

/// What to paint in one lane cell. Curves live beside the grid, not in every empty cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneGlyph {
    pub color_id: u32,
    pub is_commit: bool,
    pub up_straight: bool,
    pub down_straight: bool,
}

impl LaneGlyph {
    const BARE: Self = Self {
        color_id: 0,
        is_commit: false,
        up_straight: false,
        down_straight: false,
    };

    pub fn is_bare(self) -> bool {
        !self.is_commit && !self.up_straight && !self.down_straight && self.color_id == 0
    }
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    glyph: LaneGlyph,
    up_at: u32,
    up_len: u16,
    down_at: u32,
    down_len: u16,
}

impl Cell {
    const BARE: Self = Self {
        glyph: LaneGlyph::BARE,
        up_at: 0,
        up_len: 0,
        down_at: 0,
        down_len: 0,
    };
}

#[derive(Clone, Copy)]
struct CurveEvent {
    row: u32,
    lane: u16,
    down: bool,
    link: CurveLink,
}

#[derive(Clone, Copy, Debug)]
struct Rail {
    lane: u16,
    from_row: u32,
    to_row: u32,
    color: u32,
    seq: u32,
    up_on_start: bool,
    clear_up_on_end: bool,
}

#[derive(Clone, Debug)]
struct GlyphStore {
    commit_lane: Vec<u16>,
    commit_color: Vec<u32>,
    /// Rails grouped by lane, each group sorted by `from_row`.
    rails: Vec<Rail>,
    lane_start: Vec<u32>,
    curve_groups: Vec<CurveGroup>,
    curve_links: Vec<CurveLink>,
}

#[derive(Clone, Copy, Debug)]
struct CurveGroup {
    row: u32,
    lane: u16,
    down: bool,
    at: u32,
    len: u16,
}

/// One row of the lane grid. Occupied lanes are shared; empty lanes are not stored.
#[derive(Clone, Debug)]
pub struct GlyphRow {
    store: Arc<GlyphStore>,
    row: u32,
    len: usize,
}

impl PartialEq for GlyphRow {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len {
            return false;
        }
        (0..self.len).all(|lane| {
            self.glyph(lane) == other.glyph(lane)
                && self.down_curves(lane) == other.down_curves(lane)
                && self.up_curves(lane) == other.up_curves(lane)
        })
    }
}

impl Eq for GlyphRow {}

impl GlyphRow {
    fn empty() -> Self {
        Self {
            store: Arc::new(GlyphStore {
                commit_lane: Vec::new(),
                commit_color: Vec::new(),
                rails: Vec::new(),
                lane_start: vec![0],
                curve_groups: Vec::new(),
                curve_links: Vec::new(),
            }),
            row: 0,
            len: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn glyph(&self, lane: usize) -> LaneGlyph {
        self.paint_lane(lane)
    }

    pub fn down_curves(&self, lane: usize) -> &[CurveLink] {
        self.curve_slice(lane, true)
    }

    pub fn up_curves(&self, lane: usize) -> &[CurveLink] {
        self.curve_slice(lane, false)
    }

    fn curve_slice(&self, lane: usize, down: bool) -> &[CurveLink] {
        let Ok(lane) = u16::try_from(lane) else {
            return &[];
        };
        let groups = &self.store.curve_groups;
        let found = groups.binary_search_by(|group| {
            (group.row, group.lane, group.down).cmp(&(self.row, lane, down))
        });
        let Ok(index) = found else {
            return &[];
        };
        let group = &groups[index];
        let start = group.at as usize;
        let end = start + group.len as usize;
        self.store.curve_links.get(start..end).unwrap_or(&[])
    }

    fn paint_lane(&self, lane: usize) -> LaneGlyph {
        let mut glyph = LaneGlyph::BARE;
        let row = self.row;
        if let Some(commit_lane) = self.store.commit_lane.get(row as usize) {
            if *commit_lane as usize == lane {
                glyph.is_commit = true;
                glyph.color_id = self.store.commit_color.get(row as usize).copied().unwrap_or(0);
            }
        }
        let Ok(lane_u) = u16::try_from(lane) else {
            return glyph;
        };
        let starts = &self.store.lane_start;
        if lane + 1 >= starts.len() {
            return glyph;
        }
        let slice = &self.store.rails[starts[lane] as usize..starts[lane + 1] as usize];
        for rail in slice {
            if rail.lane != lane_u || row < rail.from_row || row > rail.to_row {
                continue;
            }
            if rail.from_row >= rail.to_row {
                if row == rail.to_row {
                    glyph.up_straight = true;
                    if !glyph.is_commit {
                        glyph.color_id = rail.color;
                    }
                }
                continue;
            }
            if row == rail.from_row {
                glyph.down_straight = true;
                if rail.up_on_start {
                    glyph.up_straight = true;
                }
            } else if row < rail.to_row {
                glyph.up_straight = true;
                glyph.down_straight = true;
            } else {
                glyph.up_straight = true;
            }
            if rail.clear_up_on_end && row == rail.to_row {
                glyph.up_straight = false;
            }
            if !glyph.is_commit {
                glyph.color_id = rail.color;
            }
        }
        glyph
    }
}

/// How an edge travels from a child row to its parent row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeRoute {
    /// Same lane the whole way.
    Straight,
    /// Curve on the child row into a newly reserved lane, then a vertical rail.
    BranchOut,
    /// Stay in the child lane until the parent row, then curve into the parent lane.
    MergeIn,
    /// Curve immediately into a lane some newer commit already reserved.
    Join,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphEdge {
    pub from_row: usize,
    pub from_lane: usize,
    pub to_row: usize,
    pub to_lane: usize,
    pub color_id: u32,
    pub is_merge: bool,
    pub route: EdgeRoute,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphRow {
    pub id: Oid,
    pub row_index: usize,
    pub lane_index: usize,
    pub color_id: u32,
    pub is_merge: bool,
    pub glyphs: GlyphRow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphLayout {
    pub rows: Vec<GraphRow>,
    pub edges: Vec<GraphEdge>,
    pub lane_count: usize,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Ready {
    time: i64,
    id: Oid,
    index: usize,
}

impl Ord for Ready {
    fn cmp(&self, other: &Self) -> Ordering {
        self.time
            .cmp(&other.time)
            .then_with(|| other.id.cmp(&self.id))
            .then_with(|| other.index.cmp(&self.index))
    }
}

impl PartialOrd for Ready {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Assign lanes, colors, edges, and per-row paint glyphs.
///
/// Input order is irrelevant. The walk is newest committer time first, and a
/// commit is emitted only after every in-set child has been emitted.
pub fn layout(commits: &[CommitNode]) -> GraphLayout {
    if commits.is_empty() {
        return GraphLayout {
            rows: Vec::new(),
            edges: Vec::new(),
            lane_count: 0,
        };
    }

    let id_to_index = index_ids(commits);
    let order = order_indices(commits, &id_to_index);

    struct Partial {
        from_row: usize,
        from_lane: usize,
        to_id: Oid,
        to_lane: usize,
        color_id: u32,
        is_merge: bool,
        route: EdgeRoute,
    }

    let mut active: Vec<Option<Oid>> = Vec::new();
    let mut lane_color: Vec<u32> = Vec::new();
    let mut next_color = 0u32;
    let mut lane_of: HashMap<Oid, usize> = HashMap::new();
    let mut partials: Vec<Partial> = Vec::new();
    let mut rows: Vec<GraphRow> = Vec::with_capacity(order.len());
    let mut parent_buf = Vec::new();
    let mut row_of_src = vec![u32::MAX; commits.len()];

    for (row_index, &src) in order.iter().enumerate() {
        row_of_src[src] = row_index as u32;
        let commit = &commits[src];
        fill_parents(commit, &mut parent_buf);
        let parent_count = parent_buf.len();
        let primary = lane_of.remove(&commit.id);
        let lane = primary.unwrap_or_else(|| first_free(&active).unwrap_or(active.len()));
        ensure(&mut active, &mut lane_color, lane + 1);

        let color = if primary.is_some() {
            lane_color[lane]
        } else {
            let assigned = next_color;
            next_color = next_color.saturating_add(1);
            lane_color[lane] = assigned;
            assigned
        };

        clear_waiting(&mut active, commit.id);
        active[lane] = None;

        for parent_index in 0..parent_count {
            let parent = parent_buf[parent_index];
            if id_to_index.get(parent).is_none() {
                continue;
            }
            if let Some(&existing) = lane_of.get(&parent) {
                if existing == lane {
                    active[lane] = Some(parent);
                    lane_color[lane] = color;
                    partials.push(Partial {
                        from_row: row_index,
                        from_lane: lane,
                        to_id: parent,
                        to_lane: lane,
                        color_id: color,
                        is_merge: false,
                        route: EdgeRoute::Straight,
                    });
                } else if parent_index == 0 && active[lane].is_none() {
                    // Side branch keeps its column until the parent row.
                    active[lane] = Some(parent);
                    partials.push(Partial {
                        from_row: row_index,
                        from_lane: lane,
                        to_id: parent,
                        to_lane: existing,
                        color_id: color,
                        is_merge: true,
                        route: EdgeRoute::MergeIn,
                    });
                } else {
                    partials.push(Partial {
                        from_row: row_index,
                        from_lane: lane,
                        to_id: parent,
                        to_lane: existing,
                        color_id: color,
                        is_merge: true,
                        route: EdgeRoute::Join,
                    });
                }
            } else if parent_index == 0 && active[lane].is_none() {
                active[lane] = Some(parent);
                lane_color[lane] = color;
                lane_of.insert(parent, lane);
                partials.push(Partial {
                    from_row: row_index,
                    from_lane: lane,
                    to_id: parent,
                    to_lane: lane,
                    color_id: color,
                    is_merge: false,
                    route: EdgeRoute::Straight,
                });
            } else {
                let target = free_to_the_right(&active, lane).unwrap_or(active.len());
                ensure(&mut active, &mut lane_color, target + 1);
                let branch_color = next_color;
                next_color = next_color.saturating_add(1);
                active[target] = Some(parent);
                lane_color[target] = branch_color;
                lane_of.insert(parent, target);
                partials.push(Partial {
                    from_row: row_index,
                    from_lane: lane,
                    to_id: parent,
                    to_lane: target,
                    color_id: branch_color,
                    is_merge: true,
                    route: EdgeRoute::BranchOut,
                });
            }
        }

        rows.push(GraphRow {
            id: commit.id,
            row_index,
            lane_index: lane,
            color_id: color,
            is_merge: parent_count > 1,
            glyphs: GlyphRow::empty(),
        });
    }

    let mut edges = Vec::new();
    for partial in partials {
        let Some(src) = id_to_index.get(partial.to_id) else {
            continue;
        };
        let to_row = row_of_src[src];
        if to_row == u32::MAX || to_row as usize <= partial.from_row {
            continue;
        }
        let to_row = to_row as usize;
        edges.push(GraphEdge {
            from_row: partial.from_row,
            from_lane: partial.from_lane,
            to_row,
            to_lane: partial.to_lane,
            color_id: partial.color_id,
            is_merge: partial.is_merge,
            route: partial.route,
        });
    }

    let lane_count = rows
        .iter()
        .map(|row| row.lane_index + 1)
        .chain(
            edges
                .iter()
                .map(|edge| edge.from_lane.max(edge.to_lane) + 1),
        )
        .max()
        .unwrap_or(0);

    let store = paint_glyphs(&rows, &edges, lane_count);
    let shared = Arc::new(store);
    for (index, row) in rows.iter_mut().enumerate() {
        row.glyphs = GlyphRow {
            store: shared.clone(),
            row: index as u32,
            len: lane_count,
        };
    }

    GraphLayout {
        rows,
        edges,
        lane_count,
    }
}

fn paint_glyphs(rows: &[GraphRow], edges: &[GraphEdge], lane_count: usize) -> GlyphStore {
    let mut commit_lane = vec![0u16; rows.len()];
    let mut commit_color = vec![0u32; rows.len()];
    for row in rows {
        if row.row_index < commit_lane.len() {
            if let Ok(lane) = u16::try_from(row.lane_index) {
                commit_lane[row.row_index] = lane;
                commit_color[row.row_index] = row.color_id;
            }
        }
    }
    let mut rails = Vec::with_capacity(edges.len());
    let mut curves = Vec::new();
    let mut seq = 0u32;
    for edge in edges {
        record_edge(&mut rails, &mut curves, &mut seq, lane_count, edge);
    }
    rails.sort_by(|left, right| (left.lane, left.seq).cmp(&(right.lane, right.seq)));
    let mut lane_start = vec![0u32; lane_count + 1];
    let mut next_lane = 0usize;
    for (index, rail) in rails.iter().enumerate() {
        let lane = rail.lane as usize;
        if lane > lane_count {
            continue;
        }
        while next_lane <= lane {
            lane_start[next_lane] = index as u32;
            next_lane += 1;
        }
    }
    while next_lane <= lane_count {
        lane_start[next_lane] = rails.len() as u32;
        next_lane += 1;
    }
    curves.sort_by(|left, right| {
        (left.row, left.lane, left.down).cmp(&(right.row, right.lane, right.down))
    });
    let mut curve_groups = Vec::new();
    let mut curve_links = Vec::with_capacity(curves.len());
    let mut index = 0;
    while index < curves.len() {
        let first = curves[index];
        let at = curve_links.len() as u32;
        let mut len = 0u16;
        while index < curves.len()
            && curves[index].row == first.row
            && curves[index].lane == first.lane
            && curves[index].down == first.down
        {
            curve_links.push(curves[index].link);
            len = len.saturating_add(1);
            index += 1;
        }
        curve_groups.push(CurveGroup {
            row: first.row,
            lane: first.lane,
            down: first.down,
            at,
            len,
        });
    }
    GlyphStore {
        commit_lane,
        commit_color,
        rails,
        lane_start,
        curve_groups,
        curve_links,
    }
}

fn record_edge(
    rails: &mut Vec<Rail>,
    curves: &mut Vec<CurveEvent>,
    seq: &mut u32,
    lane_count: usize,
    edge: &GraphEdge,
) {
    match edge.route {
        EdgeRoute::Straight => {
            push_rail(
                rails,
                edge.from_row,
                edge.to_row,
                edge.from_lane,
                edge.color_id,
                *seq,
                false,
                false,
                lane_count,
            );
            *seq = seq.saturating_add(1);
        }
        EdgeRoute::BranchOut | EdgeRoute::Join => {
            push_curve_event(
                curves,
                edge.from_row,
                edge.from_lane,
                true,
                CurveLink {
                    lane: edge.to_lane,
                    color_id: edge.color_id,
                },
                lane_count,
            );
            let start = edge.from_row.saturating_add(1);
            push_rail(
                rails,
                start,
                edge.to_row,
                edge.to_lane,
                edge.color_id,
                *seq,
                start < edge.to_row,
                false,
                lane_count,
            );
            *seq = seq.saturating_add(1);
        }
        EdgeRoute::MergeIn => {
            push_rail(
                rails,
                edge.from_row,
                edge.to_row,
                edge.from_lane,
                edge.color_id,
                *seq,
                false,
                edge.from_lane != edge.to_lane,
                lane_count,
            );
            *seq = seq.saturating_add(1);
            push_curve_event(
                curves,
                edge.to_row,
                edge.to_lane,
                false,
                CurveLink {
                    lane: edge.from_lane,
                    color_id: edge.color_id,
                },
                lane_count,
            );
        }
    }
}

fn push_rail(
    rails: &mut Vec<Rail>,
    from_row: usize,
    to_row: usize,
    lane: usize,
    color: u32,
    seq: u32,
    up_on_start: bool,
    clear_up_on_end: bool,
    lane_count: usize,
) {
    if lane >= lane_count {
        return;
    }
    let Ok(lane) = u16::try_from(lane) else {
        return;
    };
    let (from_row, to_row) = if from_row >= to_row {
        (to_row, to_row)
    } else {
        (from_row, to_row)
    };
    let Ok(from_row) = u32::try_from(from_row) else {
        return;
    };
    let Ok(to_row) = u32::try_from(to_row) else {
        return;
    };
    rails.push(Rail {
        lane,
        from_row,
        to_row,
        color,
        seq,
        up_on_start,
        clear_up_on_end,
    });
}

fn push_curve_event(
    curves: &mut Vec<CurveEvent>,
    row: usize,
    lane: usize,
    down: bool,
    link: CurveLink,
    lane_count: usize,
) {
    if lane >= lane_count {
        return;
    }
    let Ok(row) = u32::try_from(row) else {
        return;
    };
    let Ok(lane) = u16::try_from(lane) else {
        return;
    };
    curves.push(CurveEvent {
        row,
        lane,
        down,
        link,
    });
}

fn fill_parents(commit: &CommitNode, parents: &mut Vec<Oid>) {
    parents.clear();
    for parent in &commit.parents {
        if *parent != commit.id && !parents.contains(parent) {
            parents.push(*parent);
        }
    }
}

fn ensure(active: &mut Vec<Option<Oid>>, colors: &mut Vec<u32>, len: usize) {
    if active.len() < len {
        active.resize(len, None);
        colors.resize(len, 0);
    }
}

fn first_free(active: &[Option<Oid>]) -> Option<usize> {
    active.iter().position(Option::is_none)
}

fn free_to_the_right(active: &[Option<Oid>], lane: usize) -> Option<usize> {
    active
        .iter()
        .enumerate()
        .skip(lane + 1)
        .find(|(_, slot)| slot.is_none())
        .map(|(index, _)| index)
}

fn clear_waiting(active: &mut [Option<Oid>], id: Oid) {
    for slot in active.iter_mut() {
        if *slot == Some(id) {
            *slot = None;
        }
    }
}

struct IdIndex {
    keys: Vec<(Oid, u32)>,
}

impl IdIndex {
    fn get(&self, id: Oid) -> Option<usize> {
        self.keys
            .binary_search_by_key(&id, |entry| entry.0)
            .ok()
            .map(|index| self.keys[index].1 as usize)
    }

    fn len(&self) -> usize {
        self.keys.len()
    }
}

fn index_ids(commits: &[CommitNode]) -> IdIndex {
    let mut keys: Vec<(Oid, u32)> = commits
        .iter()
        .enumerate()
        .map(|(index, commit)| (commit.id, index as u32))
        .collect();
    keys.sort_unstable_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    keys.dedup_by(|left, right| left.0 == right.0);
    IdIndex { keys }
}

fn order_indices(commits: &[CommitNode], id_to_index: &IdIndex) -> Vec<usize> {

    let mut pending = vec![0u32; commits.len()];
    let mut seen = HashSet::new();
    for (index, commit) in commits.iter().enumerate() {
        if id_to_index.get(commit.id) != Some(index) {
            continue;
        }
        seen.clear();
        for parent in &commit.parents {
            if !seen.insert(*parent) || *parent == commit.id {
                continue;
            }
            if let Some(parent_index) = id_to_index.get(*parent) {
                pending[parent_index] += 1;
            }
        }
    }

    let mut heap = BinaryHeap::new();
    for (index, commit) in commits.iter().enumerate() {
        if id_to_index.get(commit.id) == Some(index) && pending[index] == 0 {
            heap.push(Ready {
                time: commit.committer_time,
                id: commit.id,
                index,
            });
        }
    }

    let mut ordered = Vec::with_capacity(id_to_index.len());
    let mut emitted = vec![false; commits.len()];
    while let Some(ready) = heap.pop() {
        if emitted[ready.index] {
            continue;
        }
        emitted[ready.index] = true;
        ordered.push(ready.index);
        seen.clear();
        for parent in &commits[ready.index].parents {
            if !seen.insert(*parent) {
                continue;
            }
            let Some(parent_index) = id_to_index.get(*parent) else {
                continue;
            };
            pending[parent_index] = pending[parent_index].saturating_sub(1);
            if pending[parent_index] == 0 {
                heap.push(Ready {
                    time: commits[parent_index].committer_time,
                    id: commits[parent_index].id,
                    index: parent_index,
                });
            }
        }
    }

    if ordered.len() < id_to_index.len() {
        let mut rest: Vec<usize> = (0..commits.len())
            .filter(|&index| {
                id_to_index.get(commits[index].id) == Some(index) && !emitted[index]
            })
            .collect();
        rest.sort_by(|&left, &right| {
            commits[right]
                .committer_time
                .cmp(&commits[left].committer_time)
                .then_with(|| commits[left].id.cmp(&commits[right].id))
        });
        ordered.extend(rest);
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(n: u8) -> Oid {
        let mut bytes = [0u8; 20];
        bytes[19] = n;
        Oid::from_bytes(bytes)
    }

    fn node(n: u8, time: i64, parents: &[u8]) -> CommitNode {
        CommitNode {
            id: oid(n),
            parents: parents.iter().copied().map(oid).collect(),
            committer_time: time,
        }
    }

    fn row<'a>(layout: &'a GraphLayout, n: u8) -> &'a GraphRow {
        layout
            .rows
            .iter()
            .find(|row| row.id == oid(n))
            .unwrap_or_else(|| panic!("missing commit {n}"))
    }

    #[test]
    fn hostile_graphs_fail_closed_and_stay_bounded() {
        let empty = layout(&[]);
        assert!(empty.rows.is_empty());
        assert!(empty.edges.is_empty());
        assert_eq!(empty.lane_count, 0);
        eprintln!("empty layout rows 0 lanes 0");

        let duplicate = [node(7, 20, &[1]), node(7, 5, &[1])];
        let laid = layout(&duplicate);
        assert_eq!(laid.rows.len(), 1, "duplicate ids must not expand");
        assert!(laid.lane_count <= 2);
        assert!(laid.edges.len() <= 2);
        eprintln!(
            "duplicate ids rows {} lanes {} edges {}",
            laid.rows.len(),
            laid.lane_count,
            laid.edges.len()
        );

        let cycle = [node(1, 30, &[2]), node(2, 20, &[1])];
        let laid = layout(&cycle);
        assert_eq!(laid.rows.len(), 2);
        assert!(laid.edges.len() <= 2);
        assert!(laid.lane_count <= 4);
        eprintln!(
            "2-cycle rows {} lanes {} edges {}",
            laid.rows.len(),
            laid.lane_count,
            laid.edges.len()
        );

        let self_loop = [node(3, 10, &[3])];
        let laid = layout(&self_loop);
        assert_eq!(laid.rows.len(), 1);
        assert!(laid.edges.is_empty(), "self-loop must not emit an edge");
        eprintln!("self-loop rows 1 edges {}", laid.edges.len());

        let ring: Vec<CommitNode> = (0..64u8)
            .map(|n| node(n, 1_000 - i64::from(n), &[n.wrapping_add(1) % 64]))
            .collect();
        let laid = layout(&ring);
        assert_eq!(laid.rows.len(), 64);
        assert!(laid.lane_count <= 64);
        assert!(laid.edges.len() <= 128);
        eprintln!(
            "64-cycle rows {} lanes {} edges {}",
            laid.rows.len(),
            laid.lane_count,
            laid.edges.len()
        );
    }

    #[test]
    fn empty_layout_is_empty() {
        let layout = layout(&[]);
        assert!(layout.rows.is_empty());
        assert!(layout.edges.is_empty());
        assert_eq!(layout.lane_count, 0);
    }

    #[test]
    fn linear_history_is_a_single_lane() {
        let commits = [
            node(1, 10, &[]),
            node(2, 20, &[1]),
            node(4, 40, &[3]),
            node(3, 30, &[2]),
        ];
        let layout = layout(&commits);
        assert_eq!(layout.lane_count, 1);
        assert_eq!(
            layout.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![oid(4), oid(3), oid(2), oid(1)]
        );
        for graph_row in &layout.rows {
            assert_eq!(graph_row.lane_index, 0);
            assert_eq!(graph_row.color_id, 0);
            assert!(!graph_row.is_merge);
            assert!(graph_row.glyphs.glyph(0).is_commit);
        }
        assert!(layout.rows[0].glyphs.glyph(0).down_straight);
        assert!(!layout.rows[0].glyphs.glyph(0).up_straight);
        assert!(layout.rows[1].glyphs.glyph(0).up_straight && layout.rows[1].glyphs.glyph(0).down_straight);
        assert!(layout.rows[3].glyphs.glyph(0).up_straight);
        assert!(!layout.rows[3].glyphs.glyph(0).down_straight);
        assert_eq!(layout.edges.len(), 3);
        assert!(layout.edges.iter().all(|edge| {
            edge.route == EdgeRoute::Straight
                && !edge.is_merge
                && edge.from_lane == 0
                && edge.to_lane == 0
                && edge.color_id == 0
        }));
    }

    #[test]
    fn simple_branch_and_merge() {
        // M parents A, B; both land on C.
        let commits = [
            node(1, 40, &[2, 3]),
            node(2, 30, &[4]),
            node(3, 20, &[4]),
            node(4, 10, &[]),
        ];
        let layout = layout(&commits);
        assert_eq!(row(&layout, 1).lane_index, 0);
        assert_eq!(row(&layout, 2).lane_index, 0);
        assert_eq!(row(&layout, 3).lane_index, 1);
        assert_eq!(row(&layout, 4).lane_index, 0);
        assert_eq!(row(&layout, 1).color_id, 0);
        assert_eq!(row(&layout, 3).color_id, 1);
        assert!(row(&layout, 1).is_merge);
        assert_eq!(layout.lane_count, 2);

        let merge = row(&layout, 1);
        assert!(merge.glyphs.glyph(0).is_commit);
        assert!(merge.glyphs.glyph(0).down_straight);
        assert_eq!(
            merge.glyphs.down_curves(0).to_vec(),
            vec![CurveLink {
                lane: 1,
                color_id: 1
            }]
        );

        let side = row(&layout, 3);
        assert!(side.glyphs.glyph(1).is_commit);
        assert!(side.glyphs.glyph(1).up_straight);
        assert!(side.glyphs.glyph(1).down_straight);

        let base = row(&layout, 4);
        assert!(base.glyphs.glyph(0).up_straight);
        assert_eq!(
            base.glyphs.up_curves(0).to_vec(),
            vec![CurveLink {
                lane: 1,
                color_id: 1
            }]
        );

        assert!(layout.edges.iter().any(|edge| {
            edge.route == EdgeRoute::BranchOut && edge.to_lane == 1 && edge.is_merge
        }));
        assert!(layout.edges.iter().any(|edge| {
            edge.route == EdgeRoute::MergeIn && edge.from_lane == 1 && edge.to_lane == 0
        }));
    }

    #[test]
    fn octopus_merge_fans_out_three_parents() {
        let commits = [
            node(1, 50, &[2, 3, 4]),
            node(2, 40, &[5]),
            node(3, 30, &[5]),
            node(4, 20, &[5]),
            node(5, 10, &[]),
        ];
        let layout = layout(&commits);
        assert_eq!(layout.lane_count, 3);
        assert_eq!(row(&layout, 1).lane_index, 0);
        assert_eq!(row(&layout, 2).lane_index, 0);
        assert_eq!(row(&layout, 3).lane_index, 1);
        assert_eq!(row(&layout, 4).lane_index, 2);
        assert_eq!(row(&layout, 5).lane_index, 0);
        assert_eq!(row(&layout, 1).glyphs.down_curves(0).len(), 2);
        assert_eq!(row(&layout, 5).glyphs.up_curves(0).len(), 2);
        assert!(row(&layout, 1).is_merge);
    }

    #[test]
    fn freed_lane_is_reused_by_the_next_tip() {
        // After B merges into C, lane 1 is free while lane 0 still carries F.
        // D must take lane 1 rather than appending lane 2.
        let commits = [
            node(1, 100, &[2, 3]),
            node(2, 90, &[4]),
            node(3, 80, &[4]),
            node(4, 70, &[6]),
            node(5, 60, &[7]),
            node(7, 50, &[]),
            node(6, 40, &[]),
        ];
        let layout = layout(&commits);
        let reused = row(&layout, 5);
        assert_eq!(reused.lane_index, 1, "lanes: {layout:?}");
        assert_eq!(reused.color_id, 2);
        assert_eq!(row(&layout, 4).lane_index, 0);
        assert_eq!(row(&layout, 6).lane_index, 0);
    }

    #[test]
    fn input_order_does_not_change_the_walk() {
        let ordered = [
            node(1, 40, &[2]),
            node(2, 30, &[3]),
            node(3, 20, &[4]),
            node(4, 10, &[]),
        ];
        let shuffled = [
            node(3, 20, &[4]),
            node(1, 40, &[2]),
            node(4, 10, &[]),
            node(2, 30, &[3]),
        ];
        let left = layout(&ordered);
        let right = layout(&shuffled);
        assert_eq!(
            left.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            right.rows.iter().map(|row| row.id).collect::<Vec<_>>()
        );
        assert_eq!(left.lane_count, right.lane_count);
    }

    #[test]
    fn missing_parent_does_not_emit_an_edge() {
        let layout = layout(&[node(1, 10, &[9])]);
        assert_eq!(layout.rows.len(), 1);
        assert!(layout.edges.is_empty());
        assert_eq!(layout.lane_count, 1);
        assert!(layout.rows[0].glyphs.glyph(0).is_commit);
        assert!(!layout.rows[0].glyphs.glyph(0).down_straight);
    }

    #[test]
    fn duplicate_parents_are_not_a_merge() {
        let layout = layout(&[node(2, 20, &[1, 1]), node(1, 10, &[])]);
        assert!(!row(&layout, 2).is_merge);
        assert_eq!(layout.edges.len(), 1);
        assert_eq!(layout.edges[0].route, EdgeRoute::Straight);
    }
}
