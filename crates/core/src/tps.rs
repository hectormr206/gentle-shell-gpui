//! What the t/s meter's status line (`tps` key) shows on its chip.

/// The speed part of a t/s meter status: `⚡ 99.4 t/s e2e · 9.0s TTFT` →
/// `99.4 t/s e2e`. `None` when nothing is left to show.
pub fn speed_label(status: &str) -> Option<String> {
    let speed = status.split(" · ").next()?.trim_start_matches('⚡').trim();
    (!speed.is_empty()).then(|| speed.to_string())
}

#[cfg(test)]
mod tests {
    use super::speed_label;

    #[test]
    fn speed_label_keeps_only_the_speed() {
        assert_eq!(
            speed_label("⚡ 99.4 t/s e2e · 9.0s TTFT"),
            Some("99.4 t/s e2e".to_string())
        );
        assert_eq!(
            speed_label("⚡ 84.2 t/s · 1.3s TTFT · 🧠 40%"),
            Some("84.2 t/s".to_string())
        );
        assert_eq!(speed_label("84.2 t/s"), Some("84.2 t/s".to_string()));
        assert_eq!(speed_label("⚡ "), None);
        assert_eq!(speed_label(""), None);
    }
}
