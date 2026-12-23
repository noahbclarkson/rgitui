use gpui::prelude::*;
use gpui::SharedString;
use gpui::{div, px, ClickEvent, Context, EventEmitter, Render, Window};
use rgitui_git::PushTarget;
use rgitui_i18n::t;
use rgitui_settings::SettingsState;
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, Icon, IconButton, IconName, IconSize, Label, LabelSize, Spinner,
    SpinnerSize, Tooltip, VerticalDivider,
};

use crate::keymap;
use crate::CommandId;

type TooltipFactory = Box<dyn Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView>;

struct ToolbarButtonState {
    disabled: bool,
    loading: bool,
    tooltip_text: SharedString,
    /// The command the button runs, if it is one a keystroke can reach. The
    /// tooltip shows that command's current binding rather than a literal.
    command: Option<CommandId>,
}

/// Events emitted by the toolbar.
#[derive(Debug, Clone)]
pub enum ToolbarEvent {
    Fetch,
    Pull,
    Push,
    Branch,
    StashSave,
    StashPop,
    CreatePr,
    /// Show the current branch's open pull request, by number.
    ViewPr(u64),
    Refresh,
    Settings,
    Search,
    OpenFileExplorer,
    OpenTerminal,
    OpenEditor,
}

/// The push button's label and tooltip. A push that creates the branch on the
/// remote, or gives it an upstream, is called publishing.
fn push_button_text(target: Option<&(String, PushTarget)>) -> (SharedString, SharedString) {
    match target {
        Some((branch, target)) if target.set_upstream => (
            t!("toolbar.publish"),
            t!(
                "toolbar.publish.tooltip",
                branch = branch,
                remote = &target.remote
            ),
        ),
        Some((_, target)) => (
            t!("toolbar.push"),
            t!(
                "toolbar.push.tooltip",
                upstream = format!("{}/{}", target.remote, target.branch)
            ),
        ),
        None => (t!("toolbar.push"), t!("common.push_remote.tooltip")),
    }
}

/// Which buttons have room for their labels beside their icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToolbarLabels {
    /// Fetch, Pull and Push.
    network: bool,
    /// Branch, Stash, Pop and the pull request.
    actions: bool,
}

impl ToolbarLabels {
    /// For a toolbar `width` rems wide. The labels drop out before the buttons
    /// at the end, Settings among them, are pushed out of the window; the
    /// tooltips still say what each button does.
    fn for_width(width: f32) -> Self {
        Self {
            network: width >= 38.,
            actions: width >= 54.,
        }
    }
}

/// The main toolbar with quick action buttons.
pub struct Toolbar {
    /// There is a remote to fetch from, pull from and push to.
    has_remote: bool,
    /// HEAD has a commit to branch from.
    has_commits: bool,
    has_stashes: bool,
    has_changes: bool,
    is_fetching: bool,
    is_pulling: bool,
    is_pushing: bool,
    has_github_token: bool,
    ahead: usize,
    behind: usize,
    /// The branch checked out and where a push sends it, when known.
    push_target: Option<(String, PushTarget)>,
    /// The number of the current branch's open pull request, when the
    /// pull requests GitHub last sent include one.
    open_pr: Option<u64>,
}

impl EventEmitter<ToolbarEvent> for Toolbar {}

impl Default for Toolbar {
    fn default() -> Self {
        Self::new()
    }
}

impl Toolbar {
    pub fn new() -> Self {
        Self {
            has_remote: true,
            has_commits: true,
            has_stashes: false,
            has_changes: false,
            is_fetching: false,
            is_pulling: false,
            is_pushing: false,
            has_github_token: false,
            ahead: 0,
            behind: 0,
            push_target: None,
            open_pr: None,
        }
    }

    /// The current branch's open pull request, which turns Create PR into
    /// View PR.
    pub fn set_open_pr(&mut self, open_pr: Option<u64>, cx: &mut Context<Self>) {
        if self.open_pr != open_pr {
            self.open_pr = open_pr;
            cx.notify();
        }
    }

