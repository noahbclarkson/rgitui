//! Which GitHub repositories a repository's remotes point at.

use gpui::prelude::*;
use gpui::{div, AnyElement, App, Context, Entity, SharedString};
use rgitui_git::RemoteInfo;
use rgitui_theme::ActiveTheme;
use rgitui_ui::{Select, SelectOption};

/// A repository on github.com.
#[derive(Debug, Clone)]
pub struct GithubRepo {
    pub owner: String,
    pub name: String,
}

impl GithubRepo {
    pub fn new(owner: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            name: name.into(),
        }
    }

    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }
}

/// GitHub names keep the case they were given but are compared without it.
impl PartialEq for GithubRepo {
    fn eq(&self, other: &Self) -> bool {
        self.owner.eq_ignore_ascii_case(&other.owner) && self.name.eq_ignore_ascii_case(&other.name)
    }
}

impl Eq for GithubRepo {}

/// A repository on github.com and the remote that points at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubRemote {
    pub remote: String,
    pub repo: GithubRepo,
}

/// The GitHub repositories of a repository's remotes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GithubRemotes(Vec<GithubRemote>);

impl GithubRemotes {
    /// Reads `remotes` in the order their pull requests and issues matter:
    /// `upstream` first, since by convention it is the project a fork was made
    /// from, then `origin`, then the rest. Two remotes of one repository count
    /// once.
    pub fn new(remotes: &[RemoteInfo]) -> Self {
        let mut ordered: Vec<&RemoteInfo> = remotes.iter().collect();
        ordered.sort_by_key(|remote| match remote.name.as_str() {
            "upstream" => 0,
            "origin" => 1,
            _ => 2,
        });
        let mut found: Vec<GithubRemote> = Vec::new();
        for remote in ordered {
            let repo = remote.url.as_deref().and_then(parse_github_repo);
            if let Some(repo) = repo.filter(|repo| !found.iter().any(|seen| seen.repo == *repo)) {
                found.push(GithubRemote {
                    remote: remote.name.clone(),
                    repo,
                });
            }
        }
        Self(found)
    }

    /// The repository named `full_name`, as `owner/name`.
    pub fn named(&self, full_name: &str) -> Option<&GithubRepo> {
        self.iter()
            .map(|remote| &remote.repo)
            .find(|repo| repo.full_name() == full_name)
    }

    pub fn iter(&self) -> impl Iterator<Item = &GithubRemote> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The repository whose pull requests and issues are shown: the one
    /// `chosen` while a remote still points at it, else the first.
    pub fn shown(&self, chosen: Option<&GithubRepo>) -> Option<&GithubRemote> {
        chosen
            .and_then(|chosen| self.0.iter().find(|remote| remote.repo == *chosen))
            .or_else(|| self.0.first())
    }

    /// The repository the user's own branches are pushed to: `origin`'s, or
    /// the first when `origin` is not on GitHub.
    pub fn own(&self) -> Option<&GithubRemote> {
        self.0
            .iter()
            .find(|remote| remote.remote == "origin")
            .or_else(|| self.0.first())
    }
}

/// The dropdown a panel offers when the remotes point at more than one GitHub
/// repository.
pub(crate) fn repository_select(id: &'static str, cx: &mut App) -> Entity<Select> {
    cx.new(|cx| {
        let mut select = Select::new(id, cx);
        select.set_full_width(true, cx);
        select
    })
}

/// Lists `remotes` in `select`, with `shown` selected. Each is named by its
/// repository, and by its remote, which is how the user knows them apart.
pub(crate) fn update_repository_select<V: 'static>(
    select: &Entity<Select>,
    remotes: &GithubRemotes,
    shown: Option<&GithubRepo>,
    cx: &mut Context<V>,
) {
    let options = remotes
        .iter()
        .map(|remote| {
            let name = remote.repo.full_name();
            SelectOption::new(name.clone(), name).detail(remote.remote.clone())
        })
        .collect();
    let selected = shown.map(|repo| SharedString::from(repo.full_name()));
    select.update(cx, |select, cx| {
        select.set_options(options, cx);
        select.set_selected(selected, cx);
    });
}

/// The strip under a panel's toolbar that holds its repository dropdown.
pub(crate) fn repository_row(select: &Entity<Select>, cx: &App) -> AnyElement {
    div()
        .flex_none()
        .w_full()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(cx.colors().border_variant)
        .child(select.clone())
        .into_any_element()
}

fn is_github_host(host: &str) -> bool {
    // `ssh.github.com` is GitHub's SSH server on port 443, for networks that
    // block port 22.
    ["github.com", "www.github.com", "ssh.github.com"]
        .iter()
        .any(|github| host.eq_ignore_ascii_case(github))
}

