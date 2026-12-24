#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Allocation-site heap profiling, enabled by `--features perf-dhat`. It has to
// be declared in the binary because a global allocator cannot come from a
// library. Runs built this way are around 100x slower, so their timings
// describe dhat rather than rgitui; the report says as much rather than
// leaving it to memory.
#[cfg(feature = "perf-dhat")]
#[global_allocator]
static ALLOC: rgitui_perf::heap_profile::Alloc = rgitui_perf::heap_profile::Alloc;

use gpui::*;
use rust_embed::RustEmbed;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

mod reqwest_client;

// ---------------------------------------------------------------------------
// AppRoot – transitions from splash screen to workspace
// ---------------------------------------------------------------------------

struct WorkspaceInit {
    repos_to_open: Vec<PathBuf>,
    startup_workspace: Option<rgitui_settings::StoredWorkspace>,
    has_cli_path: bool,
    was_clean_exit: bool,
}

struct AppRoot {
    splash: Option<Entity<rgitui_workspace::SplashScreen>>,
    workspace: Option<Entity<rgitui_workspace::Workspace>>,
    transitioning: bool,
    /// Whether the window grows from the splash to fill the screen when the
    /// workspace takes over: on a first run, and when it was maximised last
    /// time. A window restored to saved bounds opens at them instead.
    maximize_on_show: bool,
    needs_maximize: bool,
    /// Records the window's placement as it moves, once the workspace shows.
    bounds_subscription: Option<Subscription>,
    /// Records the placement once the window settles; replaced, and so
    /// cancelled, by each move.
    placement_save: Option<Task<()>>,
    focus: FocusHandle,
}

/// How the main window opens.
#[derive(Debug, Clone, Copy, PartialEq)]
enum MainWindowPlacement {
    /// At the bounds it had, which are still on a connected display.
    Restored(Bounds<Pixels>),
    /// As a small splash, maximised once the workspace shows, on this display
    /// if it is still connected.
    Maximized(Option<u64>),
}

/// Where the main window opens, from where it was last time and the displays
/// connected now (each an id and its bounds). Bounds whose top-left corner is
/// on no display, from a monitor since unplugged, fall back to maximising on
/// the main display.
fn main_window_placement(
    saved: Option<rgitui_settings::SavedMainWindow>,
    displays: &[(u64, Bounds<Pixels>)],
) -> MainWindowPlacement {
    let Some(saved) = saved else {
        return MainWindowPlacement::Maximized(None);
    };
    let connected = |id: u64| displays.iter().any(|(display, _)| *display == id);
    let display = saved.display_id.filter(|id| connected(*id));
    let bounds = Bounds {
        origin: point(px(saved.bounds.x), px(saved.bounds.y)),
        size: size(px(saved.bounds.width), px(saved.bounds.height)),
    };
    let on_screen = saved.bounds.width >= 320.0
        && saved.bounds.height >= 420.0
        && displays
            .iter()
            .any(|(_, display)| display.contains(&bounds.origin));
    if saved.maximized || !on_screen {
        MainWindowPlacement::Maximized(display)
    } else {
        MainWindowPlacement::Restored(bounds)
    }
}

/// How long the window has to stay put before its placement is recorded.
/// Moving or resizing reports bounds many times a second, and every change
/// to the settings redraws every window.
const PLACEMENT_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

/// Where the main window is and whether it is maximised.
fn main_window_snapshot(window: &Window, cx: &App) -> rgitui_settings::SavedMainWindow {
    let (bounds, maximized) = match window.window_bounds() {
        WindowBounds::Windowed(bounds) => (bounds, false),
        WindowBounds::Maximized(bounds) | WindowBounds::Fullscreen(bounds) => (bounds, true),
    };
    rgitui_settings::SavedMainWindow {
        bounds: rgitui_settings::SavedWindowBounds {
            x: bounds.origin.x.into(),
            y: bounds.origin.y.into(),
            width: bounds.size.width.into(),
            height: bounds.size.height.into(),
        },
        maximized,
        display_id: window.display(cx).map(|display| u64::from(display.id())),
    }
}

/// Keeps the window's placement in the settings, which write it out with
/// their next save and at the latest when the app quits.
fn store_main_window(placement: rgitui_settings::SavedMainWindow, cx: &mut App) {
    let Some(settings) = cx.try_global::<rgitui_settings::SettingsState>() else {
        return;
    };
    if settings.main_window() != Some(placement) {
        cx.global_mut::<rgitui_settings::SettingsState>()
            .set_main_window(placement);
    }
}

