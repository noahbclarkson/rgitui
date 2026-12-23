//! What went wrong with the settings file or the keyring, in the user's words.

use gpui::{BorrowAppContext, Context, SharedString};
use rgitui_i18n::t;
use rgitui_settings::{AiProvider, LoadWarning, SecretError, SettingsState};

use crate::toast::ToastKind;
use crate::Workspace;

/// Why a key or token could not be saved or removed, and what to do about it.
pub(crate) fn secret_error_text(error: &SecretError) -> SharedString {
    match error {
        SecretError::NoStore => t!("settings.keyring.none"),
        SecretError::Refused(error) => t!("settings.keyring.refused", error = error.clone()),
        SecretError::Other(error) => t!("settings.keyring.failed", error = error.clone()),
    }
}

fn load_warning_text(warning: &LoadWarning) -> SharedString {
    match warning {
        LoadWarning::InvalidValues(settings) => {
            t!(
                "settings.load.invalid_values",
                settings = settings.join(", ")
            )
        }
        LoadWarning::UnknownAiProvider { value, using } => t!(
            "settings.load.unknown_ai_provider",
            value = value.clone(),
            provider = AiProvider::from_id(using)
                .map(|provider| provider.display_name())
                .unwrap_or(*using)
        ),
        LoadWarning::Corrupt {
            backup: Some(backup),
        } => t!(
            "settings.load.corrupt",
            backup = backup
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        ),
        LoadWarning::Corrupt { backup: None } => t!("settings.load.corrupt_in_place"),
        LoadWarning::Unreadable { path, error } => t!(
            "settings.load.unreadable",
            path = path.display().to_string(),
            error = error.clone()
        ),
        LoadWarning::SecretsLeftInFile(error) => t!(
            "settings.load.secrets_in_file",
            reason = secret_error_text(error)
        ),
    }
}

impl Workspace {
    /// Tell the user what was wrong with the settings file at startup, once.
    pub fn show_settings_problems(&mut self, cx: &mut Context<Self>) {
        let warnings = cx.update_global::<SettingsState, _>(|state, _| state.take_warnings());
        for warning in warnings {
            self.show_toast(load_warning_text(&warning), ToastKind::Error, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_names_what_it_is_about() {
        let text = load_warning_text(&LoadWarning::InvalidValues(vec![
            "font_size".into(),
            "ai.enabled".into(),
        ]));
        assert!(text.contains("font_size, ai.enabled"), "{text}");
        let text = load_warning_text(&LoadWarning::Corrupt {
            backup: Some("/config/settings.json.corrupt-1".into()),
        });
        assert!(text.contains("settings.json.corrupt-1"), "{text}");
        let text = load_warning_text(&LoadWarning::UnknownAiProvider {
            value: "llamacorp".into(),
            using: AiProvider::Gemini.id(),
        });
        assert!(
            text.contains("llamacorp") && text.contains(AiProvider::Gemini.display_name()),
            "{text}"
        );
    }
}
