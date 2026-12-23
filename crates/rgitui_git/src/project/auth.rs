use anyhow::{Context as _, Result};
use rgitui_i18n::{msg, Message};
use rgitui_settings::{current_git_auth_runtime, GitAuthRuntime, GitProviderRuntime};

use super::argsafe::sh_quote;
use super::failure::{failure, AuthFailure, AuthFailureReason, AuthTransport, OperationFailure};
use super::messages::error;
use super::process::{network_output, OperationCancel};
use std::path::Path;
use std::process::{Command, Stdio};

/// Run a git network command via system git.
///
/// If the command fails with an SSH auth error and HTTPS credentials are
/// available (provider token, system credential helper like `gh`), the
/// command is automatically retried with SSH-to-HTTPS URL rewriting. When that
/// fails too, the SSH failure is the one reported: it is about the remote as
/// configured, where the rewritten URL may name a host that does not exist
/// (an `~/.ssh/config` alias).
///
/// A failure caused by credentials carries an [`AuthFailure`] naming the host
/// and what went wrong; its text is still git's own output.
///
/// `cancel` stops it, except in the part of a pull that changes the working
/// tree.
pub(crate) fn run_git_network_command(
    repo_path: &Path,
    args: &[&str],
    cancel: &OperationCancel,
) -> Result<Option<String>> {
    let remote_url = resolve_remote_url(repo_path, args);
    run_git_network_command_to(repo_path, args, remote_url, cancel)
}

