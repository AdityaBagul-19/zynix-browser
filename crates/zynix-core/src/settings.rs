//! Browser settings: typed, validated and persisted as a single JSON document in SQLite.

use crate::error::{Result, ZynixError};
use crate::model::{ClearOnExitSettings, TimeRange};
use crate::url::{DEFAULT_SEARCH_TEMPLATE, validate_search_template};
use serde::{Deserialize, Serialize};

/// System / light / dark theme selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

/// Tab strip placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TabLayout {
    #[default]
    Horizontal,
    Vertical,
}

/// Startup behaviour. Default is to continue where the user left off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StartupMode {
    NewTab,
    #[default]
    Continue,
}

/// Filter-list update cadence. Default 24 hours; manual-only disables startup updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FilterUpdateInterval {
    #[default]
    Hours24,
    Hours48,
    Days7,
    ManualOnly,
}

impl FilterUpdateInterval {
    pub const ALL: [FilterUpdateInterval; 4] = [
        FilterUpdateInterval::Hours24,
        FilterUpdateInterval::Hours48,
        FilterUpdateInterval::Days7,
        FilterUpdateInterval::ManualOnly,
    ];

    /// Interval in milliseconds; `None` for manual-only.
    pub fn interval_ms(self) -> Option<i64> {
        match self {
            FilterUpdateInterval::Hours24 => Some(24 * 60 * 60 * 1000),
            FilterUpdateInterval::Hours48 => Some(48 * 60 * 60 * 1000),
            FilterUpdateInterval::Days7 => Some(7 * 24 * 60 * 60 * 1000),
            FilterUpdateInterval::ManualOnly => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FilterUpdateInterval::Hours24 => "24h",
            FilterUpdateInterval::Hours48 => "48h",
            FilterUpdateInterval::Days7 => "7d",
            FilterUpdateInterval::ManualOnly => "manual",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "24h" => FilterUpdateInterval::Hours24,
            "48h" => FilterUpdateInterval::Hours48,
            "7d" => FilterUpdateInterval::Days7,
            "manual" => FilterUpdateInterval::ManualOnly,
            _ => return None,
        })
    }
}

/// How the New Tab starfield animation is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AnimationPreference {
    /// Follow the OS "Reduce Motion" / animation-scale setting.
    #[default]
    System,
    /// Animate even when Reduce Motion is on (explicit user override).
    Always,
    /// Never animate; render the static fallback.
    Off,
}

/// Appearance settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceSettings {
    pub theme: ThemePreference,
    /// Optional custom accent colour as `#RRGGBB`. `None` uses the Zynix violet accent.
    pub accent_color: Option<String>,
    /// Compact toolbar (smaller toolbar, no bookmark-bar padding).
    pub compact_toolbar: bool,
    pub tab_layout: TabLayout,
    /// Sidebar visibility (toggleable; also toggled from the toolbar / sidebar).
    pub sidebar_visible: bool,
    /// Sidebar sections the user wants visible/accessible.
    pub sidebar_bookmarks: bool,
    pub sidebar_history: bool,
    pub sidebar_downloads: bool,
    pub sidebar_settings: bool,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            accent_color: None,
            compact_toolbar: false,
            tab_layout: TabLayout::Horizontal,
            sidebar_visible: false,
            sidebar_bookmarks: true,
            sidebar_history: true,
            sidebar_downloads: true,
            sidebar_settings: true,
        }
    }
}

/// New Tab page settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NewTabSettings {
    /// "Top visited sites" is off by default and only shown when explicitly enabled.
    pub show_top_visited: bool,
    pub background_animation: AnimationPreference,
}

impl Default for NewTabSettings {
    fn default() -> Self {
        Self {
            show_top_visited: false,
            background_animation: AnimationPreference::System,
        }
    }
}

/// Download settings (shared by normal and private windows).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadSettings {
    /// Default destination folder for normal downloads. `None` = the OS Downloads folder.
    pub folder: Option<String>,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self { folder: None }
    }
}

