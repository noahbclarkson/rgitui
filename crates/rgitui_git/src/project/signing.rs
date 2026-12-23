//! Commit signing: which key and program sign a commit, resolved the way git
//! resolves them, and running that program over a commit buffer.
//!
//! The choice is the settings' [`SigningMode`] layered over git's own config
//! (`commit.gpgsign`, `gpg.format`, `user.signingkey`, `gpg.program`,
//! `gpg.ssh.program`), so someone who signs everywhere with git signs here too.
//! Every commit rgitui writes — ordinary, amended or merge — goes through
//! [`sign_buffer`].

use anyhow::{Context as _, Result};
use rgitui_i18n::{msg, Message};
use rgitui_settings::SigningMode;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::messages::error;

/// The signature formats git knows, as `gpg.format` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureFormat {
    OpenPgp,
    X509,
    Ssh,
}

impl SignatureFormat {
    fn from_config(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("ssh") => SignatureFormat::Ssh,
            Some(value) if value.eq_ignore_ascii_case("x509") => SignatureFormat::X509,
            _ => SignatureFormat::OpenPgp,
        }
    }

    /// The value of `gpg.format` that means this format.
    pub(crate) fn config_name(self) -> &'static str {
        match self {
            SignatureFormat::OpenPgp => "openpgp",
            SignatureFormat::X509 => "x509",
            SignatureFormat::Ssh => "ssh",
        }
    }
}

/// The signing settings in git's config, as read from one repository (or the
/// global config when there is none).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitSigningConfig {
    /// `commit.gpgsign`.
    pub sign_commits: bool,
    /// `gpg.format`.
    pub format: Option<String>,
    /// `user.signingkey`.
    pub signing_key: Option<String>,
    /// `gpg.program`, and `gpg.openpgp.program` which outranks it.
    pub gpg_program: Option<String>,
    pub openpgp_program: Option<String>,
    /// `gpg.x509.program`.
    pub x509_program: Option<String>,
    /// `gpg.ssh.program`.
    pub ssh_program: Option<String>,
}

impl GitSigningConfig {
    pub fn read(config: &git2::Config) -> Self {
        let text = |name: &str| {
            config
                .get_string(name)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        Self {
            sign_commits: config.get_bool("commit.gpgsign").unwrap_or(false),
            format: text("gpg.format"),
            signing_key: text("user.signingkey"),
            gpg_program: text("gpg.program"),
            openpgp_program: text("gpg.openpgp.program"),
            x509_program: text("gpg.x509.program"),
            ssh_program: text("gpg.ssh.program"),
        }
    }

    /// The config `repo_path` sees, or the global and system config when
    /// there is no repository.
    pub fn load(repo_path: Option<&Path>) -> Result<Self> {
        let config = match repo_path {
            Some(path) => git2::Repository::open(path)?.config()?,
            None => git2::Config::open_default()?,
        };
        Ok(Self::read(&config))
    }

    fn program_for(&self, format: SignatureFormat) -> String {
        match format {
            SignatureFormat::OpenPgp => self
                .openpgp_program
                .clone()
                .or_else(|| self.gpg_program.clone())
                .unwrap_or_else(|| "gpg".to_string()),
            SignatureFormat::X509 => self
                .x509_program
                .clone()
                .unwrap_or_else(|| "gpgsm".to_string()),
            SignatureFormat::Ssh => self
                .ssh_program
                .clone()
                .unwrap_or_else(|| "ssh-keygen".to_string()),
        }
    }
}

/// How to sign one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignPlan {
    pub format: SignatureFormat,
    pub program: String,
    /// The key to sign with; `None` lets the program use its default.
    pub key: Option<String>,
}

/// Whether and how to sign, from the settings' mode and key over git's config.
/// `None` means the commit is not signed.
pub fn resolve_sign_plan(
    mode: SigningMode,
    key_override: Option<&str>,
    config: &GitSigningConfig,
) -> Option<SignPlan> {
    let format = match mode {
        SigningMode::Off => return None,
        SigningMode::FollowGitConfig if !config.sign_commits => return None,
        SigningMode::FollowGitConfig => SignatureFormat::from_config(config.format.as_deref()),
        SigningMode::Gpg => SignatureFormat::OpenPgp,
        SigningMode::Ssh => SignatureFormat::Ssh,
    };
    // `user.signingkey` names a key in the format git config chose; it means
    // nothing to a different program.
    let config_key = config
        .signing_key
        .clone()
        .filter(|_| SignatureFormat::from_config(config.format.as_deref()) == format);
    let key = key_override
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .or(config_key);
    Some(SignPlan {
        format,
        program: config.program_for(format),
        key,
    })
}

