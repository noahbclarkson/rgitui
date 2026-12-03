use anyhow::{Context as _, Result};
use rgitui_i18n::Message;
use rgitui_settings::{current_git_auth_runtime, GitAuthRuntime, GitProviderRuntime};

use super::argsafe::sh_quote;
use super::failure::{failure, AuthFailure, AuthFailureReason, AuthTransport, OperationFailure};
use std::path::Path;
use std::process::Command;

/// Run a git network command via system git.
///
/// If the command fails with an SSH auth error and HTTPS credentials are
/// available (provider token, system credential helper like `gh`), the
/// command is automatically retried with SSH-to-HTTPS URL rewriting.
///
/// A failure caused by credentials carries an [`AuthFailure`] naming the host
/// and what went wrong; its text is still git's own output.
pub(crate) fn run_git_network_command(repo_path: &Path, args: &[&str]) -> Result<Option<String>> {
    let auth = current_git_auth_runtime();
    let remote_url = resolve_remote_url(repo_path, args);

    // --- First attempt: run as-is (with SSH key / HTTPS token if configured) ---
    let result = run_git_command(repo_path, args, &auth, &remote_url, false);

    // --- If SSH auth failed, retry with HTTPS rewriting ---
    let (result, effective_url) = match result {
        Err(e) if is_ssh_auth_error(&e.to_string()) => match remote_url.as_deref() {
            Some(url) if is_ssh_url(url) && can_use_https(repo_path, &auth, url) => {
                log::info!("SSH auth failed, retrying with HTTPS rewriting for {}", url);
                (
                    run_git_command(repo_path, args, &auth, &remote_url, true),
                    ssh_to_https(url),
                )
            }
            _ => (Err(e), remote_url.clone()),
        },
        other => (other, remote_url.clone()),
    };

    result.map_err(|e| {
        let text = e.to_string();
        match classify_auth_failure(&text, effective_url.as_deref()) {
            Some(auth_failure) => failure(
                OperationFailure::Auth(auth_failure),
                Message::verbatim(text),
            ),
            None => e,
        }
    })
}

/// Recognise a failure caused by credentials in git's output (which
/// [`super::git_command`] keeps in English), and say what kind it was.
///
/// This is the one place git's text is read for authentication: everything
/// downstream acts on the [`AuthFailure`] it returns. `remote_url` is the URL
/// git was talking to, for when the output does not name the host.
pub(crate) fn classify_auth_failure(output: &str, remote_url: Option<&str>) -> Option<AuthFailure> {
    let lower = output.to_lowercase();
    let has = |needle: &str| lower.contains(needle);

    let (reason, transport) = if has("permission denied (publickey") {
        (AuthFailureReason::PublicKeyDenied, AuthTransport::Ssh)
    } else if has("host key verification failed") {
        (AuthFailureReason::HostKeyUnknown, AuthTransport::Ssh)
    } else if has("without `workflow` scope") || has("without 'workflow' scope") {
        (
            AuthFailureReason::MissingWorkflowScope,
            AuthTransport::Https,
        )
    } else if has("saml sso") || has("saml single sign-on") || has("saml enforcement") {
        (AuthFailureReason::SsoRequired, AuthTransport::Https)
    } else if has("could not read username")
        || has("could not read password")
        || has("terminal prompts disabled")
    {
        (AuthFailureReason::NoCredentials, AuthTransport::Https)
    } else if has("authentication failed")
        || has("invalid username or password")
        || has("http basic: access denied")
        || has("the requested url returned error: 401")
        || has("the requested url returned error: 403")
        || has("bad credentials")
    {
        (AuthFailureReason::Rejected, AuthTransport::Https)
    } else {
        return None;
    };

    let host = quoted_url_host(output)
        .or_else(|| remote_url.and_then(url_host))
        .filter(|host| !host.is_empty());
    Some(AuthFailure {
        host,
        transport,
        reason,
    })
}

