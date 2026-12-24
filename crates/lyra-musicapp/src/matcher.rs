//! Track metadata normalization and verification helpers.
//!
//! `Music.app` reports `track number = 0` for non-library Apple Music catalog
//! streams and rounds/truncates reported duration by up to ~0.9s. Verification
//! therefore matches normalized track title + duration within [`DURATION_TOLERANCE_SECS`].

/// Maximum allowed difference between iTunes Lookup duration and `Music.app`
/// reported duration (POC observed differences up to ~0.9s).
pub const DURATION_TOLERANCE_SECS: f64 = 2.5;

/// Result of comparing a requested album track against what `Music.app` reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MatchOutcome {
    /// Title and duration match within tolerance.
    Match,
    /// `Music.app` has not populated track metadata yet (empty title).
    Empty,
    /// `Music.app` is reporting a different track or unexpected duration.
    Mismatch { reason: String },
}

impl MatchOutcome {
    pub fn is_match(&self) -> bool {
        matches!(self, Self::Match)
    }
}

/// Normalizes a track title for comparison across iTunes Lookup and `Music.app`.
///
/// - Folds common Latin diacritics (e.g., `À` → `a`, `é` → `e`, `ñ` → `n`)
/// - Normalizes curly quotes/dashes to ASCII equivalents
/// - Lowercases and collapses ASCII/Unicode whitespace and punctuation
pub fn normalize_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;

    for ch in raw.chars() {
        let folded = match ch {
            'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'Ç' | 'ç' => 'c',
            'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' => 'e',
            'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' => 'i',
            'Ñ' | 'ñ' => 'n',
            'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
            'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' => 'u',
            'Ý' | 'Ÿ' | 'ý' | 'ÿ' => 'y',
            '’' | '‘' | 'ʼ' => '\'',
            '“' | '”' => '"',
            '–' | '—' | '−' => '-',
            other => other,
        };

        for lc in folded.to_lowercase() {
            if lc.is_alphanumeric() {
                out.push(lc);
                last_space = false;
            } else if lc.is_whitespace() || matches!(lc, '-' | '/' | '_' | ':' | ',' | '.' | '(' | ')' | '[' | ']') {
                if !last_space {
                    out.push(' ');
                    last_space = true;
                }
            }
            // Apostrophes/quotes inside words (e.g., "Don't" vs "Dont") are dropped so
            // minor punctuation differences don't cause false mismatches.
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Checks whether a track reported by `Music.app` matches the expected track.
///
/// Duration is checked whenever both `expected_duration_ms` and `actual_duration_secs`
/// are positive. An empty title returns [`MatchOutcome::Empty`].
pub fn match_track(
    expected_title: &str,
    expected_duration_ms: u64,
    actual_title: &str,
    actual_duration_secs: f64,
) -> MatchOutcome {
    let got_norm = normalize_title(actual_title);
    if got_norm.is_empty() {
        return MatchOutcome::Empty;
    }

    let exp_norm = normalize_title(expected_title);
    if exp_norm.is_empty() {
        return MatchOutcome::Mismatch {
            reason: "expected track title was empty".into(),
        };
    }

    if got_norm != exp_norm {
        return MatchOutcome::Mismatch {
            reason: format!("title mismatch: expected '{expected_title}', got '{actual_title}'"),
        };
    }

    if expected_duration_ms > 0 && actual_duration_secs > 0.0 && actual_duration_secs.is_finite() {
        let exp_secs = expected_duration_ms as f64 / 1000.0;
        let delta = (exp_secs - actual_duration_secs).abs();
        if delta > DURATION_TOLERANCE_SECS {
            return MatchOutcome::Mismatch {
                reason: format!(
                    "duration mismatch for '{actual_title}': expected {exp_secs:.1}s, got {actual_duration_secs:.1}s (delta {delta:.1}s > {DURATION_TOLERANCE_SECS:.1}s)"
                ),
            };
        }
    }

    MatchOutcome::Match
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_diacritics_case_and_punctuation() {
        assert_eq!(
            normalize_title("Blue Rondo À la Turk"),
            "blue rondo a la turk"
        );
        assert_eq!(
            normalize_title("Exit Music (For a Film)"),
            "exit music for a film"
        );
        assert_eq!(normalize_title("Don’t Stop Me Now"), "dont stop me now");
        assert_eq!(normalize_title("  So   What — Live  "), "so what live");
    }

    #[test]
    fn matches_poc_observed_rounding_deltas() {
        // Real deltas observed in Option 3 POC on M2 Pro / Music.app 1.7.3.
        assert_eq!(
            match_track("Take Five", 328_800, "Take Five", 328.0),
            MatchOutcome::Match
        );
        assert_eq!(
            match_track("Airbag", 287_900, "Airbag", 287.0),
            MatchOutcome::Match
        );
        assert_eq!(
            match_track("All Blues", 692_900, "All Blues", 692.0),
            MatchOutcome::Match
        );
        assert_eq!(
            match_track(
                "Blue Rondo À la Turk",
                409_400,
                "Blue Rondo a la Turk",
                409.4
            ),
            MatchOutcome::Match
        );
    }

    #[test]
    fn rejects_empty_wrong_title_and_duration_outlier() {
        assert_eq!(
            match_track("Take Five", 328_800, "   ", 0.0),
            MatchOutcome::Empty
        );
        match match_track("Take Five", 328_800, "Strange Meadow Lark", 446.4) {
            MatchOutcome::Mismatch { reason } => assert!(reason.contains("title mismatch")),
            other => panic!("expected mismatch, got {other:?}"),
        }
        // Same title, radio edit vs full version outside ±2.5s tolerance.
        match match_track("Take Five", 328_800, "Take Five", 195.0) {
            MatchOutcome::Mismatch { reason } => assert!(reason.contains("duration mismatch")),
            other => panic!("expected mismatch, got {other:?}"),
        }
    }

    #[test]
    fn skips_duration_check_when_missing_or_negative() {
        assert_eq!(
            match_track("So What", 548_000, "So What", -1.0),
            MatchOutcome::Match
        );
        assert_eq!(
            match_track("So What", 0, "So What", 548.0),
            MatchOutcome::Match
        );
    }
}
