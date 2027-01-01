//! Read-only pull request detail rendering: overview metrics, Markdown + suggestion
//! blocks, unified line-numbered diff hunks, date-grouped conversation timeline,
//! grouped checks, expandable per-file diffs, and embedded history summary.
use std::collections::HashMap;

use buddy_core::github::{
    self, Check, CheckKind, CheckRollup, Comment, FileDiff, PageCursor, PullSummary, Review,
    ReviewThread, WriteAction,
};
use gpui_kit::base::{Disableable as _, Selectable as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    App, ClipboardItem, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, div,
};

use super::GitHubView;
use super::controls::{label_chip, pill_badge, short_date};
use super::data::{Route, ThreadRefKey};
use crate::zoom::zpx;

const MAX_HUNK_LINES: usize = 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum ConversationFilter {
    #[default]
    All,
    Active,
    Resolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConversationFeed {
    Comments,
    Reviews,
    Threads,
}

#[derive(Debug, Clone, Default)]
pub struct PrConversationData {
    pub comments: Vec<Comment>,
    pub comments_next: Option<PageCursor>,
    pub reviews: Vec<Review>,
    pub reviews_next: Option<PageCursor>,
    pub threads: Vec<ReviewThread>,
    pub threads_next: Option<PageCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BodySegment {
    Markdown(String),
    Suggestion(String),
}

/// Split a Markdown comment body into regular Markdown chunks and fenced
/// `suggestion` blocks so suggestions render with dedicated read-only styling
/// while other fenced code blocks stay intact inside Markdown.
pub(super) fn parse_body_segments(body: &str) -> Vec<BodySegment> {
    let mut segments = Vec::new();
    let mut markdown_buf = String::new();
    let mut suggestion_buf = String::new();
    let mut in_suggestion_fence: Option<(char, usize)> = None;
    let mut in_other_fence: Option<(char, usize)> = None;

    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some((fence_char, fence_len)) = in_suggestion_fence {
            if is_closing_fence(trimmed, fence_char, fence_len) {
                in_suggestion_fence = None;
                let content = suggestion_buf.trim_end_matches('\n').to_string();
                suggestion_buf.clear();
                segments.push(BodySegment::Suggestion(content));
            } else {
                suggestion_buf.push_str(line);
            }
            continue;
        }
        if let Some((fence_char, fence_len)) = in_other_fence {
            markdown_buf.push_str(line);
            if is_closing_fence(trimmed, fence_char, fence_len) {
                in_other_fence = None;
            }
            continue;
        }
        if let Some((fence_char, fence_len, info)) = parse_opening_fence(trimmed) {
            let lang = info.split_whitespace().next().unwrap_or("");
            if lang.eq_ignore_ascii_case("suggestion") {
                if !markdown_buf.trim().is_empty() {
                    segments.push(BodySegment::Markdown(
                        markdown_buf.trim_matches('\n').to_string(),
                    ));
                }
                markdown_buf.clear();
                in_suggestion_fence = Some((fence_char, fence_len));
            } else {
                in_other_fence = Some((fence_char, fence_len));
                markdown_buf.push_str(line);
            }
        } else {
            markdown_buf.push_str(line);
        }
    }

    if in_suggestion_fence.is_some() {
        let content = suggestion_buf.trim_end_matches('\n').to_string();
        segments.push(BodySegment::Suggestion(content));
    }
    if !markdown_buf.trim().is_empty() {
        segments.push(BodySegment::Markdown(
            markdown_buf.trim_matches('\n').to_string(),
        ));
    }
    segments
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize, &str)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count..].trim();
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, count, info))
}

fn is_closing_fence(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DiffLineKind {
    HunkHeader,
    Added,
    Removed,
    Context,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u64>,
    pub new_line: Option<u64>,
    pub text: String,
}

/// Parse a GitHub unified diff hunk or file patch into line-numbered rows.
pub(super) fn parse_unified_diff(patch: &str) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    let mut old_num: Option<u64> = None;
    let mut new_num: Option<u64> = None;
    let mut in_hunk = false;

    for raw in patch.lines() {
        if raw.starts_with("@@")
            && let Some((o, n)) = parse_hunk_header(raw)
        {
            old_num = Some(o);
            new_num = Some(n);
            in_hunk = true;
            lines.push(DiffLine {
                kind: DiffLineKind::HunkHeader,
                old_line: None,
                new_line: None,
                text: raw.to_string(),
            });
            continue;
        }
        if raw.starts_with('+') && (in_hunk || !raw.starts_with("+++")) {
            let current = new_num;
            if let Some(n) = new_num.as_mut() {
                *n = n.saturating_add(1);
            }
            lines.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: current,
                text: raw.to_string(),
            });
        } else if raw.starts_with('-') && (in_hunk || !raw.starts_with("---")) {
            let current = old_num;
            if let Some(o) = old_num.as_mut() {
                *o = o.saturating_add(1);
            }
            lines.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: current,
                new_line: None,
                text: raw.to_string(),
            });
        } else if raw.starts_with('\\') {
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: None,
                new_line: None,
                text: raw.to_string(),
            });
        } else {
            let o_cur = old_num;
            let n_cur = new_num;
            if let Some(o) = old_num.as_mut() {
                *o = o.saturating_add(1);
            }
            if let Some(n) = new_num.as_mut() {
                *n = n.saturating_add(1);
            }
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: o_cur,
                new_line: n_cur,
                text: raw.to_string(),
            });
        }
    }
    lines
}

fn parse_hunk_header(line: &str) -> Option<(u64, u64)> {
    let rest = line.strip_prefix("@@")?.trim_start();
    let minus_part = rest.strip_prefix('-')?;
    let (old_spec, after_old) = minus_part.split_once(' ')?;
    let plus_part = after_old.trim_start().strip_prefix('+')?;
    let new_spec = plus_part
        .split(|c: char| c.is_whitespace() || c == '@')
        .next()?;
    let old_start = old_spec.split(',').next()?.parse::<u64>().ok()?;
    let new_start = new_spec.split(',').next()?.parse::<u64>().ok()?;
    Some((old_start, new_start))
}

#[derive(Debug, Clone)]
pub(super) enum TimelineEntry {
    Comment(usize),
    Review(usize),
    Thread(usize),
}

#[derive(Debug, Clone)]
pub(super) struct TimelineDayGroup {
    pub date: String,
    pub items: Vec<TimelineEntry>,
}