/// The host of the first `'http(s)://…'` URL git quotes in its output.
fn quoted_url_host(output: &str) -> Option<String> {
    let start = output.find("'http")?;
    let rest = &output[start + 1..];
    let url = rest.split('\'').next()?;
    url_host(url)
}

/// The host of an HTTPS, `ssh://` or scp-style (`git@host:path`) remote URL.
pub(crate) fn url_host(url: &str) -> Option<String> {
    let url = url.trim();
    let host = if url.starts_with("https://") || url.starts_with("http://") {
        extract_host(url).to_string()
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let authority = rest.split('/').next()?;
        let authority = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        authority.split(':').next()?.to_string()
    } else {
        let (authority, _) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host)
            .to_string()
    };
    Some(host.to_lowercase()).filter(|host| !host.is_empty())
}

/// The stock pack program to pin for a subcommand, if it accepts one.
///
/// A repository's own config can name the program git runs on the far side of a
/// transport (`remote.<name>.uploadpack`, `remote.<name>.receivepack`, and the
/// `pack.*` equivalents). For a local-path or SSH remote that program runs on
/// this machine, so cloning an untrusted repository and pressing Fetch is enough
/// to execute whatever its `.git/config` names. The command-line flags outrank
/// repository config, so pin them to the stock programs everywhere they exist.
fn pack_program_pin(subcommand: &str) -> Option<&'static str> {
    match subcommand {
        "fetch" | "pull" => Some("--upload-pack=git-upload-pack"),
        "push" => Some("--receive-pack=git-receive-pack"),
        _ => None,
    }
}

/// Build and execute a single git command.
/// When `force_https` is true, SSH URLs are rewritten to HTTPS.
fn run_git_command(
    repo_path: &Path,
    args: &[&str],
    auth: &GitAuthRuntime,
    remote_url: &Option<String>,
    force_https: bool,
) -> Result<Option<String>> {
    // Bound network inactivity for both HTTP and SSH transports. Git still owns
    // the child process, but these limits prevent a dead peer from hanging an
    // operation indefinitely when no explicit UI cancellation token exists.
    let mut config_args: Vec<String> =
        vec!["http.lowSpeedLimit=1".into(), "http.lowSpeedTime=30".into()];
    let mut cmd = super::git_command();
    cmd.current_dir(repo_path).env("GIT_TERMINAL_PROMPT", "0");

    if let Some(ref url) = remote_url {
        if force_https && is_ssh_url(url) {
            // Rewrite SSH to HTTPS.
            if let Some((ssh_prefix, https_prefix)) = insteadof_pair(url) {
                config_args.push(format!("url.{https_prefix}.insteadOf={ssh_prefix}"));
            }
            // Inject HTTPS credentials if we have our own.
            if let Some(https_url) = ssh_to_https(url) {
                inject_https_credentials(&mut cmd, auth, &https_url);
            }
        } else if !force_https {
            // Normal mode: use SSH key or HTTPS credentials as appropriate.
            if is_ssh_url(url) {
                cmd.env("GIT_SSH_COMMAND", ssh_command(auth.ssh_key_path.as_deref()));
            } else {
                // HTTPS remote - inject credentials.
                inject_https_credentials(&mut cmd, auth, url);
            }
        }
    }

    // -c flags MUST come before the subcommand.
    for cfg in &config_args {
        cmd.arg("-c").arg(cfg);
    }
    // The pack-program pin has to land after the subcommand, so split rather
    // than appending `args` wholesale.
    if let Some((subcommand, rest)) = args.split_first() {
        cmd.arg(subcommand);
        if let Some(pin) = pack_program_pin(subcommand) {
            cmd.arg(pin);
        }
        cmd.args(rest);
    }

    let output = cmd
        .output()
        .with_context(|| format!("Failed to run system git command: git {}", args.join(" ")))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let detail = if stderr.is_empty() {
        stdout
    } else if stdout.is_empty() {
        stderr
    } else {
        format!("{stderr}\n{stdout}")
    };

    if output.status.success() {
        let detail = detail.trim().to_string();
        Ok((!detail.is_empty()).then_some(detail))
    } else {
        anyhow::bail!(
            "{}",
            if detail.is_empty() {
                format!(
                    "git {} failed with exit status {}",
                    args.join(" "),
                    output.status
                )
            } else {
                detail
            }
        );
    }
}

