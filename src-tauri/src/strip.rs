//! The tab strip's structure — split-view pairs and tab groups — as pure
//! operations on `WinState` (no Tauri types), so every rule is unit-tested
//! here. `split.rs`, `groups.rs`, `tabs.rs` and `windows.rs` call these under
//! the state lock and then do the webview work.
//!
//! The strip is a row of *units*: a pinned tab, a tab, or a split pair (two
//! tabs that move, group and close-others together). A group is a run of
//! units with a chip in front.
//!
//! Invariants, kept by every operation (`WinState::check`) and repaired by
//! `WinState::normalize` as a safety net:
//!   1. Pinned tabs come first; a pinned tab is in no group and no split.
//!   2. A split's two tabs are distinct, adjacent (left first) and in the
//!      same group (or neither); a tab is in at most one split.
//!   3. A group's tabs are contiguous and it has at least one; every
//!      `Tab::group` names a group of the window; group ids are unique.
//!   4. `active` is a valid index (when there are tabs), and the active tab
//!      is never folded away in a collapsed group.

use std::collections::HashSet;

use crate::state::{Group, Split, Tab, WinState};

/// Group colours, in the order new groups take them. Each is a
/// `--group-<name>` token in theme.css (light and dark) and a swatch in the
/// group menu.
pub const GROUP_COLORS: &[&str] = &[
    "blue", "purple", "pink", "red", "orange", "yellow", "green", "grey",
];

/// A new split's ratio (the left pane's share), and how far the divider may
/// go either way. The layout also keeps each pane `layout::MIN_PANE` wide.
pub const DEFAULT_RATIO: f64 = 0.5;
pub const MIN_RATIO: f64 = 0.1;
pub const MAX_RATIO: f64 = 0.9;

/// A usable split ratio (NaN / ∞ from a hand-edited session → 50/50).
pub fn clamp_ratio(r: f64) -> f64 {
    if r.is_finite() {
        r.clamp(MIN_RATIO, MAX_RATIO)
    } else {
        DEFAULT_RATIO
    }
}

impl WinState {
    // ---- queries ------------------------------------------------------------

    /// The split `id` is in.
    pub fn split_of(&self, id: usize) -> Option<&Split> {
        self.splits.iter().find(|s| s.left == id || s.right == id)
    }

    /// The other pane of `id`'s split.
    pub fn partner_of(&self, id: usize) -> Option<usize> {
        self.split_of(id)
            .map(|s| if s.left == id { s.right } else { s.left })
    }

    /// The split on screen: the active tab's.
    pub fn shown_split(&self) -> Option<Split> {
        self.active_tab().and_then(|t| self.split_of(t.id)).copied()
    }

    /// The tabs on screen, left to right: the active tab, or both panes of
    /// its split view.
    pub fn visible_ids(&self) -> Vec<usize> {
        match self.shown_split() {
            Some(s) => vec![s.left, s.right],
            None => self.active_tab().map(|t| vec![t.id]).unwrap_or_default(),
        }
    }

    /// Is tab `id` on screen in this window?
    pub fn is_visible(&self, id: usize) -> bool {
        self.active_tab()
            .is_some_and(|t| t.id == id || self.partner_of(t.id) == Some(id))
    }

    /// A tab with its split partner, in strip order — what moves together.
    pub fn unit_of(&self, id: usize) -> Vec<usize> {
        match self.split_of(id) {
            Some(s) => vec![s.left, s.right],
            None if self.index_of(id).is_some() => vec![id],
            None => Vec::new(),
        }
    }