/// The arguments for `gpg` (or `gpgsm`) to make a detached, armoured
/// signature of standard input, as git runs it.
pub fn gpg_sign_args(key: Option<&str>) -> Vec<String> {
    let mut args = vec!["--status-fd=2".to_string()];
    match key {
        Some(key) => {
            args.push("-bsau".to_string());
            args.push(key.to_string());
        }
        None => args.push("-bsa".to_string()),
    }
    args
}

/// An SSH signing key as `user.signingkey` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshKey {
    /// A path to a private key, or to a public key whose private half is in
    /// the agent.
    File(PathBuf),
    /// The public key itself (`key::ssh-ed25519 AAAA…`); the agent holds the
    /// private half.
    Literal(String),
}

impl SshKey {
    pub fn parse(value: &str) -> Self {
        let value = value.trim();
        if let Some(literal) = value.strip_prefix("key::") {
            return SshKey::Literal(literal.trim().to_string());
        }
        // Git still accepts a bare literal key, from before `key::`.
        if value.starts_with("ssh-") || value.starts_with("ecdsa-") || value.starts_with("sk-") {
            return SshKey::Literal(value.to_string());
        }
        SshKey::File(expand_home(value))
    }
}

/// `~/…` against the home directory, as git expands config paths.
pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => dirs::home_dir()
            .map(|home| home.join(rest))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

/// The arguments for `ssh-keygen` to sign standard input in git's namespace
/// with the key in `key_file`. `in_agent` says the file holds a public key
/// whose private half is in the agent.
pub fn ssh_sign_args(key_file: &Path, in_agent: bool) -> Vec<String> {
    let mut args = vec![
        "-Y".to_string(),
        "sign".to_string(),
        "-n".to_string(),
        "git".to_string(),
    ];
    if in_agent {
        args.push("-U".to_string());
    }
    args.push("-f".to_string());
    args.push(key_file.to_string_lossy().into_owned());
    args
}

fn command(program: &str) -> Command {
    #[cfg(target_os = "windows")]
    let cmd = {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(program);
        cmd.creation_flags(0x08000000);
        cmd
    };
    #[cfg(not(target_os = "windows"))]
    let cmd = Command::new(program);
    cmd
}

/// Sign `buffer` as `plan` says, returning the armoured signature git stores
/// in the commit's `gpgsig` header.
pub fn sign_buffer(plan: &SignPlan, buffer: &[u8]) -> Result<String> {
    // Holds a literal SSH key in a file for as long as ssh-keygen needs it.
    let mut literal_key_file = None;
    let args = match plan.format {
        SignatureFormat::OpenPgp | SignatureFormat::X509 => gpg_sign_args(plan.key.as_deref()),
        SignatureFormat::Ssh => {
            let Some(key) = plan.key.as_deref() else {
                return Err(error(msg!("git.signing.no_ssh_key")));
            };
            match SshKey::parse(key) {
                SshKey::File(path) => ssh_sign_args(&path, false),
                SshKey::Literal(literal) => {
                    let mut file = tempfile::NamedTempFile::new()?;
                    writeln!(file, "{literal}")?;
                    let args = ssh_sign_args(file.path(), true);
                    literal_key_file = Some(file);
                    args
                }
            }
        }
    };

    let mut child = command(&plan.program)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|spawn_error| {
            error(msg!(
                "git.signing.start_failed",
                program = &plan.program,
                error = spawn_error.to_string()
            ))
        })?;
    {
        let mut stdin = child.stdin.take().context("signing program has no stdin")?;
        // A program that fails before reading closes its end early; its own
        // error output says why, so a broken pipe here is not the story.
        let _ = stdin.write_all(buffer);
    }
    let output = child.wait_with_output()?;
    drop(literal_key_file);

    let signature = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(error(msg!(
            "git.signing.failed",
            program = &plan.program,
            output = signing_error_detail(&detail)
        )));
    }
    if signature.trim().is_empty() {
        return Err(error(msg!(
            "git.signing.no_signature",
            program = &plan.program
        )));
    }
    Ok(signature)
}

