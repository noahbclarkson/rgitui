//! Rendering shared by the Issues and Pull Requests panels: list rows, the
//! detail header, comment threads and the states around them.
//!
//! The two panels show the same kind of thing — a numbered GitHub item with a
//! state, an author, labels and a Markdown body — so they draw it the same way.

use gpui::prelude::*;
use gpui::{
    div, img, px, relative, rems, Animation, AnimationExt, AnyElement, App, ClickEvent, ElementId,
    SharedString, SharedUri, StyledImage, Window,
};
use rgitui_i18n::{t, Message};
use rgitui_theme::motion::LOADING_DELAY;
use rgitui_theme::{
    hex_to_hsla_strict, ActiveTheme, Color, MotionDuration, MotionEasing, StyledExt,
};
use rgitui_ui::{
    Badge, Button, ButtonSize, ButtonStyle, EmptyState, Icon, IconName, IconSize, Label, LabelSize,
    Spinner, SpinnerSize, Tooltip,
};

use crate::markdown_view::{
    render_markdown_with, MarkdownFlavor, MarkdownOptions, MarkdownSelection,
};
use crate::time::format_relative_time_abbreviated;

/// Height of one list row: a title line and a metadata line.
pub(crate) const ROW_HEIGHT_REMS: f32 = 3.25;

/// What state an issue or pull request is in, as far as its icon and chip go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ItemState {
    PullOpen,
    PullDraft,
    PullClosed,
    PullMerged,
    IssueOpen,
    IssueClosed,
}

impl ItemState {
    pub(crate) fn icon(self) -> IconName {
        match self {
            ItemState::PullOpen | ItemState::PullDraft | ItemState::PullClosed => {
                IconName::GitPullRequest
            }
            ItemState::PullMerged => IconName::GitMerge,
            ItemState::IssueOpen => IconName::DotOutline,
            ItemState::IssueClosed => IconName::CheckCircle,
        }
    }

    pub(crate) fn color(self) -> Color {
        match self {
            ItemState::PullOpen | ItemState::IssueOpen => Color::Success,
            ItemState::PullDraft => Color::Muted,
            ItemState::PullClosed => Color::Error,
            ItemState::PullMerged | ItemState::IssueClosed => Color::Accent,
        }
    }

    pub(crate) fn label(self) -> SharedString {
        match self {
            ItemState::PullOpen | ItemState::IssueOpen => t!("common.filter.open"),
            ItemState::PullDraft => t!("prs.draft"),
            ItemState::PullClosed | ItemState::IssueClosed => t!("common.filter.closed"),
            ItemState::PullMerged => t!("prs.state.merged"),
        }
    }
}

/// A GitHub label as it arrives: its name and its `rrggbb` colour.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GithubLabel {
    pub name: String,
    pub color: String,
}

/// Seconds since the epoch for an ISO-8601 timestamp from the GitHub API.
pub(crate) fn parse_github_timestamp(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.timestamp())
}

/// "Oct 15, 2026" in local time.
pub(crate) fn format_github_day(timestamp: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp, 0).map(|time| {
        time.with_timezone(&chrono::Local)
            .format("%b %-d, %Y")
            .to_string()
    })
}

/// "14:32" in local time, for when a rate limit lifts.
pub(crate) fn format_clock_time(timestamp: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp, 0).map(|time| {
        time.with_timezone(&chrono::Local)
            .format("%H:%M")
            .to_string()
    })
}

/// The web address of an issue or pull request.
pub(crate) fn github_item_url(owner: &str, repo: &str, kind: &str, number: u64) -> String {
    format!("https://github.com/{owner}/{repo}/{kind}/{number}")
}

