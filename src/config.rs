use std::{
    env,
    time::{Duration, Instant},
};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Config {
    pub output_bytes: usize,
    search_timeout: Duration,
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
            search_timeout,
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
}
