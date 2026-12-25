//! Markdown theme files.
//!
//! A theme file is a markdown file of `- token: value` lines, grouped under `##` headings.
//! A heading that ends in `(dark)` or `(light)` only applies to that mode; a file with such
//! headings makes one theme per mode ("Name Dark", "Name Light"). Without them, the `mode`
//! token picks the mode and the file makes one theme.
//!
//! ```md
//! # Pandora
//!
//! ## Shape
//! - radius: 0px
//! - border-width: 2px
//!
//! ## Colors (dark)
//! - bg: #121212
//! - text: #f2f2f2
//! ```
//!
//! Design tokens (`bg`, `text`, `accent`, ...) fill in every widget colour that uses them.
//! Any widget colour can also be set directly by its own name, such as
//! `- button.primary.background: #ffffff`, which wins over the design token.
//! Every token is also kept as written in [`ThemeExtras::tokens`], so parts of the app
//! that need more than gpui-component offers (pixel corners, border width, icon set)
//! read them from there.

use std::{collections::BTreeMap, path::Path, rc::Rc};

use gpui::{App, SharedString};
use gpui_component::{ThemeConfig, ThemeMode};

/// Theme files that ship with Pandora, always available.
/// A file in the themes folder with the same theme name replaces them.
const BUILT_IN: &[&str] = &[
    include_str!("../../../assets/themes/pandora.md"),
    include_str!("../../../assets/themes/pandora-clean.md"),
];

/// Which icon drawings the theme uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IconSet {
    /// Pixel icons, drawn on a 24px grid.
    Pixel,
    /// Line icons (the original set).
    #[default]
    Line,
}

/// The parts of a theme that gpui-component has no field for.
#[derive(Debug, Clone)]
pub struct ThemeExtras {
    /// Font for titles, headings, buttons, navigation and labels. Falls back to the body font.
    pub font_display: Option<SharedString>,
    /// Width of control borders in pixels.
    pub border_width: f32,
    /// Size of the stepped pixel corner in pixels. 0 means plain corners.
    pub pixel_step: f32,
    pub icon_set: IconSet,
    /// Every token in the theme, as written, for the parts of the app that read them directly.
    pub tokens: BTreeMap<String, String>,
}

impl Default for ThemeExtras {
    /// What a theme without these tokens gets: the original Pandora look.
    fn default() -> Self {
        Self {
            font_display: None,
            border_width: 1.0,
            pixel_step: 0.0,
            icon_set: IconSet::Line,
            tokens: BTreeMap::new(),
        }
    }
}

impl ThemeExtras {
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub fn token(&self, key: &str) -> Option<&str> {
        self.tokens.get(key).map(String::as_str)
    }
}

impl gpui::Global for ThemeExtras {}

#[derive(Debug, Clone)]
pub struct FileTheme {
    pub config: Rc<ThemeConfig>,
    pub extras: ThemeExtras,
}

/// All markdown themes, built-in ones first, then the themes folder.
#[derive(Default)]
pub struct FileThemes {
    pub themes: BTreeMap<SharedString, FileTheme>,
}

impl gpui::Global for FileThemes {}

impl FileThemes {
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    /// Reads the built-in themes and every `.md` file in `folder`.
    pub fn reload(folder: &Path, cx: &mut App) {
        let mut themes = BTreeMap::new();
        for source in BUILT_IN {
            for theme in parse_theme_file(source, "Pandora") {
                themes.insert(theme.config.name.clone(), theme);
            }
        }
        if let Ok(entries) = std::fs::read_dir(folder) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                let fallback_name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Theme").to_string();
                match std::fs::read_to_string(&path) {
                    Ok(source) => {
                        for theme in parse_theme_file(&source, &fallback_name) {
                            themes.insert(theme.config.name.clone(), theme);
                        }
                    },
                    Err(err) => log::warn!("Unable to read theme file {}: {err}", path.display()),
                }
            }
        }
        cx.set_global(FileThemes { themes });
    }
}

/// Reloads the markdown themes from the themes folder and applies the active theme again.
pub fn reload_and_apply(cx: &mut App) {
    let folder = cx.global::<crate::FrontendDirectories>().theme_folder.clone();
    FileThemes::reload(&folder, cx);
    crate::interface_config::InterfaceConfig::apply_theme(cx, true);
}

#[derive(Default)]
struct Section {
    mode: Option<ThemeMode>,
    tokens: Vec<(String, String)>,
}