/// Merge comments, meaningful review summaries, and review threads into
/// chronologically ordered date groups. Returns `(groups, hidden_resolved_count)`.
pub(super) fn build_conversation_timeline(
    conv: &PrConversationData,
    filter: ConversationFilter,
    show_resolved: bool,
    query: &str,
) -> (Vec<TimelineDayGroup>, usize) {
    let mut entries: Vec<(String, u8, TimelineEntry)> = Vec::new();
    let mut hidden_resolved = 0usize;

    let include_general = matches!(filter, ConversationFilter::All | ConversationFilter::Active);
    if include_general {
        for (idx, comment) in conv.comments.iter().enumerate() {
            if matches_query(query, &[&comment.author, &comment.body]) {
                entries.push((comment.created_at.clone(), 0, TimelineEntry::Comment(idx)));
            }
        }
        for (idx, review) in conv.reviews.iter().enumerate() {
            // Skip empty COMMENTED wrapper reviews that only carry inline thread comments.
            if review.state == "COMMENTED" && review.body.trim().is_empty() {
                continue;
            }
            if matches_query(query, &[&review.author, &review.state, &review.body]) {
                let ts = review.submitted_at.clone().unwrap_or_default();
                entries.push((ts, 1, TimelineEntry::Review(idx)));
            }
        }
    }

    for (idx, thread) in conv.threads.iter().enumerate() {
        let matches_filter = match filter {
            ConversationFilter::All => {
                if thread.resolved && !show_resolved {
                    hidden_resolved += 1;
                    false
                } else {
                    true
                }
            }
            ConversationFilter::Active => !thread.resolved,
            ConversationFilter::Resolved => thread.resolved,
        };
        if !matches_filter {
            continue;
        }
        let path = thread.path.as_deref().unwrap_or("");
        let query_ok = query.is_empty()
            || path.to_lowercase().contains(query)
            || thread.comments.items.iter().any(|c| {
                c.author.to_lowercase().contains(query) || c.body.to_lowercase().contains(query)
            });
        if !query_ok {
            continue;
        }
        let ts = thread
            .comments
            .items
            .first()
            .map(|c| c.created_at.clone())
            .unwrap_or_default();
        entries.push((ts, 2, TimelineEntry::Thread(idx)));
    }

    entries.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    let mut groups: Vec<TimelineDayGroup> = Vec::new();
    for (ts, _, entry) in entries {
        let date = if ts.len() >= 10 {
            ts[..10].to_string()
        } else if !ts.is_empty() {
            ts
        } else {
            "Undated".to_string()
        };
        if groups.last().is_some_and(|g| g.date == date) {
            groups.last_mut().unwrap().items.push(entry);
        } else {
            groups.push(TimelineDayGroup {
                date,
                items: vec![entry],
            });
        }
    }
    (groups, hidden_resolved)
}

fn matches_query(query: &str, fields: &[&str]) -> bool {
    query.is_empty()
        || fields
            .iter()
            .any(|field| field.to_lowercase().contains(query))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ThreadCounters {
    pub total: u64,
    pub outdated: u64,
    pub addressed: u64,
    pub unaddressed: u64,
    pub partial: bool,
}

pub(super) fn compute_thread_counters(
    pull: &PullSummary,
    conv: Option<&PrConversationData>,
) -> ThreadCounters {
    if let Some(conv) = conv
        && (!conv.threads.is_empty() || pull.thread_count == 0)
    {
        let addressed = conv.threads.iter().filter(|t| t.resolved).count() as u64;
        let unaddressed = conv.threads.iter().filter(|t| !t.resolved).count() as u64;
        let outdated = conv.threads.iter().filter(|t| t.outdated).count() as u64;
        let partial = conv.threads_next.is_some();
        return ThreadCounters {
            total: pull.thread_count.max(conv.threads.len() as u64),
            outdated,
            addressed,
            unaddressed,
            partial,
        };
    }
    match (pull.threads_resolved, pull.threads_unresolved) {
        (Some(resolved), Some(unresolved)) => ThreadCounters {
            total: pull.thread_count,
            outdated: 0,
            addressed: resolved,
            unaddressed: unresolved,
            partial: false,
        },
        _ => ThreadCounters {
            total: pull.thread_count,
            outdated: 0,
            addressed: 0,
            unaddressed: 0,
            partial: pull.thread_count > 0,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReviewerStatus {
    pub login: String,
    pub status: &'static str,
}

fn review_state_label(state: &str) -> &'static str {
    match state {
        "APPROVED" => "Approved",
        "CHANGES_REQUESTED" => "Changes requested",
        "COMMENTED" => "Commented",
        "DISMISSED" => "Dismissed",
        _ => "Reviewed",
    }
}

pub(super) fn compute_reviewers(
    pull: &PullSummary,
    conv: Option<&PrConversationData>,
) -> Vec<ReviewerStatus> {
    let mut latest_by_login: HashMap<String, (String, &'static str)> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    let mut record = |login: &str, status: &'static str, overwrite: bool| {
        let key = login.to_ascii_lowercase();
        match latest_by_login.entry(key.clone()) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                order.push(key);
                slot.insert((login.to_string(), status));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) if overwrite => {
                slot.insert((login.to_string(), status));
            }
            std::collections::hash_map::Entry::Occupied(_) => {}
        }
    };

    for (login, state) in &pull.latest_reviews {
        record(login, review_state_label(state), true);
    }
    if let Some(conv) = conv {
        for review in &conv.reviews {
            record(&review.author, review_state_label(&review.state), true);
        }
    }
    for requested in &pull.requested_reviewers {
        record(requested, "Requested", false);
    }
    for assignee in &pull.assignees {
        record(assignee, "Assigned", false);
    }

    order
        .into_iter()
        .filter_map(|key| {
            latest_by_login
                .remove(&key)
                .map(|(login, status)| ReviewerStatus { login, status })
        })
        .collect()
}

pub(super) fn render_markdown_with_suggestions(
    id_prefix: String,
    body: &str,
    cx: &App,
) -> gpui_kit::Div {
    let segments = parse_body_segments(body);
    let mut container = v_flex().gap_2();
    for (idx, segment) in segments.into_iter().enumerate() {
        match segment {
            BodySegment::Markdown(text) => {
                container = container.child(div().id(format!("{id_prefix}-wrap-{idx}")).child(
                    crate::copilot_view::markdown::github_response(
                        format!("{id_prefix}-md-{idx}"),
                        text,
                    ),
                ));
            }
            BodySegment::Suggestion(code) => {
                let copy_text = code.clone();
                let mut lines = v_flex()
                    .gap(zpx(1.0))
                    .font_family("monospace")
                    .text_size(zpx(12.0));
                for line in code.lines() {
                    lines = lines.child(
                        h_flex()
                            .gap_2()
                            .px_2()
                            .py(zpx(1.0))
                            .bg(gpui_kit::hsla(0.38, 0.45, 0.35, 0.14))
                            .child(
                                div()
                                    .w(zpx(12.0))
                                    .text_color(cx.theme().muted_foreground)
                                    .child("+"),
                            )
                            .child(div().flex_1().whitespace_normal().child(line.to_string())),
                    );
                }
                if code.is_empty() {
                    lines = lines.child(
                        div()
                            .px_2()
                            .text_color(cx.theme().muted_foreground)
                            .child("(delete lines)"),
                    );
                }
                container = container.child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().secondary)
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_size(zpx(11.0))
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Suggested change"),
                                )
                                .child(
                                    Button::new(format!("{id_prefix}-copy-suggestion-{idx}"))
                                        .small()
                                        .label("Copy suggestion")
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy_text.clone(),
                                            ));
                                        }),
                                ),
                        )
                        .child(lines),
                );
            }
        }
    }
    container
}

