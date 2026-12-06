//! Pushing a branch and opening its pull request, for `odx migrate pr`,
//! `odx port --open-pr` and ports the bot makes: to the remote when the
//! token may push there, else to the user's fork (found or created), or to
//! a remote of their choice.

use odx_core::system::OsRunner;
use odx_core::{Exit, Invocation};
use odx_forge::{ForgeClient, ForgeError, ForgeKind, Http, Opened, Proposal, RepoUrl, ReqwestHttp};
use schemars::JsonSchema;
use serde::Serialize;

use super::{Report, output_of};
use crate::Context;

pub(crate) fn git(ctx: &Context<'_>) -> Invocation {
    Invocation::new("git").arg("-C").arg(ctx.dir.as_os_str())
}

/// `upstream` when the clone has it, else `origin`.
pub(crate) fn default_remote(ctx: &Context<'_>) -> String {
    let remotes = output_of(&git(ctx).arg("remote")).unwrap_or_default();
    let upstream = remotes.lines().any(|remote| remote == "upstream");
    if upstream { "upstream" } else { "origin" }.to_owned()
}

/// The repository `remote` points at, when it is on a forge: the URL git
/// uses, or as configured when `insteadOf` turns it into something that is
/// not on a forge.
pub(crate) fn forge_repo(ctx: &Context<'_>, remote: &str) -> Option<RepoUrl> {
    let key = format!("remote.{remote}.url");
    let urls = [
        git(ctx).args(["remote", "get-url", remote]),
        git(ctx).args(["config", "--get", &key]),
    ];
    urls.iter()
        .find_map(|query| RepoUrl::parse(&output_of(query).unwrap_or_default()))
}

/// A pushed branch and the pull request opened for it.
#[derive(Debug)]
pub(crate) struct Pushed {
    /// Where the branch went: a remote or a URL.
    pub(crate) to: String,
    pub(crate) opened: Opened,
    pub(crate) draft: bool,
}

pub(crate) fn opened_text(pushed: &Pushed) -> String {
    let draft = if pushed.draft { " as a draft" } else { "" };
    format!(
        "pushed to {}\nopened {}{draft}\n",
        pushed.to, pushed.opened.url
    )
}

/// A pushed branch and the pull request opened for it.
#[derive(Debug, Serialize, JsonSchema)]
pub(crate) struct OpenedJson<'a> {
    /// Always `opened`.
    #[schemars(extend("const" = "opened"))]
    status: &'static str,
    /// Where the branch went: a remote or a URL.
    pushed_to: &'a str,
    /// The pull request number.
    number: u64,
    /// The pull request page.
    url: &'a str,
    /// Whether it was opened as a draft.
    draft: bool,
}

impl<'a> OpenedJson<'a> {
    pub(crate) fn of(pushed: &'a Pushed) -> Self {
        Self {
            status: "opened",
            pushed_to: &pushed.to,
            number: pushed.opened.number,
            url: &pushed.opened.url,
            draft: pushed.draft,
        }
    }
}

/// Where to push a branch for a fork: like the remote's URL, SSH or HTTPS.
fn push_url(remote_url: &str, fork: &RepoUrl) -> String {
    if remote_url.starts_with("git@") || remote_url.starts_with("ssh://") {
        format!("git@{}:{}.git", fork.host, fork.path)
    } else {
        format!("{}/{}.git", fork.origin(), fork.path)
    }
}

/// A forge error as the report that ends the command.
#[expect(
    clippy::needless_pass_by_value,
    reason = "`map_err` hands the error over by value"
)]
fn failure(e: ForgeError) -> Report {
    Report::error(Exit::Failure, e.to_string())
}

/// A branch to push and the pull request to open for it.
#[derive(Debug)]
pub(crate) struct Proposed<'a> {
    /// The branch checked out.
    pub(crate) branch: &'a str,
    /// The branch the pull request targets.
    pub(crate) base: &'a str,
    /// The remote the base comes from.
    pub(crate) remote: &'a str,
    /// The repository `remote` points at.
    pub(crate) upstream: &'a RepoUrl,
    /// A remote to push to instead.
    pub(crate) push_remote: Option<&'a str>,
    /// Open it as a draft.
    pub(crate) draft: bool,
    /// The branch is odx's own: replace what the remote has of it.
    pub(crate) replace: bool,
    pub(crate) title: String,
    pub(crate) body: String,
}

/// Push the branch and open its pull request.
pub(crate) fn propose(ctx: &Context<'_>, proposed: &Proposed<'_>) -> Result<Pushed, Report> {
    let sleep = std::thread::sleep;
    ReqwestHttp::new().map_err(failure).and_then(|http| {
        let client = ForgeClient::new(&http as &dyn Http, ctx.env, &OsRunner, &sleep);
        push_and_open(ctx, &client, proposed)
    })
}

/// What [`publish`] did with a branch.
#[derive(Debug)]
pub(crate) enum Published {
    /// Pushed, and its pull request opened.
    Opened(Pushed),
    /// Pushed to a fork only: `compare` is the page to open the pull
    /// request from.
    Pushed { to: String, compare: String },
}