/// Parses one theme file into one theme, or two when it has `(dark)` and `(light)` sections.
pub fn parse_theme_file(source: &str, fallback_name: &str) -> Vec<FileTheme> {
    let mut title: Option<String> = None;
    let mut sections = vec![Section::default()];

    for line in source.lines() {
        let line = line.trim();
        if let Some(heading) = line.strip_prefix("## ") {
            let heading = heading.trim().to_ascii_lowercase();
            let mode = if heading.ends_with("(dark)") {
                Some(ThemeMode::Dark)
            } else if heading.ends_with("(light)") {
                Some(ThemeMode::Light)
            } else {
                None
            };
            sections.push(Section {
                mode,
                tokens: Vec::new(),
            });
        } else if let Some(heading) = line.strip_prefix("# ") {
            if title.is_none() {
                title = Some(heading.trim().to_string());
            }
        } else if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* "))
            && let Some((key, value)) = item.split_once(':')
        {
            let key = key.trim().trim_matches('`').to_ascii_lowercase();
            let value = value.trim().trim_matches('`').trim();
            if !key.is_empty() && !value.is_empty() {
                sections.last_mut().unwrap().tokens.push((key, value.to_string()));
            }
        }
    }

    let title = title.unwrap_or_else(|| fallback_name.to_string());
    let has_dark = sections.iter().any(|s| s.mode == Some(ThemeMode::Dark));
    let has_light = sections.iter().any(|s| s.mode == Some(ThemeMode::Light));

    let collect = |mode: Option<ThemeMode>| -> BTreeMap<String, String> {
        let mut tokens = BTreeMap::new();
        for section in &sections {
            if section.mode.is_none() || section.mode == mode {
                for (key, value) in &section.tokens {
                    tokens.insert(key.clone(), value.clone());
                }
            }
        }
        tokens
    };

    if has_dark || has_light {
        let mut themes = Vec::new();
        for (present, mode, suffix) in [
            (has_dark, ThemeMode::Dark, "Dark"),
            (has_light, ThemeMode::Light, "Light"),
        ] {
            if present {
                themes.push(build_theme(format!("{title} {suffix}"), mode, collect(Some(mode))));
            }
        }
        themes
    } else {
        let tokens = collect(None);
        let mode = match tokens.get("mode").map(|m| m.to_ascii_lowercase()) {
            Some(m) if m == "light" => ThemeMode::Light,
            _ => ThemeMode::Dark,
        };
        vec![build_theme(title, mode, tokens)]
    }
}

/// Which widget colours each design token fills in.
const DESIGN_TOKENS: &[(&str, &[&str])] = &[
    (
        "bg",
        &[
            "background",
            "list.background",
            "table.background",
            "tab.active.background",
            "tiles.background",
        ],
    ),
    (
        "bg-elevated",
        &[
            "popover.background",
            "group_box.background",
            "accordion.background",
            "secondary.background",
            "button.background",
            "button.secondary.background",
            "button.info.background",
            "list.head.background",
            "table.head.background",
            "table.foot.background",
            "description_list.label.background",
            "tab_bar.background",
            "tab_bar.segmented.background",
        ],
    ),
    (
        "bg-sunken",
        &[
            "muted.background",
            "list.even.background",
            "table.even.background",
            "skeleton.background",
            "switch.background",
            "scrollbar.background",
        ],
    ),
    ("sidebar", &["sidebar.background", "title_bar.background", "status_bar.background"]),
    (
        "bg-hover",
        &[
            "accent.background",
            "secondary.hover.background",
            "button.hover.background",
            "button.secondary.hover.background",
            "button.info.hover.background",
            "list.hover.background",
            "table.hover.background",
            "sidebar.accent.background",
            "drop_target.background",
        ],
    ),
    (
        "bg-active",
        &[
            "secondary.active.background",
            "button.active.background",
            "button.secondary.active.background",
            "button.info.active.background",
            "list.active.background",
            "table.active.background",
        ],
    ),
    (
        "text",
        &[
            "foreground",
            "popover.foreground",
            "secondary.foreground",
            "button.foreground",
            "button.secondary.foreground",
            "button.info.foreground",
            "accent.foreground",
            "sidebar.foreground",
            "sidebar.accent.foreground",
            "tab.active.foreground",
            "table.head.foreground",
            "table.foot.foreground",
            "group_box.foreground",
            "group_box.title.foreground",
            "caret",
            "slider.thumb.background",
        ],
    ),
    (
        "text-muted",
        &[
            "muted.foreground",
            "tab.foreground",
            "description_list.label.foreground",
        ],
    ),
    ("text-faint", &["scrollbar.thumb.background"]),
    (
        "border",
        &[
            "border",
            "sidebar.border",
            "title_bar.border",
            "status_bar.border",
            "table.row.border",
            "window.border",
        ],
    ),
    (
        "border-strong",
        &[
            "input.border",
            "slider.background",
            "list.active.border",
            "table.active.border",
            "drag.border",
            "scrollbar.thumb.hover.background",
        ],
    ),
    (
        "accent",
        &[
            "primary.background",
            "button.primary.background",
            "progress.bar.background",
            "sidebar.primary.background",
            "switch.thumb.background",
            "button.success.background",
        ],
    ),
    (
        "accent-hover",
        &[
            "primary.hover.background",
            "button.primary.hover.background",
            "button.success.hover.background",
        ],
    ),
    (
        "accent-shade",
        &[
            "primary.active.background",
            "button.primary.active.background",
            "button.success.active.background",
        ],
    ),
    (
        "accent-text",
        &[
            "primary.foreground",
            "button.primary.foreground",
            "sidebar.primary.foreground",
            "button.success.foreground",
        ],
    ),
    ("success", &["success.background", "base.green", "chart.1", "chart_bullish"]),
    ("success-soft", &["base.green.light"]),
    ("warning", &["warning.background", "base.yellow", "chart.3"]),
    ("warning-soft", &["base.yellow.light"]),
    ("danger", &["danger.background", "base.red", "chart_bearish"]),
    ("danger-soft", &["base.red.light"]),
    ("info", &["info.background", "base.blue", "base.cyan", "link", "chart.2"]),
    ("info-soft", &["base.blue.light", "base.cyan.light", "selection.background"]),
    ("discovery", &["base.magenta", "chart.4"]),
    ("discovery-soft", &["base.magenta.light"]),
    ("focus", &["ring"]),
    ("overlay", &["overlay"]),
];