    pub fn pinned_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.pinned).count()
    }

    pub fn group(&self, gid: u64) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == gid)
    }

    pub fn group_mut(&mut self, gid: u64) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == gid)
    }

    /// The group's tab ids, in strip order.
    pub fn group_members(&self, gid: u64) -> Vec<usize> {
        self.tabs
            .iter()
            .filter(|t| t.group == Some(gid))
            .map(|t| t.id)
            .collect()
    }

    /// Strip index range `[start, end)` of a group's tabs.
    pub fn group_range(&self, gid: u64) -> Option<(usize, usize)> {
        let start = self.tabs.iter().position(|t| t.group == Some(gid))?;
        let end = self.tabs.iter().rposition(|t| t.group == Some(gid))? + 1;
        Some((start, end))
    }

    /// Is `t` folded away in a collapsed group?
    pub fn in_collapsed_group(&self, t: &Tab) -> bool {
        t.group
            .and_then(|g| self.group(g))
            .is_some_and(|g| g.collapsed)
    }

    /// Open the group `id` is in (the tab is about to be shown).
    pub fn expand_group_of(&mut self, id: usize) {
        if let Some(gid) = self.tab(id).and_then(|t| t.group) {
            if let Some(g) = self.group_mut(gid) {
                g.collapsed = false;
            }
        }
    }

    /// Forget groups that have no tabs left.
    pub fn drop_empty_groups(&mut self) {
        let used: HashSet<u64> = self.tabs.iter().filter_map(|t| t.group).collect();
        self.groups.retain(|g| used.contains(&g.id));
    }

    /// The colour a new group gets: the first one of the palette that this
    /// window's groups use least.
    pub fn next_group_color(&self) -> &'static str {
        GROUP_COLORS
            .iter()
            .copied()
            .min_by_key(|c| self.groups.iter().filter(|g| g.color == *c).count())
            .unwrap_or("blue")
    }

    /// Tab ids by recent use for the ⌃⇥ switcher, a split pair once (as its
    /// most recently focused pane).
    pub fn switcher_order(&self) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for id in self.mru_order() {
            if self.partner_of(id).is_some_and(|p| out.contains(&p)) {
                continue;
            }
            out.push(id);
        }
        out
    }

    /// The tab `delta` (±1) steps from the active one in strip order,
    /// wrapping round, passing over tabs folded away in collapsed groups.
    pub fn relative_tab(&self, delta: isize) -> Option<usize> {
        let n = self.tabs.len() as isize;
        if n == 0 {
            return None;
        }
        let step = if delta < 0 { -1 } else { 1 };
        let mut i = self.active as isize;
        for _ in 0..n {
            i = (i + step).rem_euclid(n);
            let t = &self.tabs[i as usize];
            if !self.in_collapsed_group(t) {
                return Some(t.id);
            }
        }
        self.active_tab().map(|t| t.id)
    }

    fn active_id(&self) -> Option<usize> {
        self.active_tab().map(|t| t.id)
    }

    /// Point `active` at tab `aid` again after the strip was reordered.
    fn restore_active(&mut self, aid: Option<usize>) {
        match aid.and_then(|a| self.index_of(a)) {
            Some(i) => self.active = i,
            None => self.active = self.active.min(self.tabs.len().saturating_sub(1)),
        }
    }

    /// Strip order + group of every tab (to tell whether a move changed
    /// anything).
    fn shape(&self) -> Vec<(usize, Option<u64>)> {
        self.tabs.iter().map(|t| (t.id, t.group)).collect()
    }

    /// After removing the tab at strip index `i`: keep `active` on the same
    /// tab, or — when the removed tab was the active one — move it to the
    /// right-hand neighbour (else the new last tab), passing over tabs
    /// folded away in collapsed groups when there is another choice.
    pub(crate) fn reselect_after_removal(&mut self, i: usize, was_active: bool) {
        let n = self.tabs.len();
        if n == 0 {
            self.active = 0;
            return;
        }
        if !was_active {
            if i < self.active {
                self.active -= 1;
            }
            self.active = self.active.min(n - 1);
            return;
        }
        let start = i.min(n - 1);
        let open = |j: &usize| !self.in_collapsed_group(&self.tabs[*j]);
        self.active = (start..n)
            .find(open)
            .or_else(|| (0..start).rev().find(open))
            .unwrap_or(start);
        let id = self.tabs[self.active].id;
        self.expand_group_of(id);
    }

    // ---- split view ----------------------------------------------------------

    /// Can `id` be shown in a split view? (Pinned tabs can't: they are
    /// icon-only and live in their own row.)
    pub fn can_split(&self, id: usize) -> bool {
        self.tab(id).is_some_and(|t| !t.pinned)
    }

    /// Show `b` beside `a`: `a` keeps its place, on the left; `b` moves right
    /// after it (into `a`'s group). A split either one was in ends first.
    /// `false` (nothing changed) for the same tab or a pinned one.
    pub fn split_with(&mut self, a: usize, b: usize) -> bool {
        if a == b || !self.can_split(a) || !self.can_split(b) {
            return false;
        }
        self.unsplit(a);
        self.unsplit(b);
        let aid = self.active_id();
        let group = self.tab(a).and_then(|t| t.group);
        let Some(bi) = self.index_of(b) else {
            return false;
        };
        let mut tb = self.tabs.remove(bi);
        tb.group = group;
        let ai = self.index_of(a).unwrap_or(0);
        self.tabs.insert(ai + 1, tb);
        self.splits.push(Split {
            left: a,
            right: b,
            ratio: DEFAULT_RATIO,
        });
        self.restore_active(aid);
        self.normalize();
        true
    }

    /// End the split `id` is in; both tabs stay where they are.
    pub fn unsplit(&mut self, id: usize) -> Option<Split> {
        let k = self
            .splits
            .iter()
            .position(|s| s.left == id || s.right == id)?;
        Some(self.splits.remove(k))
    }

    /// Swap the panes of `id`'s split, and their places in the strip. Each
    /// page keeps its width (the ratio flips).
    pub fn swap_split(&mut self, id: usize) -> bool {
        let Some(k) = self
            .splits
            .iter()
            .position(|s| s.left == id || s.right == id)
        else {
            return false;
        };
        let s = self.splits[k];
        let (Some(li), Some(ri)) = (self.index_of(s.left), self.index_of(s.right)) else {
            return false;
        };
        let aid = self.active_id();
        self.tabs.swap(li, ri);
        self.splits[k] = Split {
            left: s.right,
            right: s.left,
            ratio: clamp_ratio(1.0 - s.ratio),
        };
        self.restore_active(aid);
        true
    }

    /// Set the ratio of `id`'s split (clamped). Whether it changed.
    pub fn set_split_ratio(&mut self, id: usize, ratio: f64) -> bool {
        let r = clamp_ratio(ratio);
        match self
            .splits
            .iter_mut()
            .find(|s| s.left == id || s.right == id)
        {
            Some(s) if (s.ratio - r).abs() > 1e-6 => {
                s.ratio = r;
                true
            }
            _ => false,
        }
    }

    // ---- groups --------------------------------------------------------------

    /// Put `id` (with its split partner) in a new group `gid`. It stays where
    /// it is — or, when it was inside another group, moves just past that
    /// group. An unknown colour gets the next free one. `false` for a pinned
    /// tab or a taken id.
    pub fn create_group(&mut self, gid: u64, id: usize, name: &str, color: &str) -> bool {
        let unit = self.unit_of(id);
        if unit.is_empty() || !self.can_split(id) || self.group(gid).is_some() {
            return false;
        }
        let color = if GROUP_COLORS.contains(&color) {
            color
        } else {
            self.next_group_color()
        };
        self.groups.push(Group {
            id: gid,
            name: clean_name(name),
            color: color.to_string(),
            collapsed: false,
        });
        for u in &unit {
            if let Some(t) = self.tab_mut(*u) {
                t.group = Some(gid);
            }
        }
        // Clustering keeps the old group together: a tab from its middle
        // lands after it, its first tab stays in front of it.
        self.normalize();
        true
    }

    /// Move `id` (with its split partner) to the end of group `gid`.
    pub fn add_to_group(&mut self, id: usize, gid: u64) -> bool {
        if self.group(gid).is_none() || !self.can_split(id) {
            return false;
        }
        let unit = self.unit_of(id);
        let before = self.group_range(gid).and_then(|(_, e)| {
            self.tabs[e..]
                .iter()
                .find(|t| !unit.contains(&t.id))
                .map(|t| t.id)
        });
        self.place_unit(id, before, Some(gid))
    }

    /// Take `id` (with its split partner) out of its group: it stays in
    /// front of the group when it was the group's first tab, else it moves
    /// right after the group.
    pub fn remove_from_group(&mut self, id: usize) -> bool {
        let Some(gid) = self.tab(id).and_then(|t| t.group) else {
            return false;
        };
        let unit = self.unit_of(id);
        let members = self.group_members(gid);
        let before = if members.first() == unit.first() {
            unit.first().copied()
        } else {
            self.group_range(gid)
                .and_then(|(_, e)| self.tabs.get(e))
                .map(|t| t.id)
        };
        self.place_unit(id, before, None)
    }

    /// Dissolve group `gid`; its tabs stay where they are.
    pub fn ungroup(&mut self, gid: u64) -> bool {
        if self.group(gid).is_none() {
            return false;
        }
        for t in &mut self.tabs {
            if t.group == Some(gid) {
                t.group = None;
            }
        }
        self.groups.retain(|g| g.id != gid);
        true
    }

    pub fn rename_group(&mut self, gid: u64, name: &str) -> bool {
        let name = clean_name(name);
        match self.group_mut(gid) {
            Some(g) if g.name != name => {
                g.name = name;
                true
            }
            _ => false,
        }
    }

    /// Recolour group `gid` (one of `GROUP_COLORS`).
    pub fn set_group_color(&mut self, gid: u64, color: &str) -> bool {
        if !GROUP_COLORS.contains(&color) {
            return false;
        }
        match self.group_mut(gid) {
            Some(g) if g.color != color => {
                g.color = color.to_string();
                true
            }
            _ => false,
        }
    }

    /// Fold group `gid` to its chip or open it. Collapsing the group the
    /// active tab is in selects `nearest_outside` first (the caller's job:
    /// it may have to open a tab when there is none); here the flag only.
    pub fn set_group_collapsed(&mut self, gid: u64, collapsed: bool) -> bool {
        match self.group_mut(gid) {
            Some(g) if g.collapsed != collapsed => {
                g.collapsed = collapsed;
                true
            }
            _ => false,
        }
    }

    /// The tab to show when group `gid` collapses around the active tab: the
    /// nearest one after the group that isn't folded away, else before it.
    /// `None`: there is no such tab (the caller opens a new one).
    pub fn nearest_outside(&self, gid: u64) -> Option<usize> {
        let (s, e) = self.group_range(gid)?;
        let open = |t: &&Tab| t.group != Some(gid) && !self.in_collapsed_group(t);
        self.tabs[e..]
            .iter()
            .find(open)
            .or_else(|| self.tabs[..s].iter().rev().find(open))
            .map(|t| t.id)
    }

    // ---- moving --------------------------------------------------------------

    /// Move `id` with its split partner so it lands before tab `before`
    /// (`None` = the end), in group `group` (`None` = ungrouped). A pinned
    /// tab stays among the pinned ones and joins no group; others stay after
    /// them. A spot inside another group or between split panes snaps to the
    /// nearest edge. Whether anything changed.
    pub fn place_unit(&mut self, id: usize, before: Option<usize>, group: Option<u64>) -> bool {
        let unit = self.unit_of(id);
        let Some(&first) = unit.first() else {
            return false;
        };
        // A drop on a split pane means its pair.
        let before = before.map(|b| self.split_of(b).map_or(b, |s| s.left));
        let at = match before {
            Some(b) if unit.contains(&b) => self.index_of(first).unwrap_or(0),
            Some(b) => match self.index_of(b) {
                Some(bi) => {
                    bi - unit
                        .iter()
                        .filter(|u| self.index_of(**u).is_some_and(|ui| ui < bi))
                        .count()
                }
                None => self.tabs.len() - unit.len(),
            },
            None => self.tabs.len() - unit.len(),
        };
        self.place_at(&unit, at, group)
    }

    /// Take the `unit`'s tabs out, give them `group`, put them back at index
    /// `at` among the other tabs (snapped), keep the active tab, normalize.
    fn place_at(&mut self, unit: &[usize], at: usize, group: Option<u64>) -> bool {
        let shape = self.shape();
        let aid = self.active_id();
        let pinned = unit
            .first()
            .and_then(|u| self.tab(*u))
            .is_some_and(|t| t.pinned);
        let group = if pinned {
            None
        } else {
            group.filter(|g| self.group(*g).is_some())
        };
        let mut moved = Vec::with_capacity(unit.len());
        for u in unit {
            if let Some(i) = self.index_of(*u) {
                moved.push(self.tabs.remove(i));
            }
        }
        for t in &mut moved {
            t.group = group;
        }
        let at = self.snap_index(at.min(self.tabs.len()), pinned, group);
        for (k, t) in moved.into_iter().enumerate() {
            self.tabs.insert(at + k, t);
        }
        self.restore_active(aid);
        self.normalize();
        self.shape() != shape
    }

    /// The allowed insertion index nearest `at` (with the moving tabs taken
    /// out): among the pinned tabs for a pinned unit, after them otherwise;
    /// within `group` when it has tabs, never strictly inside another group;
    /// never between split panes.
    fn snap_index(&self, at: usize, pinned: bool, group: Option<u64>) -> usize {
        let n = self.tabs.len();
        let p = self.pinned_count();
        if pinned {
            return at.min(p);
        }
        let mut at = at.clamp(p, n);
        match group.and_then(|g| self.group_range(g)) {
            Some((s, e)) => at = at.clamp(s, e),
            None => {
                for g in &self.groups {
                    if let Some((s, e)) = self.group_range(g.id) {
                        if s < at && at < e {
                            at = if at - s <= e - at { s } else { e };
                        }
                    }
                }
            }
        }
        if at > 0
            && at < n
            && self.split_of(self.tabs[at].id).map(|s| s.right) == Some(self.tabs[at].id)
        {
            at -= 1;
        }
        at
    }

    /// Move group `gid` as a whole so it lands before tab `before` (`None` =
    /// the end) — never inside another group, between split panes or among
    /// the pinned tabs. Whether anything changed.
    pub fn move_group(&mut self, gid: u64, before: Option<usize>) -> bool {
        let members = self.group_members(gid);
        if members.is_empty() || before.is_some_and(|b| members.contains(&b)) {
            return false;
        }
        let shape = self.shape();
        let aid = self.active_id();
        let before = before.map(|b| self.split_of(b).map_or(b, |s| s.left));
        let mut moved = Vec::with_capacity(members.len());
        for m in &members {
            if let Some(i) = self.index_of(*m) {
                moved.push(self.tabs.remove(i));
            }
        }
        let at = before
            .and_then(|b| self.index_of(b))
            .unwrap_or(self.tabs.len());
        let at = self.snap_index(at, false, None);
        for (k, t) in moved.into_iter().enumerate() {
            self.tabs.insert(at + k, t);
        }
        self.restore_active(aid);
        self.normalize();
        self.shape() != shape
    }

    /// Pin or unpin `id`. Pinning ends its split and takes it out of its
    /// group; it goes to the end of the pinned tabs. Unpinning puts it right
    /// after them.
    pub fn set_pinned(&mut self, id: usize, pinned: bool) -> bool {
        let Some(i) = self.index_of(id) else {
            return false;
        };
        if self.tabs[i].pinned == pinned {
            return false;
        }
        if pinned {
            self.unsplit(id);
        }
        let aid = self.active_id();
        let mut t = self.tabs.remove(i);
        t.pinned = pinned;
        t.group = None;
        let p = self.pinned_count();
        self.tabs.insert(p, t);
        self.restore_active(aid);
        self.normalize();
        true
    }

    /// Where a new tab goes: strip index `at` (`None` = the end), moved off
    /// the pinned tabs and from between split panes (it goes after the
    /// pair). It joins its opener's group — placed within it — or a group
    /// it lands strictly inside.
    pub fn new_tab_slot(&self, at: Option<usize>, opener: Option<usize>) -> (usize, Option<u64>) {
        let n = self.tabs.len();
        let p = self.pinned_count();
        let mut at = at.unwrap_or(n).clamp(p, n);
        let mut group = opener.and_then(|o| self.tab(o)).and_then(|t| t.group);
        match group.and_then(|g| self.group_range(g)) {
            Some((s, e)) => at = at.clamp(s, e),
            None => {
                group = None;
                if at > 0 && at < n {
                    let (l, r) = (self.tabs[at - 1].group, self.tabs[at].group);
                    if l.is_some() && l == r {
                        group = l;
                    }
                }
            }
        }
        if at > 0
            && at < n
            && self.split_of(self.tabs[at].id).map(|s| s.right) == Some(self.tabs[at].id)
        {
            at += 1;
        }
        (at, group)
    }

    // ---- between windows ------------------------------------------------------

    /// Take `id` and its split partner out of this window (to move them to
    /// another). They leave their group; their split comes with them.
    /// `active` moves on as when closing.
    pub fn take_unit(&mut self, id: usize) -> Option<(Vec<Tab>, Option<Split>)> {
        let unit = self.unit_of(id);
        let first = self.index_of(*unit.first()?)?;
        let split = self.split_of(id).copied();
        let aid = self.active_id();
        let was_active = aid.is_some_and(|a| unit.contains(&a));
        self.splits
            .retain(|s| !unit.contains(&s.left) && !unit.contains(&s.right));
        let mut out = Vec::with_capacity(unit.len());
        for u in &unit {
            if let Some(i) = self.index_of(*u) {
                let mut t = self.tabs.remove(i);
                t.group = None;
                out.push(t);
            }
        }
        self.mru.retain(|x| !unit.contains(x));
        if was_active {
            self.reselect_after_removal(first, true);
        } else {
            self.restore_active(aid);
        }
        self.drop_empty_groups();
        self.note_active();
        Some((out, split))
    }

    /// Take group `gid` out of this window with all its tabs (which keep
    /// their group) and the splits among them.
    pub fn take_group(&mut self, gid: u64) -> Option<(Group, Vec<Tab>, Vec<Split>)> {
        let group = self.group(gid)?.clone();
        let (start, _) = self.group_range(gid)?;
        let members = self.group_members(gid);
        let aid = self.active_id();
        let was_active = aid.is_some_and(|a| members.contains(&a));
        let splits: Vec<Split> = self
            .splits
            .iter()
            .filter(|s| members.contains(&s.left))
            .copied()
            .collect();
        self.splits.retain(|s| !members.contains(&s.left));
        let mut out = Vec::with_capacity(members.len());
        for m in &members {
            if let Some(i) = self.index_of(*m) {
                out.push(self.tabs.remove(i));
            }
        }
        self.groups.retain(|g| g.id != gid);
        self.mru.retain(|x| !members.contains(x));
        if was_active {
            self.reselect_after_removal(start, true);
        } else {
            self.restore_active(aid);
        }
        self.note_active();
        Some((group, out, splits))
    }

    /// Bring in tabs from another window, before tab `before` (`None` = the
    /// end): a whole group (`group` is its record — the tabs keep it), or a
    /// unit that joins group `into` of this window (or none). Splits among
    /// them come along. The active tab stays.
    pub fn adopt(
        &mut self,
        mut tabs: Vec<Tab>,
        splits: Vec<Split>,
        group: Option<Group>,
        before: Option<usize>,
        into: Option<u64>,
    ) {
        if tabs.is_empty() {
            return;
        }
        let aid = self.active_id();
        let whole_group = group.is_some();
        let gid = match group {
            Some(g) => {
                let id = g.id;
                if self.group(id).is_none() {
                    self.groups.push(Group {
                        collapsed: false,
                        ..g
                    });
                }
                Some(id)
            }
            None => into.filter(|g| self.group(*g).is_some()),
        };
        let pinned = tabs[0].pinned;
        for t in &mut tabs {
            t.group = if t.pinned { None } else { gid };
        }
        let before = before.map(|b| self.split_of(b).map_or(b, |s| s.left));
        let at = before
            .and_then(|b| self.index_of(b))
            .unwrap_or(self.tabs.len());
        let at = self.snap_index(at, pinned, if whole_group { None } else { gid });
        for (k, t) in tabs.into_iter().enumerate() {
            self.tabs.insert(at + k, t);
        }
        self.splits.extend(splits);
        self.restore_active(aid);
        self.normalize();
    }

    // ---- invariants -------------------------------------------------------------

    /// Repair the invariants (see the module docs) after any change: drops
    /// broken splits and unknown groups, puts split panes side by side and
    /// each group's tabs together (where its first tab is), pinned tabs
    /// first, keeps the active tab and unfolds its group.
    pub fn normalize(&mut self) {
        let aid = self.active_id();
        let mut seen = HashSet::new();
        self.groups.retain(|g| seen.insert(g.id));
        let known: HashSet<u64> = self.groups.iter().map(|g| g.id).collect();
        for t in &mut self.tabs {
            if t.pinned || t.group.is_some_and(|g| !known.contains(&g)) {
                t.group = None;
            }
        }
        // Splits: two distinct, unpinned tabs of this window, each in one.
        let mut used = HashSet::new();
        let tabs = &self.tabs;
        let ok = |id: usize| tabs.iter().any(|t| t.id == id && !t.pinned);
        self.splits.retain(|s| {
            let fine = s.left != s.right
                && ok(s.left)
                && ok(s.right)
                && !used.contains(&s.left)
                && !used.contains(&s.right);
            if fine {
                used.insert(s.left);
                used.insert(s.right);
            }
            fine
        });
        // Panes share the left one's group and sit side by side.
        for k in 0..self.splits.len() {
            self.splits[k].ratio = clamp_ratio(self.splits[k].ratio);
            let s = self.splits[k];
            let g = self.tab(s.left).and_then(|t| t.group);
            if let Some(t) = self.tab_mut(s.right) {
                t.group = g;
            }
            if let (Some(li), Some(ri)) = (self.index_of(s.left), self.index_of(s.right)) {
                if ri != li + 1 {
                    let t = self.tabs.remove(ri);
                    let li = self.index_of(s.left).unwrap_or(0);
                    self.tabs.insert(li + 1, t);
                }
            }
        }
        // Each group's tabs together, where its first tab is (stable).
        let mut order = Vec::with_capacity(self.tabs.len());
        let mut done = HashSet::new();
        for (i, t) in self.tabs.iter().enumerate() {
            match t.group {
                None => order.push(i),
                Some(g) => {
                    if done.insert(g) {
                        order.extend(
                            self.tabs
                                .iter()
                                .enumerate()
                                .filter(|(_, u)| u.group == Some(g))
                                .map(|(j, _)| j),
                        );
                    }
                }
            }
        }
        if order.iter().enumerate().any(|(k, i)| k != *i) {
            let mut slots: Vec<Option<Tab>> = std::mem::take(&mut self.tabs)
                .into_iter()
                .map(Some)
                .collect();
            self.tabs = order.into_iter().filter_map(|i| slots[i].take()).collect();
        }
        // Pinned first (stable: pinned tabs are never grouped or split).
        if self.tabs.iter().skip_while(|t| t.pinned).any(|t| t.pinned) {
            self.tabs.sort_by_key(|t| !t.pinned);
        }
        self.drop_empty_groups();
        self.restore_active(aid);
        if let Some(id) = self.active_id() {
            self.expand_group_of(id);
        }
    }

    /// The invariants hold (tests; debug builds log a broken one with every
    /// strip push — `tabs::emit_now`).
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub fn check(&self) -> Result<(), String> {
        let p = self.pinned_count();
        if self.tabs[..p].iter().any(|t| !t.pinned) {
            return Err("pinned tabs are not first".into());
        }
        for t in &self.tabs[..p] {
            if t.group.is_some() || self.split_of(t.id).is_some() {
                return Err(format!("pinned tab {} is grouped or split", t.id));
            }
        }
        let mut seen = HashSet::new();
        for s in &self.splits {
            if s.left == s.right || !seen.insert(s.left) || !seen.insert(s.right) {
                return Err(format!("split {s:?} repeats a tab"));
            }
            let (Some(li), Some(ri)) = (self.index_of(s.left), self.index_of(s.right)) else {
                return Err(format!("split {s:?} names a missing tab"));
            };
            if ri != li + 1 {
                return Err(format!("split {s:?} panes are not side by side"));
            }
            if self.tabs[li].group != self.tabs[ri].group {
                return Err(format!("split {s:?} panes are in different groups"));
            }
            if !(MIN_RATIO..=MAX_RATIO).contains(&s.ratio) {
                return Err(format!("split {s:?} ratio out of range"));
            }
        }
        let mut ids = HashSet::new();
        for g in &self.groups {
            if !ids.insert(g.id) {
                return Err(format!("group {} twice", g.id));
            }
            let Some((s, e)) = self.group_range(g.id) else {
                return Err(format!("group {} has no tabs", g.id));
            };
            if self.tabs[s..e].iter().any(|t| t.group != Some(g.id)) {
                return Err(format!("group {} is not contiguous", g.id));
            }
        }
        if let Some(t) = self
            .tabs
            .iter()
            .find(|t| t.group.is_some_and(|g| !ids.contains(&g)))
        {
            return Err(format!("tab {} names an unknown group", t.id));
        }
        if !self.tabs.is_empty() && self.active >= self.tabs.len() {
            return Err("active out of range".into());
        }
        if let Some(t) = self.active_tab() {
            if self.in_collapsed_group(t) {
                return Err(format!("active tab {} is folded away", t.id));
            }
        }
        Ok(())
    }
}