/// One row of an issue or pull-request list.
pub(crate) struct ItemRow<'a> {
    pub id: ElementId,
    pub number: u64,
    pub title: &'a str,
    pub state: ItemState,
    pub author: &'a str,
    pub created: Option<i64>,
    pub labels: &'a [GithubLabel],
    /// The comment count, where the list reports one.
    pub comments: Option<u32>,
    pub selected: bool,
    /// The list has keyboard focus, so the selected row gets the focus ring.
    pub list_focused: bool,
}

impl ItemRow<'_> {
    pub(crate) fn render(
        self,
        cx: &App,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let colors = cx.colors();
        let state = self.state;
        let number: SharedString = format!("#{}", self.number).into();
        let title: SharedString = self.title.to_string().into();
        let author: SharedString = self.author.to_string().into();
        let when = self.created.map(format_relative_time_abbreviated);
        let selected = self.selected;
        let ring = selected && self.list_focused;
        let hover = colors.ghost_element_hover;
        let active = colors.ghost_element_active;

        let mut meta = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .overflow_hidden()
            .child(
                Label::new(number)
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(
                div().min_w_0().child(
                    Label::new(author)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                ),
            )
            .when_some(when, |el, when| {
                el.child(
                    Label::new(when)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .single_line(),
                )
            });
        for label in self.labels.iter().take(2) {
            meta = meta.child(label_chip(label, cx));
        }
        if self.labels.len() > 2 {
            meta = meta.child(
                Label::new(format!("+{}", self.labels.len() - 2))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        }

        div()
            .id(self.id)
            .h(rems(ROW_HEIGHT_REMS))
            .w_full()
            .px_2()
            .py_1()
            .flex()
            .flex_row()
            .items_start()
            .gap_2()
            .rounded_medium()
            .border_1()
            .border_color(if ring {
                colors.border_focused
            } else {
                colors.border_transparent
            })
            .when(selected, |el| el.bg(colors.ghost_element_selected))
            .when(!selected, |el| el.hover(move |style| style.bg(hover)))
            .active(move |style| style.bg(active))
            .cursor_pointer()
            .on_click(on_click)
            .child(
                div()
                    .flex_none()
                    .h(rems(1.3125))
                    .flex()
                    .items_center()
                    .child(
                        Icon::new(state.icon())
                            .size(IconSize::Small)
                            .color(state.color()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Label::new(title).size(LabelSize::Small).truncate()),
                            )
                            .when_some(self.comments.filter(|count| *count > 0), |el, count| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_0p5()
                                        .child(
                                            Icon::new(IconName::Menu)
                                                .size(IconSize::XSmall)
                                                .color(Color::Muted),
                                        )
                                        .child(
                                            Label::new(count.to_string())
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted),
                                        ),
                                )
                            }),
                    )
                    .child(meta),
            )
            .into_any_element()
    }
}

/// A GitHub label: a dot in the label's own colour and its name in the theme's
/// muted text. Label colours are picked for github.com's white page, so they
/// never colour the text — a yellow label stays readable on Latte, a navy one
/// on Mocha — and the name says what the colour means.
pub(crate) fn label_chip(label: &GithubLabel, cx: &App) -> AnyElement {
    let colors = cx.colors();
    let dot = hex_to_hsla_strict(&label.color).unwrap_or(colors.text_muted);
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .h(rems(1.125))
        .px_1p5()
        .rounded_small()
        .border_1()
        .border_color(colors.border_variant)
        .child(div().size(px(7.)).rounded_full().bg(dot))
        .child(
            Label::new(label.name.clone())
                .size(LabelSize::XSmall)
                .color(Color::Muted)
                .single_line(),
        )
        .into_any_element()
}

/// The head of an issue or pull request's detail view.
pub(crate) struct DetailHeader<'a> {
    pub title: &'a str,
    pub number: u64,
    pub state: ItemState,
    pub author: &'a str,
    pub author_avatar: Option<&'a str>,
    pub created: Option<i64>,
    /// `head → base`, for a pull request.
    pub branches: Option<(&'a str, &'a str)>,
    pub labels: &'a [GithubLabel],
}