impl AppRoot {
    fn init_workspace(
        init: WorkspaceInit,
        cx: &mut Context<Self>,
    ) -> Entity<rgitui_workspace::Workspace> {
        let workspace = cx.new(|cx| {
            let mut ws = rgitui_workspace::Workspace::new(cx);
            ws.set_crash_recovery_available(
                !init.was_clean_exit && init.startup_workspace.is_some(),
            );

            if !init.has_cli_path {
                if let Some(snapshot) = init.startup_workspace {
                    if let Err(error) = ws.restore_workspace_snapshot(snapshot, cx) {
                        log::error!("Failed to restore saved workspace: {}", error);
                        ws.show_toast(error.to_string(), rgitui_workspace::ToastKind::Error, cx);
                    }
                } else {
                    for repo_path in init.repos_to_open {
                        if let Err(error) = ws.open_repo(repo_path, cx) {
                            log::error!("Failed to open repo: {}", error);
                            ws.show_toast(
                                error.to_string(),
                                rgitui_workspace::ToastKind::Error,
                                cx,
                            );
                        }
                    }
                    ws.refresh_all_tabs_prioritized(cx);
                }
            } else {
                for repo_path in init.repos_to_open {
                    if let Err(error) = ws.open_repo(repo_path, cx) {
                        log::error!("Failed to open repo: {}", error);
                        ws.show_toast(error.to_string(), rgitui_workspace::ToastKind::Error, cx);
                    }
                }
                ws.refresh_all_tabs_prioritized(cx);
            }
            ws
        });

        workspace.update(cx, |ws, cx| {
            ws.start_background_tasks(cx);
        });

        workspace
    }

    /// Creates the workspace once the splash's first frame is on screen.
    ///
    /// The window is shown while it is being created, and a DirectComposition
    /// window has no pixels of its own until its first present, so whatever
    /// runs before then is time spent looking at the desktop through an empty
    /// frame. Opening repositories is the slowest part of startup, so it waits
    /// until the splash has been presented.
    ///
    /// gpui runs `on_next_frame` callbacks at the start of a frame request,
    /// before that frame is drawn and presented. A callback registered now
    /// runs at the first request, ahead of the first present; the callback it
    /// registers runs at the second request, which comes only after the first
    /// frame was presented. Hence the nesting.
    fn open_workspace_after_first_frame(
        this: WeakEntity<Self>,
        init: WorkspaceInit,
        window: &Window,
    ) {
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |window, cx| {
                log_startup("first frame presented");
                this.update(cx, |root, cx| root.open_workspace(init, window, cx))
                    .ok();
            });
        });
    }

    fn open_workspace(&mut self, init: WorkspaceInit, window: &mut Window, cx: &mut Context<Self>) {
        let expects_repository = !init.repos_to_open.is_empty();
        let workspace = Self::init_workspace(init, cx);
        log_startup("workspace created");
        start_perf_harness(workspace.downgrade(), window, cx);
        self.workspace = Some(workspace);
        self.hand_over_when_ready(expects_repository, cx);
        cx.notify();
    }

    /// Plays the whole opening animation, then hands over to the workspace as
    /// soon as it has something to show; logs when the first repository is
    /// ready, even if that is after the hand-over.
    fn hand_over_when_ready(&self, expects_repository: bool, cx: &mut Context<Self>) {
        cx.spawn(
            async move |this: WeakEntity<AppRoot>, cx: &mut gpui::AsyncApp| {
                let created = Instant::now();
                let mut ready_logged = !expects_repository;
                loop {
                    cx.background_executor().timer(SPLASH_POLL).await;
                    let Ok((splash_elapsed, ready)) = this.read_with(cx, |root, cx| {
                        let splash_elapsed =
                            root.splash.as_ref().map(|splash| splash.read(cx).elapsed());
                        let ready = root
                            .workspace
                            .as_ref()
                            .is_none_or(|workspace| workspace.read(cx).has_visible_content(cx));
                        (splash_elapsed, ready)
                    }) else {
                        break;
                    };
                    if ready && !ready_logged {
                        log_startup("first repository ready");
                        ready_logged = true;
                    }
                    match splash_elapsed {
                        Some(elapsed) if should_hand_over(elapsed, ready) => {
                            this.update(cx, |root, cx| root.show_workspace(cx)).ok();
                        }
                        Some(_) => {}
                        None if ready_logged || created.elapsed() >= READY_LOG_LIMIT => break,
                        None => {}
                    }
                }
            },
        )
        .detach();
    }

    fn show_workspace(&mut self, cx: &mut Context<Self>) {
        // Before the workspace exists there is nothing to hand over to.
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        if self.transitioning {
            return;
        }
        self.transitioning = true;

        workspace.update(cx, |ws, cx| {
            ws.show_crash_recovery_toast(cx);
            ws.show_settings_problems(cx);
            // Startup keymap problems are reported here rather than during
            // `keymap::init`, which runs before any window exists.
            ws.show_keymap_problems(cx);
        });

        self.splash = None;
        self.needs_maximize = self.maximize_on_show;
        cx.notify();
    }

    fn skip_splash(&mut self, cx: &mut Context<Self>) {
        self.show_workspace(cx);
    }
}