/// Search settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    /// HTTPS-only search template containing `{query}`.
    pub template: String,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            template: DEFAULT_SEARCH_TEMPLATE.to_string(),
        }
    }
}

/// Filter list update settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterSettings {
    pub update_interval: FilterUpdateInterval,
}

impl Default for FilterSettings {
    fn default() -> Self {
        Self {
            update_interval: FilterUpdateInterval::Hours24,
        }
    }
}

/// Address-bar presentation settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AddressBarSettings {
    /// Hide the `https://` prefix while the address bar is not being edited.
    pub hide_https_when_unfocused: bool,
}

impl Default for AddressBarSettings {
    fn default() -> Self {
        Self {
            hide_https_when_unfocused: true,
        }
    }
}

/// Inactive-tab suspension settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SuspensionSettings {
    pub enabled: bool,
    /// Idle interval before an inactive tab is suspended. Default 12 minutes (within 10–15).
    pub idle_minutes: u32,
}

impl Default for SuspensionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            idle_minutes: 12,
        }
    }
}

/// First-run hints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FirstRunSettings {
    /// Whether the one-line "Import bookmarks" banner was dismissed.
    pub import_banner_dismissed: bool,
}

impl Default for FirstRunSettings {
    fn default() -> Self {
        Self {
            import_banner_dismissed: false,
        }
    }
}

/// Complete browser settings document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    pub appearance: AppearanceSettings,
    pub new_tab: NewTabSettings,
    pub startup: StartupMode,
    pub downloads: DownloadSettings,
    pub search: SearchSettings,
    pub filters: FilterSettings,
    pub address_bar: AddressBarSettings,
    pub clear_on_exit: ClearOnExitSettings,
    pub suspension: SuspensionSettings,
    pub first_run: FirstRunSettings,
}

/// `#RRGGBB` colour validator.
pub fn validate_accent_color(color: &str) -> Result<String> {
    let c = color.trim();
    let bytes = c.as_bytes();
    if bytes.len() == 7
        && bytes[0] == b'#'
        && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
    {
        Ok(c.to_ascii_uppercase())
    } else {
        Err(ZynixError::InvalidSettings(format!(
            "accent colour must be #RRGGBB (got {color:?})"
        )))
    }
}

impl Settings {
    /// Validate and normalize the document, returning a typed error on invalid values.
    pub fn validate(&self) -> Result<()> {
        validate_search_template(&self.search.template)?;
        if let Some(accent) = &self.appearance.accent_color {
            validate_accent_color(accent)?;
        }
        if self.suspension.idle_minutes == 0 || self.suspension.idle_minutes > 240 {
            return Err(ZynixError::InvalidSettings(
                "suspension idle interval must be between 1 and 240 minutes".into(),
            ));
        }
        if let Some(folder) = &self.downloads.folder {
            if folder.trim().is_empty() {
                return Err(ZynixError::InvalidSettings(
                    "download folder must not be empty (use None for the default)".into(),
                ));
            }
        }
        Ok(())
    }

    /// Validate and normalize in place.
    pub fn normalize(&mut self) -> Result<()> {
        self.search.template = validate_search_template(&self.search.template)?;
        if let Some(accent) = &self.appearance.accent_color {
            self.appearance.accent_color = Some(validate_accent_color(accent)?);
        }
        self.validate()
    }

    /// Replace the search template with a validated HTTPS template.
    pub fn set_search_template(&mut self, template: &str) -> Result<()> {
        self.search.template = validate_search_template(template)?;
        Ok(())
    }

    /// Set or clear the custom accent colour.
    pub fn set_accent_color(&mut self, color: Option<&str>) -> Result<()> {
        self.appearance.accent_color = match color {
            Some(c) => Some(validate_accent_color(c)?),
            None => None,
        };
        Ok(())
    }