impl DetailHeader<'_> {
    pub(crate) fn render(self, selection: &MarkdownSelection, cx: &App) -> AnyElement {
        let title_options = MarkdownOptions {
            selection: Some(selection.scope(0)),
            ..MarkdownOptions::default()
        };
        let number: SharedString = format!("#{}", self.number).into();
        let opened = self.created.and_then(|created| {
            let day = format_github_day(created)?;
            Some(t!(
                "github.opened",
                date = day,
                relative = crate::time::format_relative_time_full(created)
            ))
        });

        let mut header = div()
            .v_flex()
            .w_full()
            .gap_2()
            .child(
                div()
                    .text_size(rems(1.0))
                    .line_height(relative(1.35))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(crate::markdown_view::render_plain_text(
                        self.title,
                        &title_options,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_x_2()
                    .gap_y_1()
                    .child(
                        Badge::new(self.state.label())
                            .icon(self.state.icon())
                            .color(self.state.color()),
                    )
                    .child(
                        Label::new(number)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(avatar(self.author_avatar, self.author, rems(1.0), cx))
                            .child(
                                Label::new(self.author.to_string())
                                    .size(LabelSize::XSmall)
                                    .color(Color::Default),
                            ),
                    )
                    .when_some(opened, |el, opened| {
                        el.child(
                            Label::new(opened)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    }),
            );

        if let Some((head, base)) = self.branches {
            header = header.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        div().min_w_0().child(
                            Label::new(t!("github.head_into_base", head = head, base = base))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                    ),
            );
        }

        if !self.labels.is_empty() {
            header = header.child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_1()
                    .children(self.labels.iter().map(|label| label_chip(label, cx))),
            );
        }

        header.into_any_element()
    }
}

/// A 16px author picture, or the author's initial while it loads, when there
/// is none, or while fetching avatars is off.
pub(crate) fn avatar(url: Option<&str>, name: &str, size: gpui::Rems, cx: &App) -> AnyElement {
    let colors = cx.colors();
    let initial: SharedString = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_default()
        .into();
    let placeholder_bg = colors.element_background;
    let placeholder = move |initial: SharedString| {
        div()
            .size_full()
            .rounded_full()
            .bg(placeholder_bg)
            .flex()
            .items_center()
            .justify_center()
            .text_size(rems(0.5625))
            .child(initial)
            .into_any_element()
    };
    let content = match url.filter(|_| rgitui_ui::avatars_enabled(cx)) {
        Some(url) => {
            let loading = initial.clone();
            let failed = initial.clone();
            img(SharedUri::from(url.to_string()))
                .size_full()
                .rounded_full()
                .with_loading(move || placeholder(loading.clone()))
                .with_fallback(move || placeholder(failed.clone()))
                .into_any_element()
        }
        None => placeholder(initial),
    };
    div()
        .flex_none()
        .size(size)
        .text_color(colors.text_muted)
        .child(content)
        .into_any_element()
}

/// One comment in a thread: who, when, and the Markdown body.
pub(crate) struct CommentView<'a> {
    pub author: &'a str,
    pub author_avatar: Option<&'a str>,
    pub created: Option<i64>,
    pub body: &'a str,
}

