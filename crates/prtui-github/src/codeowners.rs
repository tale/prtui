//! Who a CODEOWNERS file names for a set of changed paths.
//!
//! GitHub reads the file from the base branch and, for each path, takes the
//! owners of the last rule that matches it. Patterns follow `.gitignore` with
//! GitHub's exceptions: no `!` negation and no `[ ]` ranges, and `\#` escapes a
//! pattern that starts with `#`.

/// Where GitHub looks for the file, in the order it looks.
pub const LOCATIONS: [&str; 3] =
    [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

struct Rule<'a> {
    pattern: &'a str,
    owners: Vec<&'a str>,
}

/// The owners of `paths`, each once, in the order they first come up. A
/// handle loses its `@`, so `@org/team` reads as `org/team`.
pub fn owners<'a>(
    file: &str,
    paths: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let rules = parse(file);
    let mut owners: Vec<String> = Vec::new();

    for path in paths {
        let Some(rule) =
            rules.iter().rev().find(|rule| matches(rule.pattern, path))
        else {
            continue;
        };

        for owner in &rule.owners {
            let owner = owner.strip_prefix('@').unwrap_or(owner);
            if !owners.iter().any(|known| known.eq_ignore_ascii_case(owner)) {
                owners.push(owner.to_owned());
            }
        }
    }

    owners
}

fn parse(file: &str) -> Vec<Rule<'_>> {
    file.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }

            // An owner never starts with `#`, so one that does begins a
            // trailing comment.
            let mut words = line
                .split_whitespace()
                .take_while(|word| !word.starts_with('#'));
            let pattern = words.next()?;
            let pattern = pattern.strip_prefix('\\').unwrap_or(pattern);

            Some(Rule {
                pattern,
                owners: words.collect(),
            })
        })
        .collect()
}

fn matches(pattern: &str, path: &str) -> bool {
    let is_directory = pattern.ends_with('/');
    let pattern = pattern.trim_end_matches('/');

    // A slash anywhere but the end ties the pattern to the root. Without one
    // it matches at any depth.
    let is_anchored = pattern.contains('/');
    let pattern = pattern.trim_start_matches('/');
    let mut wanted: Vec<&str> = pattern.split('/').collect();
    if !is_anchored {
        wanted.insert(0, "**");
    }

    let segments: Vec<&str> = path.split('/').collect();

    // A pattern ending in a plain name names a directory as much as a file,
    // and a directory covers everything under it. One ending in a wildcard
    // only reaches what sits directly there: GitHub's `docs/*` owns
    // `docs/a.md` but not `docs/build/a.md`.
    let covers_directories =
        wanted.last().is_some_and(|last| !last.contains('*'));
    (1..=segments.len()).any(|end| {
        let is_whole = end == segments.len();
        if is_whole && is_directory {
            return false;
        }
        if !is_whole && !covers_directories {
            return false;
        }
        match_segments(&wanted, &segments[..end])
    })
}

fn match_segments(wanted: &[&str], segments: &[&str]) -> bool {
    match wanted.split_first() {
        None => segments.is_empty(),
        Some((&"**", [])) => !segments.is_empty(),
        Some((&"**", rest)) => (0..=segments.len())
            .any(|skip| match_segments(rest, &segments[skip..])),
        Some((first, rest)) => {
            segments.split_first().is_some_and(|(segment, others)| {
                glob(first.as_bytes(), segment.as_bytes())
                    && match_segments(rest, others)
            })
        }
    }
}

// `*` for any run of characters and `?` for one, within a single segment.
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => {
            (0..=text.len()).any(|skip| glob(rest, &text[skip..]))
        }
        Some((b'?', rest)) => !text.is_empty() && glob(rest, &text[1..]),
        Some((byte, rest)) => {
            text.first() == Some(byte) && glob(rest, &text[1..])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner_of(file: &str, path: &str) -> Vec<String> {
        owners(file, [path])
    }

    // The examples from GitHub's documentation for the file.
    #[test]
    fn patterns_match_the_way_github_documents_them() {
        let cases = [
            ("*", "anything/at/all.rs", true),
            ("*.js", "src/deep/app.js", true),
            ("*.js", "src/app.jsx", false),
            ("*.go", "main.go", true),
            ("/build/logs/", "build/logs/a/b.txt", true),
            ("/build/logs/", "other/build/logs/a.txt", false),
            ("docs/*", "docs/getting-started.md", true),
            ("docs/*", "docs/build-app/troubleshooting.md", false),
            ("apps/", "apps/web/index.ts", true),
            ("apps/", "nested/apps/web/index.ts", true),
            ("/docs/", "docs/a/b.md", true),
            ("/docs/", "src/docs/a.md", false),
            ("**/logs", "build/logs/a.txt", true),
            ("**/logs", "deeply/nested/logs/a.txt", true),
            ("/scripts/", "scripts/run.sh", true),
            ("README.md", "nested/README.md", true),
            ("/README.md", "nested/README.md", false),
            ("src/**/test.rs", "src/test.rs", true),
            ("src/**/test.rs", "src/a/b/test.rs", true),
            ("docs/**", "docs/a/b.md", true),
            ("ap?s/", "apps/a.ts", true),
        ];

        for (pattern, path, expected) in cases {
            assert_eq!(matches(pattern, path), expected, "{pattern} on {path}");
        }
    }

    #[test]
    fn the_last_matching_rule_wins_even_when_it_names_nobody() {
        let file = "\
# Everyone looks at everything
*       @org/everyone
*.rs    @alice @org/rust   # trailing note
/apps/github
\\#odd  @carol
";

        assert_eq!(owner_of(file, "src/main.rs"), ["alice", "org/rust"]);
        assert_eq!(owner_of(file, "README.md"), ["org/everyone"]);
        assert!(owner_of(file, "apps/github/main.rs").is_empty());
        assert_eq!(owner_of(file, "#odd"), ["carol"]);
    }

    #[test]
    fn each_owner_is_named_once_however_many_paths_they_own() {
        let file = "*.rs @Alice\n*.md @alice user@example.com\n";

        assert_eq!(
            owners(file, ["a.rs", "b.md", "c.rs"]),
            ["Alice", "user@example.com"]
        );
    }
}
