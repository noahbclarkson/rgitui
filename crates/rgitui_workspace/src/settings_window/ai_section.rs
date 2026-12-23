//! The AI settings page.
//!
//! Three sections replacing six flat cards, plus a status strip in the header
//! block that never scrolls away:
//!
//! 1. **Connection** — one expandable row per provider, each owning its own
//!    key field, its own connection status, and its own model pin. A single
//!    shared key field is what made "connected" an assertion the app could not
//!    back up.
//! 2. **Model** — folded into the expanded provider row, so it is always shown
//!    against the credentials it will actually be used with.
//! 3. **Behaviour** — commit style and the message options with a live
//!    example, and the two toggles that cost money, each stating what it
//!    costs.

use gpui::prelude::*;
use gpui::{
    div, px, App, ClickEvent, Context, ElementId, Entity, FontWeight, SharedString, Window,
};
use rgitui_ai::catalog::{
    self, classify_pinned, filter_models, CatalogSource, ModelFilter, ModelInfo, PinnedModelStatus,
    ToolSupport,
};
use rgitui_ai::{example_message, failure_of, CommitStyle, FailureKind, LOCAL_PRESETS};
use rgitui_i18n::{key, t, tp};
use rgitui_settings::{
    AiEndpoint, AiMessageOptions, AiProvider, AiSettings, CommitBody, CommitEmoji, CommitScope,
    SettingsState,
};
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{
    Button, ButtonSize, ButtonStyle, CheckState, Checkbox, ConnectionState, Disclosure, Icon,
    IconButton, IconName, IconSize, Label, LabelSize, PickerChip, PickerRow, StatusPill, TextInput,
    TextInputEvent,
};

use super::view::{
    credential_store_name, masked_tail, relative_age, MaskedField, SettingsSection, SettingsView,
    SETTINGS_TAB_INDEX_BASE,
};

/// How long a connection test may take before it is treated as a failure.
const CONNECTION_TEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long to wait after the last keystroke before writing a secret.
const SECRET_SAVE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(400);

/// How long a verified key stays "Connected" before opening the page checks
/// it again.
const VERIFICATION_TTL_SECS: i64 = 24 * 60 * 60;

/// The output limits offered on the page.
const OUTPUT_TOKEN_CHOICES: [u32; 5] = [1_024, 2_048, 4_096, 8_192, 16_384];

/// What the page shows for a provider, from what it knows. Pure.
///
/// A stored key is only "key saved" until a test or a request proves it; a
/// verification older than a day, or made against another endpoint, proves
/// nothing about today.
fn derived_connection_state(
    configured: bool,
    verified_at: Option<i64>,
    now: i64,
) -> ConnectionState {
    match (configured, verified_at) {
        (false, _) => ConnectionState::Unconfigured,
        (true, Some(at)) if now.saturating_sub(at) < VERIFICATION_TTL_SECS => {
            ConnectionState::Connected
        }
        (true, _) => ConnectionState::KeySaved,
    }
}

/// Whether opening the page should check `provider` in the background. Pure.
fn needs_background_check(configured: bool, verified_at: Option<i64>, now: i64) -> bool {
    configured && verified_at.is_none_or(|at| now.saturating_sub(at) >= VERIFICATION_TTL_SECS)
}

impl SettingsView {
    // ── Behaviour ────────────────────────────────────────────────────

    /// Show the AI page. Everything that reports an AI misconfiguration routes
    /// here so the complaint and its fix are one click apart.
    pub fn show_ai_section(&mut self, cx: &mut Context<Self>) {
        self.active_section = SettingsSection::Ai;
        self.expand_ai_provider(self.ai_provider, cx);
        self.verify_stale_ai_providers(cx);
        cx.notify();
    }

    /// The AI page was opened from the navigation: open the provider in use,
    /// or the first one when nothing is set up yet, and re-check any key not
    /// verified in the last day.
    pub(super) fn ai_page_opened(&mut self, cx: &mut Context<Self>) {
        let any_configured = AiProvider::ALL
            .iter()
            .any(|provider| self.provider_is_configured(*provider, cx));
        let provider = if any_configured {
            self.ai_provider
        } else {
            AiProvider::ALL[0]
        };
        if self.expanded_ai_provider.is_none() {
            self.expand_ai_provider(provider, cx);
        }
        self.verify_stale_ai_providers(cx);
        cx.notify();
    }

    /// Check every configured provider whose key has not been verified in the
    /// last day, with the model-list request, which costs nothing.
    fn verify_stale_ai_providers(&mut self, cx: &mut Context<Self>) {
        let now = catalog::now_unix();
        let stale: Vec<AiProvider> = AiProvider::ALL
            .iter()
            .copied()
            .filter(|provider| !self.ai_test_in_flight.contains_key(provider))
            .filter(|provider| !self.ai_connection.contains_key(provider))
            .filter(|provider| {
                needs_background_check(
                    self.provider_is_configured(*provider, cx),
                    self.ai_verified_at(*provider, cx),
                    now,
                )
            })
            .collect();
        for provider in stale {
            self.test_ai_connection(provider, cx);
        }
    }

    /// Open `provider`'s row, with its endpoint in the base URL field.
    fn expand_ai_provider(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        self.expanded_ai_provider = Some(provider);
        self.ai_model_picker_provider = None;
        let base_url = self.ai_endpoint(provider, cx).base_url;
        self.ai_base_url_editor
            .update(cx, |editor, cx| editor.set_text(base_url, cx));
        self.load_ai_catalog(provider, cx);
    }

    /// Where `provider`'s requests go, as saved.
    pub(super) fn ai_endpoint(&self, provider: AiProvider, cx: &App) -> AiEndpoint {
        cx.read_global::<SettingsState, _>(|state, _cx| state.settings().ai.endpoint_for(provider))
    }

    /// When `provider`'s key was last verified against its current endpoint.
    fn ai_verified_at(&self, provider: AiProvider, cx: &App) -> Option<i64> {
        cx.read_global::<SettingsState, _>(|state, _cx| {
            state.settings().ai.verified_at_for(provider)
        })
    }

    /// Save `endpoint` for `provider`, dropping whatever was known about the
    /// old one.
    fn set_ai_endpoint(
        &mut self,
        provider: AiProvider,
        endpoint: AiEndpoint,
        cx: &mut Context<Self>,
    ) {
        cx.update_global::<SettingsState, _>(|state, _cx| {
            state.settings_mut().ai.set_endpoint_for(provider, endpoint);
        });
        self.save_settings(cx);
        // A catalogue and a connection result describe the endpoint they came
        // from, so retargeting the provider invalidates both.
        self.invalidate_ai_provider(provider, cx);
        if self.expanded_ai_provider == Some(provider) {
            self.load_ai_catalog(provider, cx);
        }
        cx.notify();
    }

