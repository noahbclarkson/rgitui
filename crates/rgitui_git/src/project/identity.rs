//! Who git commits as, and what it authenticates with: `user.name` and
//! `user.email` in git config, the SSH public keys in `~/.ssh`, and the
//! credential helper.
//!
//! Identity is read and written through `git config`, so the result is
//! exactly what `git commit` on the command line would use. Everything here
//! touches the filesystem or runs git, so callers run it off the UI thread.

use anyhow::{Context as _, Result};
use base64::Engine as _;
use git2::Repository;
use rgitui_i18n::msg;
use sha2::Digest as _;
use std::path::{Path, PathBuf};

use super::failure::{failure, OperationFailure};

/// Which file "global" git config means.
#[derive(Debug, Clone, Copy)]
pub enum GlobalConfig<'a> {
    /// The user's own, as `git config --global` finds it.
    User,
    /// A specific file, so tests never touch the user's config.
    File(&'a Path),
}

impl GlobalConfig<'_> {
    fn scope_args(&self) -> Vec<String> {
        match self {
            GlobalConfig::User => vec!["--global".to_string()],
            GlobalConfig::File(path) => {
                vec!["--file".to_string(), path.to_string_lossy().into_owned()]
            }
        }
    }
}

/// A name and email as one config scope sets them; either may be unset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    pub name: Option<String>,
    pub email: Option<String>,
}

impl Identity {
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.email.is_none()
    }
}

/// The identity in global config, and the override in one repository's own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityInfo {
    pub global: Identity,
    /// The repository's `.git/config`; empty when it inherits the global one.
    pub repository: Option<Identity>,
}

