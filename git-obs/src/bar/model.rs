use std::collections::HashMap;
use std::mem;

use chrono::{DateTime, Utc};

use crate::action::Action;
use crate::state::{Dot, Group, Pr, Repo, State, TrunkDot};

use super::input::Key;

pub const STALE_SECONDS: i64 = 45;
const COARSE_AFTER_SECONDS: i64 = 120;
const ROWS: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Mine,
    RevReq,
    Linked,
    Queue,
}

fn plain_lane(group: Group) -> Option<Lane> {
    match group {
        Group::Mine => Some(Lane::Mine),
        Group::RevReq => Some(Lane::RevReq),
        Group::Other => None,
    }
}

#[derive(Debug)]
pub struct Member {
    pub index: usize,
    pub parent: Option<u64>,
}

#[derive(Debug)]
pub struct Row {
    pub lane: Lane,
    pub members: Vec<Member>,
}

fn rows(repo: &Repo) -> Vec<Row> {
    let mut rows = [Lane::Mine, Lane::RevReq, Lane::Linked, Lane::Queue].map(|lane| Row {
        lane,
        members: Vec::new(),
    });
    let mut links = HashMap::new();
    for child in &repo.prs {
        if let Some(parent) = repo.branch_parent(child) {
            links.entry(parent.number).or_insert(None);
            links.insert(child.number, Some(parent.number));
        }
    }
    for (index, pr) in repo.prs.iter().enumerate() {
        let link = &pr.integration;
        let relation = links.get(&pr.number);
        let lane = if link.merge_queue_entry.is_some() {
            Lane::Queue
        } else if link.stack.is_some() || relation.is_some() {
            Lane::Linked
        } else if let Some(lane) = plain_lane(pr.group) {
            lane
        } else {
            continue;
        };
        rows[lane as usize].members.push(Member {
            index,
            parent: relation.copied().flatten(),
        });
    }
    for row in &mut rows {
        row.members.sort_unstable_by_key(|member| {
            let pr = &repo.prs[member.index];
            let link = &pr.integration;
            if let Some(entry) = &link.merge_queue_entry {
                (link.target(), 0, entry.position, pr.number)
            } else if let Some(stack) = &link.stack {
                (
                    "",
                    stack.number,
                    link.stack_position.unwrap_or(u32::MAX),
                    pr.number,
                )
            } else {
                ("", 0, 0, pr.number)
            }
        });
    }
    rows.into_iter()
        .filter(|row| matches!(row.lane, Lane::Mine | Lane::RevReq) || !row.members.is_empty())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    Trunk { slug: String },
    Issues,
    Prs,
    Pr { number: u64, lane: Lane },
}

impl Item {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pr { number: left, .. }, Self::Pr { number: right, .. }) => left == right,
            _ => self == other,
        }
    }

    fn row(&self) -> usize {
        match self {
            Self::Trunk { .. } => 0,
            Self::Issues | Self::Prs => 1,
            Self::Pr { lane, .. } => 2 + *lane as usize,
        }
    }

    fn action(&self, key: Key, slug: String) -> Option<Action> {
        match (self, key) {
            (Self::Trunk { .. }, Key::Enter) => Some(Action::Trunk { slug }),
            (Self::Issues, Key::Enter) => Some(Action::Issues { slug }),
            (Self::Prs, Key::Enter) => Some(Action::Prs { slug }),
            _ => None,
        }
    }
}

pub fn enter_action(dot: Dot, slug: String, number: u64) -> Action {
    match dot {
        Dot::Approved => Action::PrMerge { slug, number },
        Dot::Passing => Action::PrReview { slug, number },
        Dot::Draft => Action::PrReady { slug, number },
        Dot::Building => Action::PrChecks { slug, number },
        Dot::Failing | Dot::ChangesRequested | Dot::Conflict => Action::PrOpen { slug, number },
    }
}

fn pr_action(key: Key, dot: Dot, slug: String, number: u64) -> Option<Action> {
    match key {
        Key::Enter => Some(enter_action(dot, slug, number)),
        Key::Review => Some(Action::PrReview { slug, number }),
        Key::AgentReview => Some(Action::PrAgentReview { slug, number }),
        Key::Chat => Some(Action::PrChat { slug, number }),
        Key::Merge => Some(Action::PrMerge { slug, number }),
        Key::Close => Some(Action::PrClose { slug, number }),
        _ => None,
    }
}