    /// The language field and the custom-instructions field of the message
    /// options, filled from `settings` and saved as they change.
    pub(super) fn new_ai_message_editors(
        settings: &AiSettings,
        cx: &mut Context<Self>,
    ) -> (Entity<TextInput>, Entity<TextInput>) {
        let language = cx.new(|cx| {
            let mut input = TextInput::new(cx);
            input.set_placeholder_message(key!("settings.ai.language.placeholder"));
            input.set_text(settings.message.language.clone(), cx);
            input
        });
        let instructions = cx.new(|cx| {
            let mut input = TextInput::new(cx).multiline();
            input.set_placeholder_message(key!("settings.ai.instructions.placeholder"));
            input.set_line_limits(3, 8);
            input.set_text(settings.message.custom_instructions.clone(), cx);
            input
        });
        cx.subscribe(
            &language,
            |this: &mut Self, input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Submit | TextInputEvent::Blurred) {
                    let text = input.read(cx).text().trim().to_string();
                    this.update_ai_message_options(cx, |options| options.language = text);
                }
            },
        )
        .detach();
        cx.subscribe(
            &instructions,
            |this: &mut Self, input, event: &TextInputEvent, cx| {
                if matches!(event, TextInputEvent::Blurred) {
                    let text = input.read(cx).text().trim().to_string();
                    this.update_ai_message_options(cx, |options| {
                        options.custom_instructions = text
                    });
                }
            },
        )
        .detach();
        (language, instructions)
    }

    /// Put the saved message options back into the two text fields.
    pub(super) fn reload_ai_message_editors(&mut self, cx: &mut Context<Self>) {
        let (language, instructions, base_url) = cx.read_global::<SettingsState, _>(|state, _| {
            let ai = &state.settings().ai;
            let provider = self.expanded_ai_provider.unwrap_or(ai.provider);
            (
                ai.message.language.clone(),
                ai.message.custom_instructions.clone(),
                ai.endpoint_for(provider).base_url,
            )
        });
        self.ai_language_editor
            .update(cx, |editor, cx| editor.set_text(language, cx));
        self.ai_instructions_editor
            .update(cx, |editor, cx| editor.set_text(instructions, cx));
        self.ai_base_url_editor
            .update(cx, |editor, cx| editor.set_text(base_url, cx));
    }

    fn ai_message_options(&self, cx: &App) -> AiMessageOptions {
        cx.read_global::<SettingsState, _>(|state, _cx| state.settings().ai.message.sanitized())
    }

    /// Change the message options and save them.
    fn update_ai_message_options(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut AiMessageOptions),
    ) {
        cx.update_global::<SettingsState, _>(|state, _cx| {
            let options = &mut state.settings_mut().ai.message;
            change(options);
            *options = options.sanitized();
        });
        self.save_settings(cx);
        cx.notify();
    }

    /// Queue a keychain write for `SECRET_SAVE_DEBOUNCE` from now.
    ///
    /// Replaces the old per-keystroke-then-never model, where typing a key and
    /// closing the window discarded it while pasting the identical key saved it
    /// immediately: same field, same value, three different outcomes.
    pub(super) fn schedule_secret_save(&mut self, cx: &mut Context<Self>) {
        self.pending_secret_save = Some(cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            cx.background_executor().timer(SECRET_SAVE_DEBOUNCE).await;
            this.update(cx, |this, cx| {
                this.pending_secret_save = None;
                this.save_settings(cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// Write any pending secret immediately, cancelling the debounce.
    pub(super) fn flush_secret_save(&mut self, cx: &mut Context<Self>) {
        self.pending_secret_save = None;
        self.save_settings(cx);
    }

    /// Make `provider` the active one, remembering the model the previous
    /// provider was using so switching back restores it.
    pub(super) fn use_ai_provider(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        if self.ai_provider == provider {
            return;
        }
        // Remember the outgoing provider's model before overwriting the pin.
        let previous = self.ai_provider;
        let previous_model = self.ai_model.clone();
        cx.update_global::<SettingsState, _>(|state, _cx| {
            let ai = &mut state.settings_mut().ai;
            if !previous_model.trim().is_empty() {
                ai.models_by_provider
                    .insert(previous.id().to_string(), previous_model);
            }
            ai.set_active_provider(provider);
        });
        self.ai_provider = provider;
        self.ai_model = cx
            .read_global::<SettingsState, _>(|state, _cx| state.settings().ai.model_for(provider));
        self.save_settings(cx);
        if self.expanded_ai_provider != Some(provider) {
            self.expand_ai_provider(provider, cx);
        }
        cx.notify();
    }

    /// Expand one provider row, collapsing whichever was open.
    pub(super) fn toggle_ai_provider_row(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        if self.expanded_ai_provider == Some(provider) {
            self.expanded_ai_provider = None;
        } else {
            self.expand_ai_provider(provider, cx);
        }
        cx.notify();
    }

    /// Pin `model` to `provider`.
    ///
    /// The provider is explicit because a suggestion can be accepted from an
    /// expanded row that is not the active one: writing it through
    /// `set_active_model` pinned that row's model to whichever provider
    /// happened to be active and left the row's own broken pin in place.
    pub(super) fn select_ai_model(
        &mut self,
        provider: AiProvider,
        model: String,
        cx: &mut Context<Self>,
    ) {
        self.ai_model_picker_provider = None;
        if provider == self.ai_provider {
            self.ai_model = model.clone();
        }
        cx.update_global::<SettingsState, _>(|state, _cx| {
            let ai = &mut state.settings_mut().ai;
            if provider == ai.provider {
                ai.set_active_model(model);
            } else {
                ai.models_by_provider
                    .insert(provider.id().to_string(), model);
            }
        });
        self.save_settings(cx);
        cx.notify();
    }

    /// Save the base URL field to the open provider's endpoint, once it
    /// passes validation. Each provider has its own: one shared override used
    /// to redirect OpenAI, DeepSeek and OpenRouter all at once.
    pub(super) fn commit_base_url_override(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self
            .expanded_ai_provider
            .filter(|provider| provider.is_openai_compatible())
        else {
            return;
        };
        let value = self.ai_base_url_editor.read(cx).text().trim().to_string();
        let mut endpoint = self.ai_endpoint(provider, cx);
        if let Err(error) = rgitui_ai::validate_base_url(&value, endpoint.allow_insecure_http) {
            self.set_feedback(error.message(), true, cx);
            return;
        }
        if value == endpoint.base_url {
            return;
        }
        endpoint.base_url = value;
        self.set_ai_endpoint(provider, endpoint, cx);
    }

    /// Fill the base URL field from a local server preset and save it.
    fn apply_local_preset(&mut self, base_url: &'static str, cx: &mut Context<Self>) {
        self.ai_base_url_editor
            .update(cx, |editor, cx| editor.set_text(base_url, cx));
        let mut endpoint = self.ai_endpoint(AiProvider::Local, cx);
        endpoint.base_url = base_url.to_string();
        self.set_ai_endpoint(AiProvider::Local, endpoint, cx);
    }

    /// Allow or refuse plain HTTP to a private-network address for
    /// `provider`. Turning it off drops a base URL that only it allowed.
    fn toggle_insecure_http(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        let mut endpoint = self.ai_endpoint(provider, cx);
        endpoint.allow_insecure_http = !endpoint.allow_insecure_http;
        let draft = self.ai_base_url_editor.read(cx).text().trim().to_string();
        if rgitui_ai::validate_base_url(&draft, endpoint.allow_insecure_http).is_ok() {
            endpoint.base_url = draft;
        } else if rgitui_ai::validate_base_url(&endpoint.base_url, endpoint.allow_insecure_http)
            .is_err()
        {
            endpoint.base_url.clear();
        }
        self.set_ai_endpoint(provider, endpoint, cx);
    }

    /// Forget what is known about `provider`'s connection, and any test still
    /// in flight for it, because the credentials or the endpoint just changed.
    pub(super) fn invalidate_ai_connection(
        &mut self,
        provider: AiProvider,
        cx: &mut Context<Self>,
    ) {
        let had_state = self.ai_connection.remove(&provider).is_some();
        self.ai_connection_error.remove(&provider);
        // A verification vouches for the key it was made with; the next save
        // writes this through.
        cx.update_global::<SettingsState, _>(|state, _cx| {
            state.settings_mut().ai.clear_verified(provider);
        });
        if self.ai_test_in_flight.remove(&provider).is_some() || had_state {
            cx.notify();
        }
    }

    /// As [`Self::invalidate_ai_connection`], and drop the model catalogue
    /// with it.
    ///
    /// `/models` results can be scoped to the credential, so a list fetched
    /// under the previous key describes an account the user is replacing.
    /// Superseding the in-flight request also stops one that is already
    /// running from installing its result afterwards.
    pub(super) fn invalidate_ai_provider(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        self.invalidate_ai_connection(provider, cx);
        self.ai_catalog.remove(&provider);
        self.ai_catalog_source.remove(&provider);
        self.ai_catalog_error.remove(&provider);
        self.ai_catalog_in_flight.remove(&provider);
        self.ai_catalog_stale.insert(provider);
        cx.notify();
    }

    /// The one honest answer the settings page can give about a key.
    ///
    /// `has_api_key` was only `!trim().is_empty()`, so a typo was
    /// indistinguishable from a working key until the user staged, clicked,
    /// waited and got a red toast.
    pub(super) fn test_ai_connection(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        let key = self
            .ai_key_editors
            .get(&provider)
            .map(|editor| editor.read(cx).text().trim().to_string())
            .unwrap_or_default();
        let endpoint = self.ai_endpoint(provider, cx);
        if key.is_empty() && rgitui_ai::requires_api_key(provider, &endpoint) {
            self.ai_connection
                .insert(provider, ConnectionState::Unconfigured);
            cx.notify();
            return;
        }

        self.ai_connection
            .insert(provider, ConnectionState::Testing);
        self.ai_connection_error.remove(&provider);
        let generation = self.ai_test_generation.wrapping_add(1);
        self.ai_test_generation = generation;
        self.ai_test_in_flight.insert(provider, generation);
        cx.notify();

        let client = cx.http_client();
        // Probe the endpoint generation will actually use. Testing the
        // official host instead sent a gateway-only key to the provider and
        // then called a working configuration broken.
        let task = cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            // The round-trip and the parse both run off the UI thread.
            let executor = cx.background_executor().clone();
            let probe_endpoint = endpoint.clone();
            let probe = executor.spawn(async move {
                let key = Some(key.as_str()).filter(|key| !key.is_empty());
                catalog::fetch_models(provider, &client, key, &probe_endpoint).await
            });
            let timeout = cx.background_executor().timer(CONNECTION_TEST_TIMEOUT);
            let result = futures::future::select(Box::pin(probe), Box::pin(timeout)).await;

            let outcome = match result {
                futures::future::Either::Left((outcome, _)) => outcome.map_err(|error| {
                    let failure = failure_of(&error);
                    let message = connection_error_message(
                        provider,
                        failure.kind,
                        failure.message.translated(),
                    );
                    (failure.kind, message)
                }),
                futures::future::Either::Right(((), _)) => Err((
                    FailureKind::Unreachable,
                    t!(
                        "settings.ai.test_timeout",
                        provider = provider.display_name(),
                        seconds = CONNECTION_TEST_TIMEOUT.as_secs()
                    ),
                )),
            };

            this.update(cx, |this, cx| {
                // The key or the endpoint may have been replaced while this
                // was in flight; reporting the old result would mark the new
                // configuration verified on evidence about a different one.
                if this.ai_test_in_flight.get(&provider) != Some(&generation) {
                    return;
                }
                this.ai_test_in_flight.remove(&provider);
                match outcome {
                    Ok(models) => {
                        this.ai_connection
                            .insert(provider, ConnectionState::Connected);
                        this.ai_connection_error.remove(&provider);
                        cx.update_global::<SettingsState, _>(|state, _cx| {
                            let ai = &mut state.settings_mut().ai;
                            if ai.endpoint_for(provider) == endpoint {
                                ai.mark_verified(provider, catalog::now_unix());
                            }
                            if let Err(error) = state.save() {
                                log::warn!("Failed to save the AI verification: {error}");
                            }
                        });
                        // The test already fetched the catalogue; keep it rather
                        // than making a second identical request.
                        this.apply_ai_catalog(provider, models, CatalogSource::Live, cx);
                        cx.notify();
                    }
                    Err((kind, message)) => {
                        this.ai_connection.insert(provider, ConnectionState::Failed);
                        this.ai_connection_error
                            .insert(provider, message.to_string());
                        // Refused as unauthorised: the key is proven not to
                        // work, so it stops counting as verified.
                        if matches!(kind, FailureKind::Status(401 | 403)) {
                            cx.update_global::<SettingsState, _>(|state, _cx| {
                                state.settings_mut().ai.clear_verified(provider);
                                if let Err(error) = state.save() {
                                    log::warn!("Failed to save the AI verification: {error}");
                                }
                            });
                        }
                        cx.notify();
                    }
                }
            })
            .ok();
        });
        // Keyed by provider: a single slot cancelled the test already running
        // for another row, which then stayed on "Testing" forever.
        self.ai_test_tasks.insert(provider, task);
    }

    /// Show `provider`'s bundled list at once, then resolve the real one.
    ///
    /// The cache used to be read and deserialised here, on the UI thread: an
    /// unfiltered OpenRouter catalogue is a few hundred KB of JSON, so cold
    /// storage stalled the settings window. Everything but the bundled list —
    /// which is compiled in — now happens on the background executor.
    pub(super) fn load_ai_catalog(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        match self.ai_catalog.entry(provider) {
            std::collections::btree_map::Entry::Occupied(_) => {
                if matches!(
                    self.ai_catalog_source.get(&provider),
                    Some(CatalogSource::Live)
                ) {
                    return;
                }
            }
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(catalog::bundled_catalog(provider));
                self.ai_catalog_source
                    .insert(provider, CatalogSource::Bundled);
                self.sync_model_picker(cx);
            }
        }

        self.refresh_ai_catalog(provider, false, cx);
    }

    /// Resolve `provider`'s catalogue: the cached list goes on screen the
    /// moment it is read, however old, and the network is asked only when it
    /// is not fresh.
    ///
    /// A failure keeps the cached list on screen and reports itself inline.
    /// Blanking the picker because a refresh failed would be strictly worse
    /// than showing a slightly stale list.
    pub(super) fn refresh_ai_catalog(
        &mut self,
        provider: AiProvider,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let key = cx.read_global::<SettingsState, _>(|state, _cx| state.ai_api_key_for(provider));
        let endpoint = self.ai_endpoint(provider, cx);
        if catalog::catalog_needs_key(provider, &endpoint) && key.is_none() {
            // Not an error: the user simply has not connected this provider
            // yet, and the bundled list is already showing.
            return;
        }
        // A credential or endpoint change makes the cached list describe
        // something other than the current configuration.
        let force = force || self.ai_catalog_stale.remove(&provider);
        if !force && self.ai_catalog_in_flight.contains_key(&provider) {
            return;
        }

        let client = cx.http_client();
        let generation = self.ai_catalog_generation.wrapping_add(1);
        self.ai_catalog_generation = generation;
        self.ai_catalog_in_flight.insert(provider, generation);
        cx.notify();

        let task = cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            // Cache read, JSON parse, request, and cache write: all off the UI
            // thread. An unfiltered OpenRouter catalogue is around 700 KB in
            // either direction.
            let cache_endpoint = endpoint.clone();
            let cached = cx
                .background_executor()
                .spawn(async move { catalog::read_cached(provider, &cache_endpoint) })
                .await;
            let cached_at = cached.as_ref().map(|cached| cached.fetched_at);

            // Drop a superseded result, the same guard `apply_refresh_data`
            // uses in `rgitui_git`.
            let current =
                |this: &SettingsView| this.ai_catalog_in_flight.get(&provider) == Some(&generation);
            if let Some(cached) = cached {
                let still_current = this
                    .update(cx, |this, cx| {
                        if !current(this) {
                            return false;
                        }
                        // A list fetched this session is newer than any cache.
                        if !matches!(
                            this.ai_catalog_source.get(&provider),
                            Some(CatalogSource::Live)
                        ) {
                            let fetched_at = cached.fetched_at;
                            this.apply_ai_catalog(
                                provider,
                                cached.models,
                                CatalogSource::Cache { fetched_at },
                                cx,
                            );
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !still_current {
                    return;
                }
            }

            if !catalog::needs_refresh(cached_at, catalog::now_unix(), force) {
                this.update(cx, |this, cx| {
                    if current(this) {
                        this.ai_catalog_in_flight.remove(&provider);
                        this.ai_catalog_error.remove(&provider);
                        cx.notify();
                    }
                })
                .ok();
                return;
            }

            let fetched = cx
                .background_executor()
                .spawn(async move { fetch_catalog(provider, &client, key, &endpoint).await })
                .await;
            this.update(cx, |this, cx| {
                if !current(this) {
                    return;
                }
                this.ai_catalog_in_flight.remove(&provider);
                match fetched {
                    Ok(models) => {
                        this.ai_catalog_error.remove(&provider);
                        this.apply_ai_catalog(provider, models, CatalogSource::Live, cx);
                    }
                    Err(error) => {
                        this.ai_catalog_error.insert(provider, error);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        // Keyed by provider: a single slot dropped — and so cancelled — the
        // request the previously expanded row was still waiting on.
        self.ai_catalog_tasks.insert(provider, task);
    }

    fn apply_ai_catalog(
        &mut self,
        provider: AiProvider,
        models: Vec<ModelInfo>,
        source: CatalogSource,
        cx: &mut Context<Self>,
    ) {
        self.ai_catalog.insert(provider, models);
        self.ai_catalog_source.insert(provider, source);
        self.sync_model_picker(cx);
    }

    /// Open `provider`'s model list, or close it if it is already open.
    ///
    /// Opening never changes the active provider: a model chosen here is
    /// pinned to the provider whose row it was chosen in, and making a
    /// provider the active one is its own button.
    fn toggle_model_picker(
        &mut self,
        provider: AiProvider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ai_model_picker_provider == Some(provider) {
            self.ai_model_picker_provider = None;
        } else {
            self.ai_model_picker_provider = Some(provider);
            self.sync_model_picker(cx);
            self.ai_model_picker
                .update(cx, |picker, cx| picker.reset(window, cx));
        }
        cx.notify();
    }

    /// Close the model list if one is open, returning whether one was.
    pub(super) fn dismiss_model_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if self.ai_model_picker_provider.take().is_none() {
            return false;
        }
        cx.notify();
        true
    }

    /// The model pinned to `provider`, as this page currently holds it.
    fn pinned_model(&self, provider: AiProvider, cx: &App) -> String {
        if provider == self.ai_provider {
            self.ai_model.clone()
        } else {
            cx.read_global::<SettingsState, _>(|state, _cx| state.settings().ai.model_for(provider))
        }
    }

    /// Feed the open picker its provider's catalogue.
    pub(super) fn sync_model_picker(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.ai_model_picker_provider else {
            return;
        };
        let pinned = self.pinned_model(provider, cx);
        let models = self
            .ai_catalog
            .get(&provider)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let offered = filter_models(
            models,
            ModelFilter {
                tools_only: self.ai_use_tools,
                ..ModelFilter::default()
            },
        );
        let hidden_for_tools = if self.ai_use_tools {
            filter_models(models, ModelFilter::default()).len() - offered.len()
        } else {
            0
        };

        let mut rows: Vec<PickerRow> = offered.into_iter().map(model_row).collect();
        // The model in use stays visible even when the list does not offer it
        // — retired, typed by hand, or served only by a gateway — so the
        // picker never opens with nothing checked.
        if !pinned.trim().is_empty() && !rows.iter().any(|row| *row.id == *pinned) {
            let note = if models.iter().any(|model| model.id == pinned) {
                t!("settings.ai.picker.current_filtered")
            } else {
                t!("settings.ai.picker.current_missing")
            };
            rows.insert(
                0,
                PickerRow::new(pinned.clone(), pinned.clone()).secondary(note),
            );
        }

        let mut footer = Vec::new();
        if let Some(source) = self.ai_catalog_source.get(&provider) {
            footer.push(catalog_source_label(*source).to_string());
        }
        // Say why a model the user knows exists is not listed.
        if hidden_for_tools > 0 {
            footer.push(t!("settings.ai.hidden_for_tools", count = hidden_for_tools).to_string());
        }
        let footer = (!footer.is_empty()).then(|| SharedString::from(footer.join(" · ")));
        let status = self
            .ai_catalog_error
            .get(&provider)
            .map(|error| tp!("settings.ai.refresh_failed", models.len(), error = error));

        self.ai_model_picker.update(cx, |picker, cx| {
            // Rows before chips: chip counts are taken against the rows in
            // place, and counting against the previous provider's rows could
            // reset a chip the new rows fill.
            picker.set_rows(rows, cx);
            picker.set_chips(
                vec![
                    PickerChip::new("", t!("settings.ai.picker.chip.all")),
                    PickerChip::new("cheap", t!("settings.ai.picker.chip.cheap")),
                    PickerChip::new("tools", t!("settings.ai.picker.chip.tools")),
                    PickerChip::new("free", t!("settings.ai.picker.chip.free")),
                ],
                cx,
            );
            picker.set_selected(Some(pinned.into()), cx);
            picker.set_footer_note(footer, cx);
            picker.set_status_note(status, cx);
        });
    }

    // ── Rendering ────────────────────────────────────────────────────

    /// The sticky status strip. Lives in the header block, outside the scroll
    /// child, so it never scrolls away and never shifts the layout.
    pub(super) fn render_ai_status_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let provider = self.ai_provider;
        let state = self.connection_state(provider, cx);
        let enabled = self.ai_enabled;
        let verified_age = self
            .ai_verified_at(provider, cx)
            .map(|at| verification_age(at, catalog::now_unix()));

        let detail = if !enabled {
            t!("settings.ai.status_off").to_string()
        } else {
            match state {
                ConnectionState::Connected => match verified_age {
                    Some(age) => t!(
                        "settings.ai.status_connected_verified",
                        provider = provider.display_name(),
                        model = self.ai_model.clone(),
                        age = age
                    )
                    .to_string(),
                    None => t!(
                        "settings.ai.status_connected",
                        provider = provider.display_name(),
                        model = self.ai_model.clone()
                    )
                    .to_string(),
                },
                ConnectionState::KeySaved if self.provider_has_key(provider) => t!(
                    "settings.ai.status_key_saved",
                    provider = provider.display_name(),
                    model = self.ai_model.clone()
                )
                .to_string(),
                // A keyless endpoint has no key to have saved.
                ConnectionState::KeySaved => t!(
                    "settings.ai.status_unverified",
                    provider = provider.display_name(),
                    model = self.ai_model.clone()
                )
                .to_string(),
                ConnectionState::Testing => t!(
                    "settings.ai.status_testing",
                    provider = provider.display_name()
                )
                .to_string(),
                ConnectionState::Failed => self
                    .ai_connection_error
                    .get(&provider)
                    .cloned()
                    .unwrap_or_else(|| {
                        t!(
                            "settings.ai.status_rejected",
                            provider = provider.display_name()
                        )
                        .to_string()
                    }),
                ConnectionState::Unconfigured => t!(
                    "settings.ai.status_add_key",
                    provider = provider.display_name()
                )
                .to_string(),
            }
        };

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.))
            .w_full()
            .p(px(10.))
            .rounded_large()
            .bg(colors.element_background)
            .child(
                div().flex_1().min_w_0().child(
                    StatusPill::new(
                        "ai-status",
                        if enabled {
                            state
                        } else {
                            ConnectionState::Unconfigured
                        },
                        t!("settings.ai.status.title"),
                    )
                    .detail(detail),
                ),
            )
            .child(
                div()
                    .id("ai-enabled-toggle")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .tab_index(SETTINGS_TAB_INDEX_BASE)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.ai_enabled = !this.ai_enabled;
                        this.save_settings(cx);
                    }))
                    .child(
                        Label::new(t!("settings.ai.enabled"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Checkbox::new(
                        "ai-enabled-cb",
                        if enabled {
                            CheckState::Checked
                        } else {
                            CheckState::Unchecked
                        },
                    )),
            )
    }

    /// The AI page body.
    pub(super) fn render_ai_section(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut section = div().flex().flex_col().w_full().min_w_0().gap(px(16.));
        section = section.child(Self::section_label_row(t!(
            "settings.ai.section_connection"
        )));
        section = section.child(self.render_provider_accordion(cx));
        section = section.child(Self::section_label_row(t!("settings.ai.section_behaviour")));
        section = section.child(self.render_behaviour_card(cx));
        section
    }

    fn section_label_row(text: SharedString) -> impl IntoElement {
        div()
            .w_full()
            .child(Label::new(text).size(LabelSize::XSmall).color(Color::Muted))
    }

    /// What the page says about `provider`: the result of a test run this
    /// session if there is one, otherwise what the saved verification shows.
    /// Being configured is "key saved", never "connected" — the difference is
    /// the whole point of the Test button.
    fn connection_state(&self, provider: AiProvider, cx: &App) -> ConnectionState {
        if let Some(state) = self.ai_connection.get(&provider) {
            return *state;
        }
        derived_connection_state(
            self.provider_is_configured(provider, cx),
            self.ai_verified_at(provider, cx),
            catalog::now_unix(),
        )
    }

    fn provider_has_key(&self, provider: AiProvider) -> bool {
        self.ai_keys_loaded
            .get(&provider)
            .is_some_and(|key| !key.trim().is_empty())
    }

    /// Whether this provider can be used as it stands: it holds a key, or it
    /// is pointed at a custom endpoint that needs none. Gating the model row
    /// on the key alone hid the picker for a keyless local gateway, whose
    /// model ids are exactly the ones the built-in default does not have.
    ///
    /// A local server needs nothing to be usable, so it counts as set up only
    /// once the user has chosen it, given it an address or stored a key.
    fn provider_is_configured(&self, provider: AiProvider, cx: &App) -> bool {
        if self.provider_has_key(provider) {
            return true;
        }
        let endpoint = self.ai_endpoint(provider, cx);
        match provider {
            AiProvider::Local => {
                provider == self.ai_provider || !endpoint.base_url.trim().is_empty()
            }
            _ => !rgitui_ai::requires_api_key(provider, &endpoint),
        }
    }

    fn render_provider_accordion(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.colors().clone();
        let mut card = Self::setting_card(cx).gap(px(2.));

        for (index, provider) in AiProvider::ALL.iter().copied().enumerate() {
            let is_expanded = self.expanded_ai_provider == Some(provider);
            let is_active = self.ai_provider == provider;
            let state = self.connection_state(provider, cx);
            // A keyless endpoint has no key to have saved.
            let pill_label = match state {
                ConnectionState::KeySaved if !self.provider_has_key(provider) => {
                    t!("settings.ai.status.not_verified")
                }
                state => state.default_label(),
            };
            // The header alone answers "which providers am I set up on, and
            // which am I using?" without expanding anything.
            let pinned_model = cx.read_global::<SettingsState, _>(|settings, _cx| {
                settings.settings().ai.model_for(provider)
            });

            let header = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .w_full()
                // A comfortable hit target; the chevron and the row body share
                // one click handler.
                .min_h(px(32.))
                .child(
                    div().flex_shrink_0().child(
                        Disclosure::new(
                            ElementId::Name(format!("ai-provider-{}", provider.id()).into()),
                            provider.display_name(),
                            is_expanded,
                        )
                        .tab_index(SETTINGS_TAB_INDEX_BASE + 1 + index as isize)
                        .on_toggle(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.toggle_ai_provider_row(provider, cx);
                            },
                        )),
                    ),
                )
                .child(
                    // The active provider is a radio, marked in the header
                    // rather than chosen from a separate pill row.
                    div().flex_shrink_0().child(
                        Icon::new(if is_active {
                            IconName::Sparkle
                        } else {
                            IconName::DotOutline
                        })
                        .size(IconSize::XSmall)
                        .color(if is_active {
                            Color::Accent
                        } else {
                            Color::Muted
                        }),
                    ),
                )
                .child(div().flex_1().min_w_0())
                .child(div().flex_shrink_0().child(StatusPill::new(
                    ElementId::Name(format!("ai-state-{}", provider.id()).into()),
                    state,
                    pill_label,
                )))
                .child(
                    div().flex_shrink_0().min_w(px(140.)).child(
                        Label::new(if state == ConnectionState::Unconfigured {
                            SharedString::default()
                        } else {
                            SharedString::from(pinned_model)
                        })
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .truncate(),
                    ),
                );

            let mut row = div()
                .id(ElementId::Name(
                    format!("ai-provider-row-{}", provider.id()).into(),
                ))
                .flex()
                .flex_col()
                .w_full()
                .min_w_0()
                .px(px(6.))
                .py(px(4.))
                .rounded_medium()
                .when(is_expanded, |el| el.bg(colors.element_background))
                .child(header);

            if is_expanded {
                row = row.child(self.render_provider_body(provider, index, cx));
            }

            card = card.child(row);
        }

        card
    }

    /// The expanded provider body — key field, model, and Advanced.
    fn render_provider_body(
        &mut self,
        provider: AiProvider,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let state = self.connection_state(provider, cx);
        let configured = self.provider_is_configured(provider, cx);
        let endpoint = self.ai_endpoint(provider, cx);
        let verified_age = self
            .ai_verified_at(provider, cx)
            .map(|at| verification_age(at, catalog::now_unix()));
        let tab_base = SETTINGS_TAB_INDEX_BASE + 20 + (index as isize * 10);

        // `div().flex().flex_col()`, never `v_flex()`/`h_flex()` here: the
        // forced vertical centring in the shared helpers is a recurring cause
        // of broken scroll containers and misaligned children.
        let mut body = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap(px(10.))
            .pt(px(10.))
            .pl(px(20.))
            .pr(px(6.))
            .pb(px(6.));

        if provider == AiProvider::Local {
            // A local server is set up by where it is, so its address comes
            // first and outside Advanced.
            body = body.child(self.render_local_endpoint(tab_base, cx));
        } else if !configured {
            // A provider with nothing configured opens onto onboarding, not an
            // empty text box. This is the first thing a new user sees.
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .w_full()
                    .child(
                        Icon::new(IconName::Sparkle)
                            .size(IconSize::Medium)
                            .color(Color::Accent),
                    )
                    .child(
                        Label::new(t!("settings.ai.connect.title"))
                            .size(LabelSize::Default)
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(t!("settings.ai.connect.description"))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            );
        }

        body = body.child(self.render_key_field(provider, tab_base, cx));

        // Status line under the field: what the app actually knows.
        let status_line: Option<SharedString> = match state {
            ConnectionState::Connected | ConnectionState::KeySaved
                if self.provider_has_key(provider) =>
            {
                Some(
                    match verified_age
                        .clone()
                        .filter(|_| state == ConnectionState::Connected)
                    {
                        Some(age) => t!(
                            "settings.ai.key_verified",
                            age = age,
                            store = credential_store_name()
                        ),
                        None => t!(
                            "settings.ai.key_stored_hint",
                            store = credential_store_name()
                        ),
                    },
                )
            }
            // A keyless custom endpoint is configured without a stored key,
            // so it needs its own line rather than the "add a key" default.
            ConnectionState::Connected | ConnectionState::KeySaved if configured => Some(t!(
                "settings.ai.no_key_hint",
                host = rgitui_ai::effective_host(provider, &endpoint)
            )),
            ConnectionState::Testing => Some(t!(
                "settings.ai.status_testing",
                provider = provider.display_name()
            )),
            ConnectionState::Failed => self
                .ai_connection_error
                .get(&provider)
                .cloned()
                .map(SharedString::from),
            _ => Some(t!(
                "settings.ai.keys_stored_note",
                store = credential_store_name()
            )),
        };
        if let Some(line) = status_line {
            body = body.child(Label::new(line).size(LabelSize::XSmall).color(match state {
                ConnectionState::Failed => Color::Error,
                ConnectionState::Connected => Color::Success,
                _ => Color::Muted,
            }));
        }

        if configured {
            body = body.child(self.render_model_row(provider, tab_base, cx));
        }

        body = body.child(self.render_provider_actions(provider, configured, tab_base, cx));

        if provider.is_openai_compatible() && provider != AiProvider::Local {
            body = body.child(self.render_ai_advanced(provider, &endpoint, tab_base, cx));
        }

        body.border_t_1()
            .border_color(colors.border_variant)
            .into_any_element()
    }

    fn render_key_field(
        &self,
        provider: AiProvider,
        tab_base: isize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(editor) = self.ai_key_editors.get(&provider).cloned() else {
            return div().into_any_element();
        };
        let unmasked = self.is_field_unmasked(MaskedField::AiApiKey(provider));
        let tail = self
            .ai_keys_loaded
            .get(&provider)
            .map(|key| masked_tail(key))
            .unwrap_or_default();

        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Label::new(if provider == AiProvider::Local {
                            t!("settings.ai.api_key_optional")
                        } else {
                            t!("settings.ai.api_key")
                        })
                        .size(LabelSize::Small)
                        .weight(FontWeight::SEMIBOLD),
                    )
                    .when(!tail.is_empty() && !unmasked, |el| {
                        // The last four characters answer "is this the right
                        // key?" without unmasking the whole thing.
                        el.child(
                            Label::new(tail.clone())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                    })
                    .child(div().flex_1())
                    .when_some(provider.key_url(), |el, key_url| {
                        el.child(
                            Button::new(
                                ElementId::Name(format!("ai-key-url-{}", provider.id()).into()),
                                t!("settings.ai.get_key"),
                            )
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Compact)
                            .icon(IconName::ExternalLink)
                            .color(Color::Accent)
                            .tab_index(tab_base + 3)
                            .on_click(move |_event, _window, cx| {
                                cx.open_url(key_url);
                            }),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .child(
                        // A lock, not a decorative eye two inches from a live
                        // Show button using the same glyph.
                        Icon::new(IconName::Lock)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1().min_w_0().child(editor))
                    .child(
                        IconButton::new(
                            ElementId::Name(format!("ai-key-paste-{}", provider.id()).into()),
                            IconName::File,
                        )
                        .size(ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(t!("settings.ai.paste.tooltip"))
                        .tab_index(tab_base + 1)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.import_from_clipboard(MaskedField::AiApiKey(provider), cx);
                            },
                        )),
                    )
                    .child(
                        IconButton::new(
                            ElementId::Name(format!("ai-key-mask-{}", provider.id()).into()),
                            if unmasked {
                                IconName::EyeOff
                            } else {
                                IconName::Eye
                            },
                        )
                        .size(ButtonSize::Compact)
                        .color(Color::Muted)
                        .tooltip(if unmasked {
                            t!("settings.ai.hide.tooltip")
                        } else {
                            t!("settings.ai.show.tooltip")
                        })
                        .tab_index(tab_base + 2)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.toggle_mask_visibility(MaskedField::AiApiKey(provider), cx);
                            },
                        )),
                    ),
            )
            .when_some(
                self.ai_key_save_error.get(&provider).cloned(),
                |el, error| el.child(Label::new(error).caption().color(Color::Error)),
            )
            .into_any_element()
    }

    fn render_model_row(
        &mut self,
        provider: AiProvider,
        tab_base: isize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.colors().clone();
        let models = self
            .ai_catalog
            .get(&provider)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let source = self
            .ai_catalog_source
            .get(&provider)
            .copied()
            .unwrap_or(CatalogSource::Bundled);
        let pinned = self.pinned_model(provider, cx);
        let status = classify_pinned(&pinned, models, source, self.ai_use_tools);

        let summary: SharedString = match &status {
            PinnedModelStatus::Known(model) => model.summary_line().into(),
            _ => SharedString::default(),
        };

        let mut column = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(4.))
            .child(
                Label::new(t!("settings.ai.model"))
                    .size(LabelSize::Small)
                    .weight(FontWeight::SEMIBOLD),
            )
            .child(
                div()
                    .id(ElementId::Name(
                        format!("ai-model-field-{}", provider.id()).into(),
                    ))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .min_h(rgitui_theme::rems_from_px(32.))
                    .px(px(10.))
                    .rounded_medium()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.editor_background)
                    .cursor_pointer()
                    .tab_index(tab_base + 4)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.toggle_model_picker(provider, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                Label::new(SharedString::from(pinned.clone()))
                                    .size(LabelSize::Small),
                            )
                            .when(!summary.is_empty(), |el| {
                                el.child(
                                    Label::new(summary.clone())
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                )
                            }),
                    )
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    ),
            );

        // Inline warnings, never a mutation: `settings.ai.model` is user
        // intent, and silently retargeting it is how someone ends up billed
        // for a model they did not choose.
        match &status {
            PinnedModelStatus::Missing { suggestion } => {
                let mut warning = div().flex().flex_row().items_center().gap(px(6.)).child(
                    Label::new(t!(
                        "settings.ai.model_missing",
                        model = pinned,
                        provider = provider.display_name()
                    ))
                    .size(LabelSize::XSmall)
                    .color(Color::Warning),
                );
                if let Some(suggestion) = suggestion.clone() {
                    warning = warning.child(
                        Button::new(
                            ElementId::Name(
                                format!("ai-model-suggestion-{}", provider.id()).into(),
                            ),
                            t!("settings.ai.use_suggestion", model = suggestion),
                        )
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Compact)
                        .color(Color::Accent)
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.select_ai_model(provider, suggestion.clone(), cx);
                            },
                        )),
                    );
                }
                column = column.child(warning);
            }
            PinnedModelStatus::Incompatible { reason } => {
                // The highest-value check: an opaque runtime 404 becomes a
                // settings-time warning.
                column = column.child(
                    Label::new(reason.translated())
                        .size(LabelSize::XSmall)
                        .color(Color::Warning),
                );
            }
            // `Unverified` deliberately warns about nothing: a bundled or
            // absent catalogue is not evidence a model is gone, and crying
            // wolf offline is worse than staying quiet.
            PinnedModelStatus::Unverified | PinnedModelStatus::Known(_) => {}
        }

        let refreshing = self.ai_catalog_in_flight.contains_key(&provider);
        column = column.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    Label::new(tp!(
                        "settings.ai.model_count",
                        models.len(),
                        source = catalog_source_label(source)
                    ))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
                )
                .child(div().flex_1())
                .child(
                    Button::new(
                        ElementId::Name(format!("ai-model-refresh-{}", provider.id()).into()),
                        if refreshing {
                            t!("settings.ai.refreshing")
                        } else {
                            t!("settings.ai.refresh")
                        },
                    )
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Compact)
                    .icon(IconName::Refresh)
                    .color(Color::Muted)
                    .disabled(refreshing)
                    .tab_index(tab_base + 5)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.refresh_ai_catalog(provider, true, cx);
                        },
                    )),
                ),
        );

        if self.ai_model_picker_provider == Some(provider) {
            column = column.child(self.ai_model_picker.clone());
        }

        column.into_any_element()
    }

    fn render_provider_actions(
        &self,
        provider: AiProvider,
        configured: bool,
        tab_base: isize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_active = self.ai_provider == provider;
        let testing = self.connection_state(provider, cx) == ConnectionState::Testing;

        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .w_full()
            .pt(px(4.))
            .child(div().flex_1());

        if !configured {
            // "Connect" is the user's goal; "Save" never was.
            return row
                .child(
                    Button::new(
                        ElementId::Name(format!("ai-connect-{}", provider.id()).into()),
                        t!("settings.ai.connect"),
                    )
                    .style(ButtonStyle::Primary)
                    .size(ButtonSize::Compact)
                    .tab_index(tab_base + 6)
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            // Save and test in one action.
                            this.flush_secret_save(cx);
                            this.use_ai_provider(provider, cx);
                            this.test_ai_connection(provider, cx);
                        },
                    )),
                )
                .into_any_element();
        }

        if !is_active {
            row = row.child(
                Button::new(
                    ElementId::Name(format!("ai-use-{}", provider.id()).into()),
                    t!("settings.ai.use_provider"),
                )
                .style(ButtonStyle::Primary)
                .size(ButtonSize::Compact)
                .tab_index(tab_base + 6)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.use_ai_provider(provider, cx);
                })),
            );
        }

        row.child(
            Button::new(
                ElementId::Name(format!("ai-test-{}", provider.id()).into()),
                if testing {
                    t!("settings.ai.testing")
                } else {
                    t!("settings.ai.test")
                },
            )
            .style(ButtonStyle::Outlined)
            .size(ButtonSize::Compact)
            .disabled(testing)
            .tab_index(tab_base + 7)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.flush_secret_save(cx);
                this.test_ai_connection(provider, cx);
            })),
        )
        .child(
            Button::new(
                ElementId::Name(format!("ai-remove-{}", provider.id()).into()),
                t!("settings.ai.remove_key"),
            )
            .style(ButtonStyle::Subtle)
            .size(ButtonSize::Compact)
            .color(Color::Error)
            .tab_index(tab_base + 8)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.remove_ai_key(provider, cx);
            })),
        )
        .into_any_element()
    }

    pub(super) fn remove_ai_key(&mut self, provider: AiProvider, cx: &mut Context<Self>) {
        if let Some(editor) = self.ai_key_editors.get(&provider).cloned() {
            editor.update(cx, |e, cx| e.clear(cx));
        }
        self.ai_connection
            .insert(provider, ConnectionState::Unconfigured);
        self.ai_connection_error.remove(&provider);
        cx.update_global::<SettingsState, _>(|state, _cx| {
            state.settings_mut().ai.clear_verified(provider);
        });
        self.flush_secret_save(cx);
        cx.notify();
    }

    /// The `base_url_override` field, behind an Advanced disclosure so it does
    /// not clutter the common path.
    /// The base URL field for `provider`, what it means, and the opt-in for
    /// plain HTTP on the user's own network.
    fn render_base_url_field(
        &self,
        provider: AiProvider,
        endpoint: &AiEndpoint,
        tab_base: isize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let host = rgitui_ai::effective_host(provider, endpoint);
        let overridden = !endpoint.base_url.trim().is_empty();
        let default_host = provider.default_host();
        let draft = self.ai_base_url_editor.read(cx).text().trim().to_string();
        // Offered only where it applies: a draft or a saved address on a
        // private network. Anywhere else plain HTTP stays refused.
        let private_http_relevant = endpoint.allow_insecure_http
            || [draft.as_str(), endpoint.base_url.as_str()]
                .iter()
                .any(|url| url_is_private_http(url));
        let allow_http = endpoint.allow_insecure_http;

        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(6.))
            .child(
                Label::new(t!("settings.ai.base_url"))
                    .size(LabelSize::Small)
                    .weight(FontWeight::SEMIBOLD),
            )
            .child(div().w_full().child(self.ai_base_url_editor.clone()))
            .child(
                Label::new(match (overridden, provider) {
                    // Say plainly where the key goes. A user pointing this at
                    // a third-party gateway should see that stated.
                    (true, AiProvider::Local) => t!("settings.ai.local_target", host = host),
                    (true, _) => t!(
                        "settings.ai.base_url_overridden",
                        host = host,
                        default_host = default_host
                    ),
                    (false, AiProvider::Local) => {
                        t!("settings.ai.local_default", host = default_host)
                    }
                    (false, _) => t!("settings.ai.base_url_empty", default_host = default_host),
                })
                .size(LabelSize::XSmall)
                .color(if overridden && provider != AiProvider::Local {
                    Color::Warning
                } else {
                    Color::Muted
                }),
            )
            .when(private_http_relevant, |el| {
                el.child(
                    div()
                        .id(ElementId::Name(
                            format!("ai-insecure-http-{}", provider.id()).into(),
                        ))
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.))
                        .cursor_pointer()
                        .tab_index(tab_base + 11)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.toggle_insecure_http(provider, cx);
                        }))
                        .child(Checkbox::new(
                            ElementId::Name(
                                format!("ai-insecure-http-cb-{}", provider.id()).into(),
                            ),
                            if allow_http {
                                CheckState::Checked
                            } else {
                                CheckState::Unchecked
                            },
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    Label::new(t!("settings.ai.insecure_http.title"))
                                        .size(LabelSize::Small),
                                )
                                .child(
                                    Label::new(t!("settings.ai.insecure_http.description"))
                                        .size(LabelSize::XSmall)
                                        .color(Color::Muted),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    /// Where a local server is, with one-click presets for the common ones.
    fn render_local_endpoint(&self, tab_base: isize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let endpoint = self.ai_endpoint(AiProvider::Local, cx);
        let current = endpoint.base_url.trim().trim_end_matches('/').to_string();
        let mut presets = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                Label::new(t!("settings.ai.local_presets"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            );
        for (index, preset) in LOCAL_PRESETS.iter().enumerate() {
            let selected = current == preset.base_url
                || (current.is_empty() && preset.base_url == rgitui_ai::LOCAL_DEFAULT_BASE_URL);
            let base_url = preset.base_url;
            presets = presets.child(
                Button::new(
                    ElementId::NamedInteger("ai-local-preset".into(), index as u64),
                    preset.name,
                )
                .style(if selected {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Outlined
                })
                .size(ButtonSize::Compact)
                .tooltip(SharedString::from(base_url))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.apply_local_preset(base_url, cx);
                })),
            );
        }
        let custom = !current.is_empty()
            && !LOCAL_PRESETS
                .iter()
                .any(|preset| preset.base_url == current);
        presets = presets.child(
            Button::new("ai-local-preset-custom", t!("settings.ai.local_custom"))
                .style(if custom {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Outlined
                })
                .size(ButtonSize::Compact)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.ai_base_url_editor.update(cx, |editor, cx| {
                        editor.select_all(cx);
                        editor.focus(window, cx);
                    });
                })),
        );

        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(8.))
            .child(
                Label::new(t!("settings.ai.local_intro"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(presets)
            .child(self.render_base_url_field(AiProvider::Local, &endpoint, tab_base, cx))
            .into_any_element()
    }

    fn render_ai_advanced(
        &self,
        provider: AiProvider,
        endpoint: &AiEndpoint,
        tab_base: isize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let open = self.ai_advanced_open;
        let mut column = div().flex().flex_col().w_full().gap(px(6.)).child(
            Disclosure::new(
                ElementId::Name(format!("ai-advanced-{}", provider.id()).into()),
                t!("settings.ai.advanced"),
                open,
            )
            .tab_index(tab_base + 9)
            .on_toggle(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.ai_advanced_open = !this.ai_advanced_open;
                cx.notify();
            })),
        );

        if !open {
            return column.into_any_element();
        }

        // A local server's address is shown above, outside Advanced.
        if provider != AiProvider::Local {
            column = column.child(self.render_base_url_field(provider, endpoint, tab_base, cx));
        }

        if provider == AiProvider::OpenRouter {
            let attribution = self.ai_openrouter_attribution;
            column = column.child(
                div()
                    .id("ai-openrouter-attribution")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .tab_index(tab_base + 10)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.ai_openrouter_attribution = !this.ai_openrouter_attribution;
                        this.save_settings(cx);
                    }))
                    .child(Checkbox::new(
                        "ai-openrouter-attribution-cb",
                        if attribution {
                            CheckState::Checked
                        } else {
                            CheckState::Unchecked
                        },
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                Label::new(t!("settings.ai.attribution.title"))
                                    .size(LabelSize::Small),
                            )
                            .child(
                                Label::new(t!("settings.ai.attribution.description"))
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    ),
            );
        }

        column.into_any_element()
    }

    fn render_behaviour_card(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let style = CommitStyle::from_id(&self.ai_commit_style).unwrap_or_default();
        let styles: Vec<(CommitStyle, SharedString)> = CommitStyle::ALL
            .iter()
            .map(|style| (*style, style.name()))
            .collect();
        let message = self.ai_message_options(cx);
        let example_note = match message.language.as_str() {
            "" => t!(
                "settings.ai.example_note_auto",
                limit = message.subject_limit
            ),
            language => t!(
                "settings.ai.example_note_language",
                limit = message.subject_limit,
                language = language
            ),
        };

        Self::setting_card(cx)
            .child(Label::new(t!("settings.ai.commit_style.title")).title())
            .child(self.pill_group(
                "commit-style",
                &styles,
                style,
                |this, value, cx| {
                    this.ai_commit_style = value.id().to_string();
                    this.save_settings(cx);
                },
                cx,
            ))
            // A live example: the labels are guesses until you see output,
            // which makes this the highest-value line on the page. It follows
            // every option below.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(4.))
                    .child(
                        Label::new(SharedString::from(example_message(style, &message)))
                            .size(LabelSize::XSmall)
                            .color(Color::Accent),
                    )
                    .child(
                        Label::new(example_note)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .child(Self::section_divider(cx))
            .child(self.render_message_options(style, &message, cx))
            .child(Self::section_divider(cx))
            .child(self.render_behaviour_toggle(
                BehaviourToggle {
                    id: "ai-inject-ctx",
                    title: t!("settings.ai.project_context.title"),
                    detail: t!("settings.ai.project_context.description"),
                    checked: self.ai_inject_project_context,
                    tab_index: SETTINGS_TAB_INDEX_BASE + 80,
                },
                |this, cx| {
                    this.ai_inject_project_context = !this.ai_inject_project_context;
                    this.save_settings(cx);
                },
                cx,
            ))
            .child(self.render_behaviour_toggle(
                BehaviourToggle {
                    id: "ai-use-tools",
                    title: t!("settings.ai.tools.title"),
                    detail: t!("settings.ai.tools.description"),
                    checked: self.ai_use_tools,
                    tab_index: SETTINGS_TAB_INDEX_BASE + 81,
                },
                |this, cx| {
                    this.ai_use_tools = !this.ai_use_tools;
                    this.sync_model_picker(cx);
                    this.save_settings(cx);
                },
                cx,
            ))
            .child(Self::section_divider(cx))
            .child(self.render_generation_limits(&message, cx))
    }

    /// One option: its name and what it does on the left, its control on the
    /// right, wrapping under the text when the page is narrow.
    fn option_row(
        title: SharedString,
        detail: SharedString,
        control: impl IntoElement,
    ) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(180.))
                    .gap(px(2.))
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(detail)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
            .child(div().flex_shrink_0().child(control))
    }

    /// A number with a minus and a plus button.
    fn ai_stepper(
        id: &'static str,
        value: SharedString,
        on_step: impl Fn(&mut Self, i32, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_step = std::rc::Rc::new(on_step);
        let down = on_step.clone();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .child(
                IconButton::new(
                    ElementId::Name(format!("{id}-down").into()),
                    IconName::Minus,
                )
                .size(ButtonSize::Compact)
                .color(Color::Muted)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    down(this, -1, cx);
                })),
            )
            .child(
                div()
                    .min_w(px(36.))
                    .flex()
                    .justify_center()
                    .child(Label::new(value).size(LabelSize::Small)),
            )
            .child(
                IconButton::new(ElementId::Name(format!("{id}-up").into()), IconName::Plus)
                    .size(ButtonSize::Compact)
                    .color(Color::Muted)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        on_step(this, 1, cx);
                    })),
            )
    }

    /// How generated messages are written: body, subject length, scope,
    /// emoji, language, style examples and custom instructions.
    fn render_message_options(
        &mut self,
        style: CommitStyle,
        message: &AiMessageOptions,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let bodies = [
            (CommitBody::None, t!("settings.ai.body.none")),
            (CommitBody::Short, t!("settings.ai.body.short")),
            (CommitBody::Detailed, t!("settings.ai.body.detailed")),
        ];
        let limits: Vec<(usize, SharedString)> = AiMessageOptions::SUBJECT_LIMITS
            .iter()
            .map(|limit| (*limit, SharedString::from(limit.to_string())))
            .collect();
        let scopes = [
            (CommitScope::Auto, t!("settings.ai.scope.auto")),
            (CommitScope::Never, t!("settings.ai.scope.never")),
        ];
        let emojis = [
            (CommitEmoji::None, t!("settings.ai.emoji.none")),
            (CommitEmoji::Gitmoji, t!("settings.ai.emoji.gitmoji")),
        ];

        let body_detail = if style == CommitStyle::Brief {
            t!("settings.ai.body.brief_note")
        } else {
            t!("settings.ai.body.description")
        };

        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(14.))
            .child(Self::option_row(
                t!("settings.ai.body.title"),
                body_detail,
                self.pill_group(
                    "ai-body",
                    &bodies,
                    message.body,
                    |this, body, cx| this.update_ai_message_options(cx, |o| o.body = body),
                    cx,
                ),
            ))
            .child(Self::option_row(
                t!("settings.ai.subject_limit.title"),
                t!("settings.ai.subject_limit.description"),
                self.pill_group(
                    "ai-subject-limit",
                    &limits,
                    message.subject_limit,
                    |this, limit, cx| {
                        this.update_ai_message_options(cx, |o| o.subject_limit = limit)
                    },
                    cx,
                ),
            ))
            .child(Self::option_row(
                t!("settings.ai.scope.title"),
                t!("settings.ai.scope.description"),
                self.pill_group(
                    "ai-scope",
                    &scopes,
                    message.scope,
                    |this, scope, cx| this.update_ai_message_options(cx, |o| o.scope = scope),
                    cx,
                ),
            ))
            .child(Self::option_row(
                t!("settings.ai.emoji.title"),
                t!("settings.ai.emoji.description"),
                self.pill_group(
                    "ai-emoji",
                    &emojis,
                    message.emoji,
                    |this, emoji, cx| this.update_ai_message_options(cx, |o| o.emoji = emoji),
                    cx,
                ),
            ))
            .child(Self::option_row(
                t!("settings.ai.language.title"),
                t!("settings.ai.language.description"),
                div().w(px(200.)).child(self.ai_language_editor.clone()),
            ))
            .child(Self::option_row(
                t!("settings.ai.style_examples.title"),
                t!("settings.ai.style_examples.description"),
                Self::ai_stepper(
                    "ai-style-examples",
                    SharedString::from(message.style_examples.to_string()),
                    |this, step, cx| {
                        this.update_ai_message_options(cx, |o| {
                            o.style_examples = o.style_examples.saturating_add_signed(step as isize)
                        })
                    },
                    cx,
                ),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(6.))
                    .child(Self::setting_label(
                        t!("settings.ai.instructions.title"),
                        t!("settings.ai.instructions.description"),
                    ))
                    .child(div().w_full().child(self.ai_instructions_editor.clone())),
            )
    }

    /// Temperature and the output limit: rarely changed, so they come last.
    fn render_generation_limits(
        &mut self,
        message: &AiMessageOptions,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tokens: Vec<(u32, SharedString)> = OUTPUT_TOKEN_CHOICES
            .iter()
            .map(|tokens| (*tokens, SharedString::from(format!("{}K", tokens / 1_024))))
            .collect();

        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(14.))
            .child(
                Label::new(t!("settings.ai.advanced"))
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
            .child(Self::option_row(
                t!("settings.ai.temperature.title"),
                t!("settings.ai.temperature.description"),
                Self::ai_stepper(
                    "ai-temperature",
                    SharedString::from(format!("{:.1}", message.temperature)),
                    |this, step, cx| {
                        this.update_ai_message_options(cx, |o| {
                            o.temperature = step_temperature(o.temperature, step)
                        })
                    },
                    cx,
                ),
            ))
            .child(Self::option_row(
                t!("settings.ai.max_tokens.title"),
                t!("settings.ai.max_tokens.description"),
                self.pill_group(
                    "ai-max-tokens",
                    &tokens,
                    message.max_output_tokens,
                    |this, tokens, cx| {
                        this.update_ai_message_options(cx, |o| o.max_output_tokens = tokens)
                    },
                    cx,
                ),
            ))
    }

    /// Render a behaviour toggle that states what it costs.
    ///
    /// `use_tools` defaults to on, which means the out-of-box configuration is
    /// the expensive multi-round-trip one; presenting that as an unremarkable
    /// checkbox hid the tradeoff entirely.
    fn render_behaviour_toggle(
        &self,
        toggle: BehaviourToggle,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let BehaviourToggle {
            id,
            title,
            detail,
            checked,
            tab_index,
        } = toggle;
        div()
            .id(id)
            .flex()
            .flex_row()
            .items_start()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .cursor_pointer()
            .tab_index(tab_index)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                on_toggle(this, cx);
            }))
            .child(div().flex_shrink_0().pt(px(1.)).child(Checkbox::new(
                ElementId::Name(format!("{id}-cb").into()),
                if checked {
                    CheckState::Checked
                } else {
                    CheckState::Unchecked
                },
            )))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        Label::new(title)
                            .size(LabelSize::Small)
                            .weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Label::new(detail)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    ),
            )
    }
}

