//! Name order as people read it: `api-2` before `api-14`, `v0.5.0` before
//! `v0.10.0`.

use std::cmp::Ordering;

/// Compare two names, ignoring case and reading each run of digits as a
/// number. Names equal that way fall back to their exact text, so the order is
/// total and the same on every refresh.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    compare(a, b, |_| Ordering::Less).then_with(|| a.cmp(b))
}

/// The order tags are listed in: the newest version first. A pre-release
/// (`v1.0.0-rc.1`) is older than the release it leads up to.
pub fn newest_tag_first(a: &str, b: &str) -> Ordering {
    compare(b, a, |rest| match rest {
        '-' => Ordering::Greater,
        _ => Ordering::Less,
    })
    .then_with(|| b.cmp(a))
}

/// Compare `a` and `b`. When one ends where the other goes on, `ended` says how
/// the shorter compares, given the longer one's next character.
fn compare(mut a: &str, mut b: &str, ended: impl Fn(char) -> Ordering) -> Ordering {
    loop {
        let (x, y) = match (a.chars().next(), b.chars().next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(y)) => return ended(y),
            (Some(x), None) => return ended(x).reverse(),
            (Some(x), Some(y)) => (x, y),
        };
        let order = if x.is_ascii_digit() && y.is_ascii_digit() {
            let (x, y);
            (x, a) = split_number(a);
            (y, b) = split_number(b);
            // Without leading zeros the longer number is the larger, whatever
            // its size.
            x.len().cmp(&y.len()).then_with(|| x.cmp(y))
        } else {
            a = &a[x.len_utf8()..];
            b = &b[y.len_utf8()..];
            x.to_lowercase().cmp(y.to_lowercase())
        };
        if order.is_ne() {
            return order;
        }
    }
}

/// The run of digits `text` starts with, without leading zeros, and the rest.
fn split_number(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, rest) = text.split_at(end);
    (digits.trim_start_matches('0'), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(mut names: Vec<&str>, order: fn(&str, &str) -> Ordering) -> Vec<&str> {
        names.sort_by(|a, b| order(a, b));
        names
    }

    #[test]
    fn numbers_in_names_sort_by_value() {
        assert_eq!(
            sorted(vec!["api-14", "api-2", "API-3", "api"], natural_cmp),
            vec!["api", "api-2", "API-3", "api-14"]
        );
        assert_eq!(
            sorted(vec!["v0.10.0", "v0.5.0", "v0.5.10", "v0.5.9"], natural_cmp),
            vec!["v0.5.0", "v0.5.9", "v0.5.10", "v0.10.0"]
        );
    }

    #[test]
    fn long_digit_runs_and_leading_zeros_compare_by_value() {
        let long = "n99999999999999999999999999999999999998";
        let longer = "n99999999999999999999999999999999999999";
        assert_eq!(natural_cmp(long, longer), Ordering::Less);
        assert_eq!(natural_cmp("n007", "n8"), Ordering::Less);
        assert_eq!(natural_cmp("n8", "n007"), Ordering::Greater);
        assert_eq!(natural_cmp("n0", "n1"), Ordering::Less);
    }

    #[test]
    fn names_that_read_the_same_still_have_one_order() {
        assert_ne!(natural_cmp("Main", "main"), Ordering::Equal);
        assert_ne!(natural_cmp("n01", "n1"), Ordering::Equal);
        assert_eq!(natural_cmp("main", "main"), Ordering::Equal);
    }

    #[test]
    fn tags_list_the_newest_version_first() {
        assert_eq!(
            sorted(
                vec![
                    "v0.5.0",
                    "v1.0.0-rc.2",
                    "v0.10.0",
                    "v1.0.0",
                    "v1.0.0-rc.10",
                    "v1.0.0.1"
                ],
                newest_tag_first
            ),
            vec![
                "v1.0.0.1",
                "v1.0.0",
                "v1.0.0-rc.10",
                "v1.0.0-rc.2",
                "v0.10.0",
                "v0.5.0"
            ]
        );
    }
}