impl Render for AppRoot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Each branch returns a different concrete type due to GPUI's builder pattern.
        // Type-erase with into_any_element() to avoid a massive enum that overflows
        // the stack frame.
        if let Some(splash) = &self.splash {
            if !self.focus.is_focused(window) {
                self.focus.focus(window, cx);
            }
            div()
                .id("app-root-splash")
                .size_full()
                .track_focus(&self.focus)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _event, _window, cx| {
                        this.skip_splash(cx);
                    }),
                )
                .on_key_down(cx.listener(|this, _event: &KeyDownEvent, _window, cx| {
                    this.skip_splash(cx);
                }))
                .child(splash.clone())
                .into_any_element()
        } else if let Some(workspace) = &self.workspace {
            if self.needs_maximize {
                self.needs_maximize = false;
                window.set_window_title("rgitui");
                window.zoom_window();
            }
            if self.bounds_subscription.is_none() {
                store_main_window(main_window_snapshot(window, cx), cx);
                self.bounds_subscription =
                    Some(cx.observe_window_bounds(window, |root, window, cx| {
                        let placement = main_window_snapshot(window, cx);
                        root.placement_save = Some(cx.spawn(
                            async move |_: WeakEntity<AppRoot>, cx: &mut gpui::AsyncApp| {
                                cx.background_executor().timer(PLACEMENT_SETTLE).await;
                                cx.update(|cx| store_main_window(placement, cx));
                            },
                        ));
                    }));
            }
            div()
                .id("app-root-workspace")
                .size_full()
                .child(workspace.clone())
                .into_any_element()
        } else {
            div().id("app-root-empty").size_full().into_any_element()
        }
    }
}

#[derive(RustEmbed)]
#[folder = "../../assets"]
#[include = "icons/**/*"]
#[include = "fonts/**/*"]
#[include = "locales/*.json"]
struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        Self::get(path)
            .map(|f| Some(f.data))
            .ok_or_else(|| anyhow::anyhow!("asset not found: {path}"))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(Self::iter()
            .filter_map(|p| {
                if p.starts_with(path) {
                    Some(SharedString::from(p.into_owned()))
                } else {
                    None
                }
            })
            .collect())
    }
}

fn load_embedded_fonts(cx: &App) {
    let asset_source = cx.asset_source();
    let font_paths = match asset_source.list("fonts") {
        Ok(paths) => paths,
        Err(e) => {
            log::error!("failed to list embedded fonts directory: {e}");
            return;
        }
    };

    if font_paths.is_empty() {
        log::warn!("no embedded fonts found — text may not render on some platforms");
        return;
    }

    log::info!("loading {} embedded font files", font_paths.len());
    let mut fonts = Vec::new();
    for font_path in &font_paths {
        if !font_path.ends_with(".ttf") {
            continue;
        }
        match asset_source.load(font_path) {
            Ok(Some(font_bytes)) => {
                log::debug!("loaded font: {font_path} ({} bytes)", font_bytes.len());
                fonts.push(font_bytes);
            }
            Ok(None) => {
                log::warn!("font path listed but load returned None: {font_path}");
            }
            Err(e) => {
                log::error!("failed to load font {}: {e}", font_path);
            }
        }
    }

    if fonts.is_empty() {
        log::error!("no embedded fonts could be loaded — text will not render");
        return;
    }

    if let Err(e) = cx.text_system().add_fonts(fonts) {
        log::error!("text_system.add_fonts failed: {e}");
    } else {
        log::info!("embedded fonts registered successfully");
    }
}