/// The fixed half of a behaviour toggle: what it says, whether it is on, and
/// where it sits in the tab order. Grouped because the renderer also takes a
/// handler and a context, and seven loose parameters is a call site nobody can
/// read.
struct BehaviourToggle {
    id: &'static str,
    title: SharedString,
    /// What the setting costs, in the user's terms.
    detail: SharedString,
    checked: bool,
    tab_index: isize,
}

/// Fetch `provider`'s catalogue and cache it. Pure I/O with no entity
/// access, so the whole thing runs on the background executor.
async fn fetch_catalog(
    provider: AiProvider,
    client: &std::sync::Arc<dyn gpui::http_client::HttpClient>,
    key: Option<String>,
    endpoint: &AiEndpoint,
) -> Result<Vec<ModelInfo>, String> {
    let models = catalog::fetch_models(provider, client, key.as_deref(), endpoint)
        .await
        .map_err(|error| failure_of(&error).message.translated().to_string())?;
    let envelope = catalog::CachedCatalog {
        schema: catalog::CATALOG_SCHEMA,
        fetched_at: catalog::now_unix(),
        models: models.clone(),
    };
    if let Err(error) = catalog::write_cached(provider, endpoint, &envelope) {
        log::warn!("Failed to cache the {} model list: {}", provider, error);
    }
    Ok(models)
}