/// The github.com repository a remote URL points at, from either form git
/// accepts: `https://github.com/owner/name.git`, with or without a user and a
/// port, or `git@github.com:owner/name.git`.
pub fn parse_github_repo(url: &str) -> Option<GithubRepo> {
    let url = url.trim();
    let (host, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let known = ["https", "http", "ssh", "git"]
                .iter()
                .any(|known| scheme.eq_ignore_ascii_case(known));
            if !known {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            let host = authority.rsplit('@').next()?;
            (host.split(':').next()?, path)
        }
        None => {
            let (authority, path) = url.split_once(':')?;
            (authority.rsplit('@').next()?, path)
        }
    };
    if !is_github_host(host) {
        return None;
    }
    let path = path.trim_matches('/');
    let (owner, name) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return None;
    }
    Some(GithubRepo::new(owner, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_of_a_github_url_is_read() {
        for url in [
            "https://github.com/owner/repo",
            "https://github.com/owner/repo.git",
            "https://github.com/owner/repo.git/",
            "https://github.com/owner/repo/",
            "http://github.com/owner/repo",
            "https://ada@github.com/owner/repo.git",
            "https://ghp_token@github.com/owner/repo",
            "https://ada:ghp_token@github.com/owner/repo.git",
            "https://github.com:443/owner/repo.git",
            "https://www.github.com/owner/repo",
            "https://GitHub.com/owner/repo",
            "git@github.com:owner/repo.git",
            "git@github.com:owner/repo",
            "git@github.com:/owner/repo.git",
            "github.com:owner/repo.git",
            "ssh://git@github.com/owner/repo",
            "ssh://git@github.com:22/owner/repo.git",
            "ssh://git@ssh.github.com:443/owner/repo.git",
            "git://github.com/owner/repo.git",
        ] {
            let repo = parse_github_repo(url).unwrap_or_else(|| panic!("{url} was not read"));
            assert_eq!(repo.full_name(), "owner/repo", "{url}");
        }
        assert_eq!(
            parse_github_repo("https://github.com/owner/site.github.io.git")
                .map(|repo| repo.full_name()),
            Some("owner/site.github.io".to_string())
        );
    }

    #[test]
    fn other_hosts_and_incomplete_paths_are_not_github_repositories() {
        for url in [
            "https://github.com/owner",
            "https://github.com/owner/",
            "https://github.com/owner/repo/tree/main",
            "https://github.com//repo",
            "git@github.com:owner",
            "https://gitlab.com/owner/repo",
            "git@mygithub.com:owner/repo.git",
            "https://github.com.evil.example/owner/repo",
            "https://github.com@evil.example/owner/repo",
            "https://example.com/github.com/owner/repo",
            "file:///srv/github.com/owner/repo",
            "/srv/github.com/owner/repo.git",
            "",
        ] {
            assert_eq!(parse_github_repo(url), None, "{url}");
        }
    }

    fn remote(name: &str, url: &str) -> RemoteInfo {
        RemoteInfo {
            name: name.into(),
            url: Some(url.into()),
            push_url: None,
        }
    }

    #[test]
    fn a_fork_shows_the_project_it_came_from_until_told_otherwise() {
        let remotes = GithubRemotes::new(&[
            remote("colleague", "https://github.com/bob/widgets"),
            remote("origin", "git@github.com:ada/widgets.git"),
            remote("upstream", "https://github.com/acme/widgets.git"),
        ]);
        let shown = |chosen: Option<&GithubRepo>| {
            remotes
                .shown(chosen)
                .map(|remote| remote.repo.full_name())
                .unwrap_or_default()
        };
        assert_eq!(shown(None), "acme/widgets");
        assert_eq!(
            shown(Some(&GithubRepo::new("Ada", "Widgets"))),
            "ada/widgets"
        );
        assert_eq!(
            shown(Some(&GithubRepo::new("gone", "widgets"))),
            "acme/widgets",
            "a repository whose remote was removed is not shown"
        );
        assert_eq!(
            remotes.own().map(|own| own.repo.full_name()).as_deref(),
            Some("ada/widgets")
        );
    }

    #[test]
    fn remotes_elsewhere_and_repeats_are_left_out() {
        let remotes = GithubRemotes::new(&[
            remote("origin", "https://gitlab.com/ada/widgets"),
            remote("github", "https://github.com/ada/widgets"),
            remote("github-ssh", "git@github.com:Ada/widgets.git"),
        ]);
        assert_eq!(remotes.len(), 1);
        assert_eq!(
            remotes.own().map(|own| own.remote.as_str()),
            Some("github"),
            "a remote on GitHub stands in for an origin that is not"
        );
        assert!(GithubRemotes::new(&[remote("origin", "/srv/repo.git")]).is_empty());
    }
}