/// Push the branch; open its pull request when it went to the repository
/// itself, or to a fork with `from_fork`.
pub(crate) fn publish(
    ctx: &Context<'_>,
    proposed: &Proposed<'_>,
    from_fork: bool,
) -> Result<Published, Report> {
    let sleep = std::thread::sleep;
    ReqwestHttp::new().map_err(failure).and_then(|http| {
        let client = ForgeClient::new(&http as &dyn Http, ctx.env, &OsRunner, &sleep);
        let (target, head, kind) = push(ctx, &client, proposed)?;
        if from_fork || head.path == proposed.upstream.path {
            open(&client, proposed, target, &head, kind).map(Published::Opened)
        } else {
            Ok(Published::Pushed {
                compare: compare_url(
                    kind,
                    proposed.upstream,
                    &head,
                    proposed.base,
                    proposed.branch,
                ),
                to: target,
            })
        }
    })
}

/// The page where a person opens the pull request of `branch` of `head`
/// (a fork) into `base` of `upstream`.
fn compare_url(
    kind: ForgeKind,
    upstream: &RepoUrl,
    head: &RepoUrl,
    base: &str,
    branch: &str,
) -> String {
    let owner = head.path.rsplit_once('/').map_or("", |(owner, _)| owner);
    match kind {
        ForgeKind::Github => format!(
            "{}/{}/compare/{base}...{owner}:{branch}?expand=1",
            upstream.origin(),
            upstream.path
        ),
        ForgeKind::Gitea => format!(
            "{}/{}/compare/{base}...{owner}:{branch}",
            upstream.origin(),
            upstream.path
        ),
        ForgeKind::Gitlab => format!(
            "{}/{}/-/merge_requests/new?merge_request%5Bsource_branch%5D={branch}",
            head.origin(),
            head.path
        ),
    }
}

fn push_and_open(
    ctx: &Context<'_>,
    client: &ForgeClient<'_>,
    proposed: &Proposed<'_>,
) -> Result<Pushed, Report> {
    let (target, head, kind) = push(ctx, client, proposed)?;
    open(client, proposed, target, &head, kind)
}

/// Push the branch: where it went, the repository that is, and the forge.
fn push(
    ctx: &Context<'_>,
    client: &ForgeClient<'_>,
    proposed: &Proposed<'_>,
) -> Result<(String, RepoUrl, ForgeKind), Report> {
    let upstream = proposed.upstream;
    let kind = client.kind(upstream).map_err(failure)?;
    let (target, head) = if let Some(other) = proposed.push_remote {
        let head = forge_repo(ctx, other).ok_or_else(|| {
            Report::error(
                Exit::Failure,
                format!("the remote {other} is not on a forge"),
            )
        })?;
        (other.to_owned(), head)
    } else if client.can_push(upstream, kind).map_err(failure)? {
        (proposed.remote.to_owned(), upstream.clone())
    } else {
        let fork = client.fork(upstream, kind).map_err(failure)?;
        let key = format!("remote.{}.url", proposed.remote);
        let url = output_of(&git(ctx).args(["config", "--get", &key])).unwrap_or_default();
        (push_url(&url, &fork), fork)
    };
    let refspec = format!(
        "{}HEAD:refs/heads/{}",
        if proposed.replace { "+" } else { "" },
        proposed.branch
    );
    super::run_checked(
        &git(ctx).args(["push", "--quiet", &target, &refspec]),
        "git push",
    )
    .map_err(|e| Report::error(Exit::Failure, e))?;
    Ok((target, head, kind))
}

/// Open the pull request of the branch pushed to `target` (`head`).
fn open(
    client: &ForgeClient<'_>,
    proposed: &Proposed<'_>,
    target: String,
    head: &RepoUrl,
    kind: ForgeKind,
) -> Result<Pushed, Report> {
    let proposal = Proposal {
        head,
        branch: proposed.branch,
        base: proposed.base,
        title: &proposed.title,
        body: &proposed.body,
        draft: proposed.draft,
    };
    let opened = client
        .open_pull_request(proposed.upstream, kind, &proposal)
        .map_err(failure)?;
    Ok(Pushed {
        to: target,
        opened,
        draft: proposed.draft,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_push_urls_follow_the_remote() {
        let fork = RepoUrl::parse("https://github.com/me/pos").unwrap();
        assert_eq!(
            push_url("git@github.com:OCA/pos.git", &fork),
            "git@github.com:me/pos.git"
        );
        assert_eq!(
            push_url("ssh://git@github.com/OCA/pos", &fork),
            "git@github.com:me/pos.git"
        );
        assert_eq!(
            push_url("https://github.com/OCA/pos", &fork),
            "https://github.com/me/pos.git"
        );
    }

    #[test]
    fn compare_pages_per_forge() {
        let upstream = RepoUrl::parse("https://forge.example/OCA/pos").unwrap();
        let fork = RepoUrl::parse("https://forge.example/me/pos").unwrap();
        let page = |kind| compare_url(kind, &upstream, &fork, "17.0", "17.0-port-x");
        assert_eq!(
            page(ForgeKind::Github),
            "https://forge.example/OCA/pos/compare/17.0...me:17.0-port-x?expand=1"
        );
        assert_eq!(
            page(ForgeKind::Gitea),
            "https://forge.example/OCA/pos/compare/17.0...me:17.0-port-x"
        );
        assert_eq!(
            page(ForgeKind::Gitlab),
            "https://forge.example/me/pos/-/merge_requests/new?merge_request%5Bsource_branch%5D=17.0-port-x"
        );
    }
}