    pub fn set_state(
        &mut self,
        has_remote: bool,
        has_commits: bool,
        has_stashes: bool,
        has_changes: bool,
        has_github_token: bool,
        cx: &mut Context<Self>,
    ) {
        if self.has_remote == has_remote
            && self.has_commits == has_commits
            && self.has_stashes == has_stashes
            && self.has_changes == has_changes
            && self.has_github_token == has_github_token
        {
            return;
        }
        self.has_remote = has_remote;
        self.has_commits = has_commits;
        self.has_stashes = has_stashes;
        self.has_changes = has_changes;
        self.has_github_token = has_github_token;
        cx.notify();
    }

    pub fn set_ahead_behind(&mut self, ahead: usize, behind: usize, cx: &mut Context<Self>) {
        if self.ahead == ahead && self.behind == behind {
            return;
        }
        self.ahead = ahead;
        self.behind = behind;
        cx.notify();
    }

    /// The branch checked out and where a push sends it, which the push button
    /// says.
    pub fn set_push_target(
        &mut self,
        push_target: Option<(String, PushTarget)>,
        cx: &mut Context<Self>,
    ) {
        if self.push_target != push_target {
            self.push_target = push_target;
            cx.notify();
        }
    }

    pub fn set_fetching(&mut self, fetching: bool, cx: &mut Context<Self>) {
        if self.is_fetching == fetching {
            return;
        }
        self.is_fetching = fetching;
        cx.notify();
    }

    pub fn set_pulling(&mut self, pulling: bool, cx: &mut Context<Self>) {
        if self.is_pulling == pulling {
            return;
        }
        self.is_pulling = pulling;
        cx.notify();
    }

    pub fn set_pushing(&mut self, pushing: bool, cx: &mut Context<Self>) {
        if self.is_pushing == pushing {
            return;
        }
        self.is_pushing = pushing;
        cx.notify();
    }

    fn build_tooltip(tooltip_text: SharedString, command: Option<CommandId>) -> TooltipFactory {
        match command {
            Some(command) => Box::new(keymap::command_tooltip(tooltip_text, command)),
            None => Box::new(Tooltip::text(tooltip_text)),
        }
    }