fn build_theme(name: String, mode: ThemeMode, tokens: BTreeMap<String, String>) -> FileTheme {
    let mut colors = serde_json::Map::new();

    // Design tokens first, so a widget colour set by its own name wins.
    // Pandora's code uses success buttons for the main action and info buttons for secondary
    // ones, so those follow the accent and the raised surface. Danger and warning buttons keep
    // their status colour.
    for (token, targets) in DESIGN_TOKENS {
        if let Some(value) = tokens.get(*token).and_then(|v| parse_color(v)) {
            for target in *targets {
                colors.insert(target.to_string(), value.clone().into());
            }
        }
    }
    // Hover and active shades fall back to the accent itself.
    if let Some(accent) = tokens.get("accent").and_then(|v| parse_color(v)) {
        for target in [
            "primary.hover.background",
            "button.primary.hover.background",
            "primary.active.background",
            "button.primary.active.background",
        ] {
            colors.entry(target.to_string()).or_insert(accent.clone().into());
        }
    }
    for (key, value) in &tokens {
        if key.contains('.')
            && let Some(color) = parse_color(value)
        {
            colors.insert(key.clone(), color.into());
        }
    }

    let px = |key: &str| tokens.get(key).and_then(|v| parse_px(v));
    let font = |key: &str| tokens.get(key).map(|v| SharedString::from(v.trim_matches('"').to_string()));

    let mut config = serde_json::Map::new();
    config.insert("name".into(), name.clone().into());
    config.insert("mode".into(), if mode.is_dark() { "dark" } else { "light" }.into());
    config.insert("colors".into(), colors.into());
    let mut config: ThemeConfig = serde_json::from_value(config.into()).unwrap_or_else(|err| {
        log::warn!("Theme {name} has a colour gpui-component can't read: {err}");
        ThemeConfig {
            name: name.clone().into(),
            mode,
            ..Default::default()
        }
    });

    config.radius = px("radius").or(px("radius-sm")).map(|r| r.round().max(0.0) as usize);
    config.radius_lg = px("radius-lg").map(|r| r.round().max(0.0) as usize);
    // Soft blurred shadows don't belong in pixel themes, which draw hard ones themselves.
    let pixel = px("pixel-step").is_some_and(|step| step > 0.0);
    config.shadow = if pixel {
        Some(false)
    } else {
        tokens
            .get("shadow")
            .map(|v| !matches!(v.to_ascii_lowercase().as_str(), "off" | "none" | "false" | "no"))
    };
    config.font_family = font("font-body");
    config.mono_font_family = font("font-mono");
    config.font_size = px("font-size");
    config.mono_font_size = px("font-mono-size");

    let extras = ThemeExtras {
        font_display: font("font-display"),
        border_width: px("border-width").unwrap_or(1.0),
        pixel_step: px("pixel-step").unwrap_or(0.0),
        icon_set: match tokens.get("icon-set").map(|v| v.to_ascii_lowercase()) {
            Some(v) if v == "pixel" => IconSet::Pixel,
            _ => IconSet::Line,
        },
        tokens,
    };

    FileTheme {
        config: Rc::new(config),
        extras,
    }
}

