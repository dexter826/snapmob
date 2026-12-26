use crate::CoreError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClipId(i64);

impl ClipId {
    /// # Errors
    /// Returns [`CoreError::InvalidClipId`] for a nonpositive SQLite row ID.
    pub fn new(id: i64) -> Result<Self, CoreError> {
        if id <= 0 {
            return Err(CoreError::InvalidClipId);
        }
        Ok(Self(id))
    }

    #[must_use]
    pub fn value(self) -> i64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    #[must_use]
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlobId(String);

impl BlobId {
    /// A lowercase ASCII file stem for `<id>.enc` (for example, a hex ID or UUID).
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidBlobId`] for an empty, overlong, or unsafe stem.
    pub fn new(id: &str) -> Result<Self, CoreError> {
        let reserved = matches!(id, "con" | "prn" | "aux" | "nul")
            || matches!(
                id.as_bytes(),
                [b'c', b'o', b'm', b'0'..=b'9'] | [b'l', b'p', b't', b'0'..=b'9']
            );
        if id.is_empty()
            || id.len() > 251
            || reserved
            || !id
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
        {
            return Err(CoreError::InvalidBlobId);
        }
        Ok(Self(id.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EmailAddress(String);

impl EmailAddress {
    /// # Errors
    /// Returns [`CoreError::InvalidEmailAddress`] unless the trimmed input is one address.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let text = raw.trim();
        if text.len() > 254 || text.contains(|ch: char| ch.is_whitespace() || ch.is_control()) {
            return Err(CoreError::InvalidEmailAddress);
        }
        let options = email_address::Options::default().without_display_text();
        email_address::EmailAddress::parse_with_options(text, options)
            .map_err(|_| CoreError::InvalidEmailAddress)?;
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.trim()
    }

    /// Original clipboard or stored text, including any outer whitespace.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HttpUrl(String);

impl HttpUrl {
    /// # Errors
    /// Returns [`CoreError::InvalidHttpUrl`] unless the trimmed input is an HTTP(S) URL.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let text = raw.trim_start();
        let prefix_len = if text
            .as_bytes()
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"http://"))
        {
            7
        } else if text
            .as_bytes()
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"https://"))
        {
            8
        } else {
            return Err(CoreError::InvalidHttpUrl);
        };
        let text = text.trim_end();
        let rest = &text[prefix_len..];
        if rest.is_empty()
            || rest.starts_with(['/', '\\', '?', '#'])
            || rest.contains(|ch: char| ch.is_whitespace() || ch.is_control() || ch == '\\')
        {
            return Err(CoreError::InvalidHttpUrl);
        }
        url::Url::parse(text).map_err(|_| CoreError::InvalidHttpUrl)?;
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.trim()
    }

    /// Original clipboard or stored text, including any outer whitespace.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.0
    }

    /// Returns an RFC 3986 percent-encoded ASCII URL safe to pass to an OS shell launcher.
    ///
    /// # Errors
    /// Returns [`CoreError::InvalidHttpUrl`] if the URL contains shell/argument-sensitive
    /// characters (`"`, `<`, `>`, `` ` ``, `\`, control characters, or whitespace) or does not
    /// parse as an `http`/`https` URL with a host.
    pub fn to_launch_url(&self) -> Result<String, CoreError> {
        let text = self.as_str();
        if text.is_empty()
            || text.contains(|ch: char| {
                ch.is_control()
                    || ch.is_whitespace()
                    || matches!(ch, '\0' | '\\' | '"' | '<' | '>' | '`')
            })
        {
            return Err(CoreError::InvalidHttpUrl);
        }
        let parsed = url::Url::parse(text).map_err(|_| CoreError::InvalidHttpUrl)?;
        if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
            return Err(CoreError::InvalidHttpUrl);
        }
        Ok(parsed.into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorValue {
    raw: String,
    rgba: [u8; 4],
}

impl ColorValue {
    /// # Errors
    /// Returns [`CoreError::InvalidColor`] unless the trimmed input is a supported CSS color.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let text = raw.trim();
        let rgba = if let Some(hex) = text.strip_prefix('#') {
            parse_hex(hex)
        } else {
            parse_color_function(text)
        }
        .ok_or(CoreError::InvalidColor)?;
        Ok(Self {
            raw: raw.to_owned(),
            rgba,
        })
    }

    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw
    }

