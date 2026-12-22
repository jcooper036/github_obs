use std::borrow::Cow;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::config::short_name;
use crate::state::{Dot, Group, Mergeable, Pr, Repo, Review, Rollup, TrunkDot};

use super::model::{Item, Lane, Model, Row};

const GREEN: Color = Color::Rgb(80, 200, 120);
const YELLOW: Color = Color::Rgb(240, 200, 60);
const YELLOW_DIM: Color = Color::Rgb(130, 105, 30);
const RED: Color = Color::Rgb(235, 80, 80);
const BLUE: Color = Color::Rgb(90, 150, 255);
const WHITE: Color = Color::Rgb(235, 235, 235);
const ORANGE: Color = Color::Rgb(255, 150, 50);
const GREY: Color = Color::Rgb(130, 130, 130);

const DOT: &str = "●";
const RING: &str = "◉";
const DIAMOND: &str = "◆";
const ELLIPSIS: &str = "…";
const SEPARATOR: &str = " · ";
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_COLUMNS: usize = 2;

const STACKED_ROWS: u16 = 6;
const MIN_INFO_COLUMNS: usize = 16;

const TRUNK_FIX_KEYS: &str = "enter start a fix agent · esc back";
const TRUNK_KEYS: &str = "enter build timeline · esc back";
const ISSUES_KEYS: &str = "enter pick an issue · esc back";
const PRS_KEYS: &str = "enter pick a pull request · esc back";
const SELECTING_KEYS: &str =
    "←/→ extend · s stack · q/u queue · m merge each · enter agent · c chat · g review · esc clear";
const SELECTED_KEYS: &str = "space toggle · s stack · q/u queue · m merge each · enter agent · c chat · g review · esc clear";
const TOGGLE_KEYS: &str = "space toggle · q enqueue · u dequeue · m merge · esc clear";
const STACK_KEYS: &str = "s sync stack · q/u queue · space mark · r review · m merge";

macro_rules! pr_keys {
    ($enter:literal) => {
        concat!(
            "enter ",
            $enter,
            " · q/u queue · space/v/* mark · r review · c chat · g agent · m merge · x close"
        )
    };
}

fn pr_keys(dot: Dot) -> &'static str {
    match dot {
        Dot::Approved => pr_keys!("merge"),
        Dot::Passing => pr_keys!("review"),
        Dot::Draft => pr_keys!("agent: get it ready"),
        Dot::Building => pr_keys!("checks"),
        Dot::Failing | Dot::ChangesRequested | Dot::Conflict => pr_keys!("agent: fix it"),
    }
}

pub fn draw(model: &Model, bright: bool, area: Rect, buf: &mut Buffer) {
    let painter = Painter {
        model,
        cursor: model.selected_item().filter(|_| model.focused()),
        bright,
        width: usize::from(area.width),
    };
    let needed = model.rows().len() + 3;
    let rows = if area.height >= STACKED_ROWS && usize::from(area.height) >= needed {
        painter.stacked(area.height)
    } else {
        painter.compact(area.height)
    };
    for (row, line) in rows {
        if row < area.height {
            let spinning = row == 0 && model.spinner().is_some();
            let reserved = if spinning { SPINNER_COLUMNS } else { 0 };
            let line = fit_cursor(line, painter.width.saturating_sub(reserved));
            buf.set_line(area.x, area.y + row, &line, area.width);
        }
    }
    if let Some(frame) = model
        .spinner()
        .filter(|_| area.width > 0 && area.height > 0)
    {
        let glyph = SPINNER[frame % SPINNER.len()];
        buf.set_string(
            area.x + area.width - 1,
            area.y,
            glyph,
            Style::new().fg(BLUE),
        );
    }
}

fn columns(text: &str) -> usize {
    Span::raw(text).width()
}

fn fit_cursor(mut line: Line<'_>, width: usize) -> Line<'_> {
    if width > 2 && line.width() > width {
        let mut offset = 0;
        for (index, span) in line.spans.iter().enumerate() {
            if span.style.add_modifier.contains(Modifier::REVERSED) {
                let selected = span.width();
                if selected <= width - 2 && offset + selected > width - 1 {
                    let mut start = index;
                    let mut room = (width - 2 - selected) / 2;
                    while start > 0 && line.spans[start - 1].width() <= room {
                        start -= 1;
                        room -= line.spans[start].width();
                    }
                    line.spans.drain(..start);
                    line.spans.insert(0, label(ELLIPSIS));
                }
                break;
            }
            offset += span.width();
        }
    }
    fit(line, width)
}

fn fit(line: Line<'_>, width: usize) -> Line<'_> {
    if line.width() <= width {
        return line;
    }
    let room = width.saturating_sub(1);
    let mut kept: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for grapheme in line.styled_graphemes(Style::default()) {
        let wide = columns(grapheme.symbol);
        if used + wide > room {
            break;
        }
        used += wide;
        match kept.last_mut() {
            Some(last) if last.style == grapheme.style => {
                last.content.to_mut().push_str(grapheme.symbol);
            }
            _ => kept.push(Span::styled(grapheme.symbol.to_string(), grapheme.style)),
        }
    }
    if width > 0 {
        kept.push(label(ELLIPSIS));
    }
    Line::from(kept)
}

fn label<'a>(text: impl Into<Cow<'a, str>>) -> Span<'a> {
    Span::styled(text, GREY)
}