/// Shortest time the splash stays up: the whole opening animation.
///
/// Taken from the splash rather than chosen here, so the animation is never cut
/// off partway by a number that drifted away from it.
const SPLASH_MIN: std::time::Duration = rgitui_workspace::SplashScreen::ANIMATION;

/// Longest the splash will wait for a repository to become ready.
///
/// Only reached when loading outlasts the animation. Past this an empty
/// workspace that is visibly filling in beats a splash that has finished
/// animating and is now just a delay.
const SPLASH_MAX: std::time::Duration = std::time::Duration::from_millis(2500);

/// How often readiness is checked while the splash is up.
const SPLASH_POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// How long after the workspace is created a repository that has still not
/// loaded stops being watched for the startup log.
const READY_LOG_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether the splash, up for `splash_elapsed`, should give way to the
/// workspace: once the animation has played and the workspace has something
/// to show, or once waiting any longer would only be a delay.
fn should_hand_over(splash_elapsed: std::time::Duration, workspace_ready: bool) -> bool {
    splash_elapsed >= SPLASH_MAX || (splash_elapsed >= SPLASH_MIN && workspace_ready)
}

/// When `main` started; startup stages in the log are timed from here.
static PROCESS_START: OnceLock<Instant> = OnceLock::new();

/// Logs that startup reached `stage`, with the time since the process started.
fn log_startup(stage: &str) {
    let since_start = PROCESS_START
        .get()
        .map_or(std::time::Duration::ZERO, Instant::elapsed);
    log::info!("startup: {stage} at {} ms", since_start.as_millis());
}

/// Baselines the clock startup measurements are taken against.
#[cfg(feature = "perf")]
fn start_perf_clock() {
    rgitui_perf::process_start();
}

/// A build without the harness has no clock to start.
#[cfg(not(feature = "perf"))]
fn start_perf_clock() {}

/// Keeps an instrumented run's settings and caches out of the user's
/// directories, so a measured run neither inherits state from the last one nor
/// leaves its corpus in somebody's recent-repository list.
#[cfg(feature = "perf")]
fn isolate_perf_state() {
    let root = match rgitui_perf::prepare_state_root() {
        Ok(Some(root)) => root,
        Ok(None) => return,
        // Refusing to touch a directory the harness does not own is the point;
        // continuing would measure against the user's real state, which is the
        // thing this exists to prevent.
        Err(error) => {
            eprintln!("perf run: {error}");
            std::process::exit(78);
        }
    };
    if rgitui_settings::redirect_state_to(&root) {
        log::info!(
            "perf run: settings and caches redirected to {}",
            root.display()
        );
    } else {
        log::warn!("perf run: state was already resolved, so this run shares the user's");
    }
}

/// A build without the harness has nothing to redirect.
#[cfg(not(feature = "perf"))]
fn isolate_perf_state() {}