    #[must_use]
    pub fn rgba(&self) -> [u8; 4] {
        self.rgba
    }
}

fn parse_hex(hex: &str) -> Option<[u8; 4]> {
    let digits = match hex.len() {
        3 | 4 => 1,
        6 | 8 => 2,
        _ => return None,
    };
    let mut rgba = [255; 4];
    for (channel, chunk) in rgba.iter_mut().zip(hex.as_bytes().chunks_exact(digits)) {
        let hex = std::str::from_utf8(chunk).ok()?;
        if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let value = u8::from_str_radix(hex, 16).ok()?;
        *channel = if digits == 1 { value * 17 } else { value };
    }
    Some(rgba)
}

const CSS_WHITESPACE: [char; 5] = [' ', '\t', '\n', '\r', '\u{000c}'];

#[derive(Clone, Copy)]
enum ColorSpace {
    Rgb,
    Hsl,
}

// shortcut: literal RGB/HSL components only, extend if clipboard colors need CSS expressions.
fn parse_color_function(text: &str) -> Option<[u8; 4]> {
    let (name, body) = text.strip_suffix(')')?.split_once('(')?;
    let space = if name.eq_ignore_ascii_case("rgb") || name.eq_ignore_ascii_case("rgba") {
        ColorSpace::Rgb
    } else if name.eq_ignore_ascii_case("hsl") || name.eq_ignore_ascii_case("hsla") {
        ColorSpace::Hsl
    } else {
        return None;
    };
    if body.contains(['\r', '\n', '\u{0085}', '\u{2028}', '\u{2029}']) {
        return None;
    }
    let legacy = body.contains(',');
    let (channels, alpha) = if legacy {
        split_legacy_color_args(body)?
    } else {
        split_modern_color_args(body, space)?
    };
    let alpha = parse_color_alpha(alpha, legacy)?;
    let [red, green, blue] = match space {
        ColorSpace::Rgb => rgb_channels(channels, legacy)?,
        ColorSpace::Hsl => hsl_channels(channels[0], channels[1], channels[2])?,
    };
    Some([
        color_byte(red),
        color_byte(green),
        color_byte(blue),
        color_byte(alpha),
    ])
}

fn split_legacy_color_args(body: &str) -> Option<([&str; 3], Option<&str>)> {
    let mut parts = body
        .split(',')
        .map(|part| part.trim_matches(CSS_WHITESPACE));
    let channels = [parts.next()?, parts.next()?, parts.next()?];
    let alpha = parts.next();
    if parts.next().is_some() {
        return None;
    }
    Some((channels, alpha))
}

fn split_modern_color_args(body: &str, space: ColorSpace) -> Option<([&str; 3], Option<&str>)> {
    let (channels, alpha) = body
        .split_once('/')
        .map_or((body, None), |(channels, alpha)| {
            (channels, Some(alpha.trim_matches(CSS_WHITESPACE)))
        });
    let mut parts = channels
        .split(CSS_WHITESPACE)
        .filter(|part| !part.is_empty());
    let mut channels = [parts.next()?, parts.next()?, parts.next()?];
    if parts.next().is_some() {
        return None;
    }
    // Standalone colors resolve missing components to zero in their own units.
    let zeroes = match space {
        ColorSpace::Rgb => ["0"; 3],
        ColorSpace::Hsl => ["0", "0%", "0%"],
    };
    for (channel, zero) in channels.iter_mut().zip(zeroes) {
        if channel.eq_ignore_ascii_case("none") {
            *channel = zero;
        }
    }
    Some((channels, alpha))
}

fn parse_color_alpha(alpha: Option<&str>, legacy: bool) -> Option<f64> {
    match alpha {
        Some(value) if !legacy && value.eq_ignore_ascii_case("none") => Some(0.0),
        Some(value) => number_or_percent(value, 1.0),
        None => Some(1.0),
    }
}

fn rgb_channels([first, second, third]: [&str; 3], legacy: bool) -> Option<[f64; 3]> {
    if legacy
        && (first.ends_with('%') != second.ends_with('%')
            || first.ends_with('%') != third.ends_with('%'))
    {
        return None;
    }
    Some([
        number_or_percent(first, 255.0)?,
        number_or_percent(second, 255.0)?,
        number_or_percent(third, 255.0)?,
    ])
}

fn number(text: &str) -> Option<f64> {
    let significand = text.split(['e', 'E']).next()?;
    if significand.ends_with('.') {
        return None;
    }
    let value: f64 = text.parse().ok()?;
    value.is_finite().then_some(value)
}

fn in_range(text: &str, max: f64) -> Option<f64> {
    let value = number(text)?;
    (0.0..=max).contains(&value).then_some(value / max)
}

fn number_or_percent(text: &str, max: f64) -> Option<f64> {
    match text.strip_suffix('%') {
        Some(percent) => in_range(percent, 100.0),
        None => in_range(text, max),
    }
}

fn hsl_channels(hue: &str, saturation: &str, lightness: &str) -> Option<[f64; 3]> {
    let units = [
        ("deg", 360.0),
        ("grad", 400.0),
        ("rad", std::f64::consts::TAU),
        ("turn", 1.0),
    ];
    let hue = hue.to_ascii_lowercase();
    let (angle, period) = units
        .iter()
        .find_map(|(unit, period)| hue.strip_suffix(unit).map(|angle| (angle, *period)))
        .unwrap_or((&hue, 360.0));
    let hue = number(angle)?.rem_euclid(period) / period * 12.0;
    let saturation = in_range(saturation.strip_suffix('%')?, 100.0)?;
    let lightness = in_range(lightness.strip_suffix('%')?, 100.0)?;
    let amplitude = saturation * lightness.min(1.0 - lightness);
    // CSS Color 4 HSL-to-sRGB conversion.
    Some([0.0, 8.0, 4.0].map(|offset| {
        let k = (offset + hue) % 12.0;
        lightness - amplitude * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    }))
}

fn color_byte(unit: f64) -> u8 {
    // Scaling and clamping keep the rounded channel in u8 range.
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let byte = (unit * 255.0).round().clamp(0.0, 255.0) as u8;
    byte
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HotkeyModifier {
    Win,
    Ctrl,
    Alt,
    Shift,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HotkeyKey(String);

impl HotkeyKey {
    /// # Errors
    /// Returns [`CoreError::InvalidHotkeyKey`] for an unsupported key name.
    pub fn parse(key: &str) -> Result<Self, CoreError> {
        if matches!(key.as_bytes(), [b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9']) {
            return Ok(Self(key.to_ascii_uppercase()));
        }
        let function_key = matches!(
            key.as_bytes(),
            [b'F', b'1'..=b'9'] | [b'F', b'1', b'0'..=b'9'] | [b'F', b'2', b'0'..=b'4']
        );
        if function_key
            || matches!(
                key,
                "Space"
                    | "Tab"
                    | "Enter"
                    | "Escape"
                    | "Backspace"
                    | "Delete"
                    | "Insert"
                    | "Home"
                    | "End"
                    | "PageUp"
                    | "PageDown"
                    | "Up"
                    | "Down"
                    | "Left"
                    | "Right"
            )
        {
            return Ok(Self(key.to_owned()));
        }
        Err(CoreError::InvalidHotkeyKey)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HotkeyChord {
    modifiers: Vec<HotkeyModifier>,
    key: HotkeyKey,
}

impl HotkeyChord {
    /// # Errors
    /// Returns [`CoreError::InvalidHotkeyChord`] if modifiers are absent or repeated.
    pub fn new(mut modifiers: Vec<HotkeyModifier>, key: HotkeyKey) -> Result<Self, CoreError> {
        modifiers.sort_unstable();
        if modifiers.is_empty() || modifiers.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(CoreError::InvalidHotkeyChord);
        }
        Ok(Self { modifiers, key })
    }

    #[must_use]
    pub fn default_win_v() -> Self {
        Self {
            modifiers: vec![HotkeyModifier::Win],
            key: HotkeyKey(String::from("V")),
        }
    }

    #[must_use]
    pub fn is_default_win_v(&self) -> bool {
        self.modifiers.as_slice() == [HotkeyModifier::Win] && self.key.as_str() == "V"
    }

    #[must_use]
    pub fn modifiers(&self) -> &[HotkeyModifier] {
        &self.modifiers
    }

    #[must_use]
    pub fn key(&self) -> &HotkeyKey {
        &self.key
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExeName(String);

impl ExeName {
    /// # Errors
    /// Returns [`CoreError::InvalidExeName`] unless the input is a valid `.exe` basename.
    pub fn parse(name: &str) -> Result<Self, CoreError> {
        if name != name.trim() {
            return Err(CoreError::InvalidExeName);
        }
        let (stem, extension) = name.rsplit_once('.').ok_or(CoreError::InvalidExeName)?;
        if stem.is_empty()
            || stem.ends_with(|ch: char| ch == '.' || ch.is_whitespace())
            || stem.chars().all(|ch| ch == '.')
            || is_windows_reserved_device_name(stem)
            || !extension.eq_ignore_ascii_case("exe")
            || name.contains(|ch: char| ch.is_control() || r#"\/:*?"<>|"#.contains(ch))
        {
            return Err(CoreError::InvalidExeName);
        }
        Ok(Self(name.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Case-insensitive Unicode equality matching Windows executable names.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        let lhs = self.as_str();
        let rhs = other.as_str();
        if lhs.is_ascii() && rhs.is_ascii() {
            lhs.eq_ignore_ascii_case(rhs)
        } else {
            lhs.to_lowercase() == rhs.to_lowercase()
        }
    }
}

fn is_windows_reserved_device_name(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem).trim_end();
    base.eq_ignore_ascii_case("con")
        || base.eq_ignore_ascii_case("prn")
        || base.eq_ignore_ascii_case("aux")
        || base.eq_ignore_ascii_case("nul")
        || matches!(
            base.as_bytes(),
            [b'c' | b'C', b'o' | b'O', b'm' | b'M', b'1'..=b'9']
                | [b'l' | b'L', b'p' | b'P', b't' | b'T', b'1'..=b'9']
        )
}

#[cfg(test)]
mod tests {
    use crate::domain::{
        BlobId, ClipId, ContentHash, EmailAddress, ExeName, HotkeyChord, HotkeyKey, HotkeyModifier,
        HttpUrl,
    };

    #[test]
    fn validates_persistence_ids() {
        assert_eq!(ClipId::new(i64::MAX).unwrap().value(), i64::MAX);
        assert!(ClipId::new(0).is_err());
        assert!(ClipId::new(-1).is_err());
        assert_eq!(ContentHash::new([42; 32]).as_bytes(), &[42; 32]);
        assert_eq!(BlobId::new("blob-123").unwrap().as_str(), "blob-123");
        for value in [
            "",
            "..",
            "../blob",
            r"dir\blob",
            "blob:ads",
            "blob.enc",
            "Blob",
            "con",
            "com1",
        ] {
            assert!(BlobId::new(value).is_err(), "{value:?}");
        }
        assert!(BlobId::new(&"a".repeat(252)).is_err());
    }

    #[test]
    fn validates_executable_basename_without_rewriting_spelling() {
        assert_eq!(
            ExeName::parse("Ứng dụng.EXE").unwrap().as_str(),
            "Ứng dụng.EXE"
        );
        for valid in ["1Password.exe", "com10.exe", "console.exe", "my.app.exe"] {
            assert_eq!(ExeName::parse(valid).unwrap().as_str(), valid);
        }
        for name in [
            "",
            ".exe",
            "..exe",
            "...exe",
            "app..exe",
            "app .exe",
            " 1Password.exe",
            "1Password.exe ",
            "\tapp.exe",
            "name",
            "app.exe ",
            r"C:\app.exe",
            "app:stream.exe",
            "app\n.exe",
            "con.exe",
            "CON.EXE",
            "prn.exe",
            "aux.exe",
            "nul.exe",
            "com1.exe",
            "COM9.exe",
            "lpt1.exe",
            "Lpt9.exe",
            "con.extra.exe",
            "con .exe",
            "con .extra.exe",
        ] {
            assert!(ExeName::parse(name).is_err(), "{name:?}");
        }

        assert!(
            ExeName::parse("1Password.exe")
                .unwrap()
                .matches(&ExeName::parse("1password.exe").unwrap())
        );
        assert!(
            ExeName::parse("Ứng dụng.EXE")
                .unwrap()
                .matches(&ExeName::parse("ứng dụng.exe").unwrap())
        );
        assert!(
            !ExeName::parse("1Password.exe")
                .unwrap()
                .matches(&ExeName::parse("Bitwarden.exe").unwrap())
        );
    }

    #[test]
    fn validates_supported_hotkey_chords() {
        let key = HotkeyKey::parse("v").unwrap();
        let win_v = HotkeyChord::new(vec![HotkeyModifier::Win], key.clone()).unwrap();
        assert_eq!(win_v, HotkeyChord::default_win_v());
        assert!(win_v.is_default_win_v());
        assert!(HotkeyChord::default_win_v().is_default_win_v());
        assert!(
            !HotkeyChord::new(vec![HotkeyModifier::Ctrl], key.clone())
                .unwrap()
                .is_default_win_v()
        );
        assert!(
            !HotkeyChord::new(vec![HotkeyModifier::Win], HotkeyKey::parse("C").unwrap())
                .unwrap()
                .is_default_win_v()
        );
        assert_eq!(win_v.modifiers(), &[HotkeyModifier::Win]);
        assert_eq!(win_v.key().as_str(), "V");
        assert!(HotkeyChord::new(vec![], key.clone()).is_err());
        assert!(
            HotkeyChord::new(vec![HotkeyModifier::Win, HotkeyModifier::Win], key.clone()).is_err()
        );
        let win_ctrl_v =
            HotkeyChord::new(vec![HotkeyModifier::Win, HotkeyModifier::Ctrl], key.clone()).unwrap();
        assert!(!win_ctrl_v.is_default_win_v());
        assert_eq!(
            win_ctrl_v,
            HotkeyChord::new(vec![HotkeyModifier::Ctrl, HotkeyModifier::Win], key).unwrap(),
        );
        for name in ["F1", "F24", "PageDown", "0"] {
            assert_eq!(HotkeyKey::parse(name).unwrap().as_str(), name);
        }
        for name in ["", "Win", "F0", "F25", "F01", "Ctrl+V"] {
            assert!(HotkeyKey::parse(name).is_err(), "{name:?}");
        }
    }

    #[test]
    fn rejects_non_http_or_malformed_links_and_nonstandalone_mailboxes() {
        for valid in [
            "http://example.com",
            "HTTP://example.com/a",
            "HtTpS://example.com/path",
            "  https://example.com  ",
        ] {
            assert!(HttpUrl::parse(valid).is_ok(), "{valid:?}");
        }
        let plain_with_late_url = format!("{}https://example.com", "plain text ".repeat(50_000));
        for input in [
            "",
            "a",
            "Đắk Lắk",
            "http:",
            "https:",
            "http://",
            "ftp://example.com",
            "https://",
            "https://[::x]",
            "https://host:99999",
            "http://\\host",
            "https://ex\0ample.com",
            plain_with_late_url.as_str(),
        ] {
            assert!(HttpUrl::parse(input).is_err(), "{input:?}");
        }
        for input in [
            "a..b@example.com",
            "a@example..com",
            "<a@example.com>",
            "Name <a@example.com>",
            "a@example.com,b@example.com",
        ] {
            assert!(EmailAddress::parse(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn http_url_to_launch_url_normalizes_and_rejects_shell_sensitive_chars() {
        let non_ascii = HttpUrl::parse("  https://example.com/tài-liệu?q=đắk#mục  ").unwrap();
        let launch = non_ascii.to_launch_url().unwrap();
        assert!(launch.is_ascii());
        assert_eq!(
            launch,
            "https://example.com/t%C3%A0i-li%E1%BB%87u?q=%C4%91%E1%BA%AFk#m%E1%BB%A5c"
        );
        // Display text retains the original trimmed Unicode URL.
        assert_eq!(non_ascii.as_str(), "https://example.com/tài-liệu?q=đắk#mục");

        let idn = HttpUrl::parse("http://bücher.example/café").unwrap();
        assert_eq!(
            idn.to_launch_url().unwrap(),
            "http://xn--bcher-kva.example/caf%C3%A9"
        );

        for dangerous in [
            r#"https://example.com/path"arg"#,
            "https://example.com/<script>",
            "https://example.com/a>b",
            "https://example.com/`whoami`",
            r#"https://example.com/?q="quoted""#,
        ] {
            let parsed = HttpUrl::parse(dangerous).unwrap();
            assert!(
                parsed.to_launch_url().is_err(),
                "expected to_launch_url to reject {dangerous:?}"
            );
        }
    }
}
