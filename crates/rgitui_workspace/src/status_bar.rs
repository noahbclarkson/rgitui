use std::path::{Path, MAIN_SEPARATOR};

use gpui::prelude::*;
use gpui::{div, px, App, ClickEvent, SharedString, Window};
use rgitui_i18n::{t, tp};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{Icon, IconName, IconSize, Label, LabelSize, Spinner, SpinnerSize, Tooltip};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Height of the status bar.
const STATUS_BAR_HEIGHT: f32 = 26.0;

/// `path` with the home directory written as `~`, the way a shell prompt shows
/// it. A path outside the home directory is returned unchanged.
///
/// The separator after `~` follows the path's own, so a Windows path that git
/// reports with forward slashes does not come back with a backslash in front.
fn abbreviate_home(path: &str, home: Option<&Path>) -> String {
    let Some(home) = home else {
        return path.to_owned();
    };
    match Path::new(path).strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => {
            let separator = if path.contains('/') {
                '/'
            } else {
                MAIN_SEPARATOR
            };
            format!("~{separator}{}", rest.display())
        }
        Err(_) => path.to_owned(),
    }
}

/// The bottom status bar.
#[derive(IntoElement)]
pub struct StatusBar {
    branch_name: SharedString,
    ahead: usize,
    behind: usize,
    staged_count: usize,
    unstaged_count: usize,
    stash_count: usize,
    operation_message: Option<String>,
    is_loading: bool,
    is_error: bool,
    head_detached: bool,
    repo_path: Option<SharedString>,
    on_path_click: Option<ClickHandler>,
}

impl Default for StatusBar {
    fn default() -> Self {
        Self::new()
    }
}

impl StatusBar {
    pub fn new() -> Self {
        Self {
            branch_name: "".into(),
            ahead: 0,
            behind: 0,
            staged_count: 0,
            unstaged_count: 0,
            stash_count: 0,
            operation_message: None,
            is_loading: false,
            is_error: false,
            head_detached: false,
            repo_path: None,
            on_path_click: None,
        }
    }

    pub fn branch(mut self, name: impl Into<SharedString>) -> Self {
        self.branch_name = name.into();
        self
    }

    pub fn ahead_behind(mut self, ahead: usize, behind: usize) -> Self {
        self.ahead = ahead;
        self.behind = behind;
        self
    }

    pub fn changes(mut self, staged: usize, unstaged: usize) -> Self {
        self.staged_count = staged;
        self.unstaged_count = unstaged;
        self
    }

    pub fn stash_count(mut self, count: usize) -> Self {
        self.stash_count = count;
        self
    }

    pub fn repo_path(mut self, path: impl Into<SharedString>) -> Self {
        self.repo_path = Some(path.into());
        self
    }