/// A picker row for one model, with the facets its filter chips need.
fn model_row(model: &ModelInfo) -> PickerRow {
    let mut row = PickerRow::new(model.id.clone(), model.display_name.clone())
        .trailing(model.trailing_label());
    // The id is what gets sent and what a gateway or a changelog calls the
    // model; a display name alone cannot tell two snapshots of one apart.
    if model.display_name != model.id {
        row = row.secondary(model.id.clone());
    }
    if let Some(badge) = model.tool_support.badge() {
        row = row.badge(badge);
    }
    // Only a model that reports tool support is in the Tools chip. Counting
    // `Unknown` too would make the chip identical to All for every provider
    // that does not report it.
    if model.tool_support == ToolSupport::Supported {
        row = row.facet("tools");
    }
    if model.is_free() {
        row = row.badge(t!("settings.ai.model.free")).facet("free");
    }
    // "Cheap" means under a dollar per million prompt tokens. A provider that
    // reports no pricing is not claimed to be cheap, and a negative BYOK
    // rebate row is not a price anyone pays.
    if model
        .prompt_price_per_mtok
        .is_some_and(|price| (0.0..1.0).contains(&price))
    {
        row = row.facet("cheap");
    }
    row
}

/// How the catalogue on screen was obtained, so "three weeks old" is
/// distinguishable from "shipped with the app".
fn catalog_source_label(source: CatalogSource) -> SharedString {
    match source {
        CatalogSource::Live => t!("settings.ai.catalog.live"),
        CatalogSource::Cache { fetched_at } => {
            let age = catalog::now_unix().saturating_sub(fetched_at).max(0) as u64;
            t!(
                "settings.ai.catalog.cached",
                age = relative_age(std::time::Duration::from_secs(age))
            )
        }
        CatalogSource::Bundled => t!("settings.ai.catalog.bundled"),
    }
}