fn main() {
    // First statement in the process: everything timed from here, so a startup
    // measurement includes the platform and window setup a user is also waiting for.
    start_perf_clock();
    PROCESS_START.get_or_init(Instant::now);

    env_logger::init();
    log_startup("process start");

    // Bound for the whole of `main` because dhat writes `dhat-heap.json` when
    // this drops, and anything allocated after that point goes unrecorded.
    #[cfg(feature = "perf-dhat")]
    let _heap_profiler = rgitui_perf::heap_profile::HeapProfiler::start();

    // Before any subsystem resolves a path.
    isolate_perf_state();

    std::panic::set_hook(Box::new(|panic_info| {
        log::error!("panic: {}", panic_info);
    }));

    let http_client = Arc::new(reqwest_client::ReqwestClient::new());
    let app = Application::with_platform(gpui_platform::current_platform(false))
        .with_http_client(http_client)
        .with_assets(Assets);

    app.run(move |cx| {
        log::info!("starting rgitui");
        load_embedded_fonts(cx);

        // Initialize subsystems
        rgitui_theme::init(cx);
        rgitui_settings::init(cx);
        // Applies the default keybindings plus the user's keymap.json, and
        // watches that file so saving it reloads the keymap. Must come after
        // settings init, which creates the config directory.
        rgitui_workspace::keymap::init(cx);

        // Avatar pictures served from disk, and the address-to-avatar cache
        // read in the background.
        rgitui_workspace::init_avatars(cx);

        // Load translations. Runs after settings so the saved language applies
        // to the first frame, and after the asset source is installed so the
        // bundled locale files are readable.
        let saved_language = cx
            .try_global::<rgitui_settings::SettingsState>()
            .map(|s| s.settings().language.clone())
            .unwrap_or_else(|| rgitui_i18n::SYSTEM_LANGUAGE.to_string());
        rgitui_i18n::init(cx, &saved_language);

        // Quit and the menu bar. After the keymap and translations, which the
        // menu reads its keystrokes and labels from.
        rgitui_workspace::app::init(cx);

        // Show the configured theme and code font, and keep following the
        // settings as they change.
        rgitui_theme::follow_settings(cx);

        // Determine which repos to open
        let cli_path = std::env::args().nth(1).map(PathBuf::from);
        let has_cli_path = cli_path.is_some();

        // Check if last session ended cleanly (crash recovery)
        let was_clean_exit =
            cx.update_global::<rgitui_settings::SettingsState, _>(|settings, _| {
                settings.mark_startup()
            });

        let startup_workspace = cx
            .try_global::<rgitui_settings::SettingsState>()
            .and_then(|settings| settings.active_workspace().cloned());

        let repos_to_open: Vec<PathBuf> = if let Some(raw_path) = cli_path.clone() {
            // CLI arg given — open that specific repo
            let repo_path = std::fs::canonicalize(&raw_path).unwrap_or(raw_path.clone());
            let repo_path = match git2::Repository::discover(&repo_path) {
                Ok(repo) => repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf(),
                Err(_) => repo_path,
            };
            vec![repo_path]
        } else {
            // No CLI arg — try to restore the active saved workspace
            if let Some(workspace) = startup_workspace.as_ref() {
                workspace
                    .repos
                    .iter()
                    .filter(|path| path.exists())
                    .cloned()
                    .collect()
            } else {
                // Fall back to current directory if it's a git repo, otherwise show welcome
                let raw_path = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                let repo_path = std::fs::canonicalize(&raw_path).unwrap_or(raw_path);
                match git2::Repository::discover(&repo_path) {
                    Ok(repo) => {
                        let workdir = repo.workdir().unwrap_or_else(|| repo.path()).to_path_buf();
                        vec![workdir]
                    }
                    Err(_) => {
                        // Not a git repo — show empty welcome screen
                        Vec::new()
                    }
                }
            }
        };

        log::info!(
            "startup resolved {} repositories (clean_exit={})",
            repos_to_open.len(),
            was_clean_exit
        );

        // Where the window was last time, if that is still on a screen;
        // otherwise a small centred splash that is maximised when the
        // workspace takes over.
        let displays: Vec<(u64, Bounds<Pixels>)> = cx
            .displays()
            .iter()
            .map(|display| (u64::from(display.id()), display.bounds()))
            .collect();
        let placement = main_window_placement(
            cx.try_global::<rgitui_settings::SettingsState>()
                .and_then(|settings| settings.main_window()),
            &displays,
        );
        let (window_bounds, display_id, maximize_on_show) = match placement {
            MainWindowPlacement::Restored(bounds) => (bounds, None, false),
            MainWindowPlacement::Maximized(display) => {
                let display = display.map(DisplayId::from);
                let splash = Bounds::centered(
                    display,
                    Size {
                        width: px(320.0),
                        height: px(420.0),
                    },
                    cx,
                );
                (splash, display, true)
            }
        };
        let options = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("rgitui".into()),
                // Where the workspace title bar doubles as the caption, the
                // system one is hidden rather than stacked on top of it.
                appears_transparent: rgitui_workspace::CLIENT_CAPTION,
                ..Default::default()
            }),
            window_min_size: Some(Size {
                width: px(320.0),
                height: px(420.0),
            }),
            window_decorations: Some(gpui::WindowDecorations::Server),
            window_bounds: Some(WindowBounds::Windowed(window_bounds)),
            display_id,
            focus: true,
            show: true,
            app_id: Some("rgitui".to_string()),
            ..Default::default()
        };

        let init = WorkspaceInit {
            repos_to_open,
            startup_workspace,
            has_cli_path,
            was_clean_exit,
        };

        // The window opens with only the splash in it. Everything slow waits
        // for the splash to reach the screen.
        let opened = cx.open_window(options, move |window, cx| {
            // Auto appearance switches theme when the system does.
            rgitui_theme::follow_window_appearance(window, cx);
            let root = cx.new(|cx| AppRoot {
                splash: Some(cx.new(rgitui_workspace::SplashScreen::new)),
                workspace: None,
                transitioning: false,
                maximize_on_show,
                needs_maximize: false,
                bounds_subscription: None,
                placement_save: None,
                focus: cx.focus_handle(),
            });
            AppRoot::open_workspace_after_first_frame(root.downgrade(), init, window);
            root
        });
        cx.spawn(async move |cx| match opened.await {
            Ok(window) => {
                log_startup("window opened");
                cx.update(|cx| {
                    rgitui_workspace::app::quit_when_closed(window.window_id(), cx);
                });
            }
            Err(error) => {
                log::error!("failed to open window: {error:#}");
                eprintln!("rgitui could not open its window: {error:#}");
                std::process::exit(1);
            }
        })
        .detach();
    });
}

