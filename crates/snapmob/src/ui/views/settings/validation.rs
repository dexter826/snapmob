use snapmob_core::domain::ExeName;

/// Parses a positive integer setting value from user text input.
///
/// # Errors
/// Returns a concise English validation error when empty, non-numeric, zero, or out of range.
pub fn parse_positive_setting(raw: &str, field_name: &str, max_value: u32) -> Result<u32, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field_name} is required"));
    }
    let parsed = trimmed
        .parse::<u32>()
        .map_err(|_| format!("{field_name} must be a positive whole number"))?;
    if parsed == 0 {
        return Err(format!("{field_name} must be greater than 0"));
    }
    if parsed > max_value {
        return Err(format!("{field_name} must be at most {max_value}"));
    }
    Ok(parsed)
}

/// Validates and appends a new excluded executable basename to `apps` (case-insensitive dedupe).
///
/// # Errors
/// Returns a concise English error if the executable name is invalid or already excluded.
pub fn append_excluded_app(apps: &[ExeName], raw_input: &str) -> Result<Vec<ExeName>, String> {
    let trimmed = raw_input.trim();
    let parsed = ExeName::parse(trimmed).map_err(|_| {
        "Enter a valid executable filename ending in .exe (e.g. 1Password.exe)".to_owned()
    })?;
    if apps
        .iter()
        .any(|existing| existing.as_str().eq_ignore_ascii_case(parsed.as_str()))
    {
        return Err(format!(
            "{} is already in the excluded list",
            parsed.as_str()
        ));
    }
    let mut next = apps.to_vec();
    next.push(parsed);
    Ok(next)
}

#[cfg(test)]
mod tests {
    use snapmob_core::domain::ExeName;

    use super::{append_excluded_app, parse_positive_setting};

    #[test]
    fn test_settings_input_validation_for_numbers_and_exe_names() {
        assert_eq!(
            parse_positive_setting("5000", "Max items", 100_000),
            Ok(5_000)
        );
        assert!(parse_positive_setting("0", "Max items", 100_000).is_err());
        assert!(parse_positive_setting("-5", "Max items", 100_000).is_err());
        assert!(parse_positive_setting("abc", "Max items", 100_000).is_err());
        assert!(parse_positive_setting("200000", "Max items", 100_000).is_err());

        let initial = vec![ExeName::parse("1Password.exe").expect("valid exe")];
        let added = append_excluded_app(&initial, "KeePassXC.exe").expect("valid add");
        assert_eq!(added.len(), 2);
        assert!(append_excluded_app(&initial, "1password.exe").is_err());
        assert!(append_excluded_app(&initial, "not_an_exe").is_err());
        assert!(append_excluded_app(&initial, r"C:\Apps\secret.exe").is_err());
    }
}
