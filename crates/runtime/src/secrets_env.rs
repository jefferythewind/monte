//! Loading a `--secrets-env` file without ever echoing what is in it.
//!
//! `dotenvy`'s own parse error quotes the line it could not parse, and that
//! line may hold a private key. These errors name the file and the line
//! number only.

use std::path::Path;

/// Loads `path` over the process environment, as `dotenvy::from_path_override`
/// does. An error names `path` and, for a line that does not parse, its line
/// number, never its text.
pub fn load(path: &Path) -> Result<(), String> {
    dotenvy::from_path_override(path).map_err(|error| describe(path, error))
}

fn describe(path: &Path, error: dotenvy::Error) -> String {
    let file = path.display();
    match error {
        dotenvy::Error::LineParse(line, _) => match line_number(path, &line) {
            Some(number) => format!("{file}: line {number} is not a valid KEY=value line"),
            None => format!("{file}: a line is not a valid KEY=value line"),
        },
        dotenvy::Error::Io(error) => format!("{file}: {error}"),
        // Loading a file never returns `EnvVar`; any other error is reported
        // without its text all the same.
        _ => format!("{file}: cannot be loaded"),
    }
}

/// The 1-based number of the line where `line` (the text dotenvy failed on,
/// which may span several physical lines) starts; `None` unless that text
/// occurs exactly once, rather than risk naming the wrong line.
fn line_number(path: &Path, line: &str) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return None;
    }
    let mut starts = text.match_indices(line).map(|(start, _)| start);
    let start = starts.next()?;
    if starts.next().is_some() {
        return None;
    }
    Some(text[..start].matches('\n').count() + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A well-known test key (Hardhat account 0), never a real one.
    const KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

    fn write(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "algo-mm-secrets-env-{}-{name}.env",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    /// Set by the good line of each test file; only these tests use it, and
    /// they remove it, so other tests in this process never see it.
    const TEST_VAR: &str = "ALGO_MM_SECRETS_ENV_TEST_ONLY";

    #[test]
    fn a_bad_line_is_reported_by_number_without_its_text() {
        for (name, bad_line) in [
            ("missing-equals", format!("STRATEGY_PRIVATE_KEY {KEY}")),
            ("unterminated-quote", format!("STRATEGY_PRIVATE_KEY='{KEY}")),
            ("bad-key", format!("STRATEGY-PRIVATE KEY={KEY}")),
        ] {
            let path = write(name, &format!("# comment\n{TEST_VAR}=1\n{bad_line}\n"));
            let error = load(&path).unwrap_err();
            std::fs::remove_file(&path).unwrap();
            // SAFETY: only these tests read or write this variable.
            unsafe { std::env::remove_var(TEST_VAR) };
            assert!(
                error.starts_with(&format!("{}: ", path.display())),
                "{error}"
            );
            assert!(error.contains("line 3"), "{name}: {error}");
            for window in KEY.as_bytes().windows(8) {
                let digits = std::str::from_utf8(window).unwrap();
                assert!(!error.contains(digits), "{name}: {error}");
            }
        }
    }

    #[test]
    fn a_bad_line_that_occurs_twice_is_not_given_a_number() {
        let bad_line = format!("STRATEGY_PRIVATE_KEY {KEY}");
        let path = write("twice", &format!("# {bad_line}\n{bad_line}\n"));
        let error = load(&path).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert!(
            error.ends_with(": a line is not a valid KEY=value line"),
            "{error}"
        );
        assert!(!error.contains(&KEY[..8]), "{error}");
    }

    #[test]
    fn a_missing_file_names_the_path() {
        let error = load(Path::new("/nonexistent/secrets.env")).unwrap_err();
        assert!(error.starts_with("/nonexistent/secrets.env: "), "{error}");
    }
}