/// `temperature` moved `step` tenths, kept between 0 and 2. Pure.
fn step_temperature(temperature: f32, step: i32) -> f32 {
    let tenths = (temperature * 10.0).round() as i32 + step;
    tenths.clamp(0, 20) as f32 / 10.0
}

/// Whether `url` is plain `http://` to a private-network host — the case the
/// "send over unencrypted HTTP" opt-in exists for. Pure.
fn url_is_private_http(url: &str) -> bool {
    let url = url.trim();
    let Some(scheme) = url.get(..7) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http://") {
        return false;
    }
    let authority = url[7..].split('/').next().unwrap_or_default();
    !authority.contains('@') && rgitui_ai::is_private_network_host(authority)
}

/// How long ago `verified_at` was, as the page words it.
fn verification_age(verified_at: i64, now: i64) -> SharedString {
    let seconds = now.saturating_sub(verified_at).max(0) as u64;
    relative_age(std::time::Duration::from_secs(seconds))
}

/// The prefix a provider's keys start with, when there is one to name.
fn key_prefix(provider: AiProvider) -> Option<&'static str> {
    match provider {
        AiProvider::Gemini => Some("AIza"),
        AiProvider::OpenAi => Some("sk-"),
        AiProvider::Anthropic => Some("sk-ant-"),
        AiProvider::OpenRouter => Some("sk-or-"),
        // No hint rather than an invented one.
        AiProvider::DeepSeek | AiProvider::Local => None,
    }
}

