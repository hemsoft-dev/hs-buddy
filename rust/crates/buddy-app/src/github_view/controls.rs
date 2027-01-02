use super::*;
use buddy_core::github::{BookmarkTarget, GitHubLabel, Reaction, ReactionGroup, RepositoryRef};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::{AnyElement, ClipboardItem, img};

const LIST_COL_AUTHOR: f32 = 135.0;
const LIST_COL_REPO: f32 = 145.0;
const LIST_COL_UPDATED: f32 = 80.0;
const LIST_COL_STATUS: f32 = 70.0;
const LIST_COL_REVIEWS: f32 = 60.0;
const LIST_COL_LABELS: f32 = 170.0;

fn initials_for(name: &str) -> String {
    let mut chars = name
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .take(2)
        .map(|ch| ch.to_ascii_uppercase());
    let text: String = chars.by_ref().collect();
    if text.is_empty() { "?".into() } else { text }
}

pub(super) fn initials_badge(name: &str, cx: &App) -> gpui_kit::Div {
    div()
        .px(zpx(5.0))
        .py(zpx(1.0))
        .rounded(zpx(999.0))
        .bg(cx.theme().secondary)
        .border_1()
        .border_color(cx.theme().border)
        .text_color(cx.theme().secondary_foreground)
        .text_size(zpx(10.0))
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .child(initials_for(name))
}

impl GitHubView {
    /// Render a cached GitHub avatar image for `login`, falling back to
    /// `initials_badge` when offline, loading, or unavailable.
    pub(super) fn avatar_or_initials(
        &self,
        login: &str,
        avatar_url: Option<&str>,
        size: f32,
        cx: &App,
    ) -> AnyElement {
        let fallback_url;
        let lookup_url = match avatar_url {
            Some(url) => Some(url),
            None => {
                fallback_url = github::github_avatar_url_for_login(login);
                fallback_url.as_deref()
            }
        };
        if let Some(url) = lookup_url
            && let Some(image) = self.avatars.image(url)
        {
            return img(image)
                .flex_shrink_0()
                .size(zpx(size))
                .rounded(zpx(999.0))
                .border_1()
                .border_color(cx.theme().border)
                .into_any_element();
        }
        initials_badge(login, cx).into_any_element()
    }

    /// Render all 8 GitHub reaction buttons with live counts and viewer-reacted
    /// highlight; clicking toggles `addReaction` / `removeReaction`.
    pub(super) fn render_reaction_bar(
        &self,
        id_prefix: &str,
        comment: &github::CommentRef,
        reactions: &[ReactionGroup],
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let mut row = h_flex().flex_wrap().items_center().gap_1();
        for (r_idx, reaction) in Reaction::ALL.into_iter().enumerate() {
            let group = reactions.iter().find(|g| g.content == reaction.graphql());
            let count = group.map_or(0, |g| g.count);
            let viewer_reacted = group.is_some_and(|g| g.viewer_has_reacted);
            let label = if count > 0 {
                format!("{} {count}", reaction.emoji())
            } else {
                reaction.emoji().to_string()
            };
            let tooltip = if viewer_reacted {
                format!("Remove {}", reaction.label())
            } else {
                format!("Add {}", reaction.label())
            };
            let reference = comment.clone();
            row = row.child(
                Button::new(format!("{id_prefix}-react-{r_idx}"))
                    .small()
                    .label(label)
                    .tooltip(tooltip)
                    .selected(viewer_reacted)
                    .toggled(viewer_reacted)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.prepare(
                            WriteAction::React {
                                comment: reference.clone(),
                                reaction,
                                remove: viewer_reacted,
                            },
                            cx,
                        );
                    })),
            );
        }
        row
    }
}

fn parse_rgb_hex(hex: &str) -> Option<(u32, bool)> {
    if hex.len() != 6 {
        return None;
    }
    let value = u32::from_str_radix(hex, 16).ok()?;
    let r = ((value >> 16) & 0xff) as f32;
    let g = ((value >> 8) & 0xff) as f32;
    let b = (value & 0xff) as f32;
    let luminance = (0.299 * r + 0.587 * g + 0.114 * b) / 255.0;
    Some((value, luminance > 0.58))
}

pub(super) fn label_chip(label: &GitHubLabel, cx: &App) -> gpui_kit::Div {
    let chip = div()
        .px(zpx(6.0))
        .py(zpx(1.0))
        .rounded(zpx(999.0))
        .text_size(zpx(11.0))
        .font_weight(gpui_kit::FontWeight::MEDIUM);
    if let Some((rgb_val, light_bg)) = label.color.as_deref().and_then(parse_rgb_hex) {
        chip.bg(gpui_kit::rgb(rgb_val))
            .text_color(if light_bg {
                gpui_kit::rgb(0x111827)
            } else {
                gpui_kit::rgb(0xf9fafb)
            })
            .child(label.name.clone())
    } else {
        chip.bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .text_color(cx.theme().secondary_foreground)
            .child(label.name.clone())
    }
}

pub(super) fn pill_badge(label: impl Into<String>, highlight: bool, cx: &App) -> gpui_kit::Div {
    let badge = div()
        .px(zpx(6.0))
        .py(zpx(1.0))
        .rounded(zpx(6.0))
        .text_size(zpx(11.0))
        .font_weight(gpui_kit::FontWeight::MEDIUM);
    if highlight {
        badge
            .bg(cx.theme().primary)
            .text_color(cx.theme().primary_foreground)
            .child(label.into())
    } else {
        badge
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .text_color(cx.theme().secondary_foreground)
            .child(label.into())
    }
}