fn build(state: Option<&State>, context: Option<&Repo>) -> (Vec<Item>, Vec<Row>) {
    let Some(state) = state else {
        return Default::default();
    };
    let trunks = state.repos.iter().map(|repo| Item::Trunk {
        slug: repo.slug.clone(),
    });
    let mut items: Vec<Item> = trunks.collect();
    let Some(repo) = context else {
        return (items, Vec::new());
    };
    items.extend([Item::Issues, Item::Prs]);
    let rows = rows(repo);
    for row in &rows {
        items.extend(row.members.iter().map(|member| Item::Pr {
            number: repo.prs[member.index].number,
            lane: row.lane,
        }));
    }
    (items, rows)
}

fn clean(text: String) -> String {
    if text.contains(char::is_control) {
        text.replace(char::is_control, " ")
    } else {
        text
    }
}

#[derive(Debug, Default)]
struct Selection {
    lane: Option<Lane>,
    anchor: Option<u64>,
    numbers: Vec<u64>,
}

fn pr_number(item: &Item) -> Option<u64> {
    match item {
        Item::Pr { number, .. } => Some(*number),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct Model {
    state: Option<State>,
    context: Option<String>,
    items: Vec<Item>,
    rows: Vec<Row>,
    selected: usize,
    focused: bool,
    notice: Option<String>,
    faults: Vec<(&'static str, String)>,
    stale_seconds: Option<i64>,
    selection: Option<Selection>,
    busy: Option<String>,
    spinner: Option<usize>,
}

impl Model {
    pub fn state(&self) -> Option<&State> {
        self.state.as_ref()
    }

    pub fn context(&self) -> Option<&str> {
        self.context.as_deref()
    }

    pub fn context_repo(&self) -> Option<&Repo> {
        self.state.as_ref()?.repo(self.context.as_deref()?)
    }

    #[cfg(test)]
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn selected_item(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn faults(&self) -> &[(&'static str, String)] {
        &self.faults
    }

    pub fn stale_seconds(&self) -> Option<i64> {
        self.stale_seconds
    }

    pub fn busy(&self) -> Option<&str> {
        self.busy.as_deref()
    }

    pub fn set_busy(&mut self, text: Option<String>) {
        self.busy = text;
    }

    pub fn spinner(&self) -> Option<usize> {
        self.spinner
    }

    pub fn set_spinner(&mut self, frame: Option<usize>) -> bool {
        mem::replace(&mut self.spinner, frame) != frame
    }

    pub fn marked(&self, number: u64) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|selection| selection.numbers.contains(&number))
    }

    pub fn marks(&self) -> &[u64] {
        self.selection
            .as_ref()
            .map_or(&[], |selection| &selection.numbers)
    }

    pub fn toggling(&self) -> bool {
        self.selection.as_ref().is_some_and(|s| s.lane.is_none())
    }

    pub fn selecting(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|selection| selection.anchor.is_some())
    }

    pub fn set_state(&mut self, state: Option<State>) {
        let anchor = self.selected_item().cloned();
        self.state = state;
        self.rebuild(anchor);
    }

    pub fn set_context(&mut self, context: Option<String>) -> bool {
        if self.context == context {
            return false;
        }
        let trunk = |item: &&Item| matches!(item, Item::Trunk { .. });
        let anchor = self.selected_item().filter(trunk).cloned();
        self.selection = None;
        self.context = context;
        self.rebuild(anchor);
        true
    }

    fn rebuild(&mut self, anchor: Option<Item>) {
        let (items, rows) = build(self.state.as_ref(), self.context_repo());
        self.rows = rows;
        let kept = anchor.and_then(|anchor| items.iter().position(|item| item.same(&anchor)));
        let last = items.len().saturating_sub(1);
        self.selected = kept.unwrap_or(self.selected).min(last);
        self.items = items;
        self.prune();
    }

    fn prune(&mut self) {
        let Some(mut selection) = self.selection.take() else {
            return;
        };
        selection.numbers.retain(|number| {
            self.items.iter().any(|item| {
                matches!(item, Item::Pr { number: n, lane }
                    if n == number && selection.lane.is_none_or(|l| l == *lane))
            })
        });
        selection.anchor = selection.anchor.filter(|anchor| {
            selection.numbers.contains(anchor)
                && matches!(self.selected_item(), Some(Item::Pr { lane, .. })
                    if Some(*lane) == selection.lane)
        });
        if !selection.numbers.is_empty() {
            self.selection = Some(selection);
        }
    }

    pub fn set_focused(&mut self, focused: bool) -> bool {
        mem::replace(&mut self.focused, focused) != focused
    }

    pub fn set_notice(&mut self, text: String) {
        self.notice = Some(clean(text));
    }

    pub fn clear_notice(&mut self) -> bool {
        self.notice.take().is_some()
    }

    pub fn set_fault(&mut self, label: &'static str, text: Option<String>) -> bool {
        let known = self.faults.iter().position(|(name, _)| *name == label);
        match (known, text.map(clean)) {
            (None, None) => false,
            (None, Some(text)) => {
                self.faults.push((label, text));
                true
            }
            (Some(index), None) => {
                self.faults.remove(index);
                true
            }
            (Some(index), Some(text)) => {
                let changed = self.faults[index].1 != text;
                self.faults[index].1 = text;
                changed
            }
        }
    }

    pub fn observe_clock(&mut self, now: DateTime<Utc>) -> bool {
        let age = self
            .state
            .as_ref()
            .map(|state| (now - state.checked_at).num_seconds());
        let stale = age.filter(|age| *age > STALE_SECONDS).map(|age| {
            if age < COARSE_AFTER_SECONDS {
                age
            } else {
                age - age % 60
            }
        });
        mem::replace(&mut self.stale_seconds, stale) != stale
    }

    pub fn clear_selection(&mut self) -> bool {
        self.selection.take().is_some()
    }

    pub fn toggle_mark(&mut self) -> bool {
        let Some(number) = self.selected_item().and_then(pr_number) else {
            return false;
        };
        let selection = self.selection.get_or_insert_default();
        selection.lane = None;
        selection.anchor = None;
        if let Some(index) = selection.numbers.iter().position(|n| *n == number) {
            selection.numbers.remove(index);
            if selection.numbers.is_empty() {
                self.selection = None;
            }
        } else {
            selection.numbers.push(number);
        }
        true
    }

    fn begin(&mut self) -> bool {
        let Some(Item::Pr { number, lane }) = self.selected_item().cloned() else {
            return false;
        };
        self.selection = Some(Selection {
            lane: Some(lane),
            anchor: Some(number),
            numbers: vec![number],
        });
        true
    }

    pub fn toggle_selecting(&mut self) -> bool {
        self.clear_selection() || self.begin()
    }

    fn stretch(&mut self, delta: isize) -> bool {
        let anchor = self
            .selection
            .as_ref()
            .and_then(|selection| selection.anchor);
        let anchor = anchor.and_then(|anchor| {
            self.items
                .iter()
                .position(|item| pr_number(item) == Some(anchor))
        });
        let span = self
            .selected_item()
            .and_then(|item| self.row_span(item.row()));
        let (Some(anchor), Some((start, len))) = (anchor, span) else {
            return false;
        };
        let next = self
            .selected
            .saturating_add_signed(delta)
            .clamp(start, start + len - 1);
        let range = anchor.min(next)..=anchor.max(next);
        if let Some(selection) = &mut self.selection {
            selection.numbers.clear();
            selection
                .numbers
                .extend(self.items[range].iter().filter_map(pr_number));
        }
        mem::replace(&mut self.selected, next) != next
    }

    pub fn extend(&mut self, delta: isize) -> bool {
        if !self.selecting() && !self.begin() {
            return self.step(delta);
        }
        self.stretch(delta);
        true
    }

    pub fn select_alike(&mut self) -> bool {
        let Some(Item::Pr { number, lane }) = self.selected_item().cloned() else {
            return false;
        };
        let Some(repo) = self.context_repo() else {
            return false;
        };
        let Some(dot) = repo.pr(number).map(Pr::dot) else {
            return false;
        };
        let row = self.rows.iter().find(|row| row.lane == lane).unwrap();
        let numbers = row
            .members
            .iter()
            .map(|member| &repo.prs[member.index])
            .filter(|pr| pr.dot() == dot)
            .map(|pr| pr.number)
            .collect();
        self.selection = Some(Selection {
            lane: Some(lane),
            anchor: None,
            numbers,
        });
        true
    }

    pub fn step(&mut self, delta: isize) -> bool {
        if self.selecting() {
            return self.stretch(delta);
        }
        let last = self.items.len().saturating_sub(1);
        let next = self.selected.saturating_add_signed(delta).min(last);
        let moved = mem::replace(&mut self.selected, next) != next;
        self.after_move(moved)
    }

    fn after_move(&mut self, moved: bool) -> bool {
        if self.toggling() && matches!(self.selected_item(), Some(Item::Pr { .. })) {
            return moved;
        }
        self.clear_selection() | moved
    }

    fn row_span(&self, row: usize) -> Option<(usize, usize)> {
        let start = self.items.iter().position(|item| item.row() == row)?;
        let len = self.items[start..]
            .iter()
            .take_while(|item| item.row() == row)
            .count();
        Some((start, len))
    }

    fn nearest_row(&self, from: usize, delta: isize) -> Option<(usize, usize)> {
        let mut row = from;
        loop {
            row = row.checked_add_signed(delta).filter(|row| *row < ROWS)?;
            if let Some(span) = self.row_span(row) {
                return Some(span);
            }
        }
    }

    pub fn climb(&mut self, delta: isize) -> bool {
        let moved = self.rise(delta);
        self.after_move(moved)
    }

    fn rise(&mut self, delta: isize) -> bool {
        let Some(row) = self.selected_item().map(Item::row) else {
            return false;
        };
        let Some((start, _)) = self.row_span(row) else {
            return false;
        };
        let Some((target, len)) = self.nearest_row(row, delta) else {
            return false;
        };
        let offset = self.selected - start;
        let next = target + offset.min(len - 1);
        mem::replace(&mut self.selected, next) != next
    }

    fn batch(&self, key: Key, numbers: &[u64]) -> Option<Action> {
        let slug = self.context.clone()?;
        let numbers = numbers.to_vec();
        match key {
            Key::Enter => Some(Action::PrsOpen { slug, numbers }),
            Key::AgentReview => Some(Action::PrsAgentReview { slug, numbers }),
            Key::Chat => Some(Action::PrsChat { slug, numbers }),
            Key::Enqueue => Some(Action::Enqueue { slug, numbers }),
            Key::Dequeue => Some(Action::Dequeue { slug, numbers }),
            Key::Stack => Some(Action::PrsStack { slug, numbers }),
            Key::Merge => Some(Action::PrsMerge { slug, numbers }),
            _ => None,
        }
    }

    pub fn action(&self, key: Key) -> Option<Action> {
        let marks = self.marks();
        if marks.len() > 1 {
            return self.batch(key, marks);
        }
        let item = self.selected_item()?;
        match item {
            Item::Pr { number, .. } => {
                let number = marks.first().copied().unwrap_or(*number);
                if matches!(key, Key::Enqueue | Key::Dequeue) {
                    return self.batch(key, &[number]);
                }
                let pr = self.context_repo()?.pr(number)?;
                if key == Key::Stack && pr.integration.stack.is_some() {
                    return self.batch(key, &[number]);
                }
                pr_action(key, pr.dot(), self.context.clone()?, number)
            }
            Item::Trunk { slug } => item.action(key, slug.clone()),
            _ => item.action(key, self.context.clone()?),
        }
    }

    pub fn pulsing(&self) -> bool {
        let Some(state) = &self.state else {
            return false;
        };
        let trunk = |repo: &Repo| repo.trunk.dot() == TrunkDot::Building;
        state.repos.iter().any(trunk)
            || self.context_repo().is_some_and(|repo| {
                self.rows.iter().any(|row| {
                    row.members
                        .iter()
                        .any(|member| repo.prs[member.index].dot() == Dot::Building)
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::fixtures::{model, now, pr, repo, select, state, two_repos};
    use crate::state::{Mergeable, Rollup};
    use chrono::Duration;

    const WIDGETS: &str = "acme/widgets";

    fn trunk(slug: &str) -> Item {
        Item::Trunk {
            slug: slug.to_string(),
        }
    }

    fn dot(number: u64, group: Group) -> Item {
        Item::Pr {
            number,
            lane: plain_lane(group).unwrap(),
        }
    }

    fn action_on(item: &Item, key: Key) -> Option<Action> {
        let mut model = model();
        select(&mut model, item);
        model.action(key)
    }

    #[test]
    fn items_run_trunks_then_counts_then_each_group_ascending() {
        let expected = vec![
            trunk(WIDGETS),
            trunk("acme/gadgets"),
            Item::Issues,
            Item::Prs,
            dot(3, Group::Mine),
            dot(5, Group::Mine),
            dot(7, Group::Mine),
            dot(4, Group::RevReq),
            dot(9, Group::RevReq),
        ];
        assert_eq!(model().items(), expected);
    }

    #[test]
    fn without_a_context_only_trunks_are_items() {
        let mut model = model();
        model.set_context(None);
        assert_eq!(model.items(), [trunk(WIDGETS), trunk("acme/gadgets")]);
        model.set_context(Some("acme/unpolled".to_string()));
        assert_eq!(model.items().len(), 2);
    }

    #[test]
    fn selection_follows_its_pr_when_others_come_and_go() {
        let mut model = model();
        select(&mut model, &dot(7, Group::Mine));
        let mut next = two_repos();
        next.repos[0].prs.retain(|pr| pr.number != 3);
        next.repos[0].prs.push(pr(1, Group::Mine));
        next.repos[0].prs.push(pr(6, Group::Mine));
        next.repos[0].prs.push(pr(8, Group::RevReq));
        model.set_state(Some(next));
        assert_eq!(model.selected_item(), Some(&dot(7, Group::Mine)));
    }

    #[test]
    fn selection_follows_a_pr_that_changes_group() {
        let mut model = model();
        select(&mut model, &dot(3, Group::Mine));
        let mut next = two_repos();
        next.repos[0].prs[2].group = Group::RevReq;
        model.set_state(Some(next));
        assert_eq!(model.selected_item(), Some(&dot(3, Group::RevReq)));
    }

    #[test]
    fn selection_falls_to_the_nearest_item_when_its_pr_disappears() {
        let mut model = model();
        select(&mut model, &dot(5, Group::Mine));
        let mut next = two_repos();
        next.repos[0].prs.retain(|pr| pr.number != 5);
        model.set_state(Some(next));
        assert_eq!(model.selected_item(), Some(&dot(7, Group::Mine)));

        select(&mut model, &dot(9, Group::RevReq));
        let mut next = two_repos();
        next.repos[0].prs.retain(|pr| pr.group != Group::RevReq);
        model.set_state(Some(next));
        assert_eq!(model.selected_item(), Some(&dot(7, Group::Mine)));
    }

    #[test]
    fn trunk_selection_survives_a_repo_reorder_and_a_context_change() {
        let mut model = model();
        select(&mut model, &trunk("acme/gadgets"));
        let mut next = two_repos();
        next.repos.reverse();
        model.set_state(Some(next));
        assert_eq!(model.selected_item(), Some(&trunk("acme/gadgets")));
        model.set_context(Some("acme/gadgets".to_string()));
        assert_eq!(model.selected_item(), Some(&trunk("acme/gadgets")));
    }

    #[test]
    fn a_pr_selection_does_not_carry_into_another_repository() {
        let mut both = two_repos();
        both.repos[1].prs = vec![pr(5, Group::Mine), pr(8, Group::RevReq)];
        let mut model = Model::default();
        model.set_state(Some(both));
        model.set_context(Some(WIDGETS.to_string()));
        select(&mut model, &dot(5, Group::Mine));
        model.set_context(Some("acme/gadgets".to_string()));
        assert_eq!(model.selected_item(), Some(&dot(8, Group::RevReq)));
    }

    #[test]
    fn moving_stops_at_both_ends() {
        let mut model = model();
        assert!(!model.step(-1));
        assert_eq!(model.selected_item(), Some(&trunk(WIDGETS)));
        assert!(model.step(1));
        assert_eq!(model.selected_item(), Some(&trunk("acme/gadgets")));
        for _ in 0..20 {
            model.step(1);
        }
        assert_eq!(model.selected_item(), Some(&dot(9, Group::RevReq)));
        assert!(!model.step(1));
        assert!(model.step(-1));
        assert_eq!(model.selected_item(), Some(&dot(4, Group::RevReq)));
    }

    #[test]
    fn moving_with_nothing_to_select_is_harmless() {
        let mut model = Model::default();
        assert!(!model.step(1));
        assert!(!model.step(-1));
        assert_eq!(model.selected_item(), None);
        assert_eq!(model.action(Key::Enter), None);
    }

    #[test]
    fn up_and_down_move_between_rows_keeping_the_position() {
        let mut model = model();
        assert!(!model.climb(-1));
        assert!(model.climb(1));
        assert_eq!(model.selected_item(), Some(&Item::Issues));
        model.step(1);
        assert!(model.climb(1));
        assert_eq!(model.selected_item(), Some(&dot(5, Group::Mine)));
        model.step(1);
        assert!(model.climb(1));
        assert_eq!(model.selected_item(), Some(&dot(9, Group::RevReq)));
        assert!(!model.climb(1));
        assert!(model.climb(-1));
        assert_eq!(model.selected_item(), Some(&dot(5, Group::Mine)));
        assert!(model.climb(-1));
        assert_eq!(model.selected_item(), Some(&Item::Prs));
        assert!(model.climb(-1));
        assert_eq!(model.selected_item(), Some(&trunk("acme/gadgets")));
    }

    #[test]
    fn enter_on_trunk_and_counts() {
        let slug = || WIDGETS.to_string();
        assert_eq!(
            action_on(&trunk("acme/gadgets"), Key::Enter),
            Some(Action::Trunk {
                slug: "acme/gadgets".to_string()
            })
        );
        assert_eq!(
            action_on(&Item::Issues, Key::Enter),
            Some(Action::Issues { slug: slug() })
        );
        assert_eq!(
            action_on(&Item::Prs, Key::Enter),
            Some(Action::Prs { slug: slug() })
        );
        for key in [
            Key::Merge,
            Key::Close,
            Key::Review,
            Key::AgentReview,
            Key::Chat,
        ] {
            assert_eq!(action_on(&trunk(WIDGETS), key), None);
            assert_eq!(action_on(&Item::Issues, key), None);
            assert_eq!(action_on(&Item::Prs, key), None);
        }
    }

    fn one_of_each() -> Model {
        let mut approved = pr(1, Group::Mine);
        approved.review = crate::state::Review::Approved;
        let mut draft = pr(3, Group::Mine);
        draft.is_draft = true;
        let mut building = pr(4, Group::Mine);
        building.rollup = Rollup::Pending;
        let mut failing = pr(5, Group::RevReq);
        failing.rollup = Rollup::Failure;
        let mut asked = pr(6, Group::RevReq);
        asked.review = crate::state::Review::ChangesRequested;
        let mut conflicted = pr(7, Group::RevReq);
        conflicted.mergeable = Mergeable::Conflicting;
        let prs = vec![
            approved,
            pr(2, Group::Mine),
            draft,
            building,
            failing,
            asked,
            conflicted,
        ];
        let mut model = Model::default();
        model.set_state(Some(state(vec![repo(WIDGETS, Rollup::Success, prs)])));
        model.set_context(Some(WIDGETS.to_string()));
        model
    }

    fn press(model: &mut Model, number: u64, group: Group, key: Key) -> Option<Action> {
        select(model, &dot(number, group));
        model.action(key)
    }

    #[test]
    fn enter_does_what_the_dot_colour_calls_for() {
        let mut model = one_of_each();
        let slug = || WIDGETS.to_string();
        let enter = |model: &mut Model, number, group| press(model, number, group, Key::Enter);
        let merge = Action::PrMerge {
            slug: slug(),
            number: 1,
        };
        assert_eq!(enter(&mut model, 1, Group::Mine), Some(merge));
        let review = Action::PrReview {
            slug: slug(),
            number: 2,
        };
        assert_eq!(enter(&mut model, 2, Group::Mine), Some(review));
        let ready = Action::PrReady {
            slug: slug(),
            number: 3,
        };
        assert_eq!(enter(&mut model, 3, Group::Mine), Some(ready));
        let checks = Action::PrChecks {
            slug: slug(),
            number: 4,
        };
        assert_eq!(enter(&mut model, 4, Group::Mine), Some(checks));
        for number in [5, 6, 7] {
            let fix = Action::PrOpen {
                slug: slug(),
                number,
            };
            assert_eq!(enter(&mut model, number, Group::RevReq), Some(fix));
        }
    }

    #[test]
    fn letter_keys_mean_the_same_on_every_dot() {
        let mut model = one_of_each();
        let slug = || WIDGETS.to_string();
        for (number, group) in [(2, Group::Mine), (6, Group::RevReq)] {
            let review = Action::PrReview {
                slug: slug(),
                number,
            };
            assert_eq!(press(&mut model, number, group, Key::Review), Some(review));
            let agent = Action::PrAgentReview {
                slug: slug(),
                number,
            };
            assert_eq!(
                press(&mut model, number, group, Key::AgentReview),
                Some(agent)
            );
            let chat = Action::PrChat {
                slug: slug(),
                number,
            };
            assert_eq!(press(&mut model, number, group, Key::Chat), Some(chat));
            let merge = Action::PrMerge {
                slug: slug(),
                number,
            };
            assert_eq!(press(&mut model, number, group, Key::Merge), Some(merge));
            let close = Action::PrClose {
                slug: slug(),
                number,
            };
            assert_eq!(press(&mut model, number, group, Key::Close), Some(close));
        }
    }

    #[test]
    fn movement_and_escape_never_produce_an_action() {
        let inert = [
            Key::Left,
            Key::Right,
            Key::Up,
            Key::Down,
            Key::Escape,
            Key::Quit,
        ];
        for key in inert {
            assert_eq!(action_on(&dot(5, Group::Mine), key), None);
        }
    }

    #[test]
    fn pulsing_needs_a_building_dot_that_is_drawn() {
        let mut model = Model::default();
        assert!(!model.pulsing());
        model.set_state(Some(two_repos()));
        assert!(!model.pulsing());
        model.set_context(Some(WIDGETS.to_string()));
        assert!(model.pulsing());

        let mut other = pr(1, Group::Other);
        other.rollup = Rollup::Pending;
        let quiet = state(vec![repo(WIDGETS, Rollup::Success, vec![other])]);
        model.set_state(Some(quiet));
        assert!(!model.pulsing());
        let building = state(vec![repo(WIDGETS, Rollup::Pending, Vec::new())]);
        model.set_state(Some(building));
        assert!(model.pulsing());
    }

    #[test]
    fn staleness_starts_after_the_threshold_and_reports_changes() {
        let mut model = model();
        assert!(!model.observe_clock(now() + Duration::seconds(STALE_SECONDS)));
        assert_eq!(model.stale_seconds(), None);
        assert!(model.observe_clock(now() + Duration::seconds(46)));
        assert_eq!(model.stale_seconds(), Some(46));
        assert!(!model.observe_clock(now() + Duration::seconds(46)));
        assert!(model.observe_clock(now() + Duration::seconds(200)));
        assert_eq!(model.stale_seconds(), Some(180));
        assert!(!model.observe_clock(now() + Duration::seconds(230)));
        model.set_state(None);
        assert!(model.observe_clock(now() + Duration::seconds(230)));
        assert_eq!(model.stale_seconds(), None);
    }

    #[test]
    fn faults_report_only_real_changes() {
        let mut model = Model::default();
        assert!(!model.set_fault("poller", None));
        assert!(model.set_fault("poller", Some("exit 1\nno token".to_string())));
        assert!(!model.set_fault("poller", Some("exit 1\nno token".to_string())));
        assert_eq!(model.faults(), [("poller", "exit 1 no token".to_string())]);
        assert!(model.set_fault("poller", Some("exit 2".to_string())));
        assert!(model.set_fault("poller", None));
        assert!(model.faults().is_empty());
    }

    fn batch(numbers: &[u64]) -> Action {
        Action::PrsOpen {
            slug: WIDGETS.to_string(),
            numbers: numbers.to_vec(),
        }
    }

    #[test]
    fn selecting_extends_within_the_group_and_stops_at_its_edge() {
        let mut model = model();
        select(&mut model, &dot(3, Group::Mine));
        assert!(model.toggle_selecting());
        assert_eq!(model.marks(), [3]);
        model.step(1);
        model.step(1);
        assert_eq!(model.marks(), [3, 5, 7]);
        assert!(!model.step(1));
        assert_eq!(model.selected_item(), Some(&dot(7, Group::Mine)));
        model.step(-1);
        assert_eq!(model.marks(), [3, 5]);
        assert_eq!(model.action(Key::Enter), Some(batch(&[3, 5])));
        let review = Action::PrsAgentReview {
            slug: WIDGETS.to_string(),
            numbers: vec![3, 5],
        };
        assert_eq!(model.action(Key::AgentReview), Some(review));
        let chat = Action::PrsChat {
            slug: WIDGETS.to_string(),
            numbers: vec![3, 5],
        };
        assert_eq!(model.action(Key::Chat), Some(chat));
        assert_eq!(
            model.action(Key::Merge),
            Some(Action::PrsMerge {
                slug: WIDGETS.to_string(),
                numbers: vec![3, 5],
            })
        );
        assert_eq!(model.action(Key::Close), None);
        assert_eq!(model.action(Key::Review), None);
    }

    #[test]
    fn a_selection_can_grow_backwards_from_where_it_started() {
        let mut model = model();
        select(&mut model, &dot(7, Group::Mine));
        model.toggle_selecting();
        model.step(-1);
        assert_eq!(model.marks(), [5, 7]);
        model.step(-5);
        assert_eq!(model.marks(), [3, 5, 7]);
        assert_eq!(model.selected_item(), Some(&dot(3, Group::Mine)));
    }

    #[test]
    fn shift_arrows_start_a_selection_and_other_movement_ends_it() {
        let mut model = model();
        select(&mut model, &dot(4, Group::RevReq));
        assert!(model.extend(1));
        assert_eq!(model.marks(), [4, 9]);
        model.extend(-1);
        model.extend(-1);
        assert_eq!(model.marks(), [4]);
        assert_eq!(model.selected_item(), Some(&dot(4, Group::RevReq)));
        model.extend(1);
        assert!(model.toggle_selecting());
        assert!(model.marks().is_empty());
        model.extend(1);
        assert!(model.climb(-1));
        assert!(model.marks().is_empty());
        select(&mut model, &Item::Issues);
        assert!(model.extend(1));
        assert_eq!(model.selected_item(), Some(&Item::Prs));
        assert!(model.marks().is_empty());
        assert!(!model.toggle_selecting());
    }

    fn conflicted(number: u64, group: Group) -> Pr {
        let mut pr = pr(number, group);
        pr.mergeable = Mergeable::Conflicting;
        pr
    }

    #[test]
    fn select_alike_marks_every_dot_of_the_cursor_colour_in_its_group() {
        let prs = vec![
            conflicted(3, Group::Mine),
            pr(5, Group::Mine),
            conflicted(7, Group::Mine),
            conflicted(4, Group::RevReq),
        ];
        let mut model = Model::default();
        model.set_state(Some(state(vec![repo(WIDGETS, Rollup::Success, prs)])));
        model.set_context(Some(WIDGETS.to_string()));
        assert!(!model.select_alike());
        select(&mut model, &dot(3, Group::Mine));
        assert!(model.select_alike());
        assert_eq!(model.marks(), [3, 7]);
        assert!(!model.selecting());
        assert_eq!(model.action(Key::Enter), Some(batch(&[3, 7])));
        assert!(model.step(1));
        assert!(model.marks().is_empty());
        assert_eq!(model.selected_item(), Some(&dot(5, Group::Mine)));
    }

    #[test]
    fn a_lone_mark_acts_like_the_cursor() {
        let mut model = model();
        select(&mut model, &dot(3, Group::Mine));
        model.toggle_selecting();
        let merge = Action::PrMerge {
            slug: WIDGETS.to_string(),
            number: 3,
        };
        assert_eq!(model.action(Key::Merge), Some(merge));
    }

    #[test]
    fn toggled_dots_keep_pick_order_across_rows_and_refreshes() {
        let mut model = model();
        select(&mut model, &dot(7, Group::Mine));
        assert!(model.toggle_mark());
        model.step(-2);
        assert_eq!(model.action(Key::Stack), None);
        assert_eq!(
            model.action(Key::Enqueue),
            Some(Action::Enqueue {
                slug: WIDGETS.into(),
                numbers: vec![7],
            })
        );
        model.toggle_mark();
        model.climb(1);
        model.toggle_mark();
        model.set_state(Some(two_repos()));
        assert_eq!(model.marks(), [7, 3, 4]);
        assert_eq!(
            model.action(Key::Stack),
            Some(Action::PrsStack {
                slug: WIDGETS.into(),
                numbers: vec![7, 3, 4],
            })
        );
        model.toggle_mark();
        assert_eq!(
            model.action(Key::Merge),
            Some(Action::PrsMerge {
                slug: WIDGETS.into(),
                numbers: vec![7, 3],
            })
        );
        assert_eq!(
            model.action(Key::Dequeue),
            Some(Action::Dequeue {
                slug: WIDGETS.into(),
                numbers: vec![7, 3],
            })
        );
        model.set_context(Some("acme/gadgets".into()));
        assert!(model.marks().is_empty());
    }

    #[test]
    fn syncing_one_layer_requires_a_native_stack() {
        let mut model = model();
        select(&mut model, &dot(3, Group::Mine));
        assert_eq!(model.action(Key::Stack), None);
        let mut next = two_repos();
        next.repos[0].prs[2].integration.stack = Some(crate::state::Stack {
            number: 2,
            size: 2,
            base_ref: "main".into(),
        });
        model.set_state(Some(next));
        assert_eq!(
            model.action(Key::Stack),
            Some(Action::PrsStack {
                slug: WIDGETS.into(),
                numbers: vec![3],
            })
        );
    }

    #[test]
    fn branch_links_require_unique_same_repository_heads() {
        let mut parent = pr(404, Group::Other);
        parent.integration.same_repo = true;
        let mut child = pr(405, Group::Mine);
        child.integration.base_ref = parent.head_ref.clone();
        let mut repo = repo(WIDGETS, Rollup::Success, vec![parent, child]);
        assert_eq!(rows(&repo).len(), 2);
        repo.prs[1].integration.same_repo = true;
        let linked = rows(&repo);
        let row = &linked[2];
        assert_eq!(row.lane, Lane::Linked);
        assert_eq!(row.members[1].parent, Some(404));
        repo.prs[0].integration.same_repo = false;
        assert_eq!(repo.branch_parent(&repo.prs[1]), None);
        repo.prs[0].integration.same_repo = true;
        let mut second = repo.prs[0].clone();
        second.number = 406;
        repo.prs.push(second);
        assert_eq!(repo.branch_parent(&repo.prs[1]), None);
    }

    #[test]
    fn a_selection_drops_pull_requests_that_leave_the_group() {
        let mut model = model();
        select(&mut model, &dot(3, Group::Mine));
        model.toggle_selecting();
        model.step(2);
        assert_eq!(model.marks(), [3, 5, 7]);
        let prs = vec![pr(3, Group::Mine), pr(7, Group::RevReq)];
        model.set_state(Some(state(vec![repo(WIDGETS, Rollup::Success, prs)])));
        assert_eq!(model.marks(), [3]);
        model.set_context(None);
        assert!(model.marks().is_empty());
    }
}