fn git_config_get(cwd: Option<&Path>, scope: &[String], key: &str) -> Result<Option<String>> {
    let mut cmd = super::git_command();
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let output = cmd
        .arg("config")
        .args(scope)
        .args(["--get", key])
        .output()
        .context("Failed to run git config")?;
    // Exit status 1 means the key is not set; anything else is an error.
    match output.status.code() {
        Some(0) => Ok(
            Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
                .filter(|value| !value.is_empty()),
        ),
        Some(1) => Ok(None),
        _ => anyhow::bail!(
            "git config --get {key} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

fn git_config_set(cwd: Option<&Path>, scope: &[String], key: &str, value: &str) -> Result<()> {
    let mut cmd = super::git_command();
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    let value = value.trim();
    cmd.arg("config").args(scope);
    if value.is_empty() {
        cmd.args(["--unset-all", key]);
    } else {
        cmd.args([key, value]);
    }
    let output = cmd.output().context("Failed to run git config")?;
    // Unsetting a key that is not set exits with 5; there is nothing to do.
    if output.status.success() || (value.is_empty() && output.status.code() == Some(5)) {
        Ok(())
    } else {
        anyhow::bail!(
            "git config {key} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

fn read_scope(cwd: Option<&Path>, scope: &[String]) -> Result<Identity> {
    Ok(Identity {
        name: git_config_get(cwd, scope, "user.name")?,
        email: git_config_get(cwd, scope, "user.email")?,
    })
}

/// The global identity, and `repo`'s own override when one is given.
pub fn read_identity(global: GlobalConfig<'_>, repo: Option<&Path>) -> Result<IdentityInfo> {
    let global_identity = read_scope(None, &global.scope_args())?;
    let repository = match repo {
        Some(repo) => Some(read_scope(Some(repo), &["--local".to_string()])?),
        None => None,
    };
    Ok(IdentityInfo {
        global: global_identity,
        repository,
    })
}

/// Set the global `user.name` and `user.email`. A blank value unsets it.
pub fn write_global_identity(global: GlobalConfig<'_>, name: &str, email: &str) -> Result<()> {
    let scope = global.scope_args();
    git_config_set(None, &scope, "user.name", name)?;
    git_config_set(None, &scope, "user.email", email)
}

/// Give `repo` its own identity, or with `None` remove its override so it
/// inherits the global one.
pub fn write_repository_identity(repo: &Path, identity: Option<(&str, &str)>) -> Result<()> {
    let scope = ["--local".to_string()];
    let (name, email) = identity.unwrap_or(("", ""));
    git_config_set(Some(repo), &scope, "user.name", name)?;
    git_config_set(Some(repo), &scope, "user.email", email)
}

/// GitHub's private commit email for an account: `ID+login@…` for accounts
/// made since July 2017 (the id is what keeps it stable across renames), the
/// bare login otherwise.
pub fn github_noreply_email(login: &str, user_id: Option<u64>) -> String {
    match user_id {
        Some(id) => format!("{id}+{login}@users.noreply.github.com"),
        None => format!("{login}@users.noreply.github.com"),
    }
}

/// The name and email `config` gives, when both are set and non-blank.
pub(crate) fn identity_from_config(config: &git2::Config) -> Option<(String, String)> {
    let value = |key: &str| {
        config
            .get_string(key)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    Some((value("user.name")?, value("user.email")?))
}

/// The signature to commit as, or a typed "identity not set" failure the
/// workspace turns into a way to set one. libgit2's own error for this names
/// a config key in a sentence no one acts on.
pub(crate) fn commit_signature(repo: &Repository) -> Result<git2::Signature<'static>> {
    if identity_from_config(&repo.config()?).is_none() {
        return Err(failure(
            OperationFailure::IdentityMissing,
            msg!("git.error.identity_missing"),
        ));
    }
    Ok(repo.signature()?.to_owned())
}

/// The credential helpers git would ask for HTTPS credentials, in order.
pub fn credential_helpers(repo: Option<&Path>) -> Result<Vec<String>> {
    let mut cmd = super::git_command();
    if let Some(repo) = repo {
        cmd.current_dir(repo);
    }
    let output = cmd
        .args(["config", "--get-all", "credential.helper"])
        .output()
        .context("Failed to run git config")?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

/// An SSH public key found in `~/.ssh`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshPublicKey {
    pub path: PathBuf,
    /// `ssh-ed25519`, `ssh-rsa`, `ecdsa-sha2-nistp256`, ...
    pub key_type: String,
    pub comment: Option<String>,
    /// `SHA256:…`, as `ssh-keygen -l` prints it.
    pub fingerprint: Option<String>,
    /// The `.pub` file's contents, for copying.
    pub public_key: String,
    /// The private key sits next to it, so ssh can use it without the agent.
    pub has_private_key: bool,
}

/// The type, base64 key blob and comment of an OpenSSH public key line.
pub fn parse_ssh_public_key(line: &str) -> Option<(String, String, Option<String>)> {
    let mut parts = line.split_whitespace();
    let key_type = parts.next()?.to_string();
    let blob = parts.next()?.to_string();
    let comment = parts.collect::<Vec<_>>().join(" ");
    Some((key_type, blob, Some(comment).filter(|c| !c.is_empty())))
}

/// The `SHA256:` fingerprint of a base64 key blob, as `ssh-keygen -l` shows it.
pub fn ssh_fingerprint(blob_base64: &str) -> Option<String> {
    let blob = base64::engine::general_purpose::STANDARD
        .decode(blob_base64)
        .ok()?;
    let digest = sha2::Sha256::digest(&blob);
    Some(format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
    ))
}

/// The user's `~/.ssh`.
pub fn default_ssh_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".ssh"))
}

/// Every readable `*.pub` key in `dir`, sorted by file name.
pub fn list_ssh_public_keys(dir: &Path) -> Vec<SshPublicKey> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut keys: Vec<SshPublicKey> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "pub"))
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            let line = text.lines().find(|line| !line.trim().is_empty())?.trim();
            let (key_type, blob, comment) = parse_ssh_public_key(line)?;
            Some(SshPublicKey {
                has_private_key: path.with_extension("").is_file(),
                fingerprint: ssh_fingerprint(&blob),
                public_key: line.to_string(),
                key_type,
                comment,
                path,
            })
        })
        .collect();
    keys.sort_by(|a, b| a.path.cmp(&b.path));
    keys
}