    /// Runs when the repository path is clicked; the workspace copies it.
    pub fn on_path_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_path_click = Some(Box::new(handler));
        self
    }

    pub fn operation_message(mut self, msg: impl Into<String>) -> Self {
        self.operation_message = Some(msg.into());
        self
    }

    pub fn loading(mut self, is_loading: bool) -> Self {
        self.is_loading = is_loading;
        self
    }

    pub fn error(mut self, is_error: bool) -> Self {
        self.is_error = is_error;
        self
    }

    pub fn head_detached(mut self, detached: bool) -> Self {
        self.head_detached = detached;
        self
    }

    fn separator(colors: &rgitui_theme::ThemeColors) -> gpui::Div {
        div()
            .flex_shrink_0()
            .w(px(1.))
            .h(px(12.))
            .bg(colors.border_variant)
    }

    /// An icon followed by a short value, the unit every status item is made of.
    fn item(icon: IconName, text: SharedString, color: Color) -> gpui::Div {
        div()
            .h_flex()
            .flex_shrink_0()
            .gap(px(4.))
            .child(Icon::new(icon).size(IconSize::XSmall).color(color))
            .child(Label::new(text).size(LabelSize::XSmall).color(color))
    }

    fn render_left_section(&self, colors: &rgitui_theme::ThemeColors) -> gpui::Div {
        let mut left = div().h_flex().flex_1().min_w_0().gap(px(10.));

        if !self.branch_name.is_empty() {
            let branch_color = if self.head_detached {
                Color::Warning
            } else {
                Color::Default
            };
            left = left.child(
                div()
                    .h_flex()
                    .flex_shrink_0()
                    .gap(px(4.))
                    .child(Icon::new(IconName::GitBranch).size(IconSize::XSmall).color(
                        if self.head_detached {
                            Color::Warning
                        } else {
                            Color::Muted
                        },
                    ))
                    .child(
                        Label::new(self.branch_name.clone())
                            .size(LabelSize::XSmall)
                            .color(branch_color),
                    )
                    .when(self.head_detached, |el| {
                        el.child(
                            Label::new(t!("status_bar.detached"))
                                .size(LabelSize::XSmall)
                                .color(Color::Warning),
                        )
                    }),
            );

            // Arrows and counts, without colour: being ahead or behind is a
            // state to read, not a warning. The toolbar's Pull and Push carry
            // the same numbers as a call to action.
            if self.ahead > 0 || self.behind > 0 {
                left = left.child(
                    div()
                        .id("status-ahead-behind")
                        .h_flex()
                        .flex_shrink_0()
                        .gap(px(6.))
                        .tooltip(Tooltip::text(t!(
                            "status_bar.ahead_behind.tooltip",
                            ahead = self.ahead,
                            behind = self.behind
                        )))
                        .when(self.ahead > 0, |el| {
                            el.child(Self::item(
                                IconName::ArrowUp,
                                self.ahead.to_string().into(),
                                Color::Muted,
                            ))
                        })
                        .when(self.behind > 0, |el| {
                            el.child(Self::item(
                                IconName::ArrowDown,
                                self.behind.to_string().into(),
                                Color::Muted,
                            ))
                        }),
                );
            }
        }

        if self.stash_count > 0 {
            left = left.child(
                div()
                    .id("status-stashes")
                    .flex_shrink_0()
                    .tooltip(Tooltip::text(tp!("status_bar.stashes", self.stash_count)))
                    .child(Self::item(
                        IconName::Stash,
                        self.stash_count.to_string().into(),
                        Color::Muted,
                    )),
            );
        }

        if let Some(ref msg) = self.operation_message {
            let (msg_color, indicator) = if self.is_loading {
                (
                    Color::Default,
                    // Space for the spinner is kept from the start and it
                    // shows after a moment, so a quick operation's message
                    // appears without a spinner blinking beside it.
                    Some(
                        Spinner::new()
                            .size(SpinnerSize::Small)
                            .delayed()
                            .into_any_element(),
                    ),
                )
            } else if self.is_error {
                (
                    Color::Error,
                    Some(
                        Icon::new(IconName::XCircle)
                            .size(IconSize::XSmall)
                            .color(Color::Error)
                            .into_any_element(),
                    ),
                )
            } else {
                (Color::Muted, None)
            };

            left = left.child(Self::separator(colors)).child(
                div()
                    .h_flex()
                    .min_w_0()
                    .gap(px(4.))
                    .children(indicator)
                    .child(
                        Label::new(SharedString::from(msg.replace('\n', " ")))
                            .size(LabelSize::XSmall)
                            .color(msg_color)
                            .truncate(),
                    ),
            );
        }

        left
    }

    fn render_right_section(
        &mut self,
        colors: &rgitui_theme::ThemeColors,
    ) -> gpui::Stateful<gpui::Div> {
        let mut right = div().id("status-right").h_flex().min_w_0().gap(px(10.));

        if self.staged_count > 0 {
            right = right.child(Self::item(
                IconName::Check,
                t!("status_bar.staged", count = self.staged_count),
                Color::Added,
            ));
        }

        if self.unstaged_count > 0 {
            right = right.child(Self::item(
                IconName::Edit,
                t!("status_bar.changed", count = self.unstaged_count),
                Color::Modified,
            ));
        }

        if self.staged_count == 0 && self.unstaged_count == 0 && !self.branch_name.is_empty() {
            right = right.child(Self::item(
                IconName::Check,
                t!("status_bar.clean"),
                Color::Muted,
            ));
        }

        if let Some(path) = self.repo_path.take() {
            let shown: SharedString = abbreviate_home(&path, dirs::home_dir().as_deref()).into();
            let hover_bg = colors.ghost_element_hover;
            let active_bg = colors.ghost_element_active;
            let mut path_item = div()
                .id("status-repo-path")
                .h_flex()
                .min_w_0()
                .max_w(px(420.))
                .h(px(20.))
                .px(px(4.))
                .gap(px(4.))
                .rounded(px(3.))
                .tooltip(Tooltip::with_meta(path, t!("status_bar.path.copy_hint")))
                .child(
                    Icon::new(IconName::Folder)
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                // Cut from the front: the end of a repository path names it.
                .child(
                    div().min_w_0().child(
                        Label::new(shown)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate_start(),
                    ),
                );
            if let Some(handler) = self.on_path_click.take() {
                path_item = path_item
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .active(move |s| s.bg(active_bg))
                    .on_click(handler);
            }
            right = right.child(Self::separator(colors)).child(path_item);
        }

        right
    }
}

impl RenderOnce for StatusBar {
    fn render(mut self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.colors();

        let left = self.render_left_section(colors);
        let right = self.render_right_section(colors);

        div()
            .h_flex()
            .flex_shrink_0()
            .w_full()
            .h(px(STATUS_BAR_HEIGHT))
            .bg(colors.status_bar_background)
            .border_t_1()
            .border_color(colors.border_variant)
            .px(px(10.))
            .gap(px(16.))
            .child(left)
            .child(right)
    }
}

#[cfg(test)]
mod tests {
    use super::abbreviate_home;
    use std::path::PathBuf;

    fn home() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\Users\dev")
        } else {
            PathBuf::from("/home/dev")
        }
    }

    #[test]
    fn a_path_under_home_starts_with_a_tilde() {
        let path = if cfg!(windows) {
            "C:/Users/dev/src/rgitui"
        } else {
            "/home/dev/src/rgitui"
        };
        assert_eq!(abbreviate_home(path, Some(&home())), "~/src/rgitui");
    }

    #[test]
    fn home_itself_is_just_a_tilde() {
        let path = home().display().to_string();
        assert_eq!(abbreviate_home(&path, Some(&home())), "~");
    }

    #[test]
    fn a_path_outside_home_is_unchanged() {
        let path = if cfg!(windows) {
            "D:/work/rgitui"
        } else {
            "/srv/work/rgitui"
        };
        assert_eq!(abbreviate_home(path, Some(&home())), path);
    }

    #[test]
    fn a_sibling_that_shares_the_prefix_is_not_home() {
        let path = if cfg!(windows) {
            "C:/Users/developer/rgitui"
        } else {
            "/home/developer/rgitui"
        };
        assert_eq!(abbreviate_home(path, Some(&home())), path);
    }

    #[test]
    fn no_home_directory_leaves_the_path_alone() {
        assert_eq!(abbreviate_home("/home/dev/x", None), "/home/dev/x");
    }
}