fn ssh_command(key_path: Option<&Path>) -> String {
    let mut command =
        String::from("ssh -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=2");
    if let Some(key_path) = key_path.filter(|path| path.exists()) {
        command.push_str(&format!(
            " -i {} -o IdentitiesOnly=yes",
            sh_quote(key_path.to_string_lossy().as_ref())
        ));
    }
    command
}

/// Check if an error message indicates SSH authentication failure.
///
/// "Could not read from remote repository" alone is not one: git prints it
/// after every SSH failure, a missing repository and a dropped connection
/// included, and retrying those over HTTPS only hides the real error.
fn is_ssh_auth_error(msg: &str) -> bool {
    msg.contains("Permission denied (publickey") || msg.contains("Host key verification failed")
}

/// Check if we have HTTPS credentials available for this SSH URL.
fn can_use_https(repo_path: &Path, auth: &GitAuthRuntime, ssh_url: &str) -> bool {
    let Some(https_url) = ssh_to_https(ssh_url) else {
        return false;
    };
    find_https_credentials(auth, &https_url).is_some()
        || has_credential_helper_for_host(repo_path, &https_url)
}

pub(crate) fn inject_https_credentials(cmd: &mut Command, auth: &GitAuthRuntime, remote_url: &str) {
    let (username, token) = match find_https_credentials(auth, remote_url) {
        Some(creds) => creds,
        None => return,
    };

    let askpass_path = match ensure_askpass_script() {
        Ok(p) => p,
        Err(e) => {
            log::warn!("Could not create HTTPS askpass helper: {e}");
            return;
        }
    };

    cmd.env("GIT_ASKPASS", &askpass_path);
    cmd.env("RGITUI_GIT_USER", username);
    cmd.env("RGITUI_GIT_TOKEN", token);
}

/// Extract the bare host from an HTTP(S) URL for credential matching.
///
/// Strips the scheme, any `user@` userinfo prefix, and any `:port` suffix so
/// that URLs like `https://user@host:443/owner/repo.git` resolve to `host`.
/// Userinfo is removed before the port so a `:` inside `user:pass@` is not
/// mistaken for the port separator. IPv6 literals are not handled.
fn extract_host(url: &str) -> &str {
    let authority = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .and_then(|rest| rest.split('/').next())
        .unwrap_or("");

    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);

    host.split(':').next().unwrap_or(host)
}

/// The user a URL names before its host (`https://alice@host/...`).
fn extract_user(url: &str) -> Option<&str> {
    let authority = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?
        .split('/')
        .next()?;
    let (userinfo, _) = authority.rsplit_once('@')?;
    let user = userinfo.split(':').next()?;
    (!user.is_empty()).then_some(user)
}

/// The account whose token goes to `remote_url`, if any.
///
/// Only an account saved for the remote's host — or for a domain the host
/// is under — qualifies; nothing is sent anywhere else. With several, the one
/// whose username or login the URL names wins, then one saved for exactly
/// this host over one for a parent domain.
fn find_https_provider<'a>(
    auth: &'a GitAuthRuntime,
    remote_url: &str,
) -> Option<&'a GitProviderRuntime> {
    let host = extract_host(remote_url);
    let user = extract_user(remote_url);
    let candidates: Vec<&GitProviderRuntime> = auth
        .providers
        .iter()
        .filter(|p| {
            p.use_for_https
                && p.token.as_deref().is_some_and(|token| !token.is_empty())
                && host_matches(&p.host, host)
        })
        .collect();
    let named = |p: &&GitProviderRuntime| {
        user.is_some_and(|user| {
            p.username.eq_ignore_ascii_case(user)
                || p.login
                    .as_deref()
                    .is_some_and(|login| login.eq_ignore_ascii_case(user))
        })
    };
    let exact = |p: &&GitProviderRuntime| p.host.trim().eq_ignore_ascii_case(host);
    candidates
        .iter()
        .find(|p| named(p))
        .or_else(|| candidates.iter().find(|p| exact(p)))
        .or_else(|| candidates.first())
        .copied()
}

