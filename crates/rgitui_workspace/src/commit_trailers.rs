//! The trailer block of a commit message: the `Token: value` lines at its end
//! that `git interpret-trailers` reads. Git only reads the last paragraph, so
//! co-authors go into the block that is there rather than after a blank line.

/// The trailer naming a co-author, as GitHub and git write it.
const CO_AUTHOR_TOKEN: &str = "Co-Authored-By";

/// A co-author entry for the `Co-Authored-By:` trailer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoAuthor {
    pub name: String,
    pub email: String,
}

impl CoAuthor {
    /// `Name <email>`, as the trailer names the co-author.
    pub fn trailer_identity(&self) -> String {
        format!("{} <{}>", self.name, self.email)
    }

    pub fn trailer(&self) -> String {
        format!("{CO_AUTHOR_TOKEN}: {}", self.trailer_identity())
    }

    /// The co-author a line of a trailer block names, if it names one.
    fn from_trailer(line: &str) -> Option<Self> {
        let (token, value) = line.split_once(':')?;
        if !token.trim_end().eq_ignore_ascii_case(CO_AUTHOR_TOKEN) {
            return None;
        }
        let (name, email) = value.trim().strip_suffix('>')?.split_once('<')?;
        let (name, email) = (name.trim(), email.trim());
        (!name.is_empty() && !email.is_empty()).then(|| Self {
            name: name.to_string(),
            email: email.to_string(),
        })
    }

    fn is_same_person(&self, other: &Self) -> bool {
        self.email.eq_ignore_ascii_case(&other.email)
    }
}

/// The commit message for a summary, a description and the co-authors added
/// to it, each named once.
pub(crate) fn compose_message(summary: &str, description: &str, co_authors: &[CoAuthor]) -> String {
    let summary = summary.trim();
    let body = description.trim_end();
    let block = trailer_block(body);
    let mut named: Vec<CoAuthor> = block
        .map(|start| {
            body[start..]
                .lines()
                .filter_map(CoAuthor::from_trailer)
                .collect()
        })
        .unwrap_or_default();

    let mut message = summary.to_string();
    if !body.trim().is_empty() {
        message.push_str("\n\n");
        message.push_str(body);
    }
    let mut in_block = block.is_some();
    for co_author in co_authors {
        if named.iter().any(|other| other.is_same_person(co_author)) {
            continue;
        }
        message.push_str(if in_block { "\n" } else { "\n\n" });
        message.push_str(&co_author.trailer());
        in_block = true;
        named.push(co_author.clone());
    }
    message
}

/// Takes the co-authors out of the trailer block of `body`, for a form that
/// lists them apart. Undoes [`compose_message`].
pub(crate) fn take_co_authors(body: &str) -> (String, Vec<CoAuthor>) {
    let body = body.trim_end();
    let Some(start) = trailer_block(body) else {
        return (body.to_string(), Vec::new());
    };
    let mut co_authors = Vec::new();
    let mut kept = String::from(&body[..start]);
    for line in body[start..].lines() {
        match CoAuthor::from_trailer(line) {
            Some(co_author) => co_authors.push(co_author),
            None => {
                kept.push_str(line);
                kept.push('\n');
            }
        }
    }
    kept.truncate(kept.trim_end().len());
    (kept, co_authors)
}

/// Where the last paragraph of `body` starts, if it is made of trailers.
fn trailer_block(body: &str) -> Option<usize> {
    let mut start = body.len();
    for line in body.split_inclusive('\n').rev() {
        if line.trim().is_empty() {
            break;
        }
        start -= line.len();
    }
    let mut lines = body[start..].lines().peekable();
    let first = lines.peek()?;
    if !is_trailer(first) {
        return None;
    }
    lines
        // An indented line continues the value above it.
        .all(|line| line.starts_with([' ', '\t']) || is_trailer(line))
        .then_some(start)
}

fn is_trailer(line: &str) -> bool {
    line.starts_with("(cherry picked from commit ")
        || line.split_once(':').is_some_and(|(token, value)| {
            !token.is_empty()
                && token.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && value.starts_with([' ', '\t'])
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn co_author(name: &str) -> CoAuthor {
        CoAuthor {
            name: name.into(),
            email: format!("{}@example.com", name.to_lowercase()),
        }
    }

    #[test]
    fn a_co_author_is_named_in_gits_trailer_form() {
        assert_eq!(
            CoAuthor {
                name: "Bob Jr.".into(),
                email: "bob+tag@example.com".into(),
            }
            .trailer(),
            "Co-Authored-By: Bob Jr. <bob+tag@example.com>"
        );
    }

    #[test]
    fn co_authors_share_one_block() {
        assert_eq!(
            compose_message("fix", "", &[co_author("Ann")]),
            "fix\n\nCo-Authored-By: Ann <ann@example.com>"
        );
        assert_eq!(
            compose_message("fix", "Why.\n", &[co_author("Ann"), co_author("Ben")]),
            "fix\n\nWhy.\n\n\
             Co-Authored-By: Ann <ann@example.com>\n\
             Co-Authored-By: Ben <ben@example.com>"
        );
    }

    #[test]
    fn co_authors_join_the_trailers_already_there() {
        assert_eq!(
            compose_message(
                "fix",
                "Why.\n\nFixes: #12\nSigned-off-by: Cy <cy@example.com>\n",
                &[co_author("Ann")]
            ),
            "fix\n\nWhy.\n\nFixes: #12\nSigned-off-by: Cy <cy@example.com>\n\
             Co-Authored-By: Ann <ann@example.com>"
        );
    }

    #[test]
    fn a_summary_that_looks_like_a_trailer_is_not_one() {
        assert_eq!(
            compose_message("fix: a thing", "", &[co_author("Ann")]),
            "fix: a thing\n\nCo-Authored-By: Ann <ann@example.com>"
        );
        assert_eq!(
            compose_message("fix", "Results were:\nfast", &[co_author("Ann")]),
            "fix\n\nResults were:\nfast\n\nCo-Authored-By: Ann <ann@example.com>"
        );
    }

    #[test]
    fn nobody_is_named_twice() {
        let body = "co-authored-by: Ann B. <ANN@example.com>";
        assert_eq!(
            compose_message(
                "fix",
                body,
                &[co_author("Ann"), co_author("Ben"), co_author("Ben")]
            ),
            format!("fix\n\n{body}\nCo-Authored-By: Ben <ben@example.com>")
        );
    }

    #[test]
    fn co_authors_come_back_out_of_the_message() {
        let authors = [co_author("Ann"), co_author("Ben")];
        for body in ["", "Why.", "Why.\n\nFixes: #12\nChange-Id: Iabc"] {
            let message = compose_message("fix", body, &authors);
            let composed = message.strip_prefix("fix\n\n").unwrap();
            assert_eq!(take_co_authors(composed), (body.into(), authors.to_vec()));
        }
        assert_eq!(take_co_authors("a: b"), ("a: b".into(), Vec::new()));
    }

    #[cfg(unix)]
    #[test]
    fn git_reads_every_co_author() {
        use std::io::Write;
        let message = compose_message("fix", "Why.", &[co_author("Ann"), co_author("Ben")]);
        let mut git = std::process::Command::new("git")
            .args(["interpret-trailers", "--parse"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        git.stdin
            .take()
            .unwrap()
            .write_all(message.as_bytes())
            .unwrap();
        let output = git.wait_with_output().unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap().lines().count(), 2);
    }
}