    /// A fetch, pull or push button.
    ///
    /// Hand-rolled rather than a [`Button`] because it carries the ahead/behind
    /// count beside its label and swaps its icon for a spinner while its
    /// operation runs, neither of which `Button` can express. It is sized and
    /// spaced like a default `Button` so the toolbar reads as one row.
    ///
    /// While the operation runs, or while the button is disabled, it has no
    /// click handler: a second press during a fetch used to queue a second
    /// fetch behind the first.
    fn network_button(
        id: &'static str,
        icon: IconName,
        label: Option<SharedString>,
        count: Option<usize>,
        state: ToolbarButtonState,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let disabled = state.disabled;
        let loading = state.loading;
        let colors = cx.colors();
        let hover_bg = colors.ghost_element_hover;
        let active_bg = colors.ghost_element_active;
        let focus_color = colors.border_focused;

        let text_color = if disabled && !loading {
            Color::Disabled
        } else {
            Color::Default
        };

        let tooltip_fn = Self::build_tooltip(state.tooltip_text, state.command);

        div()
            .id(id)
            .h_flex()
            .h(ButtonSize::Default.height())
            .px(px(8.))
            .gap_1()
            .rounded_medium()
            // Transparent until keyboard focus recolours it, as on `Button`,
            // so the ring costs no layout.
            .border_1()
            .border_color(gpui::transparent_black())
            .map(|el| {
                if loading {
                    // The button's own icon stays for the first moments, so
                    // a fetch that is over at once never flashes a spinner.
                    el.child(
                        Spinner::new()
                            .size(SpinnerSize::Small)
                            .delayed_from(icon, text_color),
                    )
                } else {
                    el.child(Icon::new(icon).size(IconSize::Small).color(text_color))
                }
            })
            .when_some(label, |el, label| {
                el.child(Label::new(label).size(LabelSize::Small).color(text_color))
            })
            // The count stays while the operation runs: taking it away would
            // shift every button to its right.
            .when_some(count, |el, count| {
                el.child(
                    Label::new(SharedString::from(count.to_string()))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .map(|el| {
                if loading {
                    el
                } else if disabled {
                    // The disabled text colour is the whole signal; fading
                    // the button as well left it barely readable.
                    el.cursor_not_allowed()
                } else {
                    el.cursor_pointer()
                        .tab_index(0)
                        .focus_visible(move |s| s.border_color(focus_color))
                        .hover(move |s| s.bg(hover_bg))
                        .active(move |s| s.bg(active_bg))
                        .on_click(on_click)
                }
            })
            .tooltip(move |window, cx| tooltip_fn(window, cx))
    }

    /// A button that is its icon alone where there is no room for its label.
    fn action_button(
        id: &'static str,
        icon: IconName,
        label: Option<SharedString>,
        disabled: bool,
        tooltip: impl Fn(&mut Window, &mut gpui::App) -> gpui::AnyView + 'static,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> gpui::AnyElement {
        match label {
            Some(label) => Button::new(id, label)
                .icon(icon)
                .disabled(disabled)
                .tooltip_fn(tooltip)
                .on_click(on_click)
                .into_any_element(),
            None => IconButton::new(id, icon)
                .disabled(disabled)
                .tooltip_fn(tooltip)
                .on_click(on_click)
                .into_any_element(),
        }
    }

    fn render_left_group(&mut self, labels: ToolbarLabels, cx: &mut Context<Self>) -> gpui::Div {
        // The labels stay put while an operation runs, so nothing to their
        // right shifts; the spinner and the tooltip say it is running.
        let has_remote = self.has_remote;
        let in_progress = |running: bool, idle: SharedString, busy: SharedString| {
            if running {
                busy
            } else if !has_remote {
                t!("toolbar.no_remote.tooltip")
            } else {
                idle
            }
        };

        let fetch = Self::network_button(
            "tb-fetch",
            IconName::Fetch,
            labels.network.then(|| t!("toolbar.fetch")),
            None,
            ToolbarButtonState {
                disabled: !has_remote,
                loading: self.is_fetching,
                tooltip_text: in_progress(
                    self.is_fetching,
                    t!("common.fetch_remote.tooltip"),
                    t!("toolbar.fetching"),
                ),
                command: Some(CommandId::Fetch),
            },
            cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ToolbarEvent::Fetch)),
            cx,
        );
        let pull = Self::network_button(
            "tb-pull",
            IconName::ArrowDown,
            labels.network.then(|| t!("toolbar.pull")),
            (self.behind > 0).then_some(self.behind),
            ToolbarButtonState {
                disabled: !has_remote,
                loading: self.is_pulling,
                tooltip_text: in_progress(
                    self.is_pulling,
                    t!("common.pull_remote.tooltip"),
                    t!("toolbar.pulling"),
                ),
                command: Some(CommandId::Pull),
            },
            cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ToolbarEvent::Pull)),
            cx,
        );
        let (push_label, push_tooltip) = push_button_text(self.push_target.as_ref());
        let push = Self::network_button(
            "tb-push",
            IconName::ArrowUp,
            labels.network.then_some(push_label),
            (self.ahead > 0).then_some(self.ahead),
            ToolbarButtonState {
                disabled: !has_remote,
                loading: self.is_pushing,
                tooltip_text: in_progress(self.is_pushing, push_tooltip, t!("toolbar.pushing")),
                command: Some(CommandId::Push),
            },
            cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ToolbarEvent::Push)),
            cx,
        );

        div()
            .h_flex()
            .min_w_0()
            .overflow_hidden()
            .gap(px(2.))
            // Network operations group
            .child(
                div()
                    .h_flex()
                    .gap(px(2.))
                    .child(fetch)
                    .child(pull)
                    .child(push),
            )
            .child(VerticalDivider::new())
            // Branch operations group
            .child(Self::action_button(
                "tb-branch",
                IconName::GitBranch,
                labels.actions.then(|| t!("toolbar.branch")),
                !self.has_commits,
                keymap::command_tooltip(
                    if self.has_commits {
                        t!("toolbar.branch.tooltip")
                    } else {
                        t!("toolbar.branch.no_commits.tooltip")
                    },
                    CommandId::CreateBranch,
                ),
                cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ToolbarEvent::Branch)),
            ))
            .child(VerticalDivider::new())
            // Stash operations group
            .child(
                div()
                    .h_flex()
                    .gap(px(2.))
                    .child(Self::action_button(
                        "tb-stash",
                        IconName::Stash,
                        labels.actions.then(|| t!("toolbar.stash")),
                        !self.has_changes,
                        keymap::command_tooltip(
                            if self.has_changes {
                                t!("toolbar.stash.tooltip")
                            } else {
                                t!("toolbar.stash.nothing.tooltip")
                            },
                            CommandId::StashSave,
                        ),
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ToolbarEvent::StashSave)),
                    ))
                    .child(Self::action_button(
                        "tb-pop",
                        IconName::Undo,
                        labels.actions.then(|| t!("toolbar.pop")),
                        !self.has_stashes,
                        keymap::command_tooltip(
                            if self.has_stashes {
                                t!("toolbar.pop.tooltip")
                            } else {
                                t!("toolbar.pop.nothing.tooltip")
                            },
                            CommandId::StashPop,
                        ),
                        cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ToolbarEvent::StashPop)),
                    )),
            )
            .child(VerticalDivider::new())
            // Pull request group: the branch's open pull request, or a new one
            .child(match self.open_pr {
                Some(number) => Self::action_button(
                    "tb-pr",
                    IconName::GitPullRequest,
                    labels
                        .actions
                        .then(|| t!("toolbar.view_pr", number = number)),
                    false,
                    Tooltip::text(t!("toolbar.view_pr.tooltip", number = number)),
                    cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(ToolbarEvent::ViewPr(number))
                    }),
                ),
                None => Self::action_button(
                    "tb-pr",
                    IconName::GitPullRequest,
                    labels.actions.then(|| t!("toolbar.create_pr")),
                    !self.has_github_token,
                    keymap::command_tooltip(
                        if self.has_github_token {
                            t!("toolbar.create_pr.tooltip")
                        } else {
                            t!("toolbar.create_pr.signed_out.tooltip")
                        },
                        CommandId::CreatePr,
                    ),
                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ToolbarEvent::CreatePr)),
                ),
            })
    }

    fn render_right_group(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .h_flex()
            .flex_shrink_0()
            .gap(px(2.))
            // External tools group
            .child(
                div()
                    .h_flex()
                    .gap(px(2.))
                    .child(
                        IconButton::new("tb-explorer", IconName::Folder)
                            .color(Color::Muted)
                            .tooltip(t!("toolbar.explorer.tooltip"))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(ToolbarEvent::OpenFileExplorer)
                            })),
                    )
                    .child(
                        IconButton::new("tb-terminal", IconName::Terminal)
                            .color(Color::Muted)
                            .tooltip(t!("toolbar.terminal.tooltip"))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(ToolbarEvent::OpenTerminal)
                            })),
                    )
                    .child(
                        IconButton::new("tb-editor", IconName::ExternalLink)
                            .color(Color::Muted)
                            .tooltip(t!("toolbar.editor.tooltip"))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(ToolbarEvent::OpenEditor)
                            })),
                    ),
            )
            .child(VerticalDivider::new())
            // Utility actions group
            .child(
                div()
                    .h_flex()
                    .gap(px(2.))
                    .child(
                        IconButton::new("tb-search", IconName::Search)
                            .color(Color::Muted)
                            .tooltip_fn(keymap::command_tooltip(
                                t!("toolbar.search_commits.tooltip"),
                                CommandId::Search,
                            ))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(ToolbarEvent::Search)
                            })),
                    )
                    .child(
                        IconButton::new("tb-refresh", IconName::Refresh)
                            .color(Color::Muted)
                            .tooltip_fn(keymap::command_tooltip(
                                t!("toolbar.refresh.tooltip"),
                                CommandId::Refresh,
                            ))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(ToolbarEvent::Refresh)
                            })),
                    )
                    .child(
                        IconButton::new("tb-settings", IconName::Settings)
                            .color(Color::Muted)
                            .tooltip_fn(keymap::command_tooltip(
                                t!("toolbar.settings.tooltip"),
                                CommandId::Settings,
                            ))
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(ToolbarEvent::Settings)
                            })),
                    ),
            )
    }
}