/// Comments under a body, separated by hairlines rather than boxed in cards,
/// each selectable along with the body above them.
pub(crate) fn comment_thread(
    comments: &[CommentView<'_>],
    selection: &MarkdownSelection,
    github: Option<crate::markdown_view::GithubRepoRef>,
    cx: &App,
) -> AnyElement {
    let colors = cx.colors();
    let load_remote_images = crate::markdown_view::remote_images_enabled_in(cx);
    let mut thread = div().v_flex().w_full();
    for (ix, comment) in comments.iter().enumerate() {
        let when = comment.created.map(|created| {
            let relative = format_relative_time_abbreviated(created);
            match format_github_day(created) {
                Some(day) => t!("github.commented", date = day, relative = relative),
                None => relative,
            }
        });
        let options = MarkdownOptions {
            flavor: MarkdownFlavor::Comment,
            github: github.clone(),
            load_remote_images,
            // Scope 0 is the title and 1 the body; comments follow in order.
            selection: Some(selection.scope(2 + ix as u64)),
            ..MarkdownOptions::default()
        };
        thread = thread.child(
            div()
                .v_flex()
                .w_full()
                .gap_1p5()
                .py_3()
                .border_t_1()
                .border_color(colors.border_variant)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .child(avatar(comment.author_avatar, comment.author, rems(1.0), cx))
                        .child(
                            Label::new(comment.author.to_string())
                                .size(LabelSize::XSmall)
                                .color(Color::Default),
                        )
                        .when_some(when, |el, when| {
                            el.child(Label::new(when).size(LabelSize::XSmall).color(Color::Muted))
                        }),
                )
                .child(render_markdown_with(comment.body, &options, cx)),
        );
    }
    thread.into_any_element()
}

/// Why a list could not load, ready to show.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LoadError {
    pub message: Message,
    /// When GitHub's rate limit lifts, if that is what stopped the request.
    pub rate_limit_reset: Option<u64>,
}

impl LoadError {
    pub(crate) fn from_collection(error: &crate::github_api::GithubCollectionError) -> Self {
        Self {
            message: (*error.message).clone(),
            rate_limit_reset: (error.rate_limit.remaining == Some(0))
                .then_some(error.rate_limit.reset_epoch_seconds)
                .flatten(),
        }
    }

    /// The sentence to show: a plain account of the rate limit, with the local
    /// time it lifts, or GitHub's own message.
    pub(crate) fn description(&self, signed_in: bool) -> SharedString {
        match self
            .rate_limit_reset
            .and_then(|reset| format_clock_time(reset as i64))
        {
            Some(time) if signed_in => t!("github.rate_limited.signed_in", time = time),
            Some(time) => t!("github.rate_limited", time = time),
            None => self.message.translated(),
        }
    }
}

/// The state shown for a repository GitHub will not show without an account,
/// with the way to sign in.
pub(crate) fn sign_in_state(
    title: SharedString,
    button_id: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .child(
            EmptyState::new(title)
                .icon(IconName::Lock)
                .description(t!("common.github_auth.description"))
                .action(
                    Button::new(button_id, t!("common.github_auth.sign_in"))
                        .size(ButtonSize::Default)
                        .style(ButtonStyle::Primary)
                        .on_click(on_click),
                ),
        )
        .into_any_element()
}

/// A quiet error state: what failed, why, and a way to try again.
pub(crate) fn error_state(
    title: SharedString,
    description: SharedString,
    retry_id: &'static str,
    on_retry: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .child(
            EmptyState::new(title)
                .icon(IconName::AlertTriangle)
                .description(description)
                .action(
                    Button::new(retry_id, t!("common.retry"))
                        .icon(IconName::Refresh)
                        .size(ButtonSize::Default)
                        .style(ButtonStyle::Subtle)
                        .on_click(on_retry),
                ),
        )
        .into_any_element()
}