/// Map a failed connection test onto the sentence that says what to do, from
/// the HTTP status it failed with rather than from words in its text.
fn connection_error_message(
    provider: AiProvider,
    kind: FailureKind,
    detail: SharedString,
) -> SharedString {
    let name = provider.display_name();
    match kind {
        FailureKind::Status(429) => t!("settings.ai.test_rate_limited", provider = name),
        FailureKind::Status(401 | 403) => match key_prefix(provider) {
            Some(prefix) => t!(
                "settings.ai.test_key_rejected_hint",
                provider = name,
                prefix = prefix
            ),
            None => t!("settings.ai.test_key_rejected", provider = name),
        },
        FailureKind::Unreachable => detail,
        FailureKind::Status(_) | FailureKind::Other => {
            t!("settings.ai.test_failed", provider = name, detail = detail)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str) -> ModelInfo {
        ModelInfo {
            id: id.to_string(),
            display_name: id.to_string(),
            context_length: Some(128_000),
            max_output_tokens: Some(4096),
            prompt_price_per_mtok: None,
            completion_price_per_mtok: None,
            tool_support: ToolSupport::Supported,
            emits_text: true,
            is_variant: false,
            created: None,
        }
    }

    #[test]
    fn a_tool_capable_model_lands_in_the_tools_chip() {
        let row = model_row(&model("gpt-5.6-luna"));
        assert!(row.facets.iter().any(|facet| facet == "tools"));
        assert!(row.badges.iter().any(|badge| badge == "Tools"));
    }

    /// Counting `Unknown` in the Tools chip would make it identical to All for
    /// every provider that does not report tool support.
    #[test]
    fn an_unknown_tool_capability_gets_no_badge_and_no_tools_chip() {
        let mut info = model("gemini-3.1-flash-lite");
        info.tool_support = ToolSupport::Unknown;
        let row = model_row(&info);
        assert!(!row.facets.iter().any(|facet| facet == "tools"));
        assert!(row.badges.is_empty());
    }

    #[test]
    fn the_id_that_gets_sent_is_shown_under_a_differing_display_name() {
        let mut info = model("anthropic/claude-sonnet-4.6");
        info.display_name = "Anthropic: Claude Sonnet 4.6".to_string();
        assert_eq!(
            model_row(&info).secondary.as_deref(),
            Some("anthropic/claude-sonnet-4.6")
        );
        // A name that already is the id needs no second line repeating it.
        assert_eq!(model_row(&model("gpt-5.6-luna")).secondary, None);
    }

    #[test]
    fn a_model_with_no_reported_price_is_not_claimed_to_be_cheap() {
        let row = model_row(&model("gpt-5.6-luna"));
        assert!(!row.facets.iter().any(|facet| facet == "cheap"));
    }

    #[test]
    fn cheap_and_free_are_derived_from_reported_pricing() {
        let mut cheap = model("vendor/cheap");
        cheap.prompt_price_per_mtok = Some(0.25);
        cheap.completion_price_per_mtok = Some(1.5);
        let row = model_row(&cheap);
        assert!(row.facets.iter().any(|facet| facet == "cheap"));
        assert!(!row.facets.iter().any(|facet| facet == "free"));

        let mut free = model("vendor/free");
        free.prompt_price_per_mtok = Some(0.0);
        free.completion_price_per_mtok = Some(0.0);
        let row = model_row(&free);
        assert!(row.facets.iter().any(|facet| facet == "free"));
        assert!(row.badges.iter().any(|badge| badge == "Free"));
    }

    #[test]
    fn an_expensive_model_or_a_rebate_price_is_not_in_the_cheap_chip() {
        let mut expensive = model("vendor/opus");
        expensive.prompt_price_per_mtok = Some(15.0);
        assert!(!model_row(&expensive)
            .facets
            .iter()
            .any(|facet| facet == "cheap"));

        let mut rebate = model("vendor/byok-rebate");
        rebate.prompt_price_per_mtok = Some(-0.1);
        assert!(!model_row(&rebate)
            .facets
            .iter()
            .any(|facet| facet == "cheap"));
    }

    #[test]
    fn the_catalogue_source_is_named_so_stale_is_distinguishable_from_bundled() {
        assert_eq!(
            catalog_source_label(CatalogSource::Live),
            "updated just now"
        );
        assert_eq!(
            catalog_source_label(CatalogSource::Bundled),
            "shipped with rgitui"
        );
        let hours_ago = catalog::now_unix() - 3 * 60 * 60;
        assert!(catalog_source_label(CatalogSource::Cache {
            fetched_at: hours_ago
        })
        .contains("h ago"));
    }

    fn detail() -> SharedString {
        "provider text".into()
    }

    #[test]
    fn an_auth_failure_names_the_key_prefix_the_provider_uses() {
        let message =
            connection_error_message(AiProvider::Gemini, FailureKind::Status(401), detail());
        assert!(message.contains("did not accept this key"));
        assert!(message.contains("AIza"));
    }

    #[test]
    fn a_rate_limit_says_it_will_clear_rather_than_looking_permanent() {
        let message =
            connection_error_message(AiProvider::OpenAi, FailureKind::Status(429), detail());
        assert!(message.contains("clears in a minute"));
        // A transient limit must not be reported as a bad key.
        assert!(!message.contains("did not accept"));
    }

    /// The status decides, not the words: a body that happens to mention
    /// "401" no longer reads as a bad key.
    #[test]
    fn text_that_mentions_a_status_is_not_mistaken_for_one() {
        let message = connection_error_message(
            AiProvider::OpenAi,
            FailureKind::Status(500),
            "error 401 in upstream".into(),
        );
        assert!(!message.contains("did not accept"));
        assert!(message.contains("error 401 in upstream"));
    }

    #[test]
    fn a_network_failure_is_passed_through_unchanged() {
        assert_eq!(
            connection_error_message(
                AiProvider::OpenAi,
                FailureKind::Unreachable,
                "Couldn't reach api.openai.com. Check your connection.".into()
            ),
            "Couldn't reach api.openai.com. Check your connection."
        );
    }

    #[test]
    fn deepseek_and_local_get_no_fabricated_key_prefix_hint() {
        for provider in [AiProvider::DeepSeek, AiProvider::Local] {
            let message = connection_error_message(provider, FailureKind::Status(401), detail());
            assert!(message.contains("did not accept this key"));
            assert!(!message.contains("start with"));
        }
    }

    // ── honest connection state ───────────────────────────────────

    /// A stored key used to show a green "Connected" although nothing had
    /// tested it.
    #[test]
    fn a_stored_key_is_only_saved_until_something_verifies_it() {
        let now = 1_000_000;
        assert_eq!(
            derived_connection_state(false, Some(now), now),
            ConnectionState::Unconfigured
        );
        assert_eq!(
            derived_connection_state(true, None, now),
            ConnectionState::KeySaved
        );
        assert_eq!(
            derived_connection_state(true, Some(now - 60), now),
            ConnectionState::Connected
        );
        assert_eq!(
            derived_connection_state(true, Some(now - VERIFICATION_TTL_SECS), now),
            ConnectionState::KeySaved
        );
    }

    #[test]
    fn only_configured_providers_unverified_for_a_day_are_rechecked() {
        let now = 1_000_000;
        assert!(needs_background_check(true, None, now));
        assert!(needs_background_check(
            true,
            Some(now - VERIFICATION_TTL_SECS),
            now
        ));
        assert!(!needs_background_check(true, Some(now - 60), now));
        assert!(!needs_background_check(false, None, now));
    }

    #[test]
    fn temperature_steps_in_tenths_and_stays_in_range() {
        assert_eq!(step_temperature(0.3, 1), 0.4);
        assert_eq!(step_temperature(0.3, -1), 0.2);
        assert_eq!(step_temperature(0.0, -1), 0.0);
        assert_eq!(step_temperature(2.0, 1), 2.0);
        assert_eq!(step_temperature(0.34, 0), 0.3);
    }

    #[test]
    fn the_http_opt_in_is_offered_only_for_a_private_address() {
        assert!(url_is_private_http("http://192.168.1.5:11434/v1"));
        assert!(url_is_private_http("HTTP://nas.local/v1"));
        assert!(!url_is_private_http("http://localhost:11434/v1"));
        assert!(!url_is_private_http("https://192.168.1.5/v1"));
        assert!(!url_is_private_http("http://gw.example.com/v1"));
        assert!(!url_is_private_http("http://user@192.168.1.5/v1"));
        assert!(!url_is_private_http(""));
    }

    #[test]
    fn every_output_limit_offered_is_inside_the_allowed_range() {
        for tokens in OUTPUT_TOKEN_CHOICES {
            assert!(
                (AiMessageOptions::MIN_OUTPUT_TOKENS..=AiMessageOptions::MAX_OUTPUT_TOKENS)
                    .contains(&tokens)
            );
        }
        assert!(OUTPUT_TOKEN_CHOICES.contains(&AiMessageOptions::default().max_output_tokens));
    }
}