pub(super) fn render_diff_hunk(patch: &str, max_lines: Option<usize>, cx: &App) -> gpui_kit::Div {
    let parsed = parse_unified_diff(patch);
    let total = parsed.len();
    let (omitted, slice) = match max_lines {
        Some(limit) if total > limit => (total - limit, &parsed[total - limit..]),
        _ => (0, parsed.as_slice()),
    };
    let mut box_el = v_flex()
        .gap(zpx(1.0))
        .p_2()
        .rounded(zpx(6.0))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .font_family("monospace")
        .text_size(zpx(12.0));
    if omitted > 0 {
        box_el = box_el.child(
            div()
                .text_size(zpx(11.0))
                .text_color(cx.theme().muted_foreground)
                .child(format!("… {omitted} earlier diff lines omitted")),
        );
    }
    for line in slice {
        let bg = match line.kind {
            DiffLineKind::Added => Some(gpui_kit::hsla(0.38, 0.50, 0.35, 0.16)),
            DiffLineKind::Removed => Some(gpui_kit::hsla(0.0, 0.55, 0.45, 0.16)),
            DiffLineKind::HunkHeader => Some(gpui_kit::hsla(0.60, 0.40, 0.45, 0.12)),
            DiffLineKind::Context => None,
        };
        let mut row = h_flex().gap_2().px_1().py(zpx(1.0));
        if let Some(bg) = bg {
            row = row.bg(bg);
        }
        let old_str = line.old_line.map(|n| n.to_string()).unwrap_or_default();
        let new_str = line.new_line.map(|n| n.to_string()).unwrap_or_default();
        row = row
            .child(
                div()
                    .w(zpx(34.0))
                    .text_right()
                    .text_color(cx.theme().muted_foreground)
                    .child(old_str),
            )
            .child(
                div()
                    .w(zpx(34.0))
                    .text_right()
                    .text_color(cx.theme().muted_foreground)
                    .child(new_str),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .text_color(if line.kind == DiffLineKind::HunkHeader {
                        cx.theme().muted_foreground
                    } else {
                        cx.theme().foreground
                    })
                    .child(line.text.clone()),
            );
        box_el = box_el.child(row);
    }
    box_el
}