pub(super) fn short_date(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

fn approval_summary(meta: &data::PullRowMeta) -> Option<String> {
    let count = meta.approval_count?;
    let denom = match meta.assignee_count {
        Some(n) if n > 0 => n.to_string(),
        _ => "?".into(),
    };
    let prefix = if meta.i_approved { "✓ " } else { "" };
    Some(format!("{prefix}{count}/{denom} approvals"))
}

fn thread_summary(meta: &data::PullRowMeta) -> Option<String> {
    match (meta.threads_resolved, meta.threads_unresolved) {
        (Some(resolved), Some(unresolved)) => {
            Some(format!("✓ {resolved} resolved · {unresolved} unresolved"))
        }
        _ if meta.thread_count > 0 => Some(format!("{} threads", meta.thread_count)),
        _ => None,
    }
}

impl GitHubView {
    pub(super) fn route_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let routes: Vec<(Route, &'static str)> = match &self.route {
            Route::Pull(pull, _) => [
                (PullTab::Conversation, "Conversation"),
                (PullTab::Reviews, "Reviews"),
                (PullTab::Commits, "Commits"),
                (PullTab::Checks, "Checks"),
                (PullTab::Files, "Files"),
                (PullTab::Threads, "Review threads"),
                (PullTab::History, "History"),
                (PullTab::AiReviews, "AI Reviews"),
            ]
            .into_iter()
            .map(|(tab, label)| (Route::Pull(pull.clone(), tab), label))
            .collect(),
            Route::Repository(repo, _) => [
                (RepoTab::Overview, "Overview"),
                (RepoTab::Pulls, "Open PRs"),
                (RepoTab::ClosedPulls, "Closed PRs"),
                (RepoTab::Issues, "Open issues"),
                (RepoTab::ClosedIssues, "Closed issues"),
                (RepoTab::Commits, "Commits"),
            ]
            .into_iter()
            .map(|(tab, label)| (Route::Repository(repo.clone(), tab), label))
            .collect(),
            Route::User(login, _) => [
                (UserTab::Overview, "Profile"),
                (UserTab::Authored, "Authored PRs"),
                (UserTab::Reviewed, "Reviewed PRs"),
                (UserTab::Activity, "Activity"),
                (UserTab::Teams, "Team memberships"),
            ]
            .into_iter()
            .map(|(tab, label)| (Route::User(login.clone(), tab), label))
            .collect(),
            _ => Vec::new(),
        };
        h_flex()
            .flex_wrap()
            .gap_2()
            .children(
                routes
                    .into_iter()
                    .enumerate()
                    .map(|(index, (route, label))| {
                        Button::new(format!("github-tab-{index}"))
                            .label(label)
                            .selected(self.route == route)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.open(route.clone(), cx)),
                            )
                    }),
            )
    }

    pub(super) fn view_mode_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex().gap_2().children(
            [(ViewMode::Card, "Cards"), (ViewMode::List, "List")]
                .into_iter()
                .enumerate()
                .map(|(index, (mode, label))| {
                    Button::new(format!("github-view-{index}"))
                        .small()
                        .label(label)
                        .selected(self.view_mode == mode)
                        .on_click(cx.listener(move |this, _, _, cx| this.choose_view(mode, cx)))
                }),
        )
    }

    pub(super) fn actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut actions = v_flex().gap_2();
        if let Some(data) = &self.data
            && let Some(pull) = &data.pull
        {
            if let Some(resource) = self.current_write_key() {
                for ((key, _), status) in &self.review_status {
                    if key == &resource {
                        actions = actions.child(div().whitespace_normal().child(status.clone()));
                    }
                }
            }
            actions = actions.child(div().child(format!(
                "{} · {} · {} → {} · {} files · {} threads · head {}",
                pull.state,
                pull.author,
                pull.head_branch,
                pull.base_branch,
                pull.changed_files,
                pull.thread_count,
                pull.head_sha
            )));
            let target = pull.target.clone();
            let url = target.web_url();
            let more_copy_url = url.clone();
            let more_open_url = url.clone();
            let repo = target.repository.clone();
            let author = pull.author.clone();
            let disabled =
                self.write_busy || self.must_reload || self.loading || self.pending.is_some();
            let view_weak = cx.entity().downgrade();
            let ralph_binding = pull.repository_id.and_then(|id| {
                buddy_core::ralph::binding::GitHubBinding::new(id, target.repository.full_name())
                    .ok()
            });
            let ralph_target = target.clone();
            let approve_for_menu = WriteAction::Approve {
                pull: target.clone(),
                head_sha: pull.head_sha.clone(),
            };
            let already_approved = pull.i_approved;
            let approval_unknown = pull.approval_count.is_none() && !pull.i_approved;
            let approve_disabled = disabled || pull.state != "OPEN" || already_approved;
            let approve_label = if already_approved {
                "✓ Approved"
            } else {
                "Approve…"
            };
            let more_refresh_disabled = self.write_busy || self.loading;
            let mut primary_row = h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("github-open-pull")
                        .label("Open on GitHub")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .child(
                    Button::new("github-pull-repo")
                        .label("Repository")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open(Route::Repository(repo.clone(), RepoTab::Overview), cx)
                        })),
                )
                .child(
                    Button::new("github-pull-author")
                        .label(format!("@{author}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open(Route::User(author.clone(), UserTab::Overview), cx)
                        })),
                )
                .child(
                    Button::new("github-pull-more")
                        .label("More ▾")
                        .dropdown_menu(move |menu, _, _| {
                            let refresh_view = view_weak.clone();
                            let copy_view = view_weak.clone();
                            let approve_view = view_weak.clone();
                            let approve_action = approve_for_menu.clone();
                            let copy_url = more_copy_url.clone();
                            let open_url = more_open_url.clone();
                            menu.item(
                                PopupMenuItem::new("Refresh")
                                    .disabled(more_refresh_disabled)
                                    .on_click(move |_, _, cx| {
                                        let _ = refresh_view.update(cx, |this, cx| {
                                            if !this.write_busy {
                                                this.load(true, false, cx);
                                            }
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(approve_label)
                                    .disabled(approve_disabled)
                                    .on_click(move |_, _, cx| {
                                        let _ = approve_view.update(cx, |this, cx| {
                                            this.prepare(approve_action.clone(), cx)
                                        });
                                    }),
                            )
                            .item(PopupMenuItem::new("Copy Link").on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                                let _ = copy_view.update(cx, |this, cx| {
                                    this.status = Some("Link copied".into());
                                    cx.notify();
                                });
                            }))
                            .item(
                                PopupMenuItem::new("Open on GitHub")
                                    .on_click(move |_, _, cx| cx.open_url(&open_url)),
                            )
                        }),
                )
                .child(
                    Button::new("github-start-ralph-pr")
                        .label("Start Ralph PR review…")
                        .disabled(pull.state != "OPEN" || ralph_binding.is_none())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(binding) = ralph_binding.clone() {
                                let handoff = crate::ralph_view::Handoff::pull_request(
                                    binding,
                                    ralph_target.number,
                                    this.local_repository(
                                        ralph_target.repository.owner(),
                                        ralph_target.repository.name(),
                                        cx,
                                    ),
                                    this.ralph_account(),
                                );
                                cx.emit(super::GitHubEvent::StartRalph(handoff));
                            }
                        })),
                );
            if let Some(account) = self.account.clone() {
                let client = self.clients.for_account(account);
                let target = target.clone();
                primary_row = primary_row.child(
                    Button::new("github-native-assistant-review")
                        .label("Review with Buddy assistant…")
                        .disabled(disabled)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(super::GitHubEvent::PrepareAssistantReview(
                                client.clone(),
                                target.clone(),
                            ))
                        })),
                );
            }
            actions = actions.child(primary_row);
            let approve = WriteAction::Approve {
                pull: target.clone(),
                head_sha: pull.head_sha.clone(),
            };
            let copilot = WriteAction::RequestCopilot {
                pull: target.clone(),
            };
            let rabbit = WriteAction::RequestCodeRabbit {
                pull: target.clone(),
            };
            actions =
                actions.child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("github-approve")
                                .label(approve_label)
                                .tooltip(if already_approved {
                                    "You already approved this pull request"
                                } else if approval_unknown {
                                    "Approval state unknown (review history truncated)"
                                } else {
                                    "Approve current head commit"
                                })
                                .disabled(approve_disabled)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.prepare(approve.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new("github-request-copilot")
                                .label("Request Copilot review…")
                                .disabled(disabled || pull.state != "OPEN")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.prepare(copilot.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new("github-request-coderabbit")
                                .label("Request CodeRabbit…")
                                .disabled(
                                    disabled
                                        || data.coderabbit != Some(true)
                                        || pull.state != "OPEN",
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.prepare(rabbit.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new("github-nudge-start")
                                .label("Nudge author…")
                                .disabled(disabled || pull.state != "OPEN")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.nudge_editing = true;
                                    cx.notify();
                                })),
                        ),
                );
            actions=actions.child(div().text_color(cx.theme().muted_foreground).child(match data.coderabbit {Some(true)=>"Review requests are submitted to GitHub. Check Reviews and Conversation for the resulting review.",Some(false)=>"No .coderabbit.yaml configuration was found in this repository.",None=>"CodeRabbit configuration could not be checked. Refresh to retry."}));
            if self.nudge_editing {
                actions = actions
                    .child("Author's Slack email")
                    .child(Input::new(&self.nudge_email))
                    .child(
                        Button::new("github-nudge-lookup")
                            .label("Look up Slack recipient…")
                            .disabled(
                                disabled
                                    || self
                                        .current_write_key()
                                        .is_some_and(|key| self.unknown_nudges.contains(&key)),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.lookup_nudge(cx))),
                    );
            }
            if matches!(self.route, Route::Pull(_, PullTab::Conversation)) {
                actions = actions
                    .child("PR comment")
                    .child(
                        Textarea::new(&self.draft)
                            .h(zpx(100.0))
                            .disabled(self.write_busy),
                    )
                    .child(
                        Button::new("github-comment")
                            .label("Review comment…")
                            .disabled(disabled || self.draft.read(cx).value().trim().is_empty())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.prepare(
                                    WriteAction::Comment {
                                        pull: target.clone(),
                                        body: this.draft.read(cx).value().to_string(),
                                    },
                                    cx,
                                )
                            })),
                    );
            }
        }
        match &self.route {
            Route::Repository(repo, tab) => {
                let target = repo.clone();
                let display_name = self.current_repo_display_name().map(str::to_string);
                let account_org = self.account.as_ref().map(|a| a.organization().to_string());
                let payload = BookmarkTarget::from_validated(
                    repo,
                    display_name.as_deref(),
                    account_org.as_deref(),
                );
                let bookmarked = self.bookmarks.as_ref().is_some_and(|items| {
                    github::backend::Bookmark::find_match(
                        items,
                        repo,
                        &payload.owner,
                        &payload.repo,
                    )
                    .is_some()
                });
                let url = payload.url.clone();
                actions = actions.child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("github-open-repository")
                                .label("Open on GitHub")
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                        .child(
                            Button::new("github-bookmark")
                                .label(if bookmarked {
                                    "Remove bookmark"
                                } else {
                                    "Bookmark repository"
                                })
                                .disabled(self.write_busy || self.bookmarks.is_none())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.bookmark_exact(
                                        target.clone(),
                                        display_name.clone(),
                                        account_org.clone(),
                                        cx,
                                    )
                                })),
                        ),
                );
                if *tab == RepoTab::Overview
                    && let Some(facts) = self.data.as_ref().and_then(|d| d.repo_facts.as_ref())
                {
                    let mut meta_row = h_flex().flex_wrap().items_center().gap_2();
                    if facts.fork {
                        meta_row = meta_row.child(pill_badge("Fork", false, cx));
                    }
                    if facts.archived {
                        meta_row = meta_row.child(pill_badge("Archived", false, cx));
                    }
                    let mut summary_parts = Vec::new();
                    if let Some(license) = &facts.license {
                        summary_parts.push(format!("License: {license}"));
                    }
                    summary_parts.push(format!("Size: {}", data::format_size_kb(facts.size_kb)));
                    summary_parts.push(format!("Updated {}", short_date(&facts.updated_at)));
                    if let Some(pushed) = &facts.pushed_at {
                        summary_parts.push(format!("Pushed {}", short_date(pushed)));
                    }
                    meta_row = meta_row.child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(summary_parts.join(" · ")),
                    );
                    for topic in &facts.topics {
                        meta_row = meta_row.child(pill_badge(topic.clone(), false, cx));
                    }
                    actions = actions.child(meta_row);
                }
            }
            Route::Repositories => {
                let filtered = Settings::global(cx).config.ui.show_bookmarked_only;
                actions = actions.child(
                    Button::new("github-bookmarked-only")
                        .label("Bookmarked only")
                        .selected(filtered)
                        .tooltip(if filtered {
                            "Showing bookmarked only"
                        } else {
                            "Showing all repos"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_bookmarked_only(cx))),
                );
            }
            Route::User(login, _) => {
                let login = login.clone();
                let org = self
                    .account
                    .as_ref()
                    .map(|a| a.organization().to_string())
                    .unwrap_or_default();
                let url = format!("https://github.com/{login}");
                actions = actions.child(
                    Button::new("github-open-user")
                        .label("Open profile on GitHub")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                );
                let favorite = github::is_favorite_user(
                    &Settings::global(cx).config.ui.favorite_users,
                    &org,
                    &login,
                );
                actions = actions.child(
                    Button::new("github-favorite-user")
                        .label(if favorite {
                            "Remove favorite"
                        } else {
                            "Favorite user"
                        })
                        .disabled(org.is_empty())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let org = org.clone();
                            let login = login.clone();
                            if Settings::update(cx, |config| {
                                github::toggle_favorite_user(
                                    &mut config.ui.favorite_users,
                                    &org,
                                    &login,
                                );
                            }) {
                                this.status = Some("Favorite saved".into());
                            }
                            cx.notify();
                        })),
                );
            }
            Route::Thread(thread) => {
                let thread = thread.0.clone();
                actions = actions
                    .child(
                        Textarea::new(&self.draft)
                            .h(zpx(100.0))
                            .disabled(self.write_busy),
                    )
                    .child(
                        Button::new("github-reply")
                            .label("Review reply…")
                            .disabled(
                                self.write_busy
                                    || self.must_reload
                                    || self.loading
                                    || self.draft.read(cx).value().trim().is_empty(),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.prepare(
                                    WriteAction::Reply {
                                        thread: thread.clone(),
                                        body: this.draft.read(cx).value().to_string(),
                                    },
                                    cx,
                                )
                            })),
                    );
            }
            Route::Issue(repo, number) => {
                let url = format!("{}/issues/{number}", repo.web_url());
                let mut row = h_flex().flex_wrap().gap_2().child(
                    Button::new("github-open-issue")
                        .label("Open issue on GitHub")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                );
                if let Some(issue) = self.data.as_ref().and_then(|data| data.issue.clone()) {
                    let has_binding = issue.binding.is_some();
                    let repo = repo.clone();
                    let number = *number;
                    row = row.child(
                        Button::new("github-start-ralph-issue")
                            .label("Start Ralph loop…")
                            .disabled(!has_binding)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(binding) = issue.binding.clone() {
                                    let handoff = crate::ralph_view::Handoff::issue(
                                        binding,
                                        number,
                                        &issue.title,
                                        &issue.body,
                                        this.local_repository(repo.owner(), repo.name(), cx),
                                        this.ralph_account(),
                                    );
                                    cx.emit(super::GitHubEvent::StartRalph(handoff));
                                }
                            })),
                    );
                }
                actions = actions.child(row);
                if let Some(meta) = self.data.as_ref().and_then(|d| d.issue_meta.as_ref()) {
                    let mut facts = v_flex().gap_1();
                    if !meta.labels.is_empty() {
                        facts = facts.child(
                            h_flex()
                                .flex_wrap()
                                .gap_1()
                                .children(meta.labels.iter().map(|label| label_chip(label, cx))),
                        );
                    }
                    let mut dates = vec![
                        format!("Created {}", short_date(&meta.created_at)),
                        format!("Updated {}", short_date(&meta.updated_at)),
                    ];
                    if let Some(closed) = &meta.closed_at {
                        dates.push(format!("Closed {}", short_date(closed)));
                    }
                    if let Some(reason) = &meta.state_reason {
                        dates.push(format!("Reason: {reason}"));
                    }
                    if let Some(milestone) = &meta.milestone {
                        let due = meta
                            .due_on
                            .as_deref()
                            .map(|d| format!(" (due {})", short_date(d)))
                            .unwrap_or_default();
                        dates.push(format!("Milestone: {milestone}{due}"));
                    }
                    facts = facts.child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(dates.join(" · ")),
                    );
                    if !meta.assignees.is_empty() {
                        facts = facts.child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(zpx(12.0))
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Assignees:"),
                                )
                                .children(meta.assignees.iter().enumerate().map(|(idx, login)| {
                                    let login = login.clone();
                                    Button::new(format!("github-issue-assignee-{idx}"))
                                        .label(format!("@{login}"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.open(
                                                Route::User(login.clone(), UserTab::Overview),
                                                cx,
                                            )
                                        }))
                                })),
                        );
                    }
                    actions = actions.child(facts);
                }
            }
            Route::Commit(repo, sha) => {
                let url = format!("{}/commit/{sha}", repo.web_url());
                let mut bar = h_flex().flex_wrap().items_center().gap_2().child(
                    Button::new("github-open-commit")
                        .label("Open commit on GitHub")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                );
                if let Some(data) = &self.data
                    && let Some(meta) = &data.commit_meta
                {
                    let file_count = data.rows.len();
                    let file_label = if data.next.is_some() {
                        format!("{file_count}+ files loaded")
                    } else if file_count == 1 {
                        "1 file".into()
                    } else {
                        format!("{file_count} files")
                    };
                    bar = bar.child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "{file_label} · +{} −{} ({} total changes)",
                                meta.additions, meta.deletions, meta.total_changes
                            )),
                    );
                    for (idx, (parent_repo, parent_sha)) in meta.parents.iter().enumerate() {
                        let short = parent_sha.get(..7).unwrap_or(parent_sha).to_string();
                        let parent_repo = parent_repo.clone();
                        let parent_sha = parent_sha.clone();
                        bar = bar.child(
                            Button::new(format!("github-commit-parent-{idx}"))
                                .label(format!("Parent {short}"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open(
                                        Route::Commit(parent_repo.clone(), parent_sha.clone()),
                                        cx,
                                    )
                                })),
                        );
                    }
                }
                actions = actions.child(bar);
            }
            Route::Members => {
                let org = self
                    .account
                    .as_ref()
                    .map(|a| a.organization().to_string())
                    .unwrap_or_default();
                let favorites = github::favorite_logins_for_org(
                    &Settings::global(cx).config.ui.favorite_users,
                    &org,
                );
                actions = actions.child(h_flex().flex_wrap().gap_2().children(
                    favorites.into_iter().enumerate().map(|(index, login)| {
                        Button::new(format!("github-favorite-{index}"))
                            .label(format!("Favorite: @{login}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open(Route::User(login.clone(), UserTab::Overview), cx)
                            }))
                    }),
                ));
            }
            _ => {}
        }
        actions
    }

    pub(super) fn shows_table(&self) -> bool {
        self.supports_view_mode() && self.view_mode == ViewMode::List
    }

    pub(super) fn table_header(&self, cx: &App) -> impl IntoElement + use<> {
        let mut header = h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .py(zpx(6.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(zpx(12.0))
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .text_color(cx.theme().muted_foreground);
        match self.route {
            Route::Pulls(_) => {
                header = header
                    .child(
                        div()
                            .flex_1()
                            .min_w(zpx(240.0))
                            .overflow_hidden()
                            .child("Title"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_AUTHOR))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Author"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_REPO))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Repo"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_UPDATED))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Updated"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_STATUS))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Status"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_REVIEWS))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Reviews"),
                    );
            }
            Route::Repository(_, RepoTab::Pulls | RepoTab::ClosedPulls) => {
                header = header
                    .child(
                        div()
                            .flex_1()
                            .min_w(zpx(240.0))
                            .overflow_hidden()
                            .child("Title"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_AUTHOR))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Author"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_UPDATED))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Updated"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_STATUS))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Status"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_REVIEWS))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Reviews"),
                    );
            }
            Route::Repository(_, RepoTab::Issues | RepoTab::ClosedIssues) => {
                header = header
                    .child(
                        div()
                            .flex_1()
                            .min_w(zpx(240.0))
                            .overflow_hidden()
                            .child("Title"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_AUTHOR))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Author"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_LABELS))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Labels"),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_UPDATED))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .child("Updated"),
                    );
            }
            _ => {}
        }
        header
    }

    pub(super) fn table_row(
        &self,
        index: usize,
        row: &data::Row,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let unseen = row
            .listed
            .as_ref()
            .is_some_and(|listed| self.is_pull_unseen(&listed.target.web_url(), cx));
        let mut title_cell = h_flex()
            .flex_1()
            .min_w(zpx(240.0))
            .overflow_hidden()
            .items_center()
            .gap_2();
        if let Some(route) = &row.route {
            let route = route.clone();
            let row_account = row.account.clone();
            title_cell = title_cell.child(
                Button::new(format!("github-item-{index}"))
                    .ghost()
                    .small()
                    .label(row.title.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_in_account(row_account.clone(), route.clone(), cx)
                    })),
            );
        } else {
            title_cell = title_cell.child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(row.title.clone()),
            );
        }
        if unseen {
            title_cell = title_cell.child(pill_badge("New", true, cx));
        }
        if row.pull_meta.as_ref().is_some_and(|m| m.draft) {
            title_cell = title_cell.child(pill_badge("Draft", false, cx));
        }

        let mut author_cell = h_flex()
            .w(zpx(LIST_COL_AUTHOR))
            .flex_shrink_0()
            .overflow_hidden()
            .items_center()
            .gap_1();
        if let Some(author) = &row.author {
            let login = author.clone();
            let row_account = row.account.clone();
            author_cell = author_cell
                .child(self.avatar_or_initials(author, row.avatar_url.as_deref(), 18.0, cx))
                .child(
                    Button::new(format!("github-item-author-{index}"))
                        .ghost()
                        .small()
                        .label(format!("@{login}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_in_account(
                                row_account.clone(),
                                Route::User(login.clone(), UserTab::Overview),
                                cx,
                            )
                        })),
                );
        }

        let mut line = h_flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .px_2()
            .py(zpx(6.0))
            .child(title_cell)
            .child(author_cell);

        match self.route {
            Route::Pulls(_) | Route::Repository(_, RepoTab::Pulls | RepoTab::ClosedPulls) => {
                if matches!(self.route, Route::Pulls(_)) {
                    let repo_name = row
                        .pull_meta
                        .as_ref()
                        .map(|m| m.repo_display.clone())
                        .unwrap_or_default();
                    line = line.child(
                        div()
                            .w(zpx(LIST_COL_REPO))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .truncate()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(repo_name),
                    );
                }
                let updated = row
                    .pull_meta
                    .as_ref()
                    .map(|m| short_date(&m.updated_at).to_string())
                    .unwrap_or_else(|| "—".into());
                let status_text = row
                    .pull_meta
                    .as_ref()
                    .map(|m| {
                        let threads = match (m.threads_resolved, m.threads_unresolved) {
                            (Some(_), Some(0)) => Some("✓ Clear".to_string()),
                            (Some(_), Some(u)) => Some(format!("{u} open")),
                            _ if m.thread_count > 0 => Some(format!("{} threads", m.thread_count)),
                            _ => None,
                        };
                        if m.state != "OPEN" {
                            match threads {
                                Some(t) => format!("{} · {t}", m.state),
                                None => m.state.clone(),
                            }
                        } else {
                            threads.unwrap_or_else(|| m.state.clone())
                        }
                    })
                    .unwrap_or_default();
                let reviews_text = row
                    .pull_meta
                    .as_ref()
                    .and_then(|m| {
                        let count = m.approval_count?;
                        if count == 0 && !m.i_approved {
                            return None;
                        }
                        let mine = if m.i_approved { "✓ " } else { "" };
                        Some(format!("{mine}{count}"))
                    })
                    .unwrap_or_else(|| "—".into());
                line = line
                    .child(
                        div()
                            .w(zpx(LIST_COL_UPDATED))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .truncate()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(updated),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_STATUS))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .truncate()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(status_text),
                    )
                    .child(
                        div()
                            .w(zpx(LIST_COL_REVIEWS))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .truncate()
                            .text_size(zpx(12.0))
                            .text_color(if row.pull_meta.as_ref().is_some_and(|m| m.i_approved) {
                                cx.theme().primary
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(reviews_text),
                    );
            }
            Route::Repository(_, RepoTab::Issues | RepoTab::ClosedIssues) => {
                let mut labels_cell = h_flex()
                    .w(zpx(LIST_COL_LABELS))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .flex_wrap()
                    .gap_1();
                for label in row.labels.iter().take(4) {
                    labels_cell = labels_cell.child(label_chip(label, cx));
                }
                let updated = row
                    .issue_meta
                    .as_ref()
                    .map(|m| short_date(&m.updated_at).to_string())
                    .unwrap_or_else(|| "—".into());
                line = line.child(labels_cell).child(
                    div()
                        .w(zpx(LIST_COL_UPDATED))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .truncate()
                        .text_size(zpx(12.0))
                        .text_color(cx.theme().muted_foreground)
                        .child(updated),
                );
            }
            _ => {}
        }

        let item = v_flex()
            .min_w_0()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(line);
        let listed = self.listed(row).cloned();
        self.wrap_row_menu(index, item, row, listed, cx)
    }

    pub(super) fn row(
        &self,
        index: usize,
        row: &data::Row,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let mut item = v_flex()
            .gap_1()
            .min_w_0()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border);
        let card = self.supports_view_mode() && self.view_mode == ViewMode::Card;
        if card {
            item = item
                .px_3()
                .py_2()
                .border_1()
                .rounded(zpx(8.0))
                .bg(cx.theme().secondary);
        }
        let unseen = row
            .listed
            .as_ref()
            .is_some_and(|listed| self.is_pull_unseen(&listed.target.web_url(), cx));
        let mut header_row = h_flex().flex_wrap().items_center().gap_2();
        if let Some(meta) = &row.pull_meta
            && let Some((org, _)) = meta.repo_display.split_once('/')
        {
            header_row = header_row.child(self.avatar_or_initials(org, None, 18.0, cx));
        } else if let Some(Route::User(login, _)) = &row.route {
            header_row = header_row.child(self.avatar_or_initials(
                login,
                row.avatar_url.as_deref(),
                18.0,
                cx,
            ));
        }
        if let Some(route) = &row.route {
            let route = route.clone();
            let row_account = row.account.clone();
            let title_button = Button::new(format!("github-item-{index}"))
                .small()
                .label(row.title.clone())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_in_account(row_account.clone(), route.clone(), cx)
                }));
            header_row = header_row.child(title_button);
        } else {
            header_row = header_row.child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(row.title.clone()),
            );
        }
        if unseen {
            header_row = header_row.child(pill_badge("New", true, cx));
        }
        if row.pull_meta.as_ref().is_some_and(|m| m.draft) {
            header_row = header_row.child(pill_badge("Draft", false, cx));
        }
        item = item.child(header_row);

        let mut chips = h_flex().flex_wrap().items_center().gap_1();
        let mut has_chips = false;
        for label in &row.labels {
            chips = chips.child(label_chip(label, cx));
            has_chips = true;
        }
        if let Some(meta) = &row.pull_meta {
            if let Some(approvals) = approval_summary(meta) {
                chips = chips.child(pill_badge(approvals, meta.i_approved, cx));
                has_chips = true;
            }
            if let Some(threads) = thread_summary(meta) {
                chips = chips.child(pill_badge(threads, false, cx));
                has_chips = true;
            }
        }
        if has_chips {
            item = item.child(chips);
        }

        item = item.child(
            div()
                .text_color(if card {
                    cx.theme().secondary_foreground.opacity(0.8)
                } else {
                    cx.theme().muted_foreground
                })
                .whitespace_normal()
                .child(row.detail.clone()),
        );
        if !row.assignees.is_empty() {
            item = item.child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child("Assignees:"),
                    )
                    .children(
                        row.assignees
                            .iter()
                            .map(|login| pill_badge(format!("@{login}"), false, cx)),
                    ),
            );
        }
        if let Some(hunk) = &row.diff_hunk {
            item = item.child(super::pr_detail::render_diff_hunk(hunk, Some(60), cx));
        }
        if let Some(body) = &row.body {
            if matches!(
                self.route,
                Route::Thread(_)
                    | Route::Issue(_, _)
                    | Route::Pull(_, PullTab::Reviews | PullTab::Threads)
            ) && !body.trim().is_empty()
            {
                let stable_row_id = row
                    .comment
                    .as_ref()
                    .map(|r| r.id().to_string())
                    .or_else(|| row.url.clone())
                    .unwrap_or_else(|| index.to_string());
                item = item.child(super::pr_detail::render_markdown_with_suggestions(
                    format!("github-row-body-{}-{stable_row_id}", self.route.key()),
                    body,
                    cx,
                ));
            } else {
                let mut text = div().whitespace_normal().child(body.clone());
                if matches!(
                    self.route,
                    Route::Pull(_, PullTab::Files) | Route::Commit(_, _)
                ) {
                    text = text.font_family(cx.theme().mono_font_family.clone());
                }
                item = item.child(text);
            }
        }
        let mut links = h_flex().flex_wrap().items_center().gap_2();
        if let Some(author) = &row.author
            && !matches!(&row.route, Some(Route::User(login, _)) if login == author)
        {
            let login = author.clone();
            let row_account = row.account.clone();
            if row.pull_meta.is_some()
                || row.issue_meta.is_some()
                || matches!(
                    self.route,
                    Route::Thread(_)
                        | Route::Issue(_, _)
                        | Route::Pull(_, PullTab::Reviews | PullTab::Commits)
                        | Route::Repository(_, RepoTab::Commits)
                )
            {
                links = links.child(self.avatar_or_initials(
                    author,
                    row.avatar_url.as_deref(),
                    18.0,
                    cx,
                ));
            }
            links = links.child(
                Button::new(format!("github-item-author-{index}"))
                    .small()
                    .label(format!("@{login}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_in_account(
                            row_account.clone(),
                            Route::User(login.clone(), UserTab::Overview),
                            cx,
                        )
                    })),
            );
        }
        if let Some((repo_ref, display_name)) = &row.repo_bookmark {
            let target = repo_ref.clone();
            let display_name = display_name.clone();
            let account_org = self.account.as_ref().map(|a| a.organization().to_string());
            let payload = BookmarkTarget::from_validated(
                &target,
                Some(display_name.as_str()),
                account_org.as_deref(),
            );
            let bookmarked = self.bookmarks.as_ref().is_some_and(|items| {
                github::backend::Bookmark::find_match(items, &target, &payload.owner, &payload.repo)
                    .is_some()
            });
            links = links.child(
                Button::new(format!("github-item-bookmark-{index}"))
                    .small()
                    .label(if bookmarked {
                        "Remove bookmark"
                    } else {
                        "Bookmark"
                    })
                    .disabled(self.write_busy || self.bookmarks.is_none())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.bookmark_exact(
                            target.clone(),
                            Some(display_name.clone()),
                            account_org.clone(),
                            cx,
                        )
                    })),
            );
        }
        if let Some(url) = &row.url {
            let url = url.clone();
            links = links.child(
                Button::new(format!("github-item-url-{index}"))
                    .small()
                    .label("Open link")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        let listed = self.listed(row).cloned();
        if let Some(pull) = &listed
            && let Some((label, enabled)) = self.row_approve(pull)
            && let Some(target) = self.row_target(pull)
        {
            links = links.child(
                Button::new(format!("github-item-approve-{index}"))
                    .small()
                    .label(label)
                    .disabled(!enabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.run_row_action(&target, list_actions::RowAction::Approve, cx)
                    })),
            );
        }
        if let Some(thread) = &row.thread {
            let thread = thread.clone();
            let resolved = !row.resolved;
            links = links.child(
                Button::new(format!("github-thread-resolve-{index}"))
                    .label(if resolved { "Resolve…" } else { "Reopen…" })
                    .disabled(self.write_busy || self.must_reload || self.loading)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.prepare(
                            WriteAction::Resolve {
                                thread: thread.clone(),
                                resolved,
                            },
                            cx,
                        )
                    })),
            );
        }
        if let Some(comment) = &row.comment {
            links = links.child(self.render_reaction_bar(
                &format!("github-reaction-{index}"),
                comment,
                &row.reactions,
                self.write_busy || self.must_reload || self.loading,
                cx,
            ));
        }
        let item = item.child(links);
        self.wrap_row_menu(index, item, row, listed, cx)
    }

    fn wrap_row_menu(
        &self,
        index: usize,
        item: gpui_kit::Div,
        row: &data::Row,
        listed: Option<data::ListedPull>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        if let Some(issue) = self.listed_issue(row).cloned() {
            return self.issue_row_menu(index, item, issue, cx);
        }
        let Some(pull) = listed else {
            return item.into_any_element();
        };
        let mut item = item;
        if let Some(write) = self.row_write(&pull) {
            item = item.child(
                div()
                    .whitespace_normal()
                    .text_color(match write {
                        list_actions::RowWrite::Failed(_) => cx.theme().danger,
                        _ => cx.theme().muted_foreground,
                    })
                    .child(write.text().to_string()),
            );
        }
        if let Some(locked) = self.row_locked(&pull) {
            item = item.child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child(locked),
            );
        }
        let target = self.row_target(&pull);
        let view = cx.entity().downgrade();
        item.id(format!("github-item-row-{index}"))
            .debug_selector(move || format!("github-item-row-{index}"))
            .context_menu(move |mut menu, _, cx| {
                let (Some(entity), Some(target)) = (view.upgrade(), target.clone()) else {
                    return menu;
                };
                let this = entity.read(cx);
                let shown = this.current_listed(&target).unwrap_or_else(|| pull.clone());
                for entry in this.menu_entries(&shown) {
                    let (view, target) = (view.clone(), target.clone());
                    menu = menu.item(
                        PopupMenuItem::new(entry.label)
                            .disabled(!entry.enabled)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.run_row_action(&target, entry.action, cx)
                                });
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }

    pub(super) fn bookmark_exact(
        &mut self,
        target: RepositoryRef,
        display_full_name: Option<String>,
        account_org: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.write_busy {
            return;
        }
        self.write_busy = true;
        let url = buddy_core::convex_data::convex_url();
        let payload = BookmarkTarget::from_validated(
            &target,
            display_full_name.as_deref(),
            account_org.as_deref(),
        );
        let existing = self
            .bookmarks
            .as_ref()
            .and_then(|items| {
                github::backend::Bookmark::find_match(items, &target, &payload.owner, &payload.repo)
            })
            .map(|item| item.id.clone());
        let removed = existing.is_some();
        let rx = Runtime::global(cx).spawn(async move {
            let result = if let Some(id) = existing {
                github::backend::remove_bookmark(&url, &id)
                    .await
                    .map(|()| true)
            } else {
                github::backend::add_bookmark(&url, &payload)
                    .await
                    .map(|receipt| receipt.stats_updated)
            };
            let refreshed = github::backend::bookmarks(&url).await;
            (result, refreshed)
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                this.write_busy = false;
                this.status = Some(match result {
                    Ok((Ok(stats), refreshed)) => {
                        this.bookmarks = refreshed.ok();
                        if removed {
                            "Repository bookmark removed".into()
                        } else if stats {
                            "Repository bookmarked".into()
                        } else {
                            "Repository bookmarked; statistics could not be updated.".into()
                        }
                    }
                    Ok((Err(error), refreshed)) => {
                        this.bookmarks = refreshed.ok();
                        error.to_string()
                    }
                    Err(_) => {
                        "The bookmark result is unknown. Reload bookmarks before retrying.".into()
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(super) fn contributions(
        &self,
        days: &[github::ContributionDay],
        cx: &App,
    ) -> impl IntoElement + use<> {
        use gpui_kit::StatefulInteractiveElement as _;
        use gpui_kit::component::tooltip::Tooltip;
        let accent = cx.theme().primary;
        let empty = cx.theme().secondary;
        let maximum = days.iter().map(|day| day.count).max().unwrap_or(1).max(1) as f32;
        v_flex()
            .gap_2()
            .child("Contribution calendar · hover a day for its date and count")
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(days.chunks(7).enumerate().map(|(week, days)| {
                        v_flex().gap_1().children(days.iter().enumerate().map(
                            move |(day_index, day)| {
                                let label = format!("{}: {} contributions", day.date, day.count);
                                div()
                                    .id(format!("github-contribution-{week}-{day_index}"))
                                    .w(zpx(10.0))
                                    .h(zpx(10.0))
                                    .bg(if day.count == 0 {
                                        empty
                                    } else {
                                        accent.opacity(
                                            0.35 + 0.65 * (day.count as f32 / maximum).sqrt(),
                                        )
                                    })
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(label.clone()).build(window, cx)
                                    })
                            },
                        ))
                    })),
            )
    }
}