fn find_https_credentials(auth: &GitAuthRuntime, remote_url: &str) -> Option<(String, String)> {
    let provider = find_https_provider(auth, remote_url)?;
    let token = provider.token.clone()?;
    let username = if provider.username.is_empty() {
        "x-access-token".to_string()
    } else {
        provider.username.clone()
    };
    Some((username, token))
}

/// Whether an account saved for `provider_host` may serve `remote_host`: the
/// same host, or one under it (`corp.com` serves `git.corp.com`). Never the
/// reverse, so a token saved for one host cannot reach its parent domain.
fn host_matches(provider_host: &str, remote_host: &str) -> bool {
    let ph = provider_host.trim().to_lowercase();
    let rh = remote_host.trim().to_lowercase();
    !ph.is_empty() && (ph == rh || rh.ends_with(&format!(".{ph}")))
}

fn resolve_remote_url(repo_path: &Path, args: &[&str]) -> Option<String> {
    let remote_name = extract_remote_name(args)?;
    let repo = git2::Repository::open(repo_path).ok()?;
    let remote = repo.find_remote(&remote_name).ok()?;
    remote.url().ok().map(str::to_string)
}

fn extract_remote_name(args: &[&str]) -> Option<String> {
    let mut iter = args.iter();
    let subcmd = iter.next()?;
    match *subcmd {
        "fetch" | "pull" | "push" => {
            for arg in iter {
                if !arg.starts_with('-') {
                    return Some(arg.to_string());
                }
            }
            None
        }
        _ => None,
    }
}

fn ensure_askpass_script() -> Result<std::path::PathBuf> {
    let dir = rgitui_settings::config_dir();
    std::fs::create_dir_all(&dir)?;

    #[cfg(windows)]
    let script_path = dir.join("askpass.cmd");
    #[cfg(not(windows))]
    let script_path = dir.join("askpass.sh");

    let needs_write = match std::fs::metadata(&script_path) {
        Ok(m) => m.len() == 0,
        Err(_) => true,
    };

    if needs_write {
        #[cfg(windows)]
        {
            // Batch helper invoked by git as `askpass.cmd "<prompt>"`. Delayed
            // expansion (`!VAR!`) avoids re-parsing token characters such as
            // `& | < > ^`, and CRLF line endings keep cmd.exe happy.
            let script = "@echo off\r\n\
                setlocal enabledelayedexpansion\r\n\
                echo %~1 | findstr /B /I \"Username\" >nul\r\n\
                if not errorlevel 1 (\r\n\
                \x20   echo !RGITUI_GIT_USER!\r\n\
                ) else (\r\n\
                \x20   echo !RGITUI_GIT_TOKEN!\r\n\
                )\r\n";
            std::fs::write(&script_path, script)?;
        }
        #[cfg(not(windows))]
        {
            let script = "#!/usr/bin/env bash\n\
                case \"$1\" in\n\
                \x20   Username*|username*) echo \"$RGITUI_GIT_USER\" ;;\n\
                \x20   *) echo \"$RGITUI_GIT_TOKEN\" ;;\n\
                esac\n";
            std::fs::write(&script_path, script)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;
            }
        }
    }

    Ok(script_path)
}

fn is_ssh_url(url: &str) -> bool {
    url.starts_with("git@") || url.starts_with("ssh://")
}