/// Starts the performance harness if `RGITUI_PERF` asked for one.
///
/// Installed as soon as the workspace exists, before the splash hands over, so
/// that startup itself — repo load, first refresh, first content — is inside
/// the measurement. That window is where a cold-start regression would hide.
fn start_perf_harness(
    workspace: WeakEntity<rgitui_workspace::Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    rgitui_workspace::perf::install(workspace, window, cx);
    if !rgitui_workspace::perf::is_active(cx) {
        return;
    }

    // A recorded session has no final step to finish on, so closing the window
    // is what ends it. Without this the run would produce no report at all,
    // which is the one outcome worse than a partial one.
    //
    // The observer is global, so it has to check which window closed: finishing
    // on any of them means dismissing the settings window writes the report and
    // ends the run while the workspace is still open, silently discarding the
    // rest of the session.
    let instrumented = window.window_handle().window_id();
    cx.on_window_closed(move |cx, closed_id| {
        if closed_id == instrumented {
            rgitui_workspace::perf::finish(cx);
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    // Named imports: a glob would bring in `gpui::test`, which shadows `#[test]`.
    use super::{
        main_window_placement, should_hand_over, MainWindowPlacement, SPLASH_MAX, SPLASH_MIN,
    };
    use gpui::{point, px, size, Bounds};
    use rgitui_settings::{SavedMainWindow, SavedWindowBounds};
    use std::time::Duration;

    fn saved(x: f32, maximized: bool, display_id: Option<u64>) -> SavedMainWindow {
        SavedMainWindow {
            bounds: SavedWindowBounds {
                x,
                y: 100.0,
                width: 1200.0,
                height: 800.0,
            },
            maximized,
            display_id,
        }
    }

    fn displays() -> Vec<(u64, Bounds<gpui::Pixels>)> {
        vec![
            (
                1,
                Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.))),
            ),
            (
                2,
                Bounds::new(point(px(1920.), px(0.)), size(px(2560.), px(1440.))),
            ),
        ]
    }

    #[test]
    fn a_first_run_opens_maximised() {
        assert_eq!(
            main_window_placement(None, &displays()),
            MainWindowPlacement::Maximized(None)
        );
    }

    #[test]
    fn a_window_reopens_where_it_was() {
        assert_eq!(
            main_window_placement(Some(saved(2000.0, false, Some(2))), &displays()),
            MainWindowPlacement::Restored(Bounds::new(
                point(px(2000.), px(100.)),
                size(px(1200.), px(800.))
            ))
        );
    }

    #[test]
    fn a_maximised_window_reopens_maximised_on_its_display() {
        assert_eq!(
            main_window_placement(Some(saved(2000.0, true, Some(2))), &displays()),
            MainWindowPlacement::Maximized(Some(2))
        );
    }

    /// The monitor it was on has been unplugged: not somewhere off-screen.
    #[test]
    fn a_window_on_a_missing_display_opens_maximised_on_the_main_one() {
        assert_eq!(
            main_window_placement(Some(saved(5000.0, false, Some(3))), &displays()),
            MainWindowPlacement::Maximized(None)
        );
    }

    #[test]
    fn splash_plays_its_whole_animation_even_when_ready() {
        assert!(!should_hand_over(Duration::ZERO, true));
        assert!(!should_hand_over(
            SPLASH_MIN - Duration::from_millis(1),
            true
        ));
        assert!(should_hand_over(SPLASH_MIN, true));
    }

    #[test]
    fn splash_waits_for_content_until_its_limit() {
        assert!(!should_hand_over(SPLASH_MIN, false));
        assert!(!should_hand_over(
            SPLASH_MAX - Duration::from_millis(1),
            false
        ));
        assert!(should_hand_over(SPLASH_MAX, false));
    }
}