fn age(seconds: i64) -> String {
    match seconds {
        ..120 => format!("{seconds}s"),
        120..7200 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

fn pr_words(pr: &Pr) -> String {
    let rollup = match pr.rollup {
        Rollup::Success => "passing",
        Rollup::Failure => "failing",
        Rollup::Pending => "building",
        Rollup::None => "no checks",
    };
    let review = match pr.review {
        Review::Approved => Some("approved"),
        Review::ChangesRequested => Some("changes requested"),
        Review::Required => Some("review required"),
        Review::None => None,
    };
    let words = [
        pr.is_draft.then_some("draft"),
        (pr.mergeable == Mergeable::Conflicting).then_some("conflict"),
        Some(rollup),
        review,
        pr.queued.then_some("local queue"),
    ];
    words.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

fn describe_pr(repo: &Repo, pr: &Pr, lane: Lane) -> (String, &'static str) {
    let link = &pr.integration;
    let mut parts = Vec::new();
    if let Some(entry) = &link.merge_queue_entry {
        parts.push(format!(
            "{} queue #{} {}",
            link.target(),
            entry.position,
            entry.state
        ));
    }
    if let Some(stack) = &link.stack {
        let position = link
            .stack_position
            .map_or_else(|| "?".into(), |n| n.to_string());
        parts.push(format!("stack #{} {position}/{}", stack.number, stack.size));
        let mut layers = repo
            .prs
            .iter()
            .filter(|p| {
                p.integration
                    .stack
                    .as_ref()
                    .is_some_and(|s| s.number == stack.number)
            })
            .collect::<Vec<_>>();
        layers.sort_unstable_by_key(|p| p.integration.stack_position.unwrap_or(u32::MAX));
        let mut chain = stack.base_ref.clone();
        for layer in layers {
            chain.push_str(&format!(" ← #{}", layer.number));
        }
        parts.push(chain);
    } else if let Some(parent) = repo.branch_parent(pr) {
        parts.push(format!("base {} (#{})", link.base_ref, parent.number));
    } else if !link.base_ref.is_empty() && link.base_ref != repo.trunk.branch {
        parts.push(format!("base {}", link.base_ref));
    }
    if link.auto_merge_enabled_at.is_some() {
        parts.push("auto-merge".into());
    }
    if link.merge_queue_enabled && link.merge_queue_entry.is_none() {
        parts.push(format!("{} queue enabled", link.target()));
    }
    if matches!(lane, Lane::Linked | Lane::Queue) {
        for child in &repo.prs {
            if child.integration.base_ref == pr.head_ref
                && repo
                    .branch_parent(child)
                    .is_some_and(|parent| parent.number == pr.number)
            {
                parts.push(format!("#{} targets {}", child.number, pr.head_ref));
            }
        }
        let group = match pr.group {
            Group::Mine => "MyPRs",
            Group::RevReq => "RevReq",
            Group::Other => "Other",
        };
        parts.push(group.into());
    }
    let keys = if parts.is_empty() {
        pr_keys(pr.dot())
    } else if link.stack.is_some() {
        STACK_KEYS
    } else {
        "q enqueue · u dequeue · space select · r review · m merge"
    };
    parts.push(format!("{} · {} · {}", pr.title, pr.author, pr_words(pr)));
    (format!("#{} {}", pr.number, parts.join(SEPARATOR)), keys)
}

fn describe_trunk(repo: &Repo) -> (String, &'static str) {
    let trunk = &repo.trunk;
    let (word, keys) = match trunk.dot() {
        TrunkDot::Failing => ("failing", TRUNK_FIX_KEYS),
        TrunkDot::Building => ("building", TRUNK_KEYS),
        TrunkDot::Passing => ("passing", TRUNK_KEYS),
        TrunkDot::Unknown => ("no checks", TRUNK_KEYS),
    };
    let sha = trunk.sha.get(..7).unwrap_or(&trunk.sha);
    let info = format!("{} {} {sha} {word}", repo.name(), trunk.branch);
    (info, keys)
}

fn row_label(repo: &Repo, row: &Row) -> String {
    let count = row.members.len();
    match row.lane {
        Lane::Mine => {
            let ready = row
                .members
                .iter()
                .filter(|m| !repo.prs[m.index].is_draft)
                .count();
            format!("MyPRs {count}/{ready}")
        }
        Lane::RevReq => format!("RevReq {count}"),
        Lane::Linked => format!("Linked {count}"),
        Lane::Queue => format!("Queue {count}"),
    }
}

struct Painter<'a> {
    model: &'a Model,
    cursor: Option<&'a Item>,
    bright: bool,
    width: usize,
}

impl<'a> Painter<'a> {
    fn mark(&self, colour: Color, chosen: bool) -> Style {
        let style = Style::new().fg(colour);
        if chosen {
            style.add_modifier(Modifier::REVERSED)
        } else {
            style
        }
    }

    fn yellow(&self) -> Color {
        if self.bright { YELLOW } else { YELLOW_DIM }
    }

    fn trunk_colour(&self, dot: TrunkDot) -> Color {
        match dot {
            TrunkDot::Failing => RED,
            TrunkDot::Building => self.yellow(),
            TrunkDot::Passing => GREEN,
            TrunkDot::Unknown => GREY,
        }
    }

    fn pr_dot(&self, pr: &Pr) -> Span<'a> {
        let dot = pr.dot();
        let colour = match dot {
            Dot::Conflict => ORANGE,
            Dot::Draft => WHITE,
            Dot::Failing | Dot::ChangesRequested => RED,
            Dot::Building => self.yellow(),
            Dot::Approved => BLUE,
            Dot::Passing => GREEN,
        };
        let glyph = match dot {
            _ if pr.queued => DIAMOND,
            Dot::ChangesRequested => RING,
            _ => DOT,
        };
        let chosen = matches!(self.cursor, Some(Item::Pr { number, .. }) if *number == pr.number);
        let style = self.mark(colour, chosen);
        if self.cursor.is_some() && self.model.marked(pr.number) {
            return Span::styled(glyph, style.add_modifier(Modifier::UNDERLINED));
        }
        Span::styled(glyph, style)
    }

    fn trunks(&self, named: bool) -> Vec<Span<'a>> {
        let repos: &[Repo] = self.model.state().map_or(&[], |state| &state.repos);
        let mut spans = Vec::new();
        if named {
            spans.push(label("trunk"));
        }
        for repo in repos {
            let chosen = matches!(self.cursor, Some(Item::Trunk { slug }) if *slug == repo.slug);
            if !spans.is_empty() {
                spans.push(Span::raw(if named { "  " } else { " " }));
            }
            let colour = self.trunk_colour(repo.trunk.dot());
            spans.push(Span::styled(DOT, self.mark(colour, chosen)));
            if named {
                spans.push(Span::styled(" ", self.mark(GREY, chosen)));
                spans.push(Span::styled(repo.name(), self.mark(GREY, chosen)));
            }
        }
        spans
    }

    fn summary(&self, repo: &'a Repo) -> Vec<Span<'a>> {
        let issues = format!("{} Issues", repo.issues_open);
        let mut prs = format!("{}/{} PRs", repo.prs_open, repo.prs_ready());
        if repo.prs.len() < repo.prs_open as usize {
            prs.push_str(ELLIPSIS);
        }
        let on_issues = matches!(self.cursor, Some(Item::Issues));
        let on_prs = matches!(self.cursor, Some(Item::Prs));
        vec![
            Span::styled(repo.name(), WHITE),
            Span::raw("  "),
            Span::styled(issues, self.mark(GREY, on_issues)),
            Span::raw("  "),
            Span::styled(prs, self.mark(GREY, on_prs)),
        ]
    }

    fn unpolled(&self) -> Option<Span<'a>> {
        let slug = self.model.context()?;
        Some(Span::styled(short_name(slug), WHITE))
    }

    fn group(&self, repo: &'a Repo, row: &Row, name: String, pad: usize) -> Vec<Span<'a>> {
        let mut spans = vec![label(format!("{name:<pad$}"))];
        let mut queue = None;
        let mut stack = None;
        for (index, member) in row.members.iter().enumerate() {
            let pr = &repo.prs[member.index];
            let link = &pr.integration;
            let target = (row.lane == Lane::Queue).then(|| link.target());
            let native = link.stack.as_ref().map(|stack| stack.number);
            let split = queue != target || stack != native;
            if split && stack.is_some() {
                spans.push(label(" )"));
            }
            if queue != target && queue.is_some() {
                spans.push(label(" ]"));
            }
            spans.push(Span::raw(if index == 0 && pad > 0 { "  " } else { " " }));
            if queue != target
                && let Some(base) = target
            {
                spans.push(label(base));
                spans.push(label(" [ "));
            }
            if split && native.is_some() {
                spans.push(label("( "));
            }
            spans.push(self.pr_dot(pr));
            if let Some(parent) = member.parent {
                spans.push(label(format!("→#{parent}")));
            }
            if link.auto_merge_enabled_at.is_some() {
                spans.push(label("a"));
            }
            if pr.group == Group::RevReq && row.lane != Lane::RevReq {
                spans.push(label("?"));
            }
            queue = target;
            stack = native;
        }
        if stack.is_some() {
            spans.push(label(" )"));
        }
        if queue.is_some() {
            spans.push(label(" ]"));
        }
        spans
    }

    fn context_rows(&self) -> Vec<Line<'a>> {
        let Some(repo) = self.model.context_repo() else {
            return self.unpolled().map(Line::from).into_iter().collect();
        };
        let rows = self.model.rows();
        let names: Vec<_> = rows.iter().map(|row| row_label(repo, row)).collect();
        let pad = names.iter().map(String::len).max().unwrap_or(0);
        let mut lines = vec![Line::from(self.summary(repo))];
        lines.extend(
            rows.iter()
                .zip(names)
                .map(|(row, name)| Line::from(self.group(repo, row, name, pad))),
        );
        lines
    }

    fn stacked(&self, height: u16) -> Vec<(u16, Line<'a>)> {
        let mut rows = vec![(0, Line::from(self.trunks(true)))];
        let context = self.context_rows();
        let start = if context.len() + 3 <= usize::from(height) {
            2
        } else {
            1
        };
        rows.extend((start..).zip(context));
        rows.push((height - 1, self.detail()));
        rows
    }

    fn compact(&self, height: u16) -> Vec<(u16, Line<'a>)> {
        let mut lines = Vec::new();
        let mut spans = self.trunks(false);
        if self.model.context().is_some() {
            spans.push(label(" │ "));
        }
        match self.model.context_repo() {
            Some(repo) => {
                spans.extend(self.summary(repo));
                let rows = self.model.rows();
                let split = if rows.len() > 2 {
                    (usize::from(height).saturating_sub(2)).min(rows.len())
                } else {
                    0
                };
                for (index, row) in rows.iter().enumerate() {
                    if index >= rows.len() - split {
                        lines.push(Line::from(spans));
                        spans = Vec::new();
                    } else {
                        spans.push(Span::raw("  "));
                    }
                    spans.extend(self.group(repo, row, row_label(repo, row), 0));
                }
            }
            None => spans.extend(self.unpolled()),
        }
        lines.push(Line::from(spans));
        lines.push(self.detail());
        (0..).zip(lines).collect()
    }

    fn describe(&self, item: &Item) -> Option<(String, &'static str)> {
        match item {
            Item::Trunk { slug } => self.model.state()?.repo(slug).map(describe_trunk),
            Item::Issues => {
                let repo = self.model.context_repo()?;
                Some((format!("{} open issues", repo.issues_open), ISSUES_KEYS))
            }
            Item::Prs => {
                let repo = self.model.context_repo()?;
                let info = format!(
                    "{} open pull requests, {} not draft",
                    repo.prs_open,
                    repo.prs_ready()
                );
                Some((info, PRS_KEYS))
            }
            Item::Pr { number, lane } => {
                let repo = self.model.context_repo()?;
                Some(describe_pr(repo, repo.pr(*number)?, *lane))
            }
        }
    }

    fn item_line(&self, info: String, keys: &'static str) -> Line<'a> {
        let info = Line::from(Span::styled(info, WHITE));
        let room = self.width.saturating_sub(columns(keys) + 2);
        let mut spans = if room >= MIN_INFO_COLUMNS {
            fit(info, room).spans
        } else {
            info.spans
        };
        spans.push(Span::raw("  "));
        spans.push(label(keys));
        Line::from(spans)
    }

    fn warnings(&self) -> Vec<String> {
        let Some(state) = self.model.state() else {
            return vec!["no state yet".to_string()];
        };
        let stale = self
            .model
            .stale_seconds()
            .map(|seconds| format!("state checked {} ago", age(seconds)));
        let usage = &state.usage;
        let throttled = usage.throttled.then(|| {
            format!(
                "throttled: {} GraphQL points and {} REST requests in the last hour, budget {}",
                usage.graphql_points_last_hour, usage.rest_requests_last_hour, usage.hourly_budget
            )
        });
        stale.into_iter().chain(throttled).collect()
    }

    fn report(&self) -> Line<'a> {
        let faults = self.model.faults().iter();
        let faults = faults.map(|(source, text)| Span::styled(format!("{source}: {text}"), RED));
        let warnings = self.warnings().into_iter();
        let warnings = warnings.map(|text| Span::styled(text, YELLOW));
        let mut spans = Vec::new();
        for span in faults.chain(warnings) {
            if !spans.is_empty() {
                spans.push(label(SEPARATOR));
            }
            spans.push(span);
        }
        Line::from(spans)
    }

    fn selection_line(&self) -> Option<Line<'a>> {
        self.cursor?;
        let marks = self.model.marks();
        let selecting = self.model.selecting();
        if marks.is_empty() {
            return None;
        }
        let numbers: Vec<String> = marks.iter().map(|number| format!("#{number}")).collect();
        let mut info = format!("{} selected: {}", marks.len(), numbers.join(" "));
        if self.model.toggling()
            && let Some(Item::Pr { number, .. }) = self.cursor
        {
            let pr = self.model.context_repo()?.pr(*number)?;
            info.push_str(&format!("{SEPARATOR}#{number} {}", pr.title));
        }
        let keys = if marks.len() == 1 {
            let marked = self.model.context_repo()?.pr(marks[0])?;
            if marked.integration.stack.is_some() {
                STACK_KEYS
            } else {
                TOGGLE_KEYS
            }
        } else if selecting {
            SELECTING_KEYS
        } else {
            SELECTED_KEYS
        };
        Some(self.item_line(info, keys))
    }

    fn detail(&self) -> Line<'a> {
        if let Some(notice) = self.model.notice() {
            return Line::from(Span::styled(notice, RED));
        }
        if let Some(busy) = self.model.busy() {
            return Line::from(Span::styled(busy, WHITE));
        }
        if let Some(line) = self.selection_line() {
            return line;
        }
        match self.cursor.and_then(|item| self.describe(item)) {
            Some((info, keys)) => self.item_line(info, keys),
            None => self.report(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::fixtures::{model, now, pr, repo, select, state, two_repos};
    use chrono::Duration;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen(model: &Model, bright: bool, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw(model, bright, frame.area(), frame.buffer_mut()))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn rows(model: &Model, width: u16, height: u16) -> Vec<String> {
        let buffer = screen(model, true, width, height);
        let row = |y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        (0..height).map(|y| row(y).trim_end().to_string()).collect()
    }

    fn mine(number: u64) -> Item {
        Item::Pr {
            number,
            lane: Lane::Mine,
        }
    }

    fn asked(number: u64) -> Item {
        Item::Pr {
            number,
            lane: Lane::RevReq,
        }
    }

    fn focused_on(item: &Item) -> Model {
        let mut model = model();
        model.set_focused(true);
        select(&mut model, item);
        model
    }

    fn detail(model: &Model) -> String {
        rows(model, 120, 7).pop().unwrap()
    }

    #[test]
    fn stacked_layout_puts_each_group_on_its_own_row() {
        let expected = [
            "trunk  ● widgets  ● gadgets",
            "",
            "widgets  12 Issues  6/5 PRs",
            "MyPRs 3/2  ● ◆ ●",
            "RevReq 2   ● ◉",
            "",
            "",
        ];
        assert_eq!(rows(&model(), 80, 7), expected);
    }

    #[test]
    fn stacked_layout_keeps_the_detail_on_the_last_row() {
        let screen = rows(&focused_on(&Item::Issues), 80, 9);
        assert_eq!(screen[4], "RevReq 2   ● ◉");
        assert_eq!(screen[5..8], ["", "", ""]);
        assert_eq!(screen[8], "12 open issues  enter pick an issue · esc back");
    }

    #[test]
    fn compact_layout_fits_everything_on_one_row() {
        let keys = pr_keys(Dot::ChangesRequested);
        let expected = [
            "● ● │ widgets  12 Issues  6/5 PRs  MyPRs 3/2 ● ◆ ●  RevReq 2 ● ◉".to_string(),
            format!("#9 Change 9 · bob · passing, changes requested  {keys}"),
            String::new(),
        ];
        assert_eq!(rows(&focused_on(&asked(9)), 160, 3), expected);
        assert_eq!(rows(&model(), 100, 5)[1..], ["", "", "", ""]);
    }

    #[test]
    fn context_rows_are_blank_without_a_context() {
        let mut model = model();
        model.set_context(None);
        let expected = ["trunk  ● widgets  ● gadgets", "", "", "", "", "", ""];
        assert_eq!(rows(&model, 80, 7), expected);
        assert_eq!(rows(&model, 80, 2), ["● ●", ""]);
    }

    #[test]
    fn a_registered_repository_without_state_shows_only_its_name() {
        let mut model = model();
        model.set_context(Some("acme/sprockets".to_string()));
        assert_eq!(rows(&model, 80, 7)[2..5], ["sprockets", "", ""]);
        assert_eq!(rows(&model, 80, 2)[0], "● ● │ sprockets");
    }

    #[test]
    fn narrow_rows_end_in_an_ellipsis() {
        let screen = rows(&focused_on(&Item::Issues), 20, 7);
        let expected = [
            "trunk  ● widgets  ●…",
            "",
            "widgets  12 Issues …",
            "MyPRs 3/2  ● ◆ ●",
            "RevReq 2   ● ◉",
            "",
            "12 open issues  ent…",
        ];
        assert_eq!(screen, expected);
        assert_eq!(rows(&model(), 12, 2)[0], "● ● │ widge…");
    }

    #[test]
    fn a_long_title_is_cut_before_the_keys() {
        let mut state = two_repos();
        state.repos[0].prs[2].title = "Rewrite the whole parser from scratch".to_string();
        let mut model = focused_on(&mine(3));
        model.set_state(Some(state));
        let keys = pr_keys(Dot::Passing);
        let width = u16::try_from(columns(keys) + 2 + 30).unwrap();
        let line = rows(&model, width, 7).pop().unwrap();
        assert_eq!(line, format!("#3 Rewrite the whole parser f…  {keys}"));
    }

    #[test]
    fn tiny_areas_draw_what_fits() {
        let model = focused_on(&Item::Issues);
        for (width, height) in [(0, 0), (0, 7), (7, 0), (1, 1), (1, 7), (2, 2), (3, 6)] {
            let screen = rows(&model, width, height);
            assert_eq!(screen.len(), usize::from(height));
        }
        assert_eq!(rows(&model, 1, 7)[0], "…");
        assert_eq!(rows(&model, 3, 1), ["● …"]);
    }

    #[test]
    fn detail_describes_each_kind_of_item() {
        let trunk = |slug: &str| Item::Trunk {
            slug: slug.to_string(),
        };
        assert_eq!(
            detail(&focused_on(&trunk("acme/widgets"))),
            "widgets main 1a2b3c4 passing  enter build timeline · esc back"
        );
        assert_eq!(
            detail(&focused_on(&trunk("acme/gadgets"))),
            "gadgets main 1a2b3c4 failing  enter start a fix agent · esc back"
        );
        assert_eq!(
            detail(&focused_on(&Item::Prs)),
            "6 open pull requests, 5 not draft  enter pick a pull request · esc back"
        );
        let wide = |item: &Item| rows(&focused_on(item), 160, 7).pop().unwrap();
        assert_eq!(
            wide(&mine(5)),
            format!(
                "#5 Change 5 · alice · building, review required, local queue  {}",
                pr_keys(Dot::Building)
            )
        );
        assert_eq!(
            wide(&mine(7)),
            format!(
                "#7 Change 7 · alice · draft, passing, review required  {}",
                pr_keys(Dot::Draft)
            )
        );
        assert!(pr_keys(Dot::Approved).starts_with("enter merge"));
        assert!(pr_keys(Dot::Passing).starts_with("enter review"));
        assert!(pr_keys(Dot::Conflict).starts_with("enter agent: fix it"));
    }

    #[test]
    fn unfocused_detail_is_empty_while_state_is_fresh() {
        let mut model = model();
        model.observe_clock(now() + Duration::seconds(10));
        assert_eq!(detail(&model), "");
    }

    #[test]
    fn unfocused_detail_reports_missing_stale_and_throttled_state() {
        assert_eq!(detail(&Model::default()), "no state yet");

        let mut stale = model();
        stale.observe_clock(now() + Duration::seconds(50));
        assert_eq!(detail(&stale), "state checked 50s ago");
        stale.observe_clock(now() + Duration::seconds(60 * 60 * 5 + 7));
        assert_eq!(detail(&stale), "state checked 5h ago");

        let mut throttled = two_repos();
        throttled.usage.throttled = true;
        let mut model = model();
        model.set_state(Some(throttled));
        assert_eq!(
            detail(&model),
            "throttled: 20 GraphQL points and 30 REST requests in the last hour, budget 250"
        );
        model.observe_clock(now() + Duration::seconds(180));
        assert!(detail(&model).starts_with("state checked 3m ago · throttled: 20 GraphQL"));
    }

    #[test]
    fn faults_and_notices_reach_the_detail_line() {
        let mut model = Model::default();
        model.set_fault("poller", Some("poller not built yet".to_string()));
        assert_eq!(
            detail(&model),
            "poller: poller not built yet · no state yet"
        );

        let mut model = focused_on(&mine(3));
        model.set_fault("poller", Some("poller not built yet".to_string()));
        assert!(detail(&model).starts_with("#3 Change 3"));
        model.set_notice("actions not built yet".to_string());
        assert_eq!(detail(&model), "actions not built yet");
        model.clear_notice();
        model.set_focused(false);
        assert_eq!(detail(&model), "poller: poller not built yet");
    }

    #[test]
    fn dots_take_their_colour_and_glyph_from_the_pr() {
        let mut conflict = pr(1, Group::Mine);
        conflict.mergeable = Mergeable::Conflicting;
        let mut draft = pr(2, Group::Mine);
        draft.is_draft = true;
        let mut failing = pr(3, Group::Mine);
        failing.rollup = Rollup::Failure;
        let mut approved = pr(4, Group::Mine);
        approved.review = Review::Approved;
        let mut blocked = pr(5, Group::RevReq);
        blocked.review = Review::ChangesRequested;
        let prs = vec![
            conflict,
            draft,
            failing,
            approved,
            pr(6, Group::Mine),
            blocked,
        ];
        let mut model = Model::default();
        model.set_state(Some(state(vec![repo("acme/widgets", Rollup::None, prs)])));
        model.set_context(Some("acme/widgets".to_string()));
        let buffer = screen(&model, true, 80, 7);
        let cell = |x: u16, y: u16| (buffer[(x, y)].symbol().to_string(), buffer[(x, y)].fg);
        assert_eq!(cell(7, 0), (DOT.to_string(), GREY));
        assert_eq!(cell(11, 3), (DOT.to_string(), ORANGE));
        assert_eq!(cell(13, 3), (DOT.to_string(), WHITE));
        assert_eq!(cell(15, 3), (DOT.to_string(), RED));
        assert_eq!(cell(17, 3), (DOT.to_string(), BLUE));
        assert_eq!(cell(19, 3), (DOT.to_string(), GREEN));
        assert_eq!(cell(11, 4), (RING.to_string(), RED));
        assert_eq!(buffer[(0, 2)].fg, WHITE);
        assert_eq!(buffer[(0, 3)].fg, GREY);
    }

    #[test]
    fn queues_use_the_landing_branch_and_navigation_follows_display_order() {
        use crate::state::{QueueEntry, Stack};

        let mut first = pr(9, Group::Other);
        first.integration.base_ref = "main".into();
        first.integration.merge_queue_entry = Some(QueueEntry {
            position: 1,
            state: "QUEUED".into(),
        });
        first.rollup = Rollup::Pending;
        let mut bottom = pr(7, Group::Mine);
        bottom.integration.stack = Some(Stack {
            number: 8,
            size: 2,
            base_ref: "main".into(),
        });
        bottom.integration.stack_position = Some(1);
        bottom.integration.base_ref = "main".into();
        bottom.integration.merge_queue_entry = Some(QueueEntry {
            position: 2,
            state: "QUEUED".into(),
        });
        bottom.review = Review::Approved;
        let mut top = pr(3, Group::RevReq);
        top.integration = bottom.integration.clone();
        top.integration.base_ref = bottom.head_ref.clone();
        top.integration.stack_position = Some(2);
        top.integration.merge_queue_entry.as_mut().unwrap().position = 3;
        top.review = Review::ChangesRequested;
        let mut other = pr(2, Group::Other);
        other.integration = first.integration.clone();
        other.integration.base_ref = "release".into();
        let prs = vec![other, top, first, bottom];
        let mut model = model();
        model.set_focused(true);
        model.set_state(Some(state(vec![repo(
            "acme/widgets",
            Rollup::Success,
            prs,
        )])));
        assert!(model.pulsing());
        model.step(3);
        let displayed = rows(&model, 140, 7);
        assert!(displayed[5].ends_with("main [ ● ( ● ◉? ) ] release [ ● ]"));
        assert!(displayed[6].starts_with("#9 main queue #1 QUEUED"));
        model.toggle_selecting();
        model.step(3);
        assert_eq!(model.marks(), [9, 7, 3, 2]);
        model.clear_selection();
        model.step(-1);
        let selected = rows(&model, 180, 7);
        assert!(selected[6].contains("#3 main queue #3 QUEUED · stack #8 2/2 · main ← #7 ← #3"));
        let narrow = screen(&model, true, 15, 7);
        assert!((0..15).any(|x| {
            let cell = &narrow[(x, 5)];
            cell.symbol() == RING && cell.fg == RED && cell.modifier.contains(Modifier::REVERSED)
        }));
    }

    #[test]
    fn unqueued_stacks_and_branch_targets_use_different_marks() {
        use crate::state::Stack;

        let mut bottom = pr(9, Group::Other);
        bottom.integration.stack = Some(Stack {
            number: 4,
            size: 2,
            base_ref: "main".into(),
        });
        bottom.integration.stack_position = Some(1);
        bottom.review = Review::ChangesRequested;
        let mut top = pr(1, Group::Mine);
        top.integration = bottom.integration.clone();
        top.integration.stack_position = Some(2);
        top.integration.auto_merge_enabled_at = Some("2026-12-20T00:00:00Z".into());
        let mut base = pr(4, Group::Mine);
        base.integration.same_repo = true;
        let mut child = pr(5, Group::Other);
        child.integration.same_repo = true;
        child.integration.base_ref = base.head_ref.clone();
        let prs = vec![top, child, bottom, base];
        let mut model = model();
        model.set_state(Some(state(vec![repo(
            "acme/widgets",
            Rollup::Success,
            prs,
        )])));
        model.set_focused(true);
        model.step(4);
        let displayed = rows(&model, 120, 7);
        assert!(displayed[5].ends_with("● ●→#4 ( ◉ ●a )"));
        assert!(displayed[6].starts_with("#5 base change-4 (#4)"));
        model.step(2);
        assert!(detail(&model).contains("main ← #9 ← #1 · auto-merge"));
    }

    #[test]
    fn spinner_sits_at_the_top_right_and_never_overwrites_the_first_row() {
        let mut model = model();
        model.set_state(Some(two_repos()));
        let idle = screen(&model, true, 40, 7);
        assert_eq!(idle[(39, 0)].symbol(), " ");
        model.set_spinner(Some(3));
        let spinning = screen(&model, true, 40, 7);
        assert_eq!(spinning[(39, 0)].symbol(), SPINNER[3]);
        let narrow = screen(&model, true, 12, 7);
        assert_eq!(narrow[(11, 0)].symbol(), SPINNER[3]);
        assert_eq!(narrow[(10, 0)].symbol(), " ");
    }

    #[test]
    fn building_dots_alternate_between_bright_and_dim() {
        let mut building = two_repos();
        building.repos[1].trunk.rollup = Rollup::Pending;
        let mut model = model();
        model.set_state(Some(building));
        let bright = screen(&model, true, 80, 7);
        let dim = screen(&model, false, 80, 7);
        assert_eq!(bright[(13, 3)].symbol(), DIAMOND);
        assert_eq!(bright[(13, 3)].fg, YELLOW);
        assert_eq!(dim[(13, 3)].fg, YELLOW_DIM);
        assert_eq!(bright[(18, 0)].fg, YELLOW);
        assert_eq!(dim[(18, 0)].fg, YELLOW_DIM);
        assert_eq!(dim[(7, 0)].fg, GREEN);
        assert_eq!(dim[(11, 3)].fg, GREEN);
    }

    #[test]
    fn the_selection_is_reversed_only_while_focused() {
        let reversed = |model: &Model, x: u16, y: u16| {
            let buffer = screen(model, true, 80, 7);
            buffer[(x, y)].modifier.contains(Modifier::REVERSED)
        };
        let mut model = focused_on(&mine(5));
        assert!(reversed(&model, 13, 3));
        assert!(!reversed(&model, 11, 3));
        assert!(!reversed(&model, 12, 3));
        model.set_focused(false);
        assert!(!reversed(&model, 13, 3));

        let trunk = Item::Trunk {
            slug: "acme/gadgets".to_string(),
        };
        let model = focused_on(&trunk);
        assert!(reversed(&model, 18, 0));
        assert!(reversed(&model, 26, 0));
        assert!(!reversed(&model, 7, 0));
        let model = focused_on(&Item::Prs);
        assert!(reversed(&model, 20, 2));
        assert!(!reversed(&model, 9, 2));
    }

    #[test]
    fn a_selection_is_underlined_and_listed_on_the_detail_line() {
        let mut model = focused_on(&mine(3));
        model.toggle_selecting();
        model.step(1);
        assert_eq!(
            detail(&model),
            format!("2 selected: #3 #5  {SELECTING_KEYS}")
        );
        let buffer = screen(&model, true, 80, 7);
        let underlined = |x: &u16| buffer[(*x, 3)].modifier.contains(Modifier::UNDERLINED);
        assert_eq!((0..80).filter(underlined).count(), 2);
        model.set_focused(false);
        let buffer = screen(&model, true, 80, 7);
        let underlined = |x: &u16| buffer[(*x, 3)].modifier.contains(Modifier::UNDERLINED);
        assert_eq!((0..80).filter(underlined).count(), 0);
    }

    #[test]
    fn work_in_progress_replaces_the_detail_line() {
        let mut model = focused_on(&mine(3));
        model.set_busy(Some("preparing 2 worktrees…".to_string()));
        assert_eq!(detail(&model), "preparing 2 worktrees…");
    }
}