fn metric_card(
    label: &str,
    value: impl Into<String>,
    sub: Option<String>,
    cx: &App,
) -> gpui_kit::Div {
    let mut card = v_flex()
        .min_w(zpx(130.0))
        .px_3()
        .py_2()
        .gap(zpx(2.0))
        .rounded(zpx(6.0))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(
            div()
                .text_size(zpx(11.0))
                .text_color(cx.theme().muted_foreground)
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(zpx(13.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(value.into()),
        );
    if let Some(sub) = sub {
        card = card.child(
            div()
                .text_size(zpx(11.0))
                .text_color(cx.theme().muted_foreground)
                .child(sub),
        );
    }
    card
}

impl GitHubView {
    /// Compact PR overview header cards, dates, and Markdown PR body for `PullTab::Conversation`.
    pub(super) fn render_pr_overview(
        &self,
        pull: &PullSummary,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let status_value = if pull.draft {
            format!("{} (Draft)", pull.state)
        } else {
            pull.state.clone()
        };
        let status_sub = pull.review_decision.as_deref().map(|d| match d {
            "APPROVED" => "Review approved".to_string(),
            "CHANGES_REQUESTED" => "Changes requested".to_string(),
            "REVIEW_REQUIRED" => "Review required".to_string(),
            other => other.to_string(),
        });
        let approvals_value = match pull.approval_count {
            Some(count) => {
                let denom = match pull.assignee_count {
                    Some(n) if n > 0 => n.to_string(),
                    _ => "?".to_string(),
                };
                format!("{count}/{denom}")
            }
            None => "Unknown".to_string(),
        };
        let you_approved_value = if pull.i_approved { "Yes" } else { "No" };

        let mut linked_card = v_flex()
            .min_w(zpx(150.0))
            .px_3()
            .py_2()
            .gap(zpx(2.0))
            .rounded(zpx(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                div()
                    .text_size(zpx(11.0))
                    .text_color(cx.theme().muted_foreground)
                    .child("Linked Issue"),
            );
        if let Some(linked) = pull.linked_issue() {
            let repo = linked.repository.clone();
            let number = linked.number;
            let suffix = if linked.confirmed { "" } else { " (inferred)" };
            let btn_label = match &linked.title {
                Some(title) if !title.is_empty() => {
                    let short: String = title.chars().take(28).collect();
                    format!("#{number} {short}{suffix}")
                }
                _ => format!("#{number}{suffix}"),
            };
            linked_card = linked_card.child(
                Button::new("github-pr-linked-issue")
                    .small()
                    .label(btn_label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open(Route::Issue(repo.clone(), number), cx);
                    })),
            );
        } else {
            linked_card = linked_card.child(
                div()
                    .text_size(zpx(13.0))
                    .text_color(cx.theme().muted_foreground)
                    .child("None"),
            );
        }

        let mut dates = vec![
            format!("Created {}", short_date(&pull.created_at)),
            format!("Last activity {}", short_date(&pull.updated_at)),
        ];
        if let Some(merged) = &pull.merged_at {
            dates.push(format!("Merged {}", short_date(merged)));
        }

        let mut overview = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(metric_card("Status", status_value, status_sub, cx))
                    .child(metric_card("Approvals", approvals_value, None, cx))
                    .child(metric_card("You Approved", you_approved_value, None, cx))
                    .child(linked_card),
            )
            .child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(dates.join(" · ")),
            );

        if !pull.labels.is_empty() {
            overview = overview.child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(pull.labels.iter().map(|label| label_chip(label, cx))),
            );
        }

        if let Some(body) = &pull.body {
            if body.trim().is_empty() {
                overview = overview.child(
                    div()
                        .text_size(zpx(12.0))
                        .text_color(cx.theme().muted_foreground)
                        .child("No description provided."),
                );
            } else {
                overview = overview.child(
                    div()
                        .p_3()
                        .rounded(zpx(6.0))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(render_markdown_with_suggestions(
                            format!("github-pr-body-{}", pull.target.key()),
                            body,
                            cx,
                        )),
                );
            }
        }
        overview
    }

    /// Embedded PR history summary card: created/updated/merged dates, commit &
    /// comment counts, thread status counters, and assigned/requested reviewers.
    pub(super) fn render_pr_history_summary(
        &self,
        pull: &PullSummary,
        conv: Option<&PrConversationData>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let counters = compute_thread_counters(pull, conv);
        let reviewers = compute_reviewers(pull, conv);

        let commits_label = pull
            .commit_count
            .map(|n| n.to_string())
            .unwrap_or_else(|| "—".into());
        let comments_label = pull
            .comment_count
            .or_else(|| conv.map(|c| c.comments.len() as u64))
            .map(|n| n.to_string())
            .unwrap_or_else(|| "—".into());
        let mut date_parts = vec![
            format!("Created {}", short_date(&pull.created_at)),
            format!("Updated {}", short_date(&pull.updated_at)),
        ];
        if let Some(merged) = &pull.merged_at {
            date_parts.push(format!("Merged {}", short_date(merged)));
        }

        let thread_line = if counters.partial {
            format!(
                "Threads: {} total · {} addressed · {} unaddressed · {} outdated (loaded page)",
                counters.total, counters.addressed, counters.unaddressed, counters.outdated
            )
        } else {
            format!(
                "Threads: {} total · {} addressed · {} unaddressed · {} outdated",
                counters.total, counters.addressed, counters.unaddressed, counters.outdated
            )
        };

        let mut card = v_flex()
            .gap_2()
            .p_3()
            .rounded(zpx(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(zpx(13.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("History Summary"),
                    )
                    .child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(date_parts.join(" · ")),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(pill_badge(format!("Commits: {commits_label}"), false, cx))
                    .child(pill_badge(format!("Comments: {comments_label}"), false, cx))
                    .child(pill_badge(
                        format!("Changed files: {}", pull.changed_files),
                        false,
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(thread_line),
            );

        if !reviewers.is_empty() {
            let mut row = h_flex().flex_wrap().items_center().gap_2().child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child("Reviewers:"),
            );
            for reviewer in reviewers {
                row = row.child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .px_2()
                        .py(zpx(2.0))
                        .rounded(zpx(6.0))
                        .bg(cx.theme().secondary)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(self.avatar_or_initials(&reviewer.login, None, 18.0, cx))
                        .child(div().text_size(zpx(12.0)).child(reviewer.login))
                        .child(
                            div()
                                .text_size(zpx(11.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("· {}", reviewer.status)),
                        ),
                );
            }
            card = card.child(row);
        }
        card
    }

    /// Date-grouped merged PR Conversation timeline with `All / Active / Resolved`
    /// filter and `Hide resolved / Show resolved` toggle.
    pub(super) fn render_pr_conversation(
        &self,
        conv: &PrConversationData,
        query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let resolved_total = conv.threads.iter().filter(|t| t.resolved).count();
        let active_threads = conv.threads.iter().filter(|t| !t.resolved).count();
        let (groups, hidden_resolved) = build_conversation_timeline(
            conv,
            self.conversation_filter,
            self.show_resolved_threads,
            query,
        );

        let mut toolbar = h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .text_size(zpx(14.0))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("Conversation Timeline"),
            )
            .children(
                [
                    (ConversationFilter::All, "All".to_string()),
                    (
                        ConversationFilter::Active,
                        format!("Active ({active_threads})"),
                    ),
                    (
                        ConversationFilter::Resolved,
                        format!("Resolved ({resolved_total})"),
                    ),
                ]
                .into_iter()
                .enumerate()
                .map(|(idx, (filter, label))| {
                    Button::new(format!("github-conv-filter-{idx}"))
                        .small()
                        .label(label)
                        .selected(self.conversation_filter == filter)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.conversation_filter = filter;
                            cx.notify();
                        }))
                }),
            );

        if resolved_total > 0 && self.conversation_filter == ConversationFilter::All {
            toolbar = toolbar.child(
                Button::new("github-conv-toggle-resolved")
                    .small()
                    .label(if self.show_resolved_threads {
                        format!("Hide resolved ({resolved_total})")
                    } else {
                        format!("Show resolved ({resolved_total})")
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_resolved_threads = !this.show_resolved_threads;
                        cx.notify();
                    })),
            );
        }

        let mut section = v_flex().gap_3().child(toolbar);

        if hidden_resolved > 0 {
            section = section.child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "{hidden_resolved} resolved review thread{} hidden.",
                        if hidden_resolved == 1 { "" } else { "s" }
                    )),
            );
        }

        if groups.is_empty() {
            section = section.child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(if !query.is_empty() {
                        "No loaded conversation items match this filter."
                    } else {
                        "No conversation items in this filter."
                    }),
            );
        }

        let disabled =
            self.write_busy || self.must_reload || self.loading || self.pending.is_some();

        for (g_idx, group) in groups.into_iter().enumerate() {
            let mut day_box = v_flex().gap_2().child(
                h_flex().items_center().gap_2().child(
                    div()
                        .px_2()
                        .py(zpx(2.0))
                        .rounded(zpx(6.0))
                        .bg(cx.theme().secondary)
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_size(zpx(11.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(cx.theme().muted_foreground)
                        .child(group.date),
                ),
            );

            for (i_idx, entry) in group.items.into_iter().enumerate() {
                let item_id = format!("conv-{g_idx}-{i_idx}");
                match entry {
                    TimelineEntry::Comment(idx) => {
                        let comment = &conv.comments[idx];
                        day_box =
                            day_box.child(self.render_comment_card(item_id, comment, disabled, cx));
                    }
                    TimelineEntry::Review(idx) => {
                        let review = &conv.reviews[idx];
                        day_box =
                            day_box.child(self.render_review_summary_card(item_id, review, cx));
                    }
                    TimelineEntry::Thread(idx) => {
                        let thread = &conv.threads[idx];
                        day_box = day_box
                            .child(self.render_review_thread_card(item_id, thread, disabled, cx));
                    }
                }
            }
            section = section.child(day_box);
        }

        // Independent pagination controls for the three merged streams.
        let mut more_row = h_flex().flex_wrap().gap_2();
        let mut has_more = false;
        if conv.comments_next.is_some() {
            has_more = true;
            more_row = more_row.child(
                Button::new("github-conv-more-comments")
                    .small()
                    .label("Load more comments")
                    .disabled(self.loading || self.conversation_more_loading)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.load_conversation_more(ConversationFeed::Comments, cx);
                    })),
            );
        }
        if conv.reviews_next.is_some() {
            has_more = true;
            more_row = more_row.child(
                Button::new("github-conv-more-reviews")
                    .small()
                    .label("Load more reviews")
                    .disabled(self.loading || self.conversation_more_loading)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.load_conversation_more(ConversationFeed::Reviews, cx);
                    })),
            );
        }
        if conv.threads_next.is_some() {
            has_more = true;
            more_row = more_row.child(
                Button::new("github-conv-more-threads")
                    .small()
                    .label("Load more review threads")
                    .disabled(self.loading || self.conversation_more_loading)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.load_conversation_more(ConversationFeed::Threads, cx);
                    })),
            );
        }
        if has_more {
            section = section.child(more_row);
        }
        section
    }

    fn render_comment_card(
        &self,
        id_prefix: String,
        comment: &Comment,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut header = h_flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(self.avatar_or_initials(
                        &comment.author,
                        comment.author_avatar_url.as_deref(),
                        20.0,
                        cx,
                    ))
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(format!("@{}", comment.author)),
                    )
                    .child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(short_date(&comment.created_at).to_string()),
                    ),
            );
        if let Some(url) = comment.url.clone() {
            header = header.child(
                Button::new(format!("{id_prefix}-open"))
                    .small()
                    .label("Open")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }

        let mut card = v_flex()
            .gap_2()
            .p_3()
            .rounded(zpx(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .child(header);

        if let Some(hunk) = &comment.diff_hunk {
            card = card.child(render_diff_hunk(hunk, Some(MAX_HUNK_LINES), cx));
        }

        if !comment.body.trim().is_empty() {
            card = card.child(render_markdown_with_suggestions(
                format!(
                    "github-comment-{}-{}",
                    self.route.key(),
                    comment.reference.id()
                ),
                &comment.body,
                cx,
            ));
        }

        let reactions_row = self.render_reaction_bar(
            &id_prefix,
            &comment.reference,
            &comment.reactions,
            disabled,
            cx,
        );
        card.child(reactions_row)
    }

    fn render_review_summary_card(
        &self,
        id_prefix: String,
        review: &Review,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut header = h_flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(self.avatar_or_initials(
                        &review.author,
                        review.author_avatar_url.as_deref(),
                        20.0,
                        cx,
                    ))
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(format!("@{}", review.author)),
                    )
                    .child(pill_badge(
                        review_state_label(&review.state),
                        review.state == "APPROVED",
                        cx,
                    ))
                    .children(review.submitted_at.as_deref().map(|ts| {
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(short_date(ts).to_string())
                    })),
            );
        if let Some(url) = review.url.clone() {
            header = header.child(
                Button::new(format!("{id_prefix}-open"))
                    .small()
                    .label("Open")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        let mut card = v_flex()
            .gap_2()
            .p_3()
            .rounded(zpx(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .child(header);
        if !review.body.trim().is_empty() {
            card = card.child(render_markdown_with_suggestions(
                format!("github-review-{}-{}", self.route.key(), review.id),
                &review.body,
                cx,
            ));
        }
        card
    }

    fn render_review_thread_card(
        &self,
        id_prefix: String,
        thread: &ReviewThread,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let path = thread
            .path
            .clone()
            .unwrap_or_else(|| "Review thread".into());
        let line_label = match (thread.start_line, thread.line) {
            (Some(start), Some(end)) if start != end => format!("lines {start}–{end}"),
            (_, Some(line)) => format!("line {line}"),
            _ => "line unknown".into(),
        };
        let thread_ref = thread.reference.clone();
        let resolve_ref = thread.reference.clone();
        let reply_ref = thread.reference.clone();
        let reply_open = self
            .reply_target
            .as_ref()
            .is_some_and(|active| active.id() == thread.reference.id());
        let next_resolved = !thread.resolved;

        let mut header = h_flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(format!("{id_prefix}-open-thread"))
                            .small()
                            .label(path)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open(Route::Thread(ThreadRefKey(thread_ref.clone())), cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(line_label),
                    )
                    .child(pill_badge(
                        if thread.resolved {
                            "Resolved"
                        } else {
                            "Unresolved"
                        },
                        !thread.resolved,
                        cx,
                    ))
                    .children(thread.outdated.then(|| pill_badge("Outdated", false, cx))),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new(format!("{id_prefix}-reply-toggle"))
                            .small()
                            .label(if reply_open { "Cancel reply" } else { "Reply" })
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this
                                    .reply_target
                                    .as_ref()
                                    .is_some_and(|active| active.id() == reply_ref.id())
                                {
                                    this.reply_target = None;
                                } else {
                                    this.reply_target = Some(reply_ref.clone());
                                    this.reply_draft
                                        .update(cx, |input, cx| input.set_value("", window, cx));
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(format!("{id_prefix}-resolve"))
                            .small()
                            .label(if thread.resolved {
                                "Reopen…"
                            } else {
                                "Resolve…"
                            })
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.prepare(
                                    WriteAction::Resolve {
                                        thread: resolve_ref.clone(),
                                        resolved: next_resolved,
                                    },
                                    cx,
                                );
                            })),
                    ),
            );
        if let Some(total) = thread.total_comments
            && total > thread.comments.items.len() as u64
        {
            header = header.child(
                div()
                    .text_size(zpx(11.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "Showing {} of {total} comments",
                        thread.comments.items.len()
                    )),
            );
        }

        let mut card = v_flex()
            .gap_2()
            .p_3()
            .rounded(zpx(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .child(header);

        if let Some(hunk) = thread
            .comments
            .items
            .first()
            .and_then(|c| c.diff_hunk.as_deref())
        {
            card = card.child(render_diff_hunk(hunk, Some(MAX_HUNK_LINES), cx));
        }

        for (c_idx, comment) in thread.comments.items.iter().enumerate() {
            let mut c_box = v_flex()
                .gap_1()
                .pt_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(self.avatar_or_initials(
                            &comment.author,
                            comment.author_avatar_url.as_deref(),
                            18.0,
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(zpx(12.0))
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(format!("@{}", comment.author)),
                        )
                        .child(
                            div()
                                .text_size(zpx(11.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(short_date(&comment.created_at).to_string()),
                        ),
                );
            if !comment.body.trim().is_empty() {
                c_box = c_box.child(render_markdown_with_suggestions(
                    format!(
                        "github-thread-{}-{}-{}",
                        self.route.key(),
                        thread.reference.id(),
                        comment.reference.id()
                    ),
                    &comment.body,
                    cx,
                ));
            }
            c_box = c_box.child(self.render_reaction_bar(
                &format!("{id_prefix}-c-{c_idx}"),
                &comment.reference,
                &comment.reactions,
                disabled,
                cx,
            ));
            card = card.child(c_box);
        }

        if thread.comments.next.is_some() {
            let more_ref = thread.reference.clone();
            card = card.child(
                Button::new(format!("{id_prefix}-more-thread-comments"))
                    .small()
                    .label("Open thread for remaining comments")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open(Route::Thread(ThreadRefKey(more_ref.clone())), cx);
                    })),
            );
        }
        if reply_open {
            let submit_thread = thread.reference.clone();
            let draft_empty = self.reply_draft.read(cx).value().trim().is_empty();
            card = card.child(
                v_flex()
                    .gap_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Textarea::new(&self.reply_draft)
                            .h(zpx(80.0))
                            .disabled(self.write_busy),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new(format!("{id_prefix}-reply-submit"))
                                    .small()
                                    .label("Review reply…")
                                    .disabled(disabled || draft_empty)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let body = this.reply_draft.read(cx).value().to_string();
                                        this.prepare(
                                            WriteAction::Reply {
                                                thread: submit_thread.clone(),
                                                body,
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new(format!("{id_prefix}-reply-cancel"))
                                    .small()
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reply_target = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_size(zpx(11.0))
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Ctrl/Cmd+Enter to review · Esc to cancel"),
                            ),
                    ),
            );
        }
        card
    }

    /// Grouped PR Checks view: overall state, Total/Passing/Failing/Pending
    /// counters, and separate Check Runs and Commit Statuses sections.
    pub(super) fn render_pr_checks(
        &self,
        rollup: &CheckRollup,
        query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let counts = rollup.counts();
        let runs: Vec<&Check> = rollup
            .checks
            .iter()
            .filter(|c| {
                c.kind == CheckKind::Run
                    && matches_query(
                        query,
                        &[
                            &c.name,
                            c.app.as_deref().unwrap_or(""),
                            &c.state,
                            c.conclusion.as_deref().unwrap_or(""),
                        ],
                    )
            })
            .collect();
        let statuses: Vec<&Check> = rollup
            .checks
            .iter()
            .filter(|c| {
                c.kind == CheckKind::Status
                    && matches_query(
                        query,
                        &[&c.name, &c.state, c.conclusion.as_deref().unwrap_or("")],
                    )
            })
            .collect();

        let mut container = v_flex()
            .gap_3()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(pill_badge(
                        format!("Checks: {}", rollup.state()),
                        rollup.state() == "passing",
                        cx,
                    ))
                    .child(metric_card("Total", counts.total.to_string(), None, cx))
                    .child(metric_card("Passing", counts.passing.to_string(), None, cx))
                    .child(metric_card("Failing", counts.failing.to_string(), None, cx))
                    .child(metric_card("Pending", counts.pending.to_string(), None, cx)),
            )
            .child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("Head {}", rollup.head_sha)),
            );

        container = container.child(render_check_group("Check Runs", "run", &runs, cx));
        if !statuses.is_empty() || rollup.checks.iter().any(|c| c.kind == CheckKind::Status) {
            container = container.child(render_check_group(
                "Commit Statuses",
                "status",
                &statuses,
                cx,
            ));
        }
        container
    }

    /// Issue detail description card rendered as Markdown (matching PR Overview).
    pub(super) fn render_issue_body(
        &self,
        issue: &super::data::IssueHandoff,
        cx: &App,
    ) -> impl IntoElement + use<> {
        if issue.body.trim().is_empty() {
            div()
                .text_size(zpx(12.0))
                .text_color(cx.theme().muted_foreground)
                .child("No description provided.")
        } else {
            div()
                .p_3()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(cx.theme().border)
                .child(render_markdown_with_suggestions(
                    format!("github-issue-body-{}", self.route.key()),
                    &issue.body,
                    cx,
                ))
        }
    }

    /// Files Changed view (PR Files tab and Commit detail): totals summary bar +
    /// expandable/collapsible per-file diffs (expanded by default).
    pub(super) fn render_pr_files(
        &self,
        files: &[FileDiff],
        has_more: bool,
        query: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let visible: Vec<&FileDiff> = files
            .iter()
            .filter(|f| {
                matches_query(
                    query,
                    &[
                        &f.filename,
                        f.previous_filename.as_deref().unwrap_or(""),
                        &f.status,
                        f.patch.as_deref().unwrap_or(""),
                    ],
                )
            })
            .collect();
        let additions: u64 = files.iter().map(|f| f.additions).sum();
        let deletions: u64 = files.iter().map(|f| f.deletions).sum();
        let changes: u64 = files.iter().map(|f| f.changes).sum();
        let all_names: Vec<String> = files.iter().map(|f| f.filename.clone()).collect();

        let file_noun = if files.len() == 1 && !has_more {
            "file"
        } else {
            "files"
        };
        let summary_text = format!(
            "{}{} {file_noun} · +{additions} −{deletions} ({changes} changes)",
            files.len(),
            if has_more { "+" } else { "" }
        );

        let mut container = v_flex().gap_2().child(
            h_flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .p_2()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary)
                .child(
                    div()
                        .text_size(zpx(12.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(summary_text),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("github-files-expand-all")
                                .small()
                                .label("Expand all")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.collapsed_files.clear();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("github-files-collapse-all")
                                .small()
                                .label("Collapse all")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.collapsed_files = all_names.iter().cloned().collect();
                                    cx.notify();
                                })),
                        ),
                ),
        );

        if visible.is_empty() {
            container = container.child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(if !query.is_empty() {
                        "No loaded files match this filter."
                    } else {
                        "No changed files."
                    }),
            );
        }

        for (idx, file) in visible.into_iter().enumerate() {
            let collapsed = self.collapsed_files.contains(&file.filename);
            let toggle_name = file.filename.clone();
            let mut header = h_flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            Button::new(format!("github-file-toggle-{idx}"))
                                .small()
                                .label(format!(
                                    "{} {}",
                                    if collapsed { "▸" } else { "▾" },
                                    file.filename
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.collapsed_files.remove(&toggle_name) {
                                        this.collapsed_files.insert(toggle_name.clone());
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(pill_badge(file.status.clone(), false, cx))
                        .child(
                            div()
                                .text_size(zpx(12.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "+{} −{}{}",
                                    file.additions,
                                    file.deletions,
                                    file.previous_filename
                                        .as_deref()
                                        .map(|prev| format!(" · renamed from {prev}"))
                                        .unwrap_or_default()
                                )),
                        ),
                );
            if let Some(url) = file.url.clone() {
                header = header.child(
                    Button::new(format!("github-file-open-{idx}"))
                        .small()
                        .label("Open")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                );
            }
            let mut card = v_flex()
                .gap_2()
                .p_3()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(cx.theme().border)
                .child(header);
            if !collapsed {
                if let Some(patch) = &file.patch {
                    card = card.child(render_diff_hunk(patch, None, cx));
                } else {
                    card = card.child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "Patch unavailable for this binary or large file. Open it on GitHub.",
                            ),
                    );
                }
            }
            container = container.child(card);
        }
        container
    }

    /// Independent pagination for one of the three merged PR Conversation streams.
    pub(super) fn load_conversation_more(
        &mut self,
        feed: ConversationFeed,
        cx: &mut Context<Self>,
    ) {
        if self.loading || self.conversation_more_loading {
            return;
        }
        let Route::Pull(pull, super::data::PullTab::Conversation) = &self.route else {
            return;
        };
        let Some(account) = self.account.clone() else {
            return;
        };
        let Some(cursor) = self
            .data
            .as_ref()
            .and_then(|d| d.pr_conversation.as_ref())
            .and_then(|conv| match feed {
                ConversationFeed::Comments => conv.comments_next.clone(),
                ConversationFeed::Reviews => conv.reviews_next.clone(),
                ConversationFeed::Threads => conv.threads_next.clone(),
            })
        else {
            return;
        };
        let pull = pull.clone();
        let expected_route = self.route.clone();
        let expected_account = account.clone();
        let expected_generation = self.conversation_generation;
        let client = self.clients.for_account(account);
        self.conversation_more_loading = true;
        cx.notify();

        enum MorePage {
            Comments(github::Page<Comment>),
            Reviews(github::Page<Review>),
            Threads(github::Page<ReviewThread>),
        }

        let rx = crate::runtime::Runtime::global(cx).spawn(async move {
            match feed {
                ConversationFeed::Comments => client
                    .pull_comments(&pull, Some(&cursor), false)
                    .await
                    .map(MorePage::Comments),
                ConversationFeed::Reviews => client
                    .pull_reviews(&pull, Some(&cursor), false)
                    .await
                    .map(MorePage::Reviews),
                ConversationFeed::Threads => client
                    .pull_threads(&pull, Some(&cursor), false)
                    .await
                    .map(MorePage::Threads),
            }
        });
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |this, cx| {
                this.conversation_more_loading = false;
                if this.route != expected_route
                    || this.account.as_ref() != Some(&expected_account)
                    || this.conversation_generation != expected_generation
                {
                    cx.notify();
                    return;
                }
                match outcome {
                    Ok(Ok(page)) => {
                        if let Some(data) = &mut this.data
                            && let Some(conv) = &mut data.pr_conversation
                        {
                            match page {
                                MorePage::Comments(p) => {
                                    conv.comments.extend(p.items);
                                    conv.comments_next = p.next;
                                }
                                MorePage::Reviews(p) => {
                                    conv.reviews.extend(p.items);
                                    conv.reviews_next = p.next;
                                }
                                MorePage::Threads(p) => {
                                    conv.threads.extend(p.items);
                                    conv.threads_next = p.next;
                                }
                            }
                            this.prefetch_visible_avatars(cx);
                        }
                    }
                    Ok(Err(error)) => {
                        this.error = Some(error.to_string());
                    }
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn render_check_group(title: &str, id_prefix: &str, items: &[&Check], cx: &App) -> gpui_kit::Div {
    let mut section = v_flex().gap_2().child(
        div()
            .text_size(zpx(13.0))
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .child(format!("{title} ({})", items.len())),
    );
    if items.is_empty() {
        return section.child(
            div()
                .text_size(zpx(12.0))
                .text_color(cx.theme().muted_foreground)
                .child("None"),
        );
    }
    for (idx, check) in items.iter().enumerate() {
        let state_text = check
            .conclusion
            .as_deref()
            .unwrap_or(&check.state)
            .to_string();
        let mut row = h_flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .p_2()
            .rounded(zpx(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(check.name.clone()),
                    )
                    .children(check.app.as_deref().map(|app| {
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(app.to_string())
                    }))
                    .child(pill_badge(state_text, check.is_passing(), cx)),
            );
        if let Some(url) = check.url.clone() {
            row = row.child(
                Button::new(format!("github-check-{id_prefix}-{idx}"))
                    .small()
                    .label("Open")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        section = section.child(row);
    }
    section
}

/// Also include PR conversation / check / file text in assistant context when viewing a PR.
pub(super) fn append_pr_assistant_text(data: &super::data::PageData, out: &mut Vec<String>) {
    if let Some(conv) = &data.pr_conversation {
        for comment in &conv.comments {
            out.push(format!("{}: {}", comment.author, comment.body));
        }
        for review in &conv.reviews {
            if !review.body.is_empty() {
                out.push(format!(
                    "{} ({}): {}",
                    review.author, review.state, review.body
                ));
            }
        }
        for thread in &conv.threads {
            if let Some(path) = &thread.path {
                out.push(path.clone());
            }
            for comment in &thread.comments.items {
                out.push(format!("{}: {}", comment.author, comment.body));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::github::{
        AccountScope, ApiRequest, ApiResponse, GitHubClients, PullRef, RepositoryRef, Transport,
    };
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn suggestion_fences_split_cleanly_while_preserving_regular_code_blocks() {
        let body =
            "Intro text\n\n```rust\nlet x = 1;\n```\n\n```suggestion\nlet x = 2;\n```\n\nClosing.";
        let segments = parse_body_segments(body);
        assert_eq!(
            segments,
            vec![
                BodySegment::Markdown("Intro text\n\n```rust\nlet x = 1;\n```".into()),
                BodySegment::Suggestion("let x = 2;".into()),
                BodySegment::Markdown("Closing.".into()),
            ]
        );
    }

    #[test]
    fn unified_diff_tracks_old_and_new_line_numbers() {
        let patch = "@@ -10,3 +20,4 @@ fn demo()\n context\n-old line\n+new line\n+added line";
        let parsed = parse_unified_diff(patch);
        assert_eq!(parsed.len(), 5);
        assert_eq!(parsed[0].kind, DiffLineKind::HunkHeader);
        assert_eq!(
            (parsed[1].old_line, parsed[1].new_line),
            (Some(10), Some(20))
        );
        assert_eq!((parsed[2].old_line, parsed[2].new_line), (Some(11), None));
        assert_eq!((parsed[3].old_line, parsed[3].new_line), (None, Some(21)));
        assert_eq!((parsed[4].old_line, parsed[4].new_line), (None, Some(22)));
    }

    #[tokio::test]
    async fn conversation_timeline_merges_dates_filters_and_hides_resolved() {
        struct TimelineFixture;
        impl Transport for TimelineFixture {
            fn request<'a>(
                &'a self,
                _: &'a AccountScope,
                request: ApiRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<ApiResponse, buddy_core::github::GitHubError>,
                        > + Send
                        + 'a,
                >,
            > {
                Box::pin(async move {
                    let query = request
                        .body
                        .as_ref()
                        .and_then(|b| b["query"].as_str())
                        .unwrap_or("");
                    let body = if query.contains("NativePullComments") {
                        json!({"data":{"repository":{"pullRequest":{"comments":{
                            "pageInfo":{"hasNextPage":false,"endCursor":null},
                            "nodes":[{
                                "id":"IC_1","body":"First note","createdAt":"2026-10-14T10:00:00Z",
                                "updatedAt":"2026-10-14T10:00:00Z","url":null,"diffHunk":null,
                                "author":{"login":"alice"},"reactionGroups":[]
                            }]
                        }}}}})
                    } else if query.contains("NativePullReviews") {
                        json!({"data":{"repository":{"pullRequest":{"reviews":{
                            "pageInfo":{"hasNextPage":false,"endCursor":null},
                            "nodes":[
                                {"id":"PRR_empty","body":"","state":"COMMENTED","submittedAt":"2026-10-14T11:00:00Z","url":null,"author":{"login":"bob"}},
                                {"id":"PRR_ok","body":"LGTM","state":"APPROVED","submittedAt":"2026-10-15T09:00:00Z","url":null,"author":{"login":"bob"}}
                            ]
                        }}}}})
                    } else {
                        json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                            "pageInfo":{"hasNextPage":false,"endCursor":null},
                            "nodes":[
                                {
                                    "id":"PRRT_open","isResolved":false,"isOutdated":false,
                                    "path":"src/lib.rs","line":12,"startLine":10,"diffSide":"RIGHT",
                                    "comments":{"totalCount":1,"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{
                                        "id":"RC_1","body":"Fix typo","createdAt":"2026-10-15T08:00:00Z",
                                        "updatedAt":"2026-10-15T08:00:00Z","url":null,"diffHunk":null,
                                        "author":{"login":"alice"},"reactionGroups":[]
                                    }]}
                                },
                                {
                                    "id":"PRRT_done","isResolved":true,"isOutdated":true,
                                    "path":"src/old.rs","line":4,"startLine":null,"diffSide":"RIGHT",
                                    "comments":{"totalCount":1,"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{
                                        "id":"RC_2","body":"Done","createdAt":"2026-10-14T12:00:00Z",
                                        "updatedAt":"2026-10-14T12:00:00Z","url":null,"diffHunk":null,
                                        "author":{"login":"alice"},"reactionGroups":[]
                                    }]}
                                }
                            ]
                        }}}}})
                    };
                    Ok(ApiResponse {
                        status: 200,
                        headers: Default::default(),
                        body,
                    })
                })
            }
        }
        let client = GitHubClients::with_transport(Arc::new(TimelineFixture))
            .for_account(AccountScope::new("alice", "team").unwrap());
        let pull = PullRef::new(RepositoryRef::parse("team/demo").unwrap(), 7).unwrap();
        let comments = client.pull_comments(&pull, None, true).await.unwrap();
        let reviews = client.pull_reviews(&pull, None, true).await.unwrap();
        let threads = client.pull_threads(&pull, None, true).await.unwrap();
        let conv = PrConversationData {
            comments: comments.items,
            comments_next: comments.next,
            reviews: reviews.items,
            reviews_next: reviews.next,
            threads: threads.items,
            threads_next: threads.next,
        };

        // All with show_resolved = false hides the resolved thread and skips empty COMMENTED review.
        let (groups, hidden) =
            build_conversation_timeline(&conv, ConversationFilter::All, false, "");
        assert_eq!(hidden, 1);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].date, "2026-10-14");
        assert_eq!(groups[0].items.len(), 1);
        assert_eq!(groups[1].date, "2026-10-15");
        assert_eq!(groups[1].items.len(), 2);

        // Resolved filter returns only the resolved thread.
        let (resolved_groups, hidden) =
            build_conversation_timeline(&conv, ConversationFilter::Resolved, false, "");
        assert_eq!(hidden, 0);
        assert_eq!(resolved_groups.len(), 1);
        assert_eq!(resolved_groups[0].items.len(), 1);
    }

    #[gpui_kit::test]
    fn conversation_and_inline_threads_render_all_8_reactions_toggle_and_avatar_fallback(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use buddy_core::bookmarks::favicon::{Favicon, Format};
        use buddy_core::github::{
            AccountScope, ApiRequest, ApiResponse, GitHubClients, PullRef, Reaction, RepositoryRef,
            Transport,
        };
        use gpui_kit::AppContext as _;
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
        use std::sync::Arc;

        struct Fixture;
        impl Transport for Fixture {
            fn request<'a>(
                &'a self,
                _: &'a AccountScope,
                request: ApiRequest,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<
                            Output = Result<ApiResponse, buddy_core::github::GitHubError>,
                        > + Send
                        + 'a,
                >,
            > {
                Box::pin(async move {
                    let q = request
                        .body
                        .as_ref()
                        .and_then(|v| v["query"].as_str())
                        .unwrap_or("");
                    let body = if q.contains("NativePullComments") {
                        serde_json::json!({"data":{"repository":{"pullRequest":{"comments":{
                            "pageInfo":{"hasNextPage":false,"endCursor":null},
                            "nodes":[{
                                "id":"IC_c1","body":"Nice :rocket:","createdAt":"2026-10-15T10:00:00Z",
                                "updatedAt":"2026-10-15T10:00:00Z","url":null,
                                "author":{"login":"alice","avatarUrl":"https://avatars.githubusercontent.com/u/1?v=4"},
                                "reactionGroups":[
                                    {"content":"THUMBS_UP","viewerHasReacted":true,"users":{"totalCount":2}},
                                    {"content":"ROCKET","viewerHasReacted":false,"users":{"totalCount":1}}
                                ]
                            }]
                        }}}}})
                    } else if q.contains("NativePullThreads") {
                        serde_json::json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                            "pageInfo":{"hasNextPage":false,"endCursor":null},
                            "nodes":[{
                                "id":"PRRT_t1","isResolved":false,"isOutdated":false,
                                "path":"src/lib.rs","line":10,"startLine":null,"diffSide":"RIGHT",
                                "comments":{"totalCount":1,"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[{
                                    "id":"PRRC_rc1","body":"Inline note","createdAt":"2026-10-15T11:00:00Z",
                                    "updatedAt":"2026-10-15T11:00:00Z","url":null,"diffHunk":null,
                                    "author":{"login":"bob","avatarUrl":"https://avatars.githubusercontent.com/u/2?v=4"},
                                    "reactionGroups":[
                                        {"content":"HEART","viewerHasReacted":true,"users":{"totalCount":1}}
                                    ]
                                }]}
                            }]
                        }}}}})
                    } else {
                        serde_json::json!({"data":{"repository":{"pullRequest":{"reviews":{
                            "pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]
                        }}}}})
                    };
                    Ok(ApiResponse {
                        status: 200,
                        headers: Default::default(),
                        body,
                    })
                })
            }
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pull = PullRef::new(RepositoryRef::parse("team/demo").unwrap(), 7).unwrap();
        let client = GitHubClients::with_transport(Arc::new(Fixture))
            .for_account(AccountScope::new("First", "team").unwrap());
        let (comments, threads) = rt.block_on(async {
            (
                client.pull_comments(&pull, None, true).await.unwrap(),
                client.pull_threads(&pull, None, true).await.unwrap(),
            )
        });
        assert_eq!(
            comments.items[0].author_avatar_url.as_deref(),
            Some("https://avatars.githubusercontent.com/u/1?v=4")
        );
        assert!(comments.items[0].reactions[0].viewer_has_reacted);

        let pull_route = pull.clone();
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                super::super::tests::setup(cx);
                gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                    cx.new(|cx| {
                        let mut view = GitHubView::new(window, cx);
                        view.change_account(Some(super::super::tests::account("First")), cx);
                        view.route = Route::Pull(
                            pull_route.clone(),
                            super::super::data::PullTab::Conversation,
                        );
                        view.selection.select(
                            Some(super::super::tests::account("First")),
                            pull_route.key(),
                        );
                        // Seed Alice's avatar as loaded, leave Bob uncached (initials fallback).
                        view.avatars.insert_ready(
                            "https://avatars.githubusercontent.com/u/1?v=4",
                            Favicon {
                                format: Format::Png,
                                image: image::RgbaImage::from_pixel(
                                    4,
                                    4,
                                    image::Rgba([0, 200, 100, 255]),
                                ),
                            },
                        );
                        view.data = Some(super::super::data::PageData {
                            title: "#7 Demo".into(),
                            pr_conversation: Some(PrConversationData {
                                comments: comments.items,
                                comments_next: None,
                                reviews: Vec::new(),
                                reviews_next: None,
                                threads: threads.items,
                                threads_next: None,
                            }),
                            ..Default::default()
                        });
                        view
                    })
                })
            }))
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // All 8 reactions exist on both the PR comment (`conv-0-0`) and inline thread (`conv-0-1-c-0`).
            for idx in 0..8 {
                assert!(window.try_find(format!("conv-0-0-react-{idx}")).is_some());
                assert!(
                    window
                        .try_find(format!("conv-0-1-c-0-react-{idx}"))
                        .is_some()
                );
            }
            assert!(!window.find_all_by_label("👍 2").is_empty());
            assert!(!window.find_all_by_label("❤️ 1").is_empty());

            // Clicking viewer-reacted ThumbsUp on PR comment prepares removeReaction (`remove: true`).
            window.click("conv-0-0-react-0", cx);
            window.render_frame(cx);
            assert!(matches!(
                view.read(cx).pending.as_ref().map(|p| p.action()),
                Some(WriteAction::React {
                    reaction: Reaction::ThumbsUp,
                    remove: true,
                    ..
                })
            ));

            // Cancel and click unreacted Eyes (`idx = 7`) on inline thread comment -> `remove: false`.
            window.click("github-cancel", cx);
            window.render_frame(cx);
            window.click("conv-0-1-c-0-react-7", cx);
            window.render_frame(cx);
            assert!(matches!(
                view.read(cx).pending.as_ref().map(|p| p.action()),
                Some(WriteAction::React {
                    reaction: Reaction::Eyes,
                    remove: false,
                    ..
                })
            ));
        })
        .unwrap();
    }
}