impl Render for Toolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compactness = cx.global::<SettingsState>().settings().compactness;
        let toolbar_h = compactness.spacing(36.0);
        let toolbar_bg = cx.colors().toolbar_background;
        let border_color = cx.colors().border_variant;

        // The toolbar runs the whole width of the window.
        let labels = ToolbarLabels::for_width(window.viewport_size().width / window.rem_size());
        let left = self.render_left_group(labels, cx);
        let right = self.render_right_group(cx);

        div()
            .h_flex()
            .w_full()
            .h(rgitui_theme::rems_from_px(toolbar_h))
            .px(px(8.))
            .justify_between()
            .bg(toolbar_bg)
            .border_b_1()
            .border_color(border_color)
            .child(left)
            .child(right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_give_way_as_the_window_narrows_or_its_text_grows() {
        let shown = |window: f32, font_size: f32| {
            let labels = ToolbarLabels::for_width(window / (font_size * 16. / 14.));
            (labels.network, labels.actions)
        };
        assert_eq!(shown(1200., 14.), (true, true));
        assert_eq!(shown(800., 14.), (true, false));
        assert_eq!(shown(800., 18.), (true, false));
        assert_eq!(shown(500., 14.), (false, false));
        assert_eq!(shown(1200., 24.), (true, false));
    }

    #[test]
    fn the_push_button_says_where_the_push_goes() {
        let text = |set_upstream| {
            let (label, tooltip) = push_button_text(Some(&(
                "topic".to_string(),
                PushTarget {
                    remote: "fork".into(),
                    branch: "topic".into(),
                    set_upstream,
                },
            )));
            (label.to_string(), tooltip.to_string())
        };
        assert_eq!(text(false), ("Push".into(), "Push to fork/topic".into()));
        assert_eq!(
            text(true),
            ("Publish".into(), "Push topic and track it on fork".into())
        );
        assert_eq!(push_button_text(None).0.as_ref(), "Push");
    }

    #[test]
    fn test_toolbar_event_debug() {
        let event = ToolbarEvent::Fetch;
        assert_eq!(format!("{:?}", event), "Fetch");

        let event = ToolbarEvent::Pull;
        assert_eq!(format!("{:?}", event), "Pull");

        let event = ToolbarEvent::Push;
        assert_eq!(format!("{:?}", event), "Push");

        let event = ToolbarEvent::Branch;
        assert_eq!(format!("{:?}", event), "Branch");

        let event = ToolbarEvent::StashSave;
        assert_eq!(format!("{:?}", event), "StashSave");

        let event = ToolbarEvent::StashPop;
        assert_eq!(format!("{:?}", event), "StashPop");

        let event = ToolbarEvent::CreatePr;
        assert_eq!(format!("{:?}", event), "CreatePr");

        let event = ToolbarEvent::Refresh;
        assert_eq!(format!("{:?}", event), "Refresh");

        let event = ToolbarEvent::Settings;
        assert_eq!(format!("{:?}", event), "Settings");

        let event = ToolbarEvent::Search;
        assert_eq!(format!("{:?}", event), "Search");

        let event = ToolbarEvent::OpenFileExplorer;
        assert_eq!(format!("{:?}", event), "OpenFileExplorer");

        let event = ToolbarEvent::OpenTerminal;
        assert_eq!(format!("{:?}", event), "OpenTerminal");

        let event = ToolbarEvent::OpenEditor;
        assert_eq!(format!("{:?}", event), "OpenEditor");
    }

    #[test]
    fn test_toolbar_event_match() {
        let event = ToolbarEvent::Push;
        if let ToolbarEvent::Push = event {
            // expected
        } else {
            panic!("Expected Push");
        }
    }
}