/// A group name as stored: trimmed, at most 40 characters.
fn clean_name(name: &str) -> String {
    name.trim().chars().take(40).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(n: usize) -> WinState {
        let mut w = WinState::default();
        for id in 0..n {
            w.tabs.push(Tab::for_test(id));
        }
        w
    }

    fn ids(w: &WinState) -> Vec<usize> {
        w.tabs.iter().map(|t| t.id).collect()
    }

    fn groups(w: &WinState) -> Vec<Option<u64>> {
        w.tabs.iter().map(|t| t.group).collect()
    }

    #[track_caller]
    fn ok(w: &WinState) {
        if let Err(e) = w.check() {
            panic!(
                "invariant broken: {e}\n tabs {:?}\n groups {:?}\n splits {:?}",
                ids(w),
                groups(w),
                w.splits
            );
        }
    }

    fn pin(w: &mut WinState, id: usize) {
        assert!(w.set_pinned(id, true));
    }

    // ---- split view ----

    #[test]
    fn split_moves_the_second_tab_beside_the_first() {
        let mut w = win(5);
        w.active = 1;
        assert!(w.split_with(1, 4));
        assert_eq!(ids(&w), [0, 1, 4, 2, 3]);
        assert_eq!(w.visible_ids(), [1, 4]);
        assert_eq!(w.active_tab().unwrap().id, 1, "focus stays");
        assert!(w.is_visible(4) && !w.is_visible(2));
        ok(&w);
        // From the right: still a on the left, b right after it.
        let mut w = win(5);
        assert!(w.split_with(3, 0));
        assert_eq!(ids(&w), [1, 2, 3, 0, 4]);
        ok(&w);
        // Same tab / pinned: refused.
        let mut w = win(3);
        assert!(!w.split_with(1, 1));
        pin(&mut w, 0);
        assert!(!w.split_with(0, 2) && !w.split_with(2, 0));
        assert!(w.splits.is_empty());
        ok(&w);
    }

    #[test]
    fn several_pairs_and_resplitting() {
        let mut w = win(6);
        assert!(w.split_with(0, 1));
        assert!(w.split_with(3, 4));
        assert_eq!(w.splits.len(), 2);
        ok(&w);
        // Only the active tab's pair is on screen.
        w.activate(4);
        assert_eq!(w.visible_ids(), [3, 4]);
        w.activate(2);
        assert_eq!(w.visible_ids(), [2]);
        // Splitting a paired tab with another ends its old pair.
        assert!(w.split_with(2, 4));
        assert_eq!(w.splits.len(), 2);
        assert_eq!(w.partner_of(2), Some(4));
        assert_eq!(w.partner_of(3), None);
        ok(&w);
    }

    #[test]
    fn closing_a_pane_leaves_the_other_shown() {
        let mut w = win(4);
        w.split_with(1, 2);
        w.activate(2); // focused: the right pane
        w.remove(2);
        assert_eq!(w.active_tab().unwrap().id, 1, "the left pane takes over");
        assert!(w.splits.is_empty());
        ok(&w);
        // Closing the unfocused pane keeps the focused one.
        let mut w = win(4);
        w.split_with(1, 2);
        w.activate(1);
        w.remove(2);
        assert_eq!(w.active_tab().unwrap().id, 1);
        assert!(w.splits.is_empty());
        ok(&w);
    }

    #[test]
    fn swap_and_ratio() {
        let mut w = win(3);
        w.split_with(0, 1);
        assert!(w.set_split_ratio(0, 0.3));
        assert!(!w.set_split_ratio(1, 0.3), "unchanged");
        w.activate(0);
        assert!(w.swap_split(0));
        assert_eq!(ids(&w), [1, 0, 2]);
        let s = w.split_of(0).unwrap();
        assert_eq!((s.left, s.right), (1, 0));
        assert!((s.ratio - 0.7).abs() < 1e-9, "each page keeps its width");
        assert_eq!(w.active_tab().unwrap().id, 0, "focus follows the tab");
        // Limits.
        w.set_split_ratio(0, 0.0);
        assert_eq!(w.split_of(0).unwrap().ratio, MIN_RATIO);
        w.set_split_ratio(0, f64::NAN);
        assert_eq!(w.split_of(0).unwrap().ratio, DEFAULT_RATIO);
        ok(&w);
        assert!(w.unsplit(1).is_some());
        assert!(w.unsplit(1).is_none());
        assert_eq!(ids(&w), [1, 0, 2], "both stay where they are");
    }

    #[test]
    fn a_pair_moves_as_one() {
        let mut w = win(5);
        w.split_with(1, 2);
        // Drag the right pane to the end: the pair goes.
        assert!(w.place_unit(2, None, None));
        assert_eq!(ids(&w), [0, 3, 4, 1, 2]);
        ok(&w);
        // Drop something "between" the panes: it lands before the pair.
        assert!(w.place_unit(0, Some(2), None));
        assert_eq!(ids(&w), [3, 4, 0, 1, 2]);
        ok(&w);
        // The pair dropped at the front.
        assert!(w.place_unit(1, Some(3), None));
        assert_eq!(ids(&w), [1, 2, 3, 4, 0]);
        ok(&w);
        // A new tab "after the left pane" goes after the pair.
        assert_eq!(w.new_tab_slot(Some(1), None), (2, None));
        // ⌘-click from the left pane: right of the pair.
        assert_eq!(w.child_insert_index(1), 2);
    }

    #[test]
    fn pinning_a_pane_ends_its_split() {
        let mut w = win(4);
        w.split_with(2, 3);
        pin(&mut w, 3);
        assert!(w.splits.is_empty());
        assert_eq!(ids(&w), [3, 0, 1, 2]);
        ok(&w);
        assert!(w.set_pinned(3, false));
        assert_eq!(
            ids(&w),
            [3, 0, 1, 2],
            "first after the pinned tabs (none left)"
        );
        ok(&w);
    }

    #[test]
    fn switcher_shows_a_pair_once() {
        let mut w = win(4);
        w.split_with(1, 2);
        for id in [0, 1, 2, 3, 2] {
            w.activate(id);
        }
        // MRU: 2, 3, 1, 0 → the pair (1|2) once, as 2.
        assert_eq!(w.switcher_order(), [2, 3, 0]);
        let sw = w.switcher_step(1).unwrap();
        assert_eq!(sw.ids, [2, 3, 0]);
    }

    // ---- groups ----

    #[test]
    fn group_create_add_remove() {
        let mut w = win(6);
        assert!(w.create_group(7, 1, "  Work  ", "nope"));
        assert_eq!(w.group(7).unwrap().name, "Work");
        assert_eq!(w.group(7).unwrap().color, GROUP_COLORS[0]);
        assert!(w.add_to_group(4, 7));
        assert_eq!(ids(&w), [0, 1, 4, 2, 3, 5]);
        assert!(w.add_to_group(0, 7));
        assert_eq!(ids(&w), [1, 4, 0, 2, 3, 5]);
        ok(&w);
        // Removing the middle tab: it goes right after the group.
        assert!(w.remove_from_group(4));
        assert_eq!(ids(&w), [1, 0, 4, 2, 3, 5]);
        assert_eq!(w.tab(4).unwrap().group, None);
        // Removing the first tab: it stays in front.
        assert!(w.remove_from_group(1));
        assert_eq!(ids(&w), [1, 0, 4, 2, 3, 5]);
        assert_eq!(w.group_members(7), [0]);
        ok(&w);
        // The last tab out: the group goes.
        assert!(w.remove_from_group(0));
        assert!(w.groups.is_empty());
        ok(&w);
        // Next colours rotate.
        let mut w = win(4);
        w.create_group(1, 0, "", "");
        w.create_group(2, 1, "", "");
        assert_eq!(w.group(2).unwrap().color, GROUP_COLORS[1]);
        assert!(!w.create_group(2, 3, "", ""), "taken id");
        ok(&w);
    }

    #[test]
    fn a_new_group_from_the_middle_of_another_lands_after_it() {
        let mut w = win(5);
        w.create_group(1, 1, "A", "blue");
        w.add_to_group(2, 1);
        w.add_to_group(3, 1);
        assert_eq!(ids(&w), [0, 1, 2, 3, 4]);
        assert!(w.create_group(2, 2, "B", "red"));
        assert_eq!(ids(&w), [0, 1, 3, 2, 4]);
        assert_eq!(groups(&w), [None, Some(1), Some(1), Some(2), None]);
        ok(&w);
    }

    #[test]
    fn groups_stay_contiguous_under_drags() {
        let mut w = win(7);
        w.create_group(1, 2, "G", "green");
        w.add_to_group(3, 1);
        w.add_to_group(4, 1); // [0 1 (2 3 4) 5 6]
                              // Ungrouped drop strictly inside the group snaps to its nearest edge.
        assert!(w.place_unit(6, Some(3), None));
        assert_eq!(ids(&w), [0, 1, 6, 2, 3, 4, 5]);
        ok(&w);
        // Into the group: it joins where it was dropped.
        assert!(w.place_unit(0, Some(4), Some(1)));
        assert_eq!(ids(&w), [1, 6, 2, 3, 0, 4, 5]);
        assert_eq!(w.tab(0).unwrap().group, Some(1));
        ok(&w);
        // Asked to join the group far from it: clamped into the group.
        assert!(w.place_unit(5, Some(1), Some(1)));
        assert_eq!(ids(&w), [1, 6, 5, 2, 3, 0, 4]);
        ok(&w);
        // Out of the group, to the end.
        assert!(w.place_unit(3, None, None));
        assert_eq!(*ids(&w).last().unwrap(), 3);
        assert_eq!(w.tab(3).unwrap().group, None);
        ok(&w);
        // Dropped between two of a group's tabs, into it; then out to the end.
        let mut w = win(5);
        w.create_group(1, 1, "", "");
        w.add_to_group(2, 1); // [0 (1 2) 3 4]
        assert!(w.place_unit(4, Some(2), Some(1))); // between 1 and 2
        assert_eq!(ids(&w), [0, 1, 4, 2, 3]);
        assert_eq!(w.tab(4).unwrap().group, Some(1));
        assert!(w.place_unit(2, None, None)); // to the end: leaves
        assert_eq!(w.tab(2).unwrap().group, None);
        ok(&w);
    }

    #[test]
    fn whole_group_moves() {
        let mut w = win(6);
        w.create_group(1, 1, "", "");
        w.add_to_group(2, 1); // [0 (1 2) 3 4 5]
        w.create_group(2, 4, "", "");
        w.add_to_group(5, 2); // [0 (1 2) 3 (4 5)]
        assert!(w.move_group(1, None));
        assert_eq!(ids(&w), [0, 3, 4, 5, 1, 2]);
        ok(&w);
        // Dropped inside another group: snaps to its edge.
        assert!(w.move_group(1, Some(5)));
        ok(&w);
        assert!(ids(&w) == [0, 3, 1, 2, 4, 5] || ids(&w) == [0, 3, 4, 5, 1, 2]);
        assert!(!w.move_group(1, Some(1)), "onto itself");
        // Never before the pinned tabs.
        pin(&mut w, 0);
        w.move_group(2, Some(0));
        assert_eq!(ids(&w)[0], 0);
        ok(&w);
    }

    #[test]
    fn pinning_leaves_the_group() {
        let mut w = win(4);
        w.create_group(1, 1, "", "");
        w.add_to_group(2, 1);
        pin(&mut w, 2);
        assert_eq!(ids(&w), [2, 0, 1, 3]);
        assert_eq!(w.tab(2).unwrap().group, None);
        ok(&w);
        // A pinned tab can't join a group or be dropped among them.
        assert!(!w.add_to_group(2, 1));
        w.place_unit(2, Some(1), Some(1));
        assert_eq!(w.tab(2).unwrap().group, None);
        assert_eq!(ids(&w)[0], 2);
        ok(&w);
        // An unpinned tab can't be dropped among the pinned.
        w.place_unit(3, Some(2), None);
        assert_eq!(ids(&w)[0], 2);
        ok(&w);
    }

    #[test]
    fn pairs_inside_groups() {
        let mut w = win(6);
        w.create_group(1, 1, "", "");
        w.add_to_group(2, 1); // [0 (1 2) 3 4 5]
                              // Splitting a grouped tab with an outsider brings it into the group.
        assert!(w.split_with(2, 5));
        assert_eq!(ids(&w), [0, 1, 2, 5, 3, 4]);
        assert_eq!(w.tab(5).unwrap().group, Some(1));
        ok(&w);
        // Removing one pane from the group takes the pair.
        assert!(w.remove_from_group(5));
        assert_eq!(w.tab(2).unwrap().group, None);
        assert_eq!(w.tab(5).unwrap().group, None);
        ok(&w);
        // Adding a pane adds the pair.
        assert!(w.add_to_group(2, 1));
        assert_eq!(w.group_members(1), [1, 2, 5]);
        ok(&w);
        // A new group from a pane takes the pair along.
        assert!(w.create_group(9, 5, "", ""));
        assert_eq!(w.group_members(9), [2, 5]);
        ok(&w);
        // Ungrouping keeps the order.
        let before = ids(&w);
        assert!(w.ungroup(9));
        assert_eq!(ids(&w), before);
        ok(&w);
    }

    #[test]
    fn new_tabs_join_their_openers_group() {
        let mut w = win(4);
        w.create_group(1, 1, "", "");
        w.add_to_group(2, 1); // [0 (1 2) 3]
                              // Opened from 1: right after it, in the group.
        let at = w.child_insert_index(1);
        assert_eq!(w.new_tab_slot(Some(at), Some(1)), (2, Some(1)));
        // ⌘T: the end, ungrouped.
        assert_eq!(w.new_tab_slot(None, None), (4, None));
        // A duplicate inside the group stays in it.
        assert_eq!(w.new_tab_slot(Some(2), None), (2, Some(1)));
        // At the group's edge without an opener: outside.
        assert_eq!(w.new_tab_slot(Some(3), None), (3, None));
        // Never among the pinned.
        pin(&mut w, 0);
        assert_eq!(w.new_tab_slot(Some(0), None).0, 1);
        // Insert and check.
        let mut t = Tab::for_test(10);
        let (at, g) = w.new_tab_slot(Some(w.child_insert_index(2)), Some(2));
        t.group = g;
        t.opener = Some(2);
        w.insert_tab(at, t);
        ok(&w);
        assert_eq!(w.group_members(1), [1, 2, 10]);
    }

    #[test]
    fn collapsing_and_selection() {
        let mut w = win(5);
        w.create_group(1, 1, "", "");
        w.add_to_group(2, 1); // [0 (1 2) 3 4]
        w.activate(2);
        // The active tab's group folds: the nearest open tab after it.
        assert_eq!(w.nearest_outside(1), Some(3));
        w.activate(3);
        assert!(w.set_group_collapsed(1, true));
        ok(&w);
        // Strip-order cycling passes over folded tabs.
        w.activate(0);
        assert_eq!(w.relative_tab(1), Some(3));
        assert_eq!(w.relative_tab(-1), Some(4));
        // Picking a folded tab opens its group.
        w.activate(1);
        assert!(!w.group(1).unwrap().collapsed);
        ok(&w);
        // Closing the active tab passes over a folded group.
        w.activate(0);
        w.set_group_collapsed(1, true);
        w.remove(0);
        assert_eq!(w.active_tab().unwrap().id, 3);
        ok(&w);
        // Everything in one group: nothing outside.
        let mut w = win(2);
        w.create_group(1, 0, "", "");
        w.add_to_group(1, 1);
        assert_eq!(w.nearest_outside(1), None);
        // If it is folded anyway, closing picks a tab in it and unfolds.
        w.groups[0].collapsed = true;
        w.remove(0);
        assert!(!w.groups[0].collapsed);
        ok(&w);
    }

    #[test]
    fn closing_tabs_drops_empty_groups() {
        let mut w = win(3);
        w.create_group(1, 1, "", "");
        w.remove(1);
        assert!(w.groups.is_empty());
        ok(&w);
    }

    #[test]
    fn units_and_groups_move_between_windows() {
        let mut a = win(5);
        a.create_group(1, 1, "G", "red");
        a.add_to_group(2, 1);
        a.split_with(3, 4); // [0 (1 2) 3|4]
        a.activate(4);
        // The pair leaves; the window shows its neighbour (wraps to the last).
        let (tabs, split) = a.take_unit(3).unwrap();
        assert_eq!(tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [3, 4]);
        assert!(split.is_some());
        assert_eq!(a.active_tab().unwrap().id, 2);
        assert!(a.splits.is_empty());
        ok(&a);
        let mut b = win(2);
        b.tabs.iter_mut().for_each(|t| t.id += 100);
        b.adopt(tabs, split.into_iter().collect(), None, Some(101), None);
        assert_eq!(ids(&b), [100, 3, 4, 101]);
        assert_eq!(b.partner_of(3), Some(4));
        ok(&b);
        // A whole group: keeps its id, name and colour.
        let (g, tabs, splits) = a.take_group(1).unwrap();
        assert!(a.groups.is_empty());
        assert_eq!(ids(&a), [0]);
        ok(&a);
        b.adopt(tabs, splits, Some(g), None, None);
        assert_eq!(b.group(1).unwrap().name, "G");
        assert_eq!(b.group_members(1), [1, 2]);
        ok(&b);
        // A tab joining a group of the target window.
        let (tabs, _) = a.take_unit(0).unwrap();
        b.adopt(tabs, Vec::new(), None, Some(2), Some(1));
        assert_eq!(b.group_members(1), [1, 0, 2]);
        ok(&b);
    }

    #[test]
    fn normalize_repairs_anything() {
        let mut w = win(8);
        w.groups.push(Group {
            id: 1,
            name: String::new(),
            color: "blue".into(),
            collapsed: true,
        });
        w.groups.push(Group {
            id: 1,
            name: "dup".into(),
            color: "red".into(),
            collapsed: false,
        });
        w.tabs[1].group = Some(1);
        w.tabs[5].group = Some(1);
        w.tabs[6].group = Some(42); // unknown
        w.tabs[7].pinned = true;
        w.tabs[7].group = Some(1);
        w.splits = vec![
            Split {
                left: 2,
                right: 6,
                ratio: 3.0,
            },
            Split {
                left: 6,
                right: 0,
                ratio: 0.5,
            }, // 6 twice
            Split {
                left: 3,
                right: 3,
                ratio: 0.5,
            },
            Split {
                left: 4,
                right: 99,
                ratio: 0.5,
            },
            Split {
                left: 7,
                right: 0,
                ratio: 0.5,
            }, // pinned
        ];
        w.active = 5;
        w.normalize();
        ok(&w);
        assert_eq!(w.splits.len(), 1);
        assert_eq!(w.active_tab().unwrap().id, 5);
        assert!(
            !w.group(1).unwrap().collapsed,
            "the active tab's group opens"
        );
        assert_eq!(ids(&w)[0], 7);
    }

    /// Random operations never break an invariant.
    #[test]
    fn invariants_hold_under_random_operations() {
        // Tiny deterministic generator (no dependencies).
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        // How much structure the runs reached (so the test can't pass on
        // empty strips): pairs, groups, grouped pairs, folded groups.
        let mut seen = [0usize; 4];
        for round in 0..200 {
            let mut w = win(3 + round % 6);
            let mut next_id = 100;
            let mut next_gid = 1;
            for _ in 0..60 {
                let n = w.tabs.len();
                if n == 0 {
                    break;
                }
                let a = w.tabs[next(n)].id;
                let b = w.tabs[next(n)].id;
                let c = w.tabs[next(n)].id;
                let gid = w.groups.get(next(w.groups.len() + 1)).map(|g| g.id);
                match next(16) {
                    0 => {
                        w.split_with(a, b);
                    }
                    1 => {
                        w.unsplit(a);
                    }
                    2 => {
                        w.swap_split(a);
                    }
                    3 => {
                        w.create_group(next_gid, a, "g", "");
                        next_gid += 1;
                    }
                    4 => {
                        if let Some(g) = gid {
                            w.add_to_group(a, g);
                        }
                    }
                    5 => {
                        w.remove_from_group(a);
                    }
                    6 => {
                        w.place_unit(a, Some(b), gid);
                    }
                    7 => {
                        w.place_unit(a, None, gid);
                    }
                    8 => {
                        if let Some(g) = gid {
                            w.move_group(g, Some(b));
                        }
                    }
                    9 => {
                        w.set_pinned(a, !w.tab(a).unwrap().pinned);
                    }
                    10 => {
                        if n > 1 {
                            w.remove(a);
                        }
                    }
                    11 => {
                        w.activate(a);
                    }
                    12 => {
                        if let Some(g) = gid {
                            let folds_active = w.active_tab().is_some_and(|t| t.group == Some(g));
                            match w.nearest_outside(g) {
                                Some(o) if folds_active => {
                                    w.activate(o);
                                    w.set_group_collapsed(g, true);
                                }
                                _ if !folds_active => {
                                    w.set_group_collapsed(g, true);
                                }
                                _ => {}
                            }
                        }
                    }
                    13 => {
                        let opener = Some(a);
                        let (at, g) = w.new_tab_slot(Some(w.child_insert_index(a)), opener);
                        let mut t = Tab::for_test(next_id);
                        next_id += 1;
                        t.group = g;
                        t.opener = opener;
                        w.insert_tab(at, t);
                    }
                    14 => {
                        if let Some(g) = gid {
                            w.ungroup(g);
                        }
                    }
                    _ => {
                        if let Some((tabs, split)) = w.take_unit(a) {
                            if w.tabs.is_empty() {
                                w.adopt(tabs, split.into_iter().collect(), None, None, None);
                            } else {
                                // (`c` may be one of the tabs taken: then
                                // the end.)
                                w.adopt(tabs, split.into_iter().collect(), None, Some(c), gid);
                            }
                        }
                    }
                }
                ok(&w);
                seen[0] += w.splits.len();
                seen[1] += w.groups.len();
                seen[2] += w
                    .splits
                    .iter()
                    .filter(|s| w.tab(s.left).is_some_and(|t| t.group.is_some()))
                    .count();
                seen[3] += w.groups.iter().filter(|g| g.collapsed).count();
            }
        }
        assert!(seen.iter().all(|n| *n > 50), "{seen:?}");
    }
}