/// [`run_git_network_command`] for a command whose arguments name no remote:
/// `remote_url` is where it will connect to.
pub(crate) fn run_git_network_command_to(
    repo_path: &Path,
    args: &[&str],
    remote_url: Option<String>,
    cancel: &OperationCancel,
) -> Result<Option<String>> {
    let auth = current_git_auth_runtime();

    // --- First attempt: run as-is (with SSH key / HTTPS token if configured) ---
    let result = run_git_command(repo_path, args, &auth, &remote_url, false, cancel);

    // --- If SSH auth failed, retry with HTTPS rewriting ---
    let result = match result {
        Err(e) if is_ssh_auth_error(&e.to_string()) => match remote_url.as_deref() {
            Some(url) if is_ssh_url(url) && can_use_https(repo_path, &auth, url) => {
                log::info!("SSH auth failed, retrying over HTTPS");
                run_git_command(repo_path, args, &auth, &remote_url, true, cancel).map_err(
                    |retry| {
                        log::warn!("the HTTPS retry failed too: {retry}");
                        e
                    },
                )
            }
            _ => Err(e),
        },
        other => other,
    };

    result.map_err(|e| {
        let text = e.to_string();
        match classify_auth_failure(&text, remote_url.as_deref()) {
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
        // The host is named as git asks for it: `for 'http://host'`.
        let plain = match output.find("'http") {
            Some(start) => output[start + 1..].starts_with("http://"),
            None => remote_url.is_some_and(is_plain_http),
        };
        let reason = if plain {
            AuthFailureReason::InsecureTransport
        } else {
            AuthFailureReason::NoCredentials
        };
        (reason, AuthTransport::Https)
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

fn is_plain_http(url: &str) -> bool {
    url.trim()
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
}

/// The host of an HTTPS, `ssh://` or scp-style (`git@host:path`) remote URL.
pub(crate) fn url_host(url: &str) -> Option<String> {
    let url = url.trim();
    let host = if url.starts_with("https://") || url.starts_with("http://") {
        extract_host(url)?.0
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
    cancel: &OperationCancel,
) -> Result<Option<String>> {
    // Bound network inactivity for both HTTP and SSH transports, so a dead
    // peer does not hang an operation nobody is there to cancel.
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
                let key = auth.ssh_key_path.as_deref().filter(|path| path.exists());
                let configured = key.is_none().then(|| SshSetup::of(repo_path));
                if let Some(command) = ssh_command(key, configured.as_ref()) {
                    cmd.env("GIT_SSH_COMMAND", command);
                }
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

    // With no standard input and no terminal, nothing git starts can wait for
    // an answer nobody is asked for.
    cmd.stdin(Stdio::null());
    // `git fetch`, which a pull runs first, says where it fetched from once it
    // has everything; the merge or rebase starts after that.
    let seal_at = (args.first() == Some(&"pull")).then_some("From ");
    let output = network_output(cmd, cancel, seal_at)
        .with_context(|| format!("Failed to run system git command: git {}", args.join(" ")))?
        .ok_or_else(|| error(msg!("git.network.cancelled")))?;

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

/// How the user has told git to run ssh, in the order git looks.
#[derive(Debug, Default)]
struct SshSetup {
    /// `GIT_SSH_COMMAND`, or `core.sshCommand` without it.
    command: Option<String>,
    /// `GIT_SSH`: a program rather than a command line, used when there is no
    /// command.
    program: bool,
}

impl SshSetup {
    fn of(repo_path: &Path) -> Self {
        Self {
            command: std::env::var("GIT_SSH_COMMAND")
                .ok()
                .filter(|command| !command.trim().is_empty())
                // Asked of git rather than libgit2, which does not follow
                // every `includeIf` condition.
                .or_else(|| git_config(repo_path, "core.sshCommand")),
            program: std::env::var_os("GIT_SSH").is_some(),
        }
    }
}

fn git_config(repo_path: &Path, key: &str) -> Option<String> {
    let output = super::git_command()
        .args(["config", "--get", key])
        .current_dir(repo_path)
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !value.is_empty()).then_some(value)
}

/// The `GIT_SSH_COMMAND` to run git with, or `None` to leave git to the user's
/// own setup.
///
/// A key chosen in rgitui decides the command. Otherwise the user's command
/// keeps its options, which come first because ssh takes the first value it is
/// given for each, and gains the timeouts. Something other than plain `ssh`
/// (PuTTY, a wrapper) may not understand them and is left alone.
fn ssh_command(key: Option<&Path>, configured: Option<&SshSetup>) -> Option<String> {
    const TIMEOUTS: &str =
        "-o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=2";
    if let Some(key) = key {
        return Some(format!(
            "ssh {TIMEOUTS} -i {} -o IdentitiesOnly=yes",
            sh_quote(key.to_string_lossy().as_ref())
        ));
    }
    match configured.and_then(|setup| setup.command.as_deref()) {
        Some(command) => is_plain_ssh(command).then(|| format!("{} {TIMEOUTS}", command.trim())),
        None if configured.is_some_and(|setup| setup.program) => None,
        None => Some(format!("ssh {TIMEOUTS}")),
    }
}

/// Whether `command` is one run of OpenSSH that options can be added to the
/// end of, rather than another program or a longer shell script.
fn is_plain_ssh(command: &str) -> bool {
    let program = command.split_whitespace().next().unwrap_or_default();
    let name = program.rsplit('/').next().unwrap_or_default();
    (name == "ssh" || name == "ssh.exe") && !command.contains([';', '|', '&', '#', '\n', '<', '>'])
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

/// Give `cmd`, a git command whose subcommand has not been added yet, the
/// credentials saved for the host of `remote_url`.
///
/// They are offered through a credential helper configured for that host
/// alone, so git itself decides who gets them. The environment reaches every
/// git the command starts, and those may talk to other hosts: a submodule's, a
/// redirect's, a `git-lfs` server's. Nothing is offered over plain `http://`,
/// where the token could be read on the way.
pub(crate) fn inject_https_credentials(cmd: &mut Command, auth: &GitAuthRuntime, remote_url: &str) {
    let Some(remote) = parse_https_remote(remote_url) else {
        return;
    };
    let Some((username, token)) = find_https_credentials(auth, remote_url) else {
        return;
    };
    remove_old_askpass_script();

    let host = remote
        .port
        .map(|port| format!("{}:{port}", remote.spelled))
        .unwrap_or_else(|| remote.spelled.clone());
    cmd.arg("-c").arg(format!(
        "credential.https://{host}.helper={CREDENTIAL_HELPER}"
    ));
    // The user the URL names is the one git asks for a password for.
    cmd.env(
        "RGITUI_GIT_USER",
        remote.user.as_deref().unwrap_or(&username),
    );
    cmd.env("RGITUI_GIT_TOKEN", token);
}

/// Answers git's request for credentials from the environment. Git runs it
/// through `sh` on every platform. The token never appears on a command line.
const CREDENTIAL_HELPER: &str = "!f() { test \"$1\" = get && \
     printf 'username=%s\\npassword=%s\\n' \"$RGITUI_GIT_USER\" \"$RGITUI_GIT_TOKEN\"; }; f";

/// Versions up to 0.6.1 answered git through a script in the settings folder
/// that gave the token to any host that asked.
fn remove_old_askpass_script() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // A test has no business in the settings folder of whoever runs it.
    if cfg!(test) {
        return;
    }
    ONCE.call_once(|| {
        for name in ["askpass.sh", "askpass.cmd"] {
            let _ = std::fs::remove_file(rgitui_settings::config_dir().join(name));
        }
    });
}

/// `url` without the secrets it may carry, for showing and for the log: the
/// user name and password of a web address, the password of an `ssh://` one,
/// and a web address's query, where some servers take a token. The `git@` of
/// an SSH URL is not a secret and stays.
///
/// Meant for whatever was typed, so it does not rely on the URL being valid: a
/// password with an unescaped `/`, `#` or `?` in it goes as well.
pub fn url_without_credentials(url: &str) -> String {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
    if !web && !scheme.eq_ignore_ascii_case("ssh") {
        return url.to_string();
    }

    let authority = rest.split('/').next().unwrap_or(rest);
    // `user:pa/ss@host`: what follows the colon is no port, so the password
    // goes on past the slash.
    let cut_password = !authority.contains('@')
        && !authority.starts_with('[')
        && authority
            .split_once(':')
            .is_some_and(|(_, port)| !port.bytes().all(|byte| byte.is_ascii_digit()));
    let searched = if cut_password { rest } else { authority };
    let (user, rest) = match searched.rfind('@') {
        Some(at) => (Some(&rest[..at]), &rest[at + 1..]),
        None => (None, rest),
    };
    if web {
        let end = rest.find(['?', '#']).unwrap_or(rest.len());
        return format!("{scheme}://{}", &rest[..end]);
    }
    match user {
        Some(user) => {
            let name = user.split(':').next().unwrap_or(user);
            format!("{scheme}://{name}@{rest}")
        }
        None => url.to_string(),
    }
}

/// Parse an HTTP(S) URL and return its exact host and scheme.
///
/// Routing through `url::Url` keeps the host authoritative: crafted remotes
/// containing `@github.com` after `?`, `#`, or a backslash cannot make a
/// different host look like the configured one.
fn extract_host(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let scheme = parsed.scheme().to_string();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    Some((parsed.host_str()?.to_lowercase(), scheme))
}

/// The parts of a remote URL that HTTPS credential lookup may act on.
struct HttpsRemote {
    /// As accounts are matched: lower case, and in its ASCII form.
    host: String,
    /// As the URL spells it, which is how git compares it with the host a
    /// credential helper is configured for.
    spelled: String,
    port: Option<u16>,
    user: Option<String>,
}

/// Parse a remote URL that is safe to send saved credentials to.
///
/// Only `https://` remotes qualify: plain `http://` would put a saved token on
/// the wire in clear text. Query and fragment components have no place in a
/// git remote and are refused as well.
fn parse_https_remote(url: &str) -> Option<HttpsRemote> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    if parsed.scheme() != "https" || parsed.query().is_some() || parsed.fragment().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_lowercase();
    if host.is_empty() {
        return None;
    }
    let port = parsed.port();
    // Git decodes the name before it asks for a password, so the answer has to
    // carry the decoded one. A line break in it would end the line it is
    // written on in that answer; git refuses such a URL too.
    let user = percent_decode(parsed.username());
    if user.chars().any(char::is_control) {
        return None;
    }
    Some(HttpsRemote {
        spelled: spelled_host(url, &host).unwrap_or_else(|| host.clone()),
        host,
        port,
        user: (!user.is_empty()).then_some(user),
    })
}

/// How `url` writes the internationalised host that parses as `host`:
/// `münchen.de` for `xn--mnchen-3ya.de`. `None` for an ASCII host.
fn spelled_host(url: &str, host: &str) -> Option<String> {
    let (_, rest) = url.trim().split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let raw = authority.rsplit('@').next()?;
    let raw = raw.split(':').next()?;
    (!raw.is_ascii() && canonical_host(raw) == host).then(|| raw.to_string())
}

/// `host` in lower case and in its ASCII form, as `url` reports hosts.
fn canonical_host(host: &str) -> String {
    let host = host.trim();
    url::Host::parse(host)
        .map(|parsed| parsed.to_string())
        .unwrap_or_else(|_| host.to_string())
        .to_lowercase()
}

/// Undo `%XX` escapes. Text that would not be UTF-8 afterwards stays escaped.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .filter(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        decoded.push(escaped.unwrap_or(bytes[index]));
        index += if escaped.is_some() { 3 } else { 1 };
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_string())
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
    let remote = parse_https_remote(remote_url)?;
    let host = remote.host.as_str();
    let user = remote.user.as_deref();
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
    let exact = |p: &&GitProviderRuntime| canonical_host(&p.host) == host;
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
    let ph = canonical_host(provider_host);
    let rh = canonical_host(remote_host);
    !ph.is_empty() && (ph == rh || rh.ends_with(&format!(".{ph}")))
}

/// The URL the command in `args` talks to: a push goes to the remote's
/// `pushurl` when it has one.
fn resolve_remote_url(repo_path: &Path, args: &[&str]) -> Option<String> {
    let remote_name = extract_remote_name(args)?;
    let repo = git2::Repository::open(repo_path).ok()?;
    let remote = repo.find_remote(&remote_name).ok()?;
    let push_url = if args.first() == Some(&"push") {
        remote.pushurl().ok().flatten().map(str::to_string)
    } else {
        None
    };
    push_url.or_else(|| remote.url().ok().map(str::to_string))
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
    let Some((host, _)) = extract_host(https_url) else {
        return false;
    };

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
        let user = |url| parse_https_remote(url).and_then(|remote| remote.user);
        assert_eq!(
            user("https://alice@github.com/o/r").as_deref(),
            Some("alice")
        );
        assert_eq!(
            user("https://alice:pw@github.com/o/r").as_deref(),
            Some("alice")
        );
        assert_eq!(user("https://github.com/o/r"), None);
        assert_eq!(user("git@github.com:o/r"), None);
    }

    #[test]
    fn crafted_urls_never_resolve_a_token_for_another_host() {
        let auth = GitAuthRuntime {
            providers: vec![account("gh", "github.com", "", Some("alice"))],
            ..Default::default()
        };
        for url in [
            "https://evil.example?@github.com/o/r.git",
            "https://evil.example#@github.com/o/r.git",
            "https://evil.example\\@github.com/o/r.git",
            "https://evil.example/@github.com/o/r.git",
            "https://github.com@evil.example/o/r.git",
        ] {
            assert_eq!(token_for(&auth, url), None, "for {url:?}");
        }
    }

    #[test]
    fn plain_http_never_resolves_or_injects_a_saved_token() {
        let auth = GitAuthRuntime {
            providers: vec![account("gh", "github.com", "", Some("alice"))],
            ..Default::default()
        };
        assert_eq!(token_for(&auth, "http://github.com/o/r.git"), None);

        let mut cmd = Command::new("git");
        inject_https_credentials(&mut cmd, &auth, "http://github.com/o/r.git");
        let injected: Vec<_> = cmd
            .get_envs()
            .filter(|(key, value)| {
                value.is_some()
                    && matches!(
                        key.to_str(),
                        Some("GIT_ASKPASS" | "RGITUI_GIT_USER" | "RGITUI_GIT_TOKEN")
                    )
            })
            .collect();
        assert!(injected.is_empty(), "plain http injected {injected:?}");
    }

    #[test]
    fn valid_https_remotes_still_match() {
        let auth = GitAuthRuntime {
            providers: vec![
                account("exact", "github.com", "", Some("alice")),
                account("sub", "corp.com", "", None),
            ],
            ..Default::default()
        };
        assert_eq!(
            token_for(&auth, "https://github.com/o/r.git").as_deref(),
            Some("exact-token")
        );
        assert_eq!(
            token_for(&auth, "https://alice@github.com/o/r.git").as_deref(),
            Some("exact-token")
        );
        assert_eq!(
            token_for(&auth, "https://git.corp.com/o/r.git").as_deref(),
            Some("sub-token")
        );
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
    fn a_plain_http_remote_is_told_apart_from_a_missing_account() {
        let output = |url: &str| {
            format!("fatal: could not read Username for '{url}': terminal prompts disabled")
        };
        let failure = classify_auth_failure(&output("http://git.lan:3000"), None).unwrap();
        assert_eq!(failure.reason, AuthFailureReason::InsecureTransport);
        assert_eq!(failure.host.as_deref(), Some("git.lan"));
        // A submodule on another host decides by its own address.
        let failure =
            classify_auth_failure(&output("https://github.com"), Some("http://git.lan/r")).unwrap();
        assert_eq!(failure.reason, AuthFailureReason::NoCredentials);
        let failure =
            classify_auth_failure("terminal prompts disabled", Some("http://git.lan/r")).unwrap();
        assert_eq!(failure.reason, AuthFailureReason::InsecureTransport);
        // A server that refused what git's own helper sent is not about this.
        assert_eq!(
            reason("fatal: Authentication failed for 'http://git.lan/r/'"),
            Some(AuthFailureReason::Rejected)
        );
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

    // ─── ssh_command ───────────────────────────────────────────────────────

    fn setup(command: &str) -> SshSetup {
        SshSetup {
            command: Some(command.to_string()),
            program: false,
        }
    }

    #[test]
    fn ssh_transport_has_bounded_connect_and_idle_timeouts() {
        let command = ssh_command(None, Some(&SshSetup::default())).unwrap();
        assert!(command.starts_with("ssh -o ConnectTimeout=15"));
        assert!(command.contains("ServerAliveInterval=15"));
        assert!(command.contains("ServerAliveCountMax=2"));
    }

    #[test]
    fn the_users_own_ssh_command_keeps_its_options_first() {
        let command = ssh_command(
            None,
            Some(&setup("ssh -i ~/.ssh/work -o ConnectTimeout=60")),
        );
        assert!(command
            .unwrap()
            .starts_with("ssh -i ~/.ssh/work -o ConnectTimeout=60 -o ConnectTimeout=15"));
        assert!(ssh_command(None, Some(&setup("/usr/bin/ssh -F cfg"))).is_some());
    }

    #[test]
    fn an_ssh_command_that_is_not_plain_ssh_is_left_alone() {
        for command in [
            "plink -batch",
            "my-ssh-wrapper",
            "FOO=1 ssh",
            "ssh-add key; ssh",
            "ssh -v 2>/tmp/log",
            "\"C:/Program Files/PuTTY/plink.exe\" -agent",
        ] {
            assert_eq!(ssh_command(None, Some(&setup(command))), None, "{command}");
        }
        let program = SshSetup {
            command: None,
            program: true,
        };
        assert_eq!(ssh_command(None, Some(&program)), None);
    }

    #[test]
    fn a_key_chosen_in_the_app_decides_the_command() {
        let command = ssh_command(Some(Path::new("/keys/it's")), None).unwrap();
        assert!(command.ends_with(r"-i '/keys/it'\''s' -o IdentitiesOnly=yes"));
    }

    // ─── the credential helper ─────────────────────────────────────────────

    /// What git finds when it needs credentials for `asked`, run as a command
    /// against `remote_url` is.
    fn credentials_for(remote_url: &str, asked: &str) -> Option<String> {
        let auth = GitAuthRuntime {
            providers: vec![
                account("hub", "github.com", "", None),
                account("corp", "git.corp.com", "deploy", None),
            ],
            ..Default::default()
        };
        credentials_from(&auth, remote_url, asked)
    }

    fn credentials_from(auth: &GitAuthRuntime, remote_url: &str, asked: &str) -> Option<String> {
        use std::io::Write as _;

        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        std::fs::write(&empty, "").unwrap();
        let mut cmd = super::super::git_command();
        cmd.current_dir(dir.path())
            .env("GIT_CONFIG_GLOBAL", &empty)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CEILING_DIRECTORIES", dir.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_ASKPASS")
            .env_remove("SSH_ASKPASS");
        inject_https_credentials(&mut cmd, auth, remote_url);
        let mut child = cmd
            .args(["credential", "fill"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "url={asked}\n").unwrap();
        let output = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let field = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name))
                .map(str::to_string)
        };
        output
            .status
            .success()
            .then(|| Some(format!("{}:{}", field("username=")?, field("password=")?)))
            .flatten()
    }

    #[test]
    fn git_gets_the_token_for_the_remotes_own_host() {
        assert_eq!(
            credentials_for("https://github.com/o/r.git", "https://github.com/o/r.git").as_deref(),
            Some("x-access-token:hub-token")
        );
        assert_eq!(
            credentials_for(
                "https://git.corp.com:8443/o/r.git",
                "https://git.corp.com:8443/o/other.git"
            )
            .as_deref(),
            Some("deploy:corp-token")
        );
        assert_eq!(
            credentials_for(
                "https://alice@github.com/o/r.git",
                "https://alice@github.com/o/r.git"
            )
            .as_deref(),
            Some("alice:hub-token")
        );
    }

    /// A submodule, a redirect or an LFS server can name any host, in the
    /// middle of a command that was given a token for another.
    #[test]
    fn git_gets_no_token_for_any_other_host() {
        for asked in [
            "https://evil.example/o/r.git",
            "https://github.com.evil.example/o/r.git",
            "https://sub.github.com/o/r.git",
            "https://github.com:8443/o/r.git",
            "http://github.com/o/r.git",
            "https://github.com%2F@evil.example/o/r.git",
        ] {
            assert_eq!(
                credentials_for("https://github.com/o/r.git", asked),
                None,
                "for {asked}"
            );
        }
    }

    /// Git compares hosts as they are spelled, and decodes the user name.
    #[test]
    fn git_gets_the_token_for_unusual_but_valid_addresses() {
        let auth = GitAuthRuntime {
            providers: vec![
                account("idn", "münchen.example", "", None),
                account("corp", "corp.com", "alice@corp.com", None),
            ],
            ..Default::default()
        };
        for (url, expected) in [
            (
                "https://münchen.example/o/r.git",
                "x-access-token:idn-token",
            ),
            (
                "https://xn--mnchen-3ya.example/o/r.git",
                "x-access-token:idn-token",
            ),
            (
                "https://alice%40corp.com@git.corp.com/o/r.git",
                "alice@corp.com:corp-token",
            ),
            (
                "https://git.corp.com:443/o/r.git",
                "alice@corp.com:corp-token",
            ),
        ] {
            assert_eq!(
                credentials_from(&auth, url, url).as_deref(),
                Some(expected),
                "for {url}"
            );
        }
        // A line break would start a line of its own in the answer.
        let url = "https://a%0ahost=evil.example@git.corp.com/o/r.git";
        assert_eq!(token_for(&auth, url), None);
    }

    #[test]
    fn no_token_is_offered_over_plain_http() {
        for asked in ["http://github.com/o/r.git", "https://github.com/o/r.git"] {
            assert_eq!(credentials_for("http://github.com/o/r.git", asked), None);
        }
    }

    // ─── against a repository ──────────────────────────────────────────────

    #[test]
    fn a_push_uses_the_remotes_push_url() {
        let repo = rgitui_test_support::TempRepo::init();
        let git = repo.repo();
        git.remote("origin", "https://github.com/o/r.git").unwrap();
        let push = ["push", "origin", "HEAD:refs/heads/main"];
        assert_eq!(
            resolve_remote_url(repo.path(), &push).as_deref(),
            Some("https://github.com/o/r.git")
        );
        git.remote_set_pushurl("origin", Some("git@git.corp.com:o/r.git"))
            .unwrap();
        assert_eq!(
            resolve_remote_url(repo.path(), &push).as_deref(),
            Some("git@git.corp.com:o/r.git")
        );
        assert_eq!(
            resolve_remote_url(repo.path(), &["fetch", "--prune", "origin"]).as_deref(),
            Some("https://github.com/o/r.git")
        );
    }

    /// `github-work` is an alias only ssh knows, so the HTTPS retry has no
    /// host to reach. Its error must not hide the one that matters.
    #[test]
    fn a_failed_https_retry_reports_the_ssh_failure() {
        let repo = rgitui_test_support::TempRepo::init();
        repo.repo()
            .remote("origin", "git@github-work.invalid:o/r.git")
            .unwrap();
        let mut config = repo.repo().config().unwrap();
        config
            .set_str(
                "core.sshCommand",
                "echo 'git@github-work: Permission denied (publickey).' >&2; exit 255; #",
            )
            .unwrap();
        config.set_str("credential.helper", "none").unwrap();
        // Refused at once, whatever proxy or network the machine has.
        config.set_str("http.proxy", "http://127.0.0.1:1").unwrap();

        let error = run_git_network_command(
            repo.path(),
            &["fetch", "origin"],
            &OperationCancel::default(),
        )
        .unwrap_err();

        assert!(
            error.to_string().contains("Permission denied (publickey)"),
            "got {error}"
        );
        assert!(matches!(
            super::super::failure::failure_of(&error),
            Some(OperationFailure::Auth(AuthFailure {
                reason: AuthFailureReason::PublicKeyDenied,
                ..
            }))
        ));
    }

    #[test]
    fn a_shown_url_carries_no_credentials() {
        for (url, shown) in [
            ("https://alice:s3cret@host/o/r.git", "https://host/o/r.git"),
            ("https://ghp_token@github.com/o/r", "https://github.com/o/r"),
            ("http://a:p@ss@host:8080/r", "http://host:8080/r"),
            ("https://host/o/a@b.git", "https://host/o/a@b.git"),
            ("git@github.com:o/r.git", "git@github.com:o/r.git"),
            // Passwords nobody escaped.
            ("https://user:pa#ss@host/o/r", "https://host/o/r"),
            ("https://user:pa?ss@host/o/r", "https://host/o/r"),
            ("https://user:pa/ss@host/o/r", "https://host/o/r"),
            ("HTTPS://user:pw@host/o/r", "HTTPS://host/o/r"),
            (
                "https://host/o/r.git?private_token=x",
                "https://host/o/r.git",
            ),
            ("ssh://user:pw@host:2222/o/r", "ssh://user@host:2222/o/r"),
            ("ssh://git@host/o/r.git", "ssh://git@host/o/r.git"),
            // Nothing to hide.
            ("https://host:8443/o/r", "https://host:8443/o/r"),
            ("https://[::1]:8443/o/a@b", "https://[::1]:8443/o/a@b"),
            ("ssh://host/o/r.git", "ssh://host/o/r.git"),
            ("/srv/a#b?c.git", "/srv/a#b?c.git"),
            ("file:///srv/a#b.git", "file:///srv/a#b.git"),
        ] {
            assert_eq!(url_without_credentials(url), shown);
        }
    }
}