fn ssh_to_https(url: &str) -> Option<String> {
    if let Some(rest) = url.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        Some(format!("https://{host}/{path}"))
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let rest = rest.strip_prefix("git@").unwrap_or(rest);
        Some(format!("https://{rest}"))
    } else {
        None
    }
}

fn insteadof_pair(ssh_url: &str) -> Option<(String, String)> {
    if let Some(rest) = ssh_url.strip_prefix("git@") {
        let host = rest.split_once(':')?.0;
        Some((format!("git@{host}:"), format!("https://{host}/")))
    } else if let Some(rest) = ssh_url.strip_prefix("ssh://") {
        let rest = rest.strip_prefix("git@").unwrap_or(rest);
        let host = rest.split_once('/')?.0;
        Some((format!("ssh://git@{host}/"), format!("https://{host}/")))
    } else {
        None
    }
}

fn has_credential_helper_for_host(repo_path: &Path, https_url: &str) -> bool {
    let host = extract_host(https_url);
    if host.is_empty() {
        return false;
    }

    let output = super::git_command()
        .args(["config", "--get-regexp", "credential"])
        .current_dir(repo_path)
        .output();

    match output {
        Ok(out) => {
            let config = String::from_utf8_lossy(&out.stdout);
            config.contains(&format!("credential.https://{host}"))
                || config.contains("credential.helper")
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── is_ssh_auth_error ───────────────────────────────────────────────────

    #[test]
    fn is_ssh_auth_error_detects_publickey() {
        assert!(is_ssh_auth_error("Permission denied (publickey)"));
        assert!(is_ssh_auth_error(
            "Permission denied (publickey) for github.com"
        ));
    }

    #[test]
    fn is_ssh_auth_error_detects_host_key() {
        assert!(is_ssh_auth_error("Host key verification failed"));
        assert!(is_ssh_auth_error(
            "Host key verification failed for github.com"
        ));
    }

    #[test]
    fn a_missing_repository_is_not_an_ssh_auth_error() {
        // Git ends every SSH failure with this line, a missing repository
        // and a dropped connection included.
        assert!(!is_ssh_auth_error(
            "ERROR: Repository not found.\nfatal: Could not read from remote repository."
        ));
        assert!(is_ssh_auth_error(
            "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository."
        ));
    }

    #[test]
    fn is_ssh_auth_error_false_for_other_errors() {
        assert!(!is_ssh_auth_error("object not found"));
        assert!(!is_ssh_auth_error("Connection timed out"));
        assert!(!is_ssh_auth_error("Permission denied (password)"));
    }

    // ─── host_matches ──────────────────────────────────────────────────────

    #[test]
    fn host_matches_exact() {
        assert!(host_matches("github.com", "github.com"));
        assert!(host_matches("gitlab.com", "gitlab.com"));
    }

    #[test]
    fn host_matches_case_insensitive() {
        assert!(host_matches("GitHub.COM", "github.com"));
        assert!(host_matches("github.com", "GITHUB.COM"));
    }

    #[test]
    fn host_matches_downward_only() {
        // An account for a domain serves the hosts under it.
        assert!(host_matches("github.com", "github.com"));
        assert!(host_matches("corp.com", "git.corp.com"));
        // An account for one host never serves its parent domain.
        assert!(!host_matches("git.corp.com", "corp.com"));
        assert!(!host_matches("foo.github.com", "github.com"));
        assert!(!host_matches("", "github.com"));
    }

    fn account(id: &str, host: &str, username: &str, login: Option<&str>) -> GitProviderRuntime {
        GitProviderRuntime {
            id: id.into(),
            host: host.into(),
            username: username.into(),
            login: login.map(String::from),
            token: Some(format!("{id}-token")),
            use_for_https: true,
            ..Default::default()
        }
    }

    fn token_for(auth: &GitAuthRuntime, url: &str) -> Option<String> {
        find_https_credentials(auth, url).map(|(_, token)| token)
    }

    #[test]
    fn a_token_only_goes_to_the_host_it_was_saved_for() {
        let auth = GitAuthRuntime {
            providers: vec![account("corp", "git.corp.com", "", None)],
            ..Default::default()
        };
        assert_eq!(
            token_for(&auth, "https://git.corp.com/o/r.git").as_deref(),
            Some("corp-token")
        );
        assert_eq!(token_for(&auth, "https://corp.com/o/r.git"), None);
        assert_eq!(token_for(&auth, "https://evil.example/o/r.git"), None);
    }

    #[test]
    fn an_account_not_used_for_https_or_without_a_token_is_skipped() {
        let mut off = account("off", "github.com", "", None);
        off.use_for_https = false;
        let mut empty = account("empty", "github.com", "", None);
        empty.token = Some(String::new());
        let auth = GitAuthRuntime {
            providers: vec![off, empty],
            ..Default::default()
        };
        assert_eq!(token_for(&auth, "https://github.com/o/r.git"), None);
    }

    #[test]
    fn the_account_the_url_names_wins_over_the_first() {
        let auth = GitAuthRuntime {
            providers: vec![
                account("personal", "github.com", "", Some("alice")),
                account("work", "github.com", "", Some("alice-work")),
            ],
            ..Default::default()
        };
        assert_eq!(
            token_for(&auth, "https://alice-work@github.com/acme/app.git").as_deref(),
            Some("work-token")
        );
        assert_eq!(
            token_for(&auth, "https://github.com/acme/app.git").as_deref(),
            Some("personal-token")
        );
    }

    #[test]
    fn an_exact_host_wins_over_a_parent_domain() {
        let auth = GitAuthRuntime {
            providers: vec![
                account("domain", "corp.com", "", None),
                account("exact", "git.corp.com", "", None),
            ],
            ..Default::default()
        };
        assert_eq!(
            token_for(&auth, "https://git.corp.com/o/r.git").as_deref(),
            Some("exact-token")
        );
    }

    #[test]
    fn the_user_is_read_from_the_url() {
        assert_eq!(extract_user("https://alice@github.com/o/r"), Some("alice"));
        assert_eq!(
            extract_user("https://alice:pw@github.com/o/r"),
            Some("alice")
        );
        assert_eq!(extract_user("https://github.com/o/r"), None);
        assert_eq!(extract_user("git@github.com:o/r"), None);
    }

    // ─── classify_auth_failure ─────────────────────────────────────────────

    fn reason(output: &str) -> Option<AuthFailureReason> {
        classify_auth_failure(output, None).map(|failure| failure.reason)
    }

    #[test]
    fn missing_https_credentials_are_recognised_with_their_host() {
        let failure = classify_auth_failure(
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            None,
        )
        .unwrap();
        assert_eq!(failure.reason, AuthFailureReason::NoCredentials);
        assert_eq!(failure.transport, AuthTransport::Https);
        assert_eq!(failure.host.as_deref(), Some("github.com"));
    }

    #[test]
    fn refused_credentials_are_recognised() {
        assert_eq!(
            reason("remote: Invalid username or password.\nfatal: Authentication failed for 'https://github.com/o/r.git/'"),
            Some(AuthFailureReason::Rejected)
        );
        assert_eq!(
            reason("remote: HTTP Basic: Access denied\nfatal: Authentication failed for 'https://gitlab.com/o/r.git/'"),
            Some(AuthFailureReason::Rejected)
        );
        assert_eq!(
            reason("fatal: unable to access 'https://github.com/o/r.git/': The requested URL returned error: 403"),
            Some(AuthFailureReason::Rejected)
        );
    }

    #[test]
    fn a_push_needing_the_workflow_scope_is_recognised() {
        let output = " ! [remote rejected] HEAD -> main (refusing to allow an OAuth App to create or update workflow `.github/workflows/ci.yml` without `workflow` scope)\nerror: failed to push some refs to 'https://github.com/o/r.git'";
        let failure = classify_auth_failure(output, None).unwrap();
        assert_eq!(failure.reason, AuthFailureReason::MissingWorkflowScope);
        assert_eq!(failure.host.as_deref(), Some("github.com"));
    }

    #[test]
    fn sso_enforcement_is_recognised() {
        assert_eq!(
            reason("remote: The 'acme' organization has enabled or enforced SAML SSO. To access this repository, you must re-authorize the OAuth Application.\nfatal: unable to access 'https://github.com/acme/r.git/': The requested URL returned error: 403"),
            Some(AuthFailureReason::SsoRequired)
        );
    }

    #[test]
    fn ssh_failures_take_their_host_from_the_remote() {
        let failure = classify_auth_failure(
            "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
            Some("git@github.com:o/r.git"),
        )
        .unwrap();
        assert_eq!(failure.reason, AuthFailureReason::PublicKeyDenied);
        assert_eq!(failure.transport, AuthTransport::Ssh);
        assert_eq!(failure.host.as_deref(), Some("github.com"));

        assert_eq!(
            reason("Host key verification failed.\nfatal: Could not read from remote repository."),
            Some(AuthFailureReason::HostKeyUnknown)
        );
    }

    #[test]
    fn other_failures_are_not_blamed_on_credentials() {
        for output in [
            "ssh: connect to host github.com port 22: Connection timed out\nfatal: Could not read from remote repository.",
            "fatal: unable to access 'https://github.com/o/r.git/': Could not resolve host: github.com",
            "ERROR: Repository not found.\nfatal: Could not read from remote repository.",
            " ! [rejected]        main -> main (fetch first)",
        ] {
            assert_eq!(reason(output), None, "for {output:?}");
        }
    }

    #[test]
    fn hosts_are_read_from_every_remote_form() {
        assert_eq!(
            url_host("https://GitHub.com/o/r.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            url_host("https://u@git.corp.com:8443/o/r").as_deref(),
            Some("git.corp.com")
        );
        assert_eq!(
            url_host("ssh://git@gitlab.com:2222/o/r.git").as_deref(),
            Some("gitlab.com")
        );
        assert_eq!(
            url_host("git@github.com:o/r.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(url_host("/srv/repos/r.git"), None);
    }

    #[test]
    fn a_classified_failure_keeps_gits_text() {
        let error = failure(
            OperationFailure::Auth(
                classify_auth_failure("fatal: Authentication failed for 'https://h/'", None)
                    .unwrap(),
            ),
            Message::verbatim("fatal: Authentication failed for 'https://h/'"),
        );
        assert_eq!(
            error.to_string(),
            "fatal: Authentication failed for 'https://h/'"
        );
    }

    #[test]
    fn host_matches_no_match() {
        assert!(!host_matches("github.com", "gitlab.com"));
        assert!(!host_matches("github.com", "notgithub.com"));
        assert!(!host_matches("githu.com", "github.com"));
    }

    #[test]
    fn host_matches_trims_whitespace() {
        assert!(host_matches(" github.com ", "github.com"));
        assert!(host_matches("github.com", " github.com "));
    }

    // ─── extract_remote_name ─────────────────────────────────────────────────

    #[test]
    fn extract_remote_name_fetch() {
        assert_eq!(
            extract_remote_name(&["fetch", "origin"]),
            Some("origin".to_string())
        );
    }

    #[test]
    fn extract_remote_name_pull() {
        assert_eq!(
            extract_remote_name(&["pull", "upstream", "main"]),
            Some("upstream".to_string())
        );
    }

    #[test]
    fn extract_remote_name_push() {
        assert_eq!(
            extract_remote_name(&["push", "github"]),
            Some("github".to_string())
        );
    }

    #[test]
    fn extract_remote_name_skips_flags() {
        assert_eq!(
            extract_remote_name(&["push", "--force", "origin"]),
            Some("origin".to_string())
        );
        assert_eq!(
            extract_remote_name(&["fetch", "-v", "--thin", "origin"]),
            Some("origin".to_string())
        );
    }

    #[test]
    fn extract_remote_name_empty_args() {
        assert_eq!(extract_remote_name(&[]), None);
    }

    #[test]
    fn extract_remote_name_unknown_subcommand() {
        assert_eq!(extract_remote_name(&["clone"]), None);
        assert_eq!(extract_remote_name(&["remote", "add"]), None);
    }

    #[test]
    fn extract_remote_name_only_flags() {
        assert_eq!(extract_remote_name(&["fetch", "--all"]), None);
    }

    // ─── is_ssh_url ────────────────────────────────────────────────────────

    #[test]
    fn is_ssh_url_git_at() {
        assert!(is_ssh_url("git@github.com:user/repo.git"));
        assert!(is_ssh_url("git@gitlab.com:foo/bar.git"));
    }

    #[test]
    fn is_ssh_url_ssh_protocol() {
        assert!(is_ssh_url("ssh://git@github.com/user/repo.git"));
        assert!(is_ssh_url("ssh://user@github.com/user/repo.git"));
    }

    #[test]
    fn is_ssh_url_not_https() {
        assert!(!is_ssh_url("https://github.com/user/repo.git"));
        assert!(!is_ssh_url("http://github.com/user/repo.git"));
    }

    #[test]
    fn is_ssh_url_not_file() {
        assert!(!is_ssh_url("file:///path/to/repo"));
    }

    // ─── ssh_to_https ──────────────────────────────────────────────────────

    #[test]
    fn ssh_to_https_git_at() {
        assert_eq!(
            ssh_to_https("git@github.com:user/repo.git"),
            Some("https://github.com/user/repo.git".to_string())
        );
        assert_eq!(
            ssh_to_https("git@gitlab.com:foo/bar.git"),
            Some("https://gitlab.com/foo/bar.git".to_string())
        );
    }

    #[test]
    fn ssh_to_https_ssh_protocol() {
        assert_eq!(
            ssh_to_https("ssh://git@github.com/user/repo.git"),
            Some("https://github.com/user/repo.git".to_string())
        );
        // ssh://user@host/path — user@ prefix is preserved as-is in the HTTPS URL
        assert_eq!(
            ssh_to_https("ssh://user@github.com/user/repo.git"),
            Some("https://user@github.com/user/repo.git".to_string())
        );
    }

    #[test]
    fn ssh_to_https_no_op_for_https() {
        assert_eq!(ssh_to_https("https://github.com/user/repo.git"), None);
        assert_eq!(ssh_to_https("http://github.com/user/repo.git"), None);
    }

    #[test]
    fn ssh_to_https_no_op_for_scp_style_without_host() {
        // "user@host:path" — the split_once on ':' won't find a valid host/path split
        assert_eq!(ssh_to_https("git@github.comuser/repo.git"), None);
    }

    // ─── insteadof_pair ────────────────────────────────────────────────────

    #[test]
    fn insteadof_pair_git_at() {
        assert_eq!(
            insteadof_pair("git@github.com:user/repo.git"),
            Some((
                "git@github.com:".to_string(),
                "https://github.com/".to_string()
            ))
        );
    }

    #[test]
    fn insteadof_pair_ssh_protocol() {
        assert_eq!(
            insteadof_pair("ssh://git@github.com/user/repo.git"),
            Some((
                "ssh://git@github.com/".to_string(),
                "https://github.com/".to_string()
            ))
        );
    }

    #[test]
    fn insteadof_pair_no_op_for_https() {
        assert_eq!(insteadof_pair("https://github.com/user/repo.git"), None);
    }

    #[test]
    fn ssh_transport_has_bounded_connect_and_idle_timeouts() {
        let command = ssh_command(None);
        assert!(command.contains("ConnectTimeout=15"));
        assert!(command.contains("ServerAliveInterval=15"));
        assert!(command.contains("ServerAliveCountMax=2"));
    }
}