/// GPG's error output without its `[GNUPG:]` status lines, which `--status-fd`
/// sends to the same stream.
fn signing_error_detail(stderr: &str) -> Message {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| !line.starts_with("[GNUPG:]"))
        .collect();
    let detail = lines.join("\n").trim().to_string();
    if detail.is_empty() {
        Message::verbatim(stderr.trim().to_string())
    } else {
        Message::verbatim(detail)
    }
}

/// Sign a throwaway buffer exactly as a commit would be, so a broken setup
/// shows its real error before anyone commits. Returns the plan used, or
/// `None` when nothing would be signed; the error is what a commit would
/// have failed with.
pub fn test_signing(
    repo_path: Option<&Path>,
    mode: SigningMode,
    key_override: Option<&str>,
) -> Result<Option<SignPlan>, Message> {
    let run = || -> Result<Option<SignPlan>> {
        let config = GitSigningConfig::load(repo_path)?;
        let Some(plan) = resolve_sign_plan(mode, key_override, &config) else {
            return Ok(None);
        };
        sign_buffer(&plan, b"rgitui signing test\n")?;
        Ok(Some(plan))
    };
    run().map_err(|error| super::messages::error_message(&error))
}

/// A secret key GPG can sign with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpgSecretKey {
    /// The 16-hex-digit long key id.
    pub key_id: String,
    pub fingerprint: Option<String>,
    /// The primary user id, `Name <email>`.
    pub user_id: Option<String>,
    /// Revoked, expired or disabled, so GPG will refuse to sign with it.
    pub unusable: bool,
}

/// Parse `gpg --list-secret-keys --with-colons`.
///
/// Each `sec` record starts a key; the `fpr` and `uid` records after it belong
/// to it until the next `sec`. `ssb` subkeys are skipped, along with their
/// fingerprints.
pub fn parse_gpg_secret_keys(output: &str) -> Vec<GpgSecretKey> {
    let mut keys: Vec<GpgSecretKey> = Vec::new();
    let mut in_primary = false;
    for line in output.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        match fields.first().copied() {
            Some("sec") => {
                let validity = fields.get(1).copied().unwrap_or("");
                let capabilities = fields.get(11).copied().unwrap_or("");
                keys.push(GpgSecretKey {
                    key_id: fields.get(4).copied().unwrap_or("").to_string(),
                    fingerprint: None,
                    user_id: None,
                    unusable: matches!(validity, "r" | "e" | "d")
                        || (!capabilities.is_empty() && !capabilities.contains('S')),
                });
                in_primary = true;
            }
            Some("ssb") => in_primary = false,
            Some("fpr") if in_primary => {
                if let Some(key) = keys.last_mut() {
                    if key.fingerprint.is_none() {
                        key.fingerprint = fields
                            .get(9)
                            .map(|fpr| fpr.to_string())
                            .filter(|fpr| !fpr.is_empty());
                    }
                }
            }
            Some("uid") => {
                if let Some(key) = keys.last_mut() {
                    let revoked = matches!(fields.get(1).copied(), Some("r"));
                    if key.user_id.is_none() && !revoked {
                        key.user_id = fields
                            .get(9)
                            .map(|uid| unescape_colons(uid))
                            .filter(|uid| !uid.is_empty());
                    }
                }
            }
            _ => {}
        }
    }
    keys.retain(|key| !key.key_id.is_empty());
    keys
}

/// GPG escapes `:` in colon-listing fields as `\x3a`.
fn unescape_colons(field: &str) -> String {
    field.replace("\\x3a", ":")
}