/// Placeholder rows shown while a list loads. They fade in only after
/// [`rgitui_theme::motion::LOADING_DELAY`], so a fetch answered from the cache
/// or a fast network never flashes them.
pub(crate) fn loading_rows(id: &'static str, cx: &App) -> AnyElement {
    let bone = cx.colors().ghost_element_hover;
    let rows = (0..6).map(move |ix| {
        let title_width = [0.72, 0.55, 0.8, 0.62, 0.48, 0.7][ix];
        div()
            .h(rems(ROW_HEIGHT_REMS))
            .w_full()
            .px_2()
            .py_1()
            .flex()
            .flex_row()
            .items_start()
            .gap_2()
            .child(
                div()
                    .h(rems(1.3125))
                    .flex()
                    .items_center()
                    .child(div().size(rems(0.875)).rounded_full().bg(bone)),
            )
            .child(
                div()
                    .flex_1()
                    .v_flex()
                    .gap_1p5()
                    .pt_1()
                    .child(
                        div()
                            .w(relative(title_width))
                            .h(rems(0.75))
                            .rounded_small()
                            .bg(bone),
                    )
                    .child(
                        div()
                            .w(relative(0.35))
                            .h(rems(0.625))
                            .rounded_small()
                            .bg(bone),
                    ),
            )
    });
    div()
        .id(id)
        .v_flex()
        .flex_1()
        .w_full()
        .p_1()
        .children(rows)
        .with_animation(
            id,
            Animation::new(LOADING_DELAY + MotionDuration::Standard.duration()),
            |el, delta| el.opacity(loading_opacity(delta)),
        )
        .into_any_element()
}

/// A GitHub avatar URL asking for a small image: a comment header shows it at
/// 16px, so there is no point decoding the 460px original.
pub(crate) fn small_avatar_url(url: &str) -> String {
    let separator = if url.contains('?') { '&' } else { '?' };
    format!("{url}{separator}s=48")
}

/// "Loading comments…" with a spinner, shown only once loading has taken
/// longer than [`LOADING_DELAY`].
pub(crate) fn comments_loading() -> AnyElement {
    div()
        .id("comments-loading")
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .py_2()
        .child(Spinner::new().size(SpinnerSize::Small))
        .child(
            Label::new(t!("common.comments.loading"))
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .with_animation(
            "comments-loading",
            Animation::new(LOADING_DELAY + MotionDuration::Standard.duration()),
            |el, delta| el.opacity(loading_opacity(delta)),
        )
        .into_any_element()
}

/// How visible the loading rows are `delta` of the way through their
/// animation: nothing for [`LOADING_DELAY`], then a standard fade in.
fn loading_opacity(delta: f32) -> f32 {
    let delay = LOADING_DELAY.as_secs_f32();
    let total = delay + MotionDuration::Standard.duration().as_secs_f32();
    let fade = ((delta * total - delay) / (total - delay)).clamp(0., 1.);
    MotionEasing::Enter.apply(fade)
}

/// Tooltip text for "open on GitHub", with the address.
pub(crate) fn open_on_github_tooltip(url: &str) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
    Tooltip::with_meta(t!("github.open_on_github"), url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_timestamps_parse() {
        assert_eq!(
            parse_github_timestamp("2026-10-15T09:34:31Z"),
            Some(1_792_056_871)
        );
        assert_eq!(parse_github_timestamp("not a date"), None);
        assert_eq!(parse_github_timestamp(""), None);
    }

    #[test]
    fn loading_rows_stay_hidden_for_the_loading_delay() {
        let delay = LOADING_DELAY.as_secs_f32();
        let total = delay + MotionDuration::Standard.duration().as_secs_f32();
        assert_eq!(loading_opacity(0.0), 0.0);
        assert_eq!(loading_opacity(delay / total * 0.99), 0.0);
        assert!(loading_opacity((delay / total + 1.0) / 2.0) > 0.0);
        assert_eq!(loading_opacity(1.0), 1.0);
    }

    #[test]
    fn avatars_are_requested_small() {
        assert_eq!(
            small_avatar_url("https://avatars.githubusercontent.com/u/1?v=4"),
            "https://avatars.githubusercontent.com/u/1?v=4&s=48"
        );
        assert_eq!(
            small_avatar_url("https://avatars.githubusercontent.com/u/1"),
            "https://avatars.githubusercontent.com/u/1?s=48"
        );
    }

    #[test]
    fn item_urls_point_at_github() {
        assert_eq!(
            github_item_url("noahbclarkson", "rgitui", "pull", 92),
            "https://github.com/noahbclarkson/rgitui/pull/92"
        );
    }
}
