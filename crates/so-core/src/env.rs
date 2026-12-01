//! Environment variable helpers with `SO_*` primary and `SUPERORCHESTRATOR_*` fallback.

/// Environment lookup, injectable so tests never touch the process environment.
pub type EnvFn<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Reads a variable from the process environment, treating empty values as unset.
pub fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

/// Reads `key` from `env`, treating empty values as unset.
pub fn non_empty(env: EnvFn<'_>, key: &str) -> Option<String> {
    env(key).filter(|v| !v.is_empty())
}

/// Returns the `(SO_<suffix>, SUPERORCHESTRATOR_<suffix>)` variable names.
pub fn names(suffix: &str) -> (String, String) {
    (
        format!("SO_{suffix}"),
        format!("SUPERORCHESTRATOR_{suffix}"),
    )
}

/// Looks up `SO_<suffix>`, falling back to `SUPERORCHESTRATOR_<suffix>`.
/// Empty values are treated as unset.
pub fn var(env: EnvFn<'_>, suffix: &str) -> Option<String> {
    let (primary, legacy) = names(suffix);
    non_empty(env, &primary).or_else(|| non_empty(env, &legacy))
}

/// Like [`var`], also returning the variable name that matched.
pub fn var_with_name(env: EnvFn<'_>, suffix: &str) -> Option<(String, String)> {
    let (primary, legacy) = names(suffix);
    if let Some(v) = non_empty(env, &primary) {
        return Some((primary, v));
    }
    non_empty(env, &legacy).map(|v| (legacy, v))
}

/// Like [`var_with_name`], treating whitespace-only values as unset.
pub fn var_trimmed_with_name(env: EnvFn<'_>, suffix: &str) -> Option<(String, String)> {
    let (primary, legacy) = names(suffix);
    if let Some(v) = env(&primary).filter(|v| !v.trim().is_empty()) {
        return Some((primary, v));
    }
    env(&legacy)
        .filter(|v| !v.trim().is_empty())
        .map(|v| (legacy, v))
}

/// Reads `SO_<suffix>` (falling back to `SUPERORCHESTRATOR_<suffix>`) from the process environment.
pub fn get(suffix: &str) -> Option<String> {
    var(&process_env, suffix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn so_var_wins_over_legacy() {
        let env = env_of(&[
            ("SO_CONFIG_DIR", "/new"),
            ("SUPERORCHESTRATOR_CONFIG_DIR", "/old"),
        ]);
        assert_eq!(var(&env, "CONFIG_DIR").as_deref(), Some("/new"));
        assert_eq!(
            var_with_name(&env, "CONFIG_DIR"),
            Some(("SO_CONFIG_DIR".into(), "/new".into()))
        );
    }

    #[test]
    fn falls_back_to_legacy_when_so_unset_or_empty() {
        let unset = env_of(&[("SUPERORCHESTRATOR_CONFIG_DIR", "/old")]);
        assert_eq!(var(&unset, "CONFIG_DIR").as_deref(), Some("/old"));
        assert_eq!(
            var_with_name(&unset, "CONFIG_DIR"),
            Some(("SUPERORCHESTRATOR_CONFIG_DIR".into(), "/old".into()))
        );

        let empty = env_of(&[
            ("SO_CONFIG_DIR", ""),
            ("SUPERORCHESTRATOR_CONFIG_DIR", "/old"),
        ]);
        assert_eq!(var(&empty, "CONFIG_DIR").as_deref(), Some("/old"));
    }

    #[test]
    fn empty_values_are_unset() {
        let empty = env_of(&[("SO_SOCKET", ""), ("SUPERORCHESTRATOR_SOCKET", "")]);
        assert_eq!(var(&empty, "SOCKET"), None);
    }

    #[test]
    fn trimmed_treats_whitespace_as_unset() {
        let env = env_of(&[
            ("SO_DECIDER", "   "),
            ("SUPERORCHESTRATOR_DECIDER", " jev "),
        ]);
        assert_eq!(
            var_trimmed_with_name(&env, "DECIDER"),
            Some(("SUPERORCHESTRATOR_DECIDER".into(), " jev ".into()))
        );
    }
}