/// Reads `12px`, `12` or `1.5px` as a number of pixels.
fn parse_px(value: &str) -> Option<f32> {
    value.trim().trim_end_matches("px").trim().parse().ok()
}

/// Accepts `#rgb`, `#rrggbb`, `#rrggbbaa` and `rgba(r, g, b, a)`, and returns a hex colour.
fn parse_color(value: &str) -> Option<String> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        let valid = matches!(hex.len(), 3 | 4 | 6 | 8) && hex.chars().all(|c| c.is_ascii_hexdigit());
        return valid.then(|| value.to_string());
    }
    let inner = value.strip_prefix("rgba(").or_else(|| value.strip_prefix("rgb("))?.strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() < 3 || parts.len() > 4 {
        return None;
    }
    let channel = |s: &str| s.parse::<f32>().ok().map(|v| v.clamp(0.0, 255.0).round() as u8);
    let (r, g, b) = (channel(parts[0])?, channel(parts[1])?, channel(parts[2])?);
    let a = match parts.get(3) {
        Some(a) => (a.parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0).round() as u8,
        None => 255,
    };
    Some(format!("#{r:02x}{g:02x}{b:02x}{a:02x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_sections_make_two_themes() {
        let themes = parse_theme_file(
            "# Test\n## Shape\n- radius: 4px\n## Colors (dark)\n- bg: #000000\n## Colors (light)\n- bg: #ffffff\n",
            "fallback",
        );
        let names: Vec<_> = themes.iter().map(|t| t.config.name.to_string()).collect();
        assert_eq!(names, ["Test Dark", "Test Light"]);
        assert_eq!(themes[0].config.radius, Some(4));
        assert_eq!(themes[1].config.radius, Some(4));
        assert_eq!(themes[0].extras.token("bg"), Some("#000000"));
        assert_eq!(themes[1].extras.token("bg"), Some("#ffffff"));
        assert!(themes[0].config.mode.is_dark());
        assert!(!themes[1].config.mode.is_dark());
    }

    #[test]
    fn single_theme_uses_mode_token_and_file_name() {
        let themes = parse_theme_file("- mode: light\n- pixel-step: 2px\n- icon-set: pixel\n", "Mine");
        assert_eq!(themes.len(), 1);
        assert_eq!(themes[0].config.name.as_ref(), "Mine");
        assert!(!themes[0].config.mode.is_dark());
        assert_eq!(themes[0].extras.pixel_step, 2.0);
        assert_eq!(themes[0].extras.icon_set, IconSet::Pixel);
    }

    #[test]
    fn widget_colour_wins_over_design_token() {
        let themes = parse_theme_file("- accent: #111111\n- button.primary.background: #222222\n", "T");
        let colors = &themes[0].config.colors;
        assert_eq!(colors.primary.as_deref(), Some("#111111"));
        assert_eq!(colors.button_primary.as_deref(), Some("#222222"));
    }

    #[test]
    fn colours_and_sizes_parse() {
        assert_eq!(parse_color("rgba(0, 0, 0, 0.5)").as_deref(), Some("#00000080"));
        assert_eq!(parse_color("#abc").as_deref(), Some("#abc"));
        assert_eq!(parse_color("#zzzzzz"), None);
        assert_eq!(parse_color("0 2px 0 black"), None);
        assert_eq!(parse_px("12px"), Some(12.0));
        assert_eq!(parse_px(" 1.5 "), Some(1.5));
    }

    #[test]
    fn built_in_themes_parse() {
        let names: Vec<String> = BUILT_IN
            .iter()
            .flat_map(|source| parse_theme_file(source, "x"))
            .map(|t| t.config.name.to_string())
            .collect();
        assert_eq!(
            names,
            [
                "Pandora Dark",
                "Pandora Light",
                "Pandora Clean Dark",
                "Pandora Clean Light"
            ]
        );
        assert!(names.iter().any(|name| name == crate::interface_config::DEFAULT_THEME));

        let dark = &parse_theme_file(BUILT_IN[0], "x")[0];
        assert_eq!(dark.config.colors.background.as_deref(), Some("#121212"));
        assert_eq!(dark.config.colors.list_hover.as_deref(), Some("#ffffff0d"));
        assert_eq!(dark.config.radius, Some(0));
        assert_eq!(dark.extras.border_width, 2.0);

        let clean = &parse_theme_file(BUILT_IN[1], "x")[0];
        assert_eq!(clean.extras.pixel_step, 0.0);
        assert_eq!(clean.extras.icon_set, IconSet::Line);
        assert_eq!(clean.config.colors.background, dark.config.colors.background);
    }
}