    /// Whether startup should update filter lists.
    pub fn filter_update_due(&self, last_success_ms: Option<i64>, now_ms: i64) -> bool {
        match self.filters.update_interval.interval_ms() {
            None => false,
            Some(interval) => match last_success_ms {
                None => true,
                Some(last) => now_ms.saturating_sub(last) >= interval,
            },
        }
    }

    /// Whether clearing on exit is enabled and has any selected data types.
    pub fn clear_on_exit_active(&self) -> bool {
        self.clear_on_exit.enabled && self.clear_on_exit.selection.any()
    }

    /// Time range used by "clear on exit".
    pub fn clear_on_exit_range(&self) -> TimeRange {
        self.clear_on_exit.time_range
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_product_requirements() {
        let s = Settings::default();
        assert_eq!(s.startup, StartupMode::Continue);
        assert!(!s.new_tab.show_top_visited);
        assert_eq!(s.filters.update_interval, FilterUpdateInterval::Hours24);
        assert_eq!(s.appearance.tab_layout, TabLayout::Horizontal);
        assert!(s.address_bar.hide_https_when_unfocused);
        assert!((10..=15).contains(&s.suspension.idle_minutes));
        assert!(s.suspension.enabled);
        assert_eq!(s.search.template, DEFAULT_SEARCH_TEMPLATE);
        assert!(!s.first_run.import_banner_dismissed);
        s.validate().unwrap();
    }

    #[test]
    fn interval_due_logic() {
        let mut s = Settings::default();
        let now = 1_000_000_000_000_i64;
        assert!(s.filter_update_due(None, now));
        assert!(s.filter_update_due(Some(now - 24 * 3600 * 1000), now));
        assert!(!s.filter_update_due(Some(now - 23 * 3600 * 1000), now));
        s.filters.update_interval = FilterUpdateInterval::Hours48;
        assert!(!s.filter_update_due(Some(now - 24 * 3600 * 1000), now));
        assert!(s.filter_update_due(Some(now - 48 * 3600 * 1000), now));
        s.filters.update_interval = FilterUpdateInterval::Days7;
        assert!(!s.filter_update_due(Some(now - 6 * 24 * 3600 * 1000), now));
        assert!(s.filter_update_due(Some(now - 7 * 24 * 3600 * 1000), now));
        s.filters.update_interval = FilterUpdateInterval::ManualOnly;
        assert!(!s.filter_update_due(None, now));
        assert!(!s.filter_update_due(Some(0), now));
    }

    #[test]
    fn invalid_settings_are_rejected() {
        let mut s = Settings::default();
        assert!(s.set_search_template("http://insecure.example/?q={query}").is_err());
        assert!(s.set_accent_color(Some("violet")).is_err());
        assert!(s.set_accent_color(Some("#12345")).is_err());
        assert_eq!(s.set_accent_color(Some("#8b5cf6")).unwrap(), ());
        assert_eq!(s.appearance.accent_color.as_deref(), Some("#8B5CF6"));
        s.appearance.accent_color = None;
        s.suspension.idle_minutes = 0;
        assert!(s.validate().is_err());
        s.suspension.idle_minutes = 241;
        assert!(s.validate().is_err());
        s.suspension.idle_minutes = 12;
        s.downloads.folder = Some("   ".into());
        assert!(s.validate().is_err());
    }

    #[test]
    fn settings_roundtrip_and_forward_compat() {
        let mut s = Settings::default();
        s.startup = StartupMode::NewTab;
        s.appearance.theme = ThemePreference::Dark;
        s.appearance.tab_layout = TabLayout::Vertical;
        s.appearance.sidebar_visible = true;
        s.new_tab.show_top_visited = true;
        s.set_search_template("https://search.example/?q={query}").unwrap();
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
        // Unknown fields from newer versions are ignored; missing fields fall back to defaults.
        let partial: Settings = serde_json::from_str(r#"{"startup":"new_tab","future_option":42}"#).unwrap();
        assert_eq!(partial.startup, StartupMode::NewTab);
        assert_eq!(partial.new_tab, NewTabSettings::default());
    }
}