/// The private key ssh offers first when nothing chooses one: OpenSSH tries
/// `id_rsa`, `id_ecdsa`, `id_ecdsa_sk`, `id_ed25519` and `id_ed25519_sk`, in
/// that order.
pub fn default_ssh_identity(dir: &Path) -> Option<PathBuf> {
    [
        "id_rsa",
        "id_ecdsa",
        "id_ecdsa_sk",
        "id_ed25519",
        "id_ed25519_sk",
    ]
    .iter()
    .map(|name| dir.join(name))
    .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgitui_test_support::TempRepo;

    #[test]
    fn the_global_identity_is_read_and_written_through_git_config() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gitconfig");
        let global = GlobalConfig::File(&file);

        assert_eq!(
            read_identity(global, None).unwrap().global,
            Identity::default()
        );

        write_global_identity(global, "Ada Lovelace", "ada@example.com").unwrap();
        assert_eq!(
            read_identity(global, None).unwrap().global,
            Identity {
                name: Some("Ada Lovelace".into()),
                email: Some("ada@example.com".into()),
            }
        );

        write_global_identity(global, "Ada Lovelace", "").unwrap();
        assert_eq!(read_identity(global, None).unwrap().global.email, None);
    }

    #[test]
    fn a_repository_override_can_be_set_and_removed() {
        let repo = TempRepo::init();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gitconfig");
        let global = GlobalConfig::File(&file);

        // TempRepo configures its own identity, which is an override.
        let info = read_identity(global, Some(repo.path())).unwrap();
        assert_eq!(
            info.repository.unwrap().name.as_deref(),
            Some(TempRepo::AUTHOR_NAME)
        );

        write_repository_identity(repo.path(), Some(("Work Me", "me@work.example"))).unwrap();
        let info = read_identity(global, Some(repo.path())).unwrap();
        assert_eq!(
            info.repository.unwrap().email.as_deref(),
            Some("me@work.example")
        );

        write_repository_identity(repo.path(), None).unwrap();
        let info = read_identity(global, Some(repo.path())).unwrap();
        assert!(info.repository.unwrap().is_empty());
        // Removing an override that is already gone is not an error.
        write_repository_identity(repo.path(), None).unwrap();
    }

    #[test]
    fn an_unset_identity_is_recognised_from_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, "[user]\n\tname = Ada\n").unwrap();
        let config = git2::Config::open(&path).unwrap();
        assert_eq!(identity_from_config(&config), None);

        std::fs::write(&path, "[user]\n\tname = Ada\n\temail = \" \"\n").unwrap();
        let config = git2::Config::open(&path).unwrap();
        assert_eq!(identity_from_config(&config), None);

        std::fs::write(&path, "[user]\n\tname = Ada\n\temail = ada@example.com\n").unwrap();
        let config = git2::Config::open(&path).unwrap();
        assert_eq!(
            identity_from_config(&config),
            Some(("Ada".to_string(), "ada@example.com".to_string()))
        );
    }

    #[test]
    fn noreply_addresses_follow_githubs_two_forms() {
        assert_eq!(
            github_noreply_email("octocat", Some(583231)),
            "583231+octocat@users.noreply.github.com"
        );
        assert_eq!(
            github_noreply_email("octocat", None),
            "octocat@users.noreply.github.com"
        );
    }

    #[test]
    fn public_keys_are_listed_with_their_fingerprints() {
        let dir = tempfile::tempdir().unwrap();
        // The fingerprint ssh-keygen -l prints for this key.
        let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEHENb2IRO0KdyDc021u5lXP9r4Y+QZ5V6k85dCUVnHQ me@laptop";
        std::fs::write(dir.path().join("id_ed25519.pub"), format!("{key}\n")).unwrap();
        std::fs::write(dir.path().join("id_ed25519"), "private").unwrap();
        std::fs::write(dir.path().join("work.pub"), "ssh-rsa AAAAB3NzaC1yc2E=\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "not a key").unwrap();
        std::fs::write(dir.path().join("broken.pub"), "\n\n").unwrap();

        let keys = list_ssh_public_keys(dir.path());
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].key_type, "ssh-ed25519");
        assert_eq!(keys[0].comment.as_deref(), Some("me@laptop"));
        assert_eq!(keys[0].public_key, key);
        assert!(keys[0].has_private_key);
        assert_eq!(
            keys[0].fingerprint.as_deref(),
            Some("SHA256:lbbyO0Pufnvaimwidq2YN3YUeg6jXmSmhfPNzVYDfNM")
        );
        assert_eq!(keys[1].key_type, "ssh-rsa");
        assert_eq!(keys[1].comment, None);
        assert!(!keys[1].has_private_key);
    }

    #[test]
    fn a_missing_ssh_directory_lists_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list_ssh_public_keys(&dir.path().join("absent")).is_empty());
        assert_eq!(default_ssh_identity(&dir.path().join("absent")), None);
    }

    #[test]
    fn ssh_offers_keys_in_its_own_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("id_ed25519"), "k").unwrap();
        assert_eq!(
            default_ssh_identity(dir.path()),
            Some(dir.path().join("id_ed25519"))
        );
        std::fs::write(dir.path().join("id_rsa"), "k").unwrap();
        assert_eq!(
            default_ssh_identity(dir.path()),
            Some(dir.path().join("id_rsa"))
        );
    }
}
