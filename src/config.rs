use std::{
    env,
    path::PathBuf,
    time::{Duration, Instant},
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Config {
    pub output_bytes: usize,
    search_timeout: Duration,
    pub max_files: usize,
    pub max_results: usize,
    pub max_entries: usize,
    pub respect_gitignore: bool,
    pub ignored_dirs: Vec<String>,
    pub fuzzy_threshold: f32,
    pub snippet_chars: usize,
    pub enable_tree_sitter: bool,
    pub max_line_length: usize,
    pub backup_dir: Option<PathBuf>,
    pub max_backups: usize,
    pub max_batch_changes: usize,
}

impl Config {
    pub fn from_env() -> Self {
        Self::resolve(|key| env::var(key).ok())
    }

    pub fn deadline(&self) -> Instant {
        let now = Instant::now();
        now.checked_add(self.search_timeout)
            .unwrap_or_else(|| now + DEFAULT_TIMEOUT)
    }

    pub fn timeout_seconds(&self) -> u64 {
        if Instant::now().checked_add(self.search_timeout).is_some() {
            self.search_timeout.as_secs()
        } else {
            DEFAULT_TIMEOUT.as_secs()
        }
    }

    fn resolve(get: impl Fn(&str) -> Option<String>) -> Self {
        let number = |key| {
            let value = get(key)?.trim().parse::<i128>().ok()?;
            usize::try_from(value.max(1)).ok()
        };
        let output_bytes = number("LARGEFILE_MAX_OUTPUT_TOKENS")
            .and_then(|tokens| tokens.checked_mul(4))
            .or_else(|| number("LARGEFILE_MAX_OUTPUT_BYTES"))
            .unwrap_or(8000);
        let search_timeout = number("LARGEFILE_SEARCH_TIMEOUT")
            .map(|seconds| Duration::from_secs(seconds as u64))
            .unwrap_or(DEFAULT_TIMEOUT);
        Self {
            output_bytes,
            backup_dir: env::var_os("LARGEFILE_BACKUP_DIR")
                .map(PathBuf::from)
                .or_else(|| env::home_dir().map(|home| home.join(".largefile/backups"))),
            max_backups: number("LARGEFILE_MAX_BACKUPS").unwrap_or(10),
            max_batch_changes: number("LARGEFILE_MAX_BATCH_CHANGES").unwrap_or(50),
            enable_tree_sitter: get("LARGEFILE_ENABLE_TREE_SITTER")
                .is_none_or(|s| s.eq_ignore_ascii_case("true")),
            max_line_length: number("LARGEFILE_MAX_LINE_LENGTH").unwrap_or(1000),
            search_timeout,
            max_files: number("LARGEFILE_MAX_DIR_SEARCH_FILES").unwrap_or(10_000),
            max_results: number("LARGEFILE_MAX_DIR_SEARCH_RESULTS")
                .unwrap_or(100)
                .min(500),
            max_entries: number("LARGEFILE_MAX_DIR_ENTRIES").unwrap_or(200).min(1000),
            respect_gitignore: get("LARGEFILE_RESPECT_GITIGNORE")
                .is_none_or(|s| s.eq_ignore_ascii_case("true")),
            ignored_dirs: get("LARGEFILE_IGNORED_DIR_PATTERNS")
                .unwrap_or_else(|| "__pycache__,node_modules,.git".into())
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect(),
            fuzzy_threshold: get("LARGEFILE_FUZZY_THRESHOLD")
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|n| n.is_finite())
                .unwrap_or(0.8)
                .clamp(0.0, 1.0),
            snippet_chars: number("LARGEFILE_TRUNCATE_LENGTH")
                .unwrap_or(500)
                .min(output_bytes),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_precedence_and_minimums() {
        let resolve = |tokens: &str, bytes: &str| {
            Config::resolve(|name| match name {
                "LARGEFILE_MAX_OUTPUT_TOKENS" => Some(tokens.to_owned()),
                "LARGEFILE_MAX_OUTPUT_BYTES" => Some(bytes.to_owned()),
                _ => None,
            })
            .output_bytes
        };
        assert_eq!(resolve("1234", "999999"), 4936);
        assert_eq!(resolve("bad", "16001"), 16001);
        assert_eq!(resolve(&usize::MAX.to_string(), "987"), 987);
        assert_eq!(resolve("", &u128::MAX.to_string()), 8000);
        assert_eq!(resolve("-1", "500"), 4);
        assert_eq!(resolve("", "0"), 1);
        let defaults = Config::resolve(|_| None);
        assert_eq!(defaults.output_bytes, 8000);
        assert_eq!(defaults.search_timeout, Duration::from_secs(5));
        assert_eq!(
            Config::resolve(|_| Some("0".into())).search_timeout,
            Duration::from_secs(1)
        );
    }

    #[test]
    fn fuzzy_threshold_clamps_bounds_and_secondary_caps() {
        let fuzzy = |raw: &str| {
            Config::resolve(|name| (name == "LARGEFILE_FUZZY_THRESHOLD").then(|| raw.to_owned()))
                .fuzzy_threshold
        };
        for invalid in ["", "bad", "nan", "NaN", "inf", "-inf", "infinity"] {
            assert_eq!(fuzzy(invalid), 0.8, "{invalid}");
        }
        assert_eq!(fuzzy("-1"), 0.0);
        assert_eq!(fuzzy("-0.01"), 0.0);
        assert_eq!(fuzzy("2.5"), 1.0);
        assert_eq!(fuzzy("1.01"), 1.0);
        assert_eq!(fuzzy(" 0.65 "), 0.65);

        let defaults = Config::resolve(|_| None);
        assert_eq!(defaults.fuzzy_threshold, 0.8);
        assert_eq!(defaults.max_results, 100);
        assert_eq!(defaults.max_entries, 200);
        assert_eq!(defaults.snippet_chars, 500);
        assert!(defaults.enable_tree_sitter);

        let capped = Config::resolve(|name| match name {
            "LARGEFILE_MAX_OUTPUT_BYTES" => Some("120".into()),
            "LARGEFILE_TRUNCATE_LENGTH" => Some("500".into()),
            "LARGEFILE_MAX_DIR_SEARCH_RESULTS" => Some("999".into()),
            "LARGEFILE_MAX_DIR_ENTRIES" => Some("5000".into()),
            "LARGEFILE_ENABLE_TREE_SITTER" => Some("false".into()),
            _ => None,
        });
        assert_eq!(capped.max_results, 500);
        assert_eq!(capped.max_entries, 1000);
        assert_eq!(capped.snippet_chars, 120);
        assert!(!capped.enable_tree_sitter);

        let minimums = Config::resolve(|name| match name {
            "LARGEFILE_MAX_DIR_SEARCH_RESULTS" | "LARGEFILE_MAX_DIR_ENTRIES" => Some("-5".into()),
            "LARGEFILE_ENABLE_TREE_SITTER" => Some("TRUE".into()),
            _ => None,
        });
        assert_eq!(minimums.max_results, 1);
        assert_eq!(minimums.max_entries, 1);
        assert!(minimums.enable_tree_sitter);
    }

    #[test]
    fn gitignore_flag_ignored_dirs_and_search_timeout_bounds() {
        let defaults = Config::resolve(|_| None);
        assert!(defaults.respect_gitignore);
        assert_eq!(
            defaults.ignored_dirs,
            vec!["__pycache__", "node_modules", ".git"]
        );
        assert_eq!(defaults.search_timeout, Duration::from_secs(5));

        for value in ["true", "True", "TRUE"] {
            let cfg =
                Config::resolve(|k| (k == "LARGEFILE_RESPECT_GITIGNORE").then(|| value.to_owned()));
            assert!(cfg.respect_gitignore, "{value}");
        }
        for value in ["false", "False", "0", "", "no"] {
            let cfg =
                Config::resolve(|k| (k == "LARGEFILE_RESPECT_GITIGNORE").then(|| value.to_owned()));
            assert!(!cfg.respect_gitignore, "{value}");
        }

        for empty in ["", " , "] {
            let cfg = Config::resolve(|k| {
                (k == "LARGEFILE_IGNORED_DIR_PATTERNS").then(|| empty.to_owned())
            });
            assert!(cfg.ignored_dirs.is_empty(), "{empty:?}");
        }
        let custom = Config::resolve(|k| match k {
            "LARGEFILE_IGNORED_DIR_PATTERNS" => Some(" dist , target , ".into()),
            "LARGEFILE_SEARCH_TIMEOUT" => Some("9".into()),
            _ => None,
        });
        assert_eq!(custom.ignored_dirs, vec!["dist", "target"]);
        assert_eq!(custom.search_timeout, Duration::from_secs(9));

        for clamped in ["0", "-3"] {
            let cfg =
                Config::resolve(|k| (k == "LARGEFILE_SEARCH_TIMEOUT").then(|| clamped.to_owned()));
            assert_eq!(cfg.search_timeout, Duration::from_secs(1), "{clamped}");
        }
        let fallback = Config::resolve(|k| (k == "LARGEFILE_SEARCH_TIMEOUT").then(|| "bad".into()));
        assert_eq!(fallback.search_timeout, Duration::from_secs(5));
    }
}
