//! Hiding secrets before text leaves the machine.
//!
//! [`redact`] applies the shared pattern redaction of the store (`store::redact`: tokens, bearer
//! headers, `PASSWORD=...` lines, PEM keys...). [`redact_with_env`] also hides the exact values
//! that a project's `.env` declares, which catches secrets with no recognisable shape.

/// What a hidden known value becomes.
pub const KNOWN_PLACEHOLDER: &str = "«oculto:entorno»";

/// Shortest value replaced by exact match. Shorter ones (`1`, `true`) would hide ordinary text.
pub const MIN_KNOWN_LEN: usize = 8;

/// Masked display of a value in the UI. Fixed width: it does not reveal the value's length.
pub const MASK: &str = "••••••••";

/// Pattern-based redaction (the store's rules). Idempotent.
pub fn redact(text: &str) -> String {
    store::redact::redact(text).text
}

/// Replaces every exact occurrence of the `known` values (longest first, values shorter than
/// [`MIN_KNOWN_LEN`] are ignored), then applies [`redact`].
pub fn redact_with_env<'a>(text: &str, known: impl IntoIterator<Item = &'a str>) -> String {
    let mut values: Vec<&str> = known
        .into_iter()
        .filter(|v| v.len() >= MIN_KNOWN_LEN)
        .collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    values.dedup();
    let mut out = text.to_string();
    for value in values {
        if out.contains(value) {
            out = out.replace(value, KNOWN_PLACEHOLDER);
        }
    }
    redact(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fake values for the tests; none is a real credential.
    const FAKE_VALUE: &str = "valor-falso-0123456789";
    const SHORT: &str = "abc";

    #[test]
    fn known_values_are_hidden_wherever_they_appear() {
        let text = format!("curl -H 'x: {FAKE_VALUE}' y {FAKE_VALUE}");
        let out = redact_with_env(&text, [FAKE_VALUE]);
        assert!(!out.contains(FAKE_VALUE));
        assert_eq!(out.matches(KNOWN_PLACEHOLDER).count(), 2);
    }

    #[test]
    fn short_values_do_not_mask_ordinary_text() {
        let out = redact_with_env("abc de abcdef", [SHORT]);
        assert_eq!(out, "abc de abcdef");
    }

    #[test]
    fn longer_known_value_wins_over_its_prefix() {
        let long = "valor-falso-0123456789-extra";
        let out = redact_with_env(long, [FAKE_VALUE, long]);
        assert_eq!(out, KNOWN_PLACEHOLDER);
    }

    #[test]
    fn pattern_rules_still_apply() {
        let text = "API_TOKEN=valor-falso-0123456789";
        let out = redact(text);
        assert!(!out.contains("valor-falso-0123456789"));
    }

    #[test]
    fn redaction_is_idempotent() {
        let once = redact_with_env(FAKE_VALUE, [FAKE_VALUE]);
        assert_eq!(redact_with_env(&once, [FAKE_VALUE]), once);
    }
}