/// The secret keys `program` (GPG) holds.
pub fn list_gpg_secret_keys(program: &str) -> Result<Vec<GpgSecretKey>, Message> {
    let output = command(program)
        .args(["--list-secret-keys", "--with-colons"])
        .stdin(Stdio::null())
        .output()
        .map_err(|spawn_error| {
            msg!(
                "git.signing.start_failed",
                program = program,
                error = spawn_error.to_string()
            )
        })?;
    Ok(parse_gpg_secret_keys(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> GitSigningConfig {
        GitSigningConfig::default()
    }

    #[test]
    fn off_never_signs_whatever_git_says() {
        let config = GitSigningConfig {
            sign_commits: true,
            ..config()
        };
        assert_eq!(resolve_sign_plan(SigningMode::Off, None, &config), None);
    }

    #[test]
    fn following_git_signs_only_when_commit_gpgsign_is_set() {
        assert_eq!(
            resolve_sign_plan(SigningMode::FollowGitConfig, None, &config()),
            None
        );
        let config = GitSigningConfig {
            sign_commits: true,
            signing_key: Some("ABCDEF0123456789".into()),
            ..config()
        };
        assert_eq!(
            resolve_sign_plan(SigningMode::FollowGitConfig, None, &config),
            Some(SignPlan {
                format: SignatureFormat::OpenPgp,
                program: "gpg".into(),
                key: Some("ABCDEF0123456789".into()),
            })
        );
    }

    #[test]
    fn following_git_uses_its_format_and_program() {
        let config = GitSigningConfig {
            sign_commits: true,
            format: Some("ssh".into()),
            signing_key: Some("~/.ssh/id_ed25519.pub".into()),
            ssh_program: Some("/opt/ssh-keygen".into()),
            gpg_program: Some("gpg2".into()),
            ..config()
        };
        let plan = resolve_sign_plan(SigningMode::FollowGitConfig, None, &config).unwrap();
        assert_eq!(plan.format, SignatureFormat::Ssh);
        assert_eq!(plan.program, "/opt/ssh-keygen");
        assert_eq!(plan.key.as_deref(), Some("~/.ssh/id_ed25519.pub"));

        let x509 = GitSigningConfig {
            sign_commits: true,
            format: Some("x509".into()),
            ..GitSigningConfig::default()
        };
        let plan = resolve_sign_plan(SigningMode::FollowGitConfig, None, &x509).unwrap();
        assert_eq!(plan.format, SignatureFormat::X509);
        assert_eq!(plan.program, "gpgsm");
    }

    #[test]
    fn openpgp_program_outranks_gpg_program() {
        let config = GitSigningConfig {
            gpg_program: Some("gpg2".into()),
            openpgp_program: Some("C:/Tools/gpg.exe".into()),
            ..config()
        };
        let plan = resolve_sign_plan(SigningMode::Gpg, None, &config).unwrap();
        assert_eq!(plan.program, "C:/Tools/gpg.exe");
    }

    #[test]
    fn an_empty_key_leaves_the_choice_to_git_or_gpg() {
        let plan = resolve_sign_plan(SigningMode::Gpg, Some("  "), &config()).unwrap();
        assert_eq!(plan.key, None);
        assert_eq!(gpg_sign_args(None), vec!["--status-fd=2", "-bsa"]);
    }

    #[test]
    fn the_settings_key_outranks_user_signingkey() {
        let config = GitSigningConfig {
            signing_key: Some("FROMCONFIG".into()),
            ..config()
        };
        let plan = resolve_sign_plan(SigningMode::Gpg, Some("FROMSETTINGS"), &config).unwrap();
        assert_eq!(plan.key.as_deref(), Some("FROMSETTINGS"));
        assert_eq!(
            gpg_sign_args(plan.key.as_deref()),
            vec!["--status-fd=2", "-bsau", "FROMSETTINGS"]
        );
    }

    #[test]
    fn a_gpg_signing_key_is_not_offered_to_ssh() {
        let config = GitSigningConfig {
            signing_key: Some("ABCDEF0123456789".into()),
            ..config()
        };
        let plan = resolve_sign_plan(SigningMode::Ssh, None, &config).unwrap();
        assert_eq!(plan.key, None);
        assert_eq!(plan.program, "ssh-keygen");
    }

    #[test]
    fn ssh_without_a_key_says_so_before_running_anything() {
        let plan = SignPlan {
            format: SignatureFormat::Ssh,
            program: "program-that-does-not-exist".into(),
            key: None,
        };
        let message = super::super::messages::error_message(&sign_buffer(&plan, b"x").unwrap_err());
        assert_eq!(message, msg!("git.signing.no_ssh_key"));
    }

    #[test]
    fn a_missing_program_is_named_in_the_error() {
        let plan = SignPlan {
            format: SignatureFormat::OpenPgp,
            program: "rgitui-no-such-gpg".into(),
            key: None,
        };
        let text = sign_buffer(&plan, b"x").unwrap_err().to_string();
        assert!(text.contains("rgitui-no-such-gpg"), "got {text:?}");
    }

    #[test]
    fn ssh_keys_are_read_as_git_reads_them() {
        assert_eq!(
            SshKey::parse("key::ssh-ed25519 AAAAC3Nza me@host"),
            SshKey::Literal("ssh-ed25519 AAAAC3Nza me@host".into())
        );
        assert_eq!(
            SshKey::parse("ssh-ed25519 AAAAC3Nza"),
            SshKey::Literal("ssh-ed25519 AAAAC3Nza".into())
        );
        assert_eq!(
            SshKey::parse("/keys/id_ed25519"),
            SshKey::File(PathBuf::from("/keys/id_ed25519"))
        );
        if let Some(home) = dirs::home_dir() {
            assert_eq!(
                SshKey::parse("~/.ssh/id_ed25519.pub"),
                SshKey::File(home.join(".ssh/id_ed25519.pub"))
            );
        }
    }

    #[test]
    fn ssh_signing_uses_gits_namespace_and_the_agent_for_literal_keys() {
        assert_eq!(
            ssh_sign_args(Path::new("/k/id"), false),
            vec!["-Y", "sign", "-n", "git", "-f", "/k/id"]
        );
        assert_eq!(
            ssh_sign_args(Path::new("/tmp/key"), true),
            vec!["-Y", "sign", "-n", "git", "-U", "-f", "/tmp/key"]
        );
    }

    #[test]
    fn gpg_status_lines_are_left_out_of_the_error() {
        let stderr = "[GNUPG:] KEY_CONSIDERED ABC 2\ngpg: signing failed: No secret key\n[GNUPG:] FAILURE sign 17";
        assert_eq!(
            signing_error_detail(stderr),
            Message::verbatim("gpg: signing failed: No secret key")
        );
    }

    #[test]
    fn secret_keys_are_read_from_the_colon_listing() {
        let listing = "\
sec:u:255:22:AAAABBBBCCCCDDDD:1700000000:::u:::scESC:::+:::ed25519:::0:
fpr:::::::::0123456789ABCDEF0123AAAABBBBCCCCDDDD:
grp:::::::::ABCDEF:
uid:u::::1700000000::HASH::Ada Lovelace <ada@example.com>::::::::::0:
uid:r::::1600000000::HASH::Old Name <old@example.com>::::::::::0:
ssb:u:255:18:EEEEFFFF00001111:1700000000::::::e:::+:::cv25519::
fpr:::::::::SUBKEYFINGERPRINT:
sec:e:4096:1:1111222233334444:1500000000:1600000000::u:::sc:::+:::::0:
fpr:::::::::FFFF1111222233334444:
uid:e::::1500000000::HASH::Expired \\x3a Key <x@example.com>::::::::::0:
";
        let keys = parse_gpg_secret_keys(listing);
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].key_id, "AAAABBBBCCCCDDDD");
        assert_eq!(
            keys[0].fingerprint.as_deref(),
            Some("0123456789ABCDEF0123AAAABBBBCCCCDDDD")
        );
        assert_eq!(
            keys[0].user_id.as_deref(),
            Some("Ada Lovelace <ada@example.com>")
        );
        assert!(!keys[0].unusable);
        assert!(keys[1].unusable, "an expired key cannot sign");
        assert_eq!(
            keys[1].user_id.as_deref(),
            Some("Expired : Key <x@example.com>")
        );
    }

    #[test]
    fn a_key_without_the_sign_capability_is_unusable() {
        let keys = parse_gpg_secret_keys("sec:u:255:22:AAAABBBBCCCCDDDD:1::::::e:::+:::::0:\n");
        assert!(keys[0].unusable);
    }
}
