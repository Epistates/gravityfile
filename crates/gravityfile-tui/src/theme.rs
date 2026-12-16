//! Colour themes.
//!
//! A theme is built from a small semantic [`Palette`], as in carwash. The
//! built-in palettes are in [`BUILTIN`]; files in the `themes` directory of
//! the config directory add more, or replace a built-in one of the same name.
//! `auto` picks a dark or light theme from the terminal's background colour.
//! Backgrounds stay the terminal's own, and truecolour palettes fall back to
//! the terminal's 16 colours when it cannot show 24-bit colour.
//!
//! ```toml
//! # ~/.config/gravityfile/themes/midnight.toml
//! extends = "tokyonight"   # optional; any colour not set comes from here
//! accent = "#ff9e64"
//! surface = "#24283b"
//! ```

use std::borrow::Cow;
use std::path::Path;
use std::str::FromStr;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use serde::Deserialize;

/// The semantic colours a theme is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Palette {
    pub name: Cow<'static, str>,
    /// The terminal background the palette is designed for. Themes leave the
    /// background to the terminal; this decides whether the palette is light.
    pub base: Color,
    pub text: Color,
    pub subtle: Color,
    pub muted: Color,
    /// Highlighted rows, header and footer.
    pub surface: Color,
    pub border: Color,
    pub accent: Color,
    pub accent2: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,
    /// Text drawn on a cell filled with a status or size colour.
    pub ink: Color,
    /// The other extreme, for fills `ink` cannot be read on.
    pub ink_alt: Color,
    pub truecolor: bool,
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// A truecolour palette from its colours, in [`Palette`] field order.
const fn builtin(name: &'static str, c: [u32; 14]) -> Palette {
    Palette {
        name: Cow::Borrowed(name),
        base: rgb(c[0]),
        text: rgb(c[1]),
        subtle: rgb(c[2]),
        muted: rgb(c[3]),
        surface: rgb(c[4]),
        border: rgb(c[5]),
        accent: rgb(c[6]),
        accent2: rgb(c[7]),
        success: rgb(c[8]),
        warning: rgb(c[9]),
        error: rgb(c[10]),
        info: rgb(c[11]),
        ink: rgb(c[12]),
        ink_alt: rgb(c[13]),
        truecolor: true,
    }
}

/// The built-in palettes, in the order the picker lists them.
pub static BUILTIN: [Palette; 18] = [
    // Catppuccin Mocha, the default dark theme.
    builtin(
        "gestalt",
        [
            0x1e1e2e, 0xcdd6f4, 0xa6adc8, 0x6c7086, 0x313244, 0x45475a, 0xb4befe, 0xcba6f7,
            0xa6e3a1, 0xf9e2af, 0xf38ba8, 0x89b4fa, 0x11111b, 0xcdd6f4,
        ],
    ),
    // Catppuccin Macchiato.
    builtin(
        "macchiato",
        [
            0x24273a, 0xcad3f5, 0xb8c0e0, 0x8087a2, 0x363a4f, 0x494d64, 0xb7bdf8, 0xc6a0f6,
            0xa6da95, 0xeed49f, 0xed8796, 0x8aadf4, 0x181926, 0xcad3f5,
        ],
    ),
    // Catppuccin Frappé.
    builtin(
        "frappe",
        [
            0x303446, 0xc6d0f5, 0xb5bfe2, 0x838ba7, 0x414559, 0x51576d, 0xbabbf1, 0xca9ee6,
            0xa6d189, 0xe5c890, 0xe78284, 0x8caaee, 0x232634, 0xc6d0f5,
        ],
    ),
    // Catppuccin Latte, the default light theme.
    builtin(
        "latte",
        [
            0xeff1f5, 0x4c4f69, 0x5c5f77, 0x7c7f93, 0xccd0da, 0xbcc0cc, 0x2f45d1, 0x8839ef,
            0x3a8f27, 0xb36b00, 0xd20f39, 0x1e66f5, 0xeff1f5, 0x11111b,
        ],
    ),
    // Tokyo Night.
    builtin(
        "tokyonight",
        [
            0x1a1b26, 0xc0caf5, 0xa9b1d6, 0x737aa2, 0x292e42, 0x3b4261, 0x7aa2f7, 0xbb9af7,
            0x9ece6a, 0xe0af68, 0xf7768e, 0x7dcfff, 0x15161e, 0xc0caf5,
        ],
    ),
    // Tokyo Night Day, for light terminals.
    builtin(
        "tokyonight-day",
        [
            0xe1e2e7, 0x2e4f9f, 0x4c5a8f, 0x6172b0, 0xd0d5e3, 0xc4c8da, 0x2e5fb8, 0x7847bd,
            0x587539, 0x8c6c3e, 0xc64343, 0x007197, 0xe1e2e7, 0x15161e,
        ],
    ),
    // Gruvbox dark.
    builtin(
        "gruvbox",
        [
            0x282828, 0xebdbb2, 0xd5c4a1, 0x928374, 0x3c3836, 0x504945, 0xfabd2f, 0xd3869b,
            0xb8bb26, 0xfe8019, 0xfb4934, 0x83a598, 0x1d2021, 0xebdbb2,
        ],
    ),
    // Gruvbox light.
    builtin(
        "gruvbox-light",
        [
            0xfbf1c7, 0x3c3836, 0x504945, 0x7c6f64, 0xebdbb2, 0xd5c4a1, 0xaf3a03, 0x8f3f71,
            0x79740e, 0xb57614, 0x9d0006, 0x076678, 0xfbf1c7, 0x1d2021,
        ],
    ),
    // Rosé Pine.
    builtin(
        "rose-pine",
        [
            0x191724, 0xe0def4, 0x908caa, 0x6e6a86, 0x26233a, 0x403d52, 0xebbcba, 0xc4a7e7,
            0x3e8fb0, 0xf6c177, 0xeb6f92, 0x9ccfd8, 0x191724, 0xe0def4,
        ],
    ),
    // Rosé Pine Dawn, for light terminals.
    builtin(
        "rose-pine-dawn",
        [
            0xfaf4ed, 0x575279, 0x575279, 0x797593, 0xf2e9e1, 0xdfdad9, 0x286983, 0x907aa9,
            0x56949f, 0xb8741a, 0xb4637a, 0x286983, 0xfaf4ed, 0x191724,
        ],
    ),
    // Kanagawa Wave.
    builtin(
        "kanagawa",
        [
            0x1f1f28, 0xdcd7ba, 0xc8c093, 0x727169, 0x2a2a37, 0x363646, 0x7e9cd8, 0x957fb8,
            0x98bb6c, 0xe6c384, 0xff5d62, 0x7fb4ca, 0x16161d, 0xdcd7ba,
        ],
    ),
    // Everforest dark.
    builtin(
        "everforest",
        [
            0x2d353b, 0xd3c6aa, 0x9da9a0, 0x859289, 0x3d484d, 0x4f585e, 0xa7c080, 0xd699b6,
            0xa7c080, 0xdbbc7f, 0xe67e80, 0x7fbbb3, 0x232a2e, 0xd3c6aa,
        ],
    ),
    // Solarized dark.
    builtin(
        "solarized",
        [
            0x002b36, 0x93a1a1, 0x839496, 0x657b83, 0x073642, 0x073642, 0x268bd2, 0xd33682,
            0x859900, 0xb58900, 0xdc322f, 0x2aa198, 0x002b36, 0xfdf6e3,
        ],
    ),
    // Solarized light.
    builtin(
        "solarized-light",
        [
            0xfdf6e3, 0x073642, 0x586e75, 0x657b83, 0xeee8d5, 0xeee8d5, 0x6c71c4, 0xd33682,
            0x6c7c00, 0x9a7500, 0xdc322f, 0x268bd2, 0xfdf6e3, 0x002b36,
        ],
    ),
    // One Dark.
    builtin(
        "onedark",
        [
            0x282c34, 0xabb2bf, 0x9da5b4, 0x7f848e, 0x3e4451, 0x3e4451, 0x61afef, 0xc678dd,
            0x98c379, 0xe5c07b, 0xe06c75, 0x56b6c2, 0x21252b, 0xabb2bf,
        ],
    ),
    // Nord.
    builtin(
        "nord",
        [
            0x2e3440, 0xeceff4, 0xd8dee9, 0x7b88a1, 0x3b4252, 0x434c5e, 0x88c0d0, 0x81a1c1,
            0xa3be8c, 0xebcb8b, 0xbf616a, 0x5e81ac, 0x2e3440, 0xeceff4,
        ],
    ),
    // Dracula.
    builtin(
        "dracula",
        [
            0x282a36, 0xf8f8f2, 0xd6d6d0, 0x7787bd, 0x44475a, 0x44475a, 0xbd93f9, 0xff79c6,
            0x50fa7b, 0xf1fa8c, 0xff5555, 0x8be9fd, 0x282a36, 0xf8f8f2,
        ],
    ),
    Palette::ANSI,
];

/// The name that picks a dark or light theme from the terminal's background.
pub const AUTO: &str = "auto";

impl Palette {
    /// The terminal's own 16 colours.
    pub const ANSI: Self = Self {
        name: Cow::Borrowed("ansi"),
        base: Color::Reset,
        text: Color::Reset,
        subtle: Color::Gray,
        muted: Color::DarkGray,
        surface: Color::DarkGray,
        border: Color::DarkGray,
        accent: Color::Cyan,
        accent2: Color::Magenta,
        success: Color::Green,
        warning: Color::Yellow,
        error: Color::Red,
        info: Color::Blue,
        ink: Color::Black,
        ink_alt: Color::White,
        truecolor: false,
    };

    /// The palette called `name`: a user theme, then a built-in one. `dark`
    /// and `light` name the default pair, and `mocha` the default dark one.
    pub fn named(name: &str) -> Option<Self> {
        let name = match name {
            "dark" | "mocha" | "catppuccin" => "gestalt",
            "light" => "latte",
            name => name,
        };
        catalog().find(|palette| palette.name == name).cloned()
    }

    /// Whether the palette is designed for a light background. The terminal's
    /// own colours are treated as dark.
    pub fn is_light(&self) -> bool {
        relative_luminance(self.base).is_some_and(|luminance| luminance > 0.4)
    }
}

static USER_THEMES: OnceLock<Vec<Palette>> = OnceLock::new();

/// Every palette, user themes first, then the built-in ones they do not
/// replace. Theme names are unique in it.
pub fn catalog() -> impl Iterator<Item = &'static Palette> {
    let user = USER_THEMES.get().map(Vec::as_slice).unwrap_or_default();
    user.iter().chain(
        BUILTIN
            .iter()
            .filter(move |builtin| !user.iter().any(|theme| theme.name == builtin.name)),
    )
}

/// The names the picker offers: `auto`, then every palette.
pub fn names() -> Vec<String> {
    std::iter::once(AUTO.to_string())
        .chain(catalog().map(|palette| palette.name.to_string()))
        .collect()
}

/// Read the theme files in `dir` once, before any theme is looked up.
/// Returns the files that could not be used, with the reason. Later calls
/// change nothing and report nothing.
pub fn load_user_themes(dir: Option<&Path>) -> Vec<String> {
    let mut problems = Vec::new();
    USER_THEMES.get_or_init(|| {
        let Some(dir) = dir else {
            return Vec::new();
        };
        let (themes, found) = read_theme_dir(dir);
        problems = found;
        themes
    });
    problems
}

/// The themes in `dir`, sorted by name, and the files that are not themes.
fn read_theme_dir(dir: &Path) -> (Vec<Palette>, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    paths.sort();
    let mut themes: Vec<Palette> = Vec::new();
    let mut problems = Vec::new();
    for path in paths {
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let parsed = crate::config::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|text| parse_theme(name, &text.unwrap_or_default(), &themes));
        match parsed {
            Ok(palette) => themes.push(palette),
            Err(error) => problems.push(format!("{}: {error}", path.display())),
        }
    }
    (themes, problems)
}

/// The colours a theme file may set, each optional.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemeFile {
    extends: Option<String>,
    background: Option<String>,
    text: Option<String>,
    subtle: Option<String>,
    muted: Option<String>,
    surface: Option<String>,
    border: Option<String>,
    accent: Option<String>,
    accent2: Option<String>,
    success: Option<String>,
    warning: Option<String>,
    error: Option<String>,
    info: Option<String>,
    ink: Option<String>,
    ink_alt: Option<String>,
}

/// A theme called `name` from the text of its file. `extends` may name a
/// built-in palette or a user theme read before this one.
fn parse_theme(name: &str, text: &str, earlier: &[Palette]) -> Result<Palette, String> {
    if name == AUTO {
        return Err("`auto` is reserved; give the theme another name".into());
    }
    let file: ThemeFile = toml::from_str(text).map_err(|error| error.message().to_string())?;
    let parent = file.extends.as_deref().unwrap_or("gestalt");
    let mut palette = earlier
        .iter()
        .find(|theme| theme.name == parent)
        .or_else(|| BUILTIN.iter().find(|theme| theme.name == parent))
        .cloned()
        .ok_or_else(|| format!("`extends` names no theme called {parent:?}"))?;
    palette.name = Cow::Owned(name.to_string());
    let fields = [
        (&file.background, &mut palette.base, "background"),
        (&file.text, &mut palette.text, "text"),
        (&file.subtle, &mut palette.subtle, "subtle"),
        (&file.muted, &mut palette.muted, "muted"),
        (&file.surface, &mut palette.surface, "surface"),
        (&file.border, &mut palette.border, "border"),
        (&file.accent, &mut palette.accent, "accent"),
        (&file.accent2, &mut palette.accent2, "accent2"),
        (&file.success, &mut palette.success, "success"),
        (&file.warning, &mut palette.warning, "warning"),
        (&file.error, &mut palette.error, "error"),
        (&file.info, &mut palette.info, "info"),
        (&file.ink, &mut palette.ink, "ink"),
        (&file.ink_alt, &mut palette.ink_alt, "ink_alt"),
    ];
    for (value, slot, key) in fields {
        if let Some(value) = value {
            *slot = Color::from_str(value.trim()).map_err(|_| {
                format!("{key} = {value:?} is not a colour; use \"#rrggbb\", a name such as \"blue\", or 0-255")
            })?;
        }
    }
    let colours = [
        palette.text,
        palette.subtle,
        palette.muted,
        palette.surface,
        palette.border,
        palette.accent,
        palette.accent2,
        palette.success,
        palette.warning,
        palette.error,
        palette.info,
    ];
    palette.truecolor = colours
        .iter()
        .any(|colour| matches!(colour, Color::Rgb(..)));
    Ok(palette)
}

static TERMINAL_BACKGROUND: OnceLock<Option<Color>> = OnceLock::new();

/// Record the terminal's background colour, as the startup query found it,
/// for `auto`. Only the first call counts.
pub fn set_terminal_background(color: Option<Color>) {
    let _ = TERMINAL_BACKGROUND.set(color);
}

/// Whether the terminal's background is light: as queried at startup, else
/// from `COLORFGBG` (`foreground;background`, set by rxvt, Konsole and
/// others), else assumed dark.
pub fn terminal_is_light() -> bool {
    if let Some(Some(color)) = TERMINAL_BACKGROUND.get() {
        return relative_luminance(*color).is_some_and(|luminance| luminance > 0.4);
    }
    std::env::var("COLORFGBG")
        .ok()
        .as_deref()
        .and_then(colorfgbg_is_light)
        .unwrap_or(false)
}

/// Whether a `COLORFGBG` value names a light background (ANSI 7 or 15).
fn colorfgbg_is_light(value: &str) -> Option<bool> {
    let background: u8 = value.rsplit(';').next()?.trim().parse().ok()?;
    Some(matches!(background, 7 | 15))
}

/// Parse an OSC 11 reply's colour, `rgb:RRRR/GGGG/BBBB` with one to four
/// hex digits per channel. Only Unix terminals are asked.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn parse_osc_color(spec: &str) -> Option<Color> {
    let channels = spec.strip_prefix("rgb:")?;
    let mut parts = channels.split('/');
    let mut channel = || -> Option<u8> {
        let hex = parts.next()?;
        if hex.is_empty() || hex.len() > 4 {
            return None;
        }
        let value = u32::from_str_radix(hex, 16).ok()?;
        let max = (1u32 << (4 * hex.len())) - 1;
        Some(((value * 255 + max / 2) / max) as u8)
    };
    let (r, g, b) = (channel()?, channel()?, channel()?);
    Some(Color::Rgb(r, g, b))
}

/// Whether the terminal advertises 24-bit colour.
fn supports_truecolor() -> bool {
    std::env::var("COLORTERM").is_ok_and(|value| value == "truecolor" || value == "24bit")
        || std::env::var("TERM_PROGRAM").is_ok_and(|value| {
            matches!(
                value.as_str(),
                "iTerm.app" | "WezTerm" | "ghostty" | "vscode" | "WarpTerminal"
            )
        })
}

/// WCAG relative luminance of a colour, or `None` for the terminal's own.
fn relative_luminance(color: Color) -> Option<f64> {
    let Color::Rgb(r, g, b) = color else {
        return None;
    };
    let linear = |channel: u8| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Some(0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b))
}

/// WCAG contrast ratio between two truecolour colours (1.0 if either is not).
fn contrast_ratio(a: Color, b: Color) -> f64 {
    match (relative_luminance(a), relative_luminance(b)) {
        (Some(a), Some(b)) => (a.max(b) + 0.05) / (a.min(b) + 0.05),
        _ => 1.0,
    }
}

/// Styles for every part of the interface, derived from a [`Palette`].
#[derive(Debug, Clone)]
pub struct Theme {
    /// The theme asked for (a palette's name, or `auto`), which the picker
    /// and cycling start from even when the terminal shows it as `ansi`.
    pub name: String,
    /// The palette the styles are drawn from.
    pub palette: Palette,

    // Base colors
    pub background: Color,
    pub foreground: Color,
    pub muted: Color,

    // Interactive elements
    pub selected: Style,
    pub hover: Style,

    // Size indicators (gradient by proportion)
    pub size_huge: Color,   // > 50%
    pub size_large: Color,  // > 25%
    pub size_medium: Color, // > 10%
    pub size_small: Color,  // > 1%
    pub size_tiny: Color,   // <= 1%

    // Status colors
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,
    /// Text on a cell filled with a status or size colour.
    pub ink: Color,
    /// The other extreme, for fills `ink` cannot be read on.
    pub ink_alt: Color,

    // UI elements
    pub border: Style,
    pub title: Style,
    pub help_key: Style,
    pub help_desc: Style,

    // Tree elements
    pub tree_lines: Style,
    pub directory: Style,
    pub file: Style,
    pub symlink: Style,
    pub executable: Style,

    // Header/Footer
    pub header: Style,
    pub footer: Style,

    // Footer keybinding hints (pill/badge style)
    pub help_key_bg: Color,
    pub help_key_fg: Color,
    pub help_desc_fg: Color,

    // Git status colors
    pub git_modified: Color,
    pub git_staged: Color,
    pub git_untracked: Color,
    pub git_ignored: Color,
    pub git_conflict: Color,
}

impl Theme {
    /// The theme called `name`, if there is one, adjusted to the terminal:
    /// `auto` becomes the dark or light default to suit its background, and
    /// a truecolour palette becomes `ansi` where 24-bit colour is missing.
    pub fn named(name: &str) -> Option<Self> {
        let palette = if name == AUTO {
            Palette::named(if terminal_is_light() {
                "latte"
            } else {
                "gestalt"
            })?
        } else {
            Palette::named(name)?
        };
        let shown = if palette.truecolor && !supports_truecolor() {
            Palette::ANSI
        } else {
            palette
        };
        Some(Self {
            name: name.to_string(),
            ..Self::from_palette(shown)
        })
    }

    /// The default dark theme, Gestalt.
    pub fn dark() -> Self {
        Self::from_palette(BUILTIN[0].clone())
    }

    /// The theme after (or, with `back`, before) this one in [`names`].
    pub fn cycled(&self, back: bool) -> Self {
        let names = names();
        let count = names.len();
        let index = names
            .iter()
            .position(|name| *name == self.name)
            .map_or(0, |index| {
                if back {
                    (index + count - 1) % count
                } else {
                    (index + 1) % count
                }
            });
        Self::named(&names[index]).unwrap_or_else(Self::dark)
    }

    /// The next theme in [`names`].
    pub fn next(&self) -> Self {
        self.cycled(false)
    }

    /// The background of the row under the pointer: halfway between the
    /// terminal's and the highlighted row's, or `None` for a theme of the
    /// terminal's own colours, which underlines instead.
    pub fn hover_background(&self) -> Option<Color> {
        match (self.palette.base, self.palette.surface) {
            (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
                let mix = |a: u8, b: u8| ((u16::from(a) + u16::from(b)) / 2) as u8;
                Some(Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2)))
            }
            _ => None,
        }
    }

    /// The border of the pane with focus.
    pub fn focus_border(&self) -> Style {
        Style::new().fg(self.palette.accent)
    }

    /// The title of the pane with focus.
    pub fn focus_title(&self) -> Style {
        Style::new()
            .fg(self.palette.accent)
            .add_modifier(Modifier::BOLD)
    }

    /// Every style, derived from `palette`.
    pub fn from_palette(palette: Palette) -> Self {
        let p = palette.clone();
        Self {
            name: palette.name.to_string(),
            palette,
            background: Color::Reset,
            foreground: p.text,
            muted: p.muted,

            selected: Style::new()
                .bg(p.surface)
                .fg(p.text)
                .add_modifier(Modifier::BOLD),
            hover: Style::new().bg(p.surface),

            size_huge: p.error,
            size_large: p.warning,
            size_medium: p.success,
            size_small: p.info,
            size_tiny: p.muted,

            success: p.success,
            warning: p.warning,
            error: p.error,
            info: p.info,
            ink: p.ink,
            ink_alt: p.ink_alt,

            border: Style::new().fg(p.border),
            title: Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
            help_key: Style::new().fg(p.accent).add_modifier(Modifier::BOLD),
            help_desc: Style::new().fg(p.subtle),

            tree_lines: Style::new().fg(p.muted),
            directory: Style::new().fg(p.info).add_modifier(Modifier::BOLD),
            file: Style::new().fg(p.text),
            symlink: Style::new().fg(p.accent2),
            executable: Style::new().fg(p.success),

            header: Style::new().bg(p.surface).fg(p.text),
            footer: Style::new().bg(p.surface).fg(p.subtle),

            help_key_bg: p.border,
            help_key_fg: p.accent,
            help_desc_fg: p.subtle,

            git_modified: p.warning,
            git_staged: p.success,
            git_untracked: p.accent2,
            git_ignored: p.muted,
            git_conflict: p.error,
        }
    }

    /// Get color for a size ratio (0.0 to 1.0).
    pub fn size_color(&self, ratio: f64) -> Color {
        match ratio {
            r if r > 0.50 => self.size_huge,
            r if r > 0.25 => self.size_large,
            r if r > 0.10 => self.size_medium,
            r if r > 0.01 => self.size_small,
            _ => self.size_tiny,
        }
    }

    /// The text colour to draw on a cell filled with `fill`: `ink` or
    /// `ink_alt`, whichever reads better. The terminal's own colours cannot be
    /// measured, so those use a fixed choice.
    pub fn ink_on(&self, fill: Color) -> Color {
        match fill {
            Color::Rgb(..) => {
                if contrast_ratio(self.ink, fill) >= contrast_ratio(self.ink_alt, fill) {
                    self.ink
                } else {
                    self.ink_alt
                }
            }
            // Dark fills take light text; the rest take the theme's ink.
            Color::Black
            | Color::Red
            | Color::Blue
            | Color::Magenta
            | Color::DarkGray
            | Color::Indexed(0..=4 | 8 | 16..=21 | 52..=57 | 232..=243) => {
                if self.ink == Color::Black {
                    self.ink_alt
                } else {
                    self.ink
                }
            }
            _ => self.ink,
        }
    }

    /// Get style for a size bar at given ratio.
    pub fn size_bar_style(&self, ratio: f64) -> Style {
        Style::new().fg(self.size_color(ratio))
    }

    /// Style for keybinding keys in footer (pill/badge style).
    pub fn help_key_style(&self) -> Style {
        Style::new()
            .bg(self.help_key_bg)
            .fg(self.help_key_fg)
            .add_modifier(Modifier::BOLD)
    }

    /// Style for keybinding descriptions in footer.
    pub fn help_desc_style(&self) -> Style {
        Style::new().fg(self.help_desc_fg)
    }

    /// Get color for a git status.
    pub fn git_status_color(&self, status: gravityfile_core::GitStatus) -> Color {
        use gravityfile_core::GitStatus;
        match status {
            GitStatus::Modified => self.git_modified,
            GitStatus::Staged => self.git_staged,
            GitStatus::Untracked => self.git_untracked,
            GitStatus::Ignored => self.git_ignored,
            GitStatus::Conflict => self.git_conflict,
            GitStatus::Clean => self.muted,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_palette_is_reachable_by_name_and_by_cycling() {
        for palette in &BUILTIN {
            assert_eq!(Palette::named(&palette.name).as_ref(), Some(palette));
        }
        assert_eq!(Palette::named("dark").unwrap().name, "gestalt");
        assert_eq!(Palette::named("mocha").unwrap().name, "gestalt");
        assert_eq!(Palette::named("light").unwrap().name, "latte");
        assert_eq!(Palette::named("vaporwave"), None);

        let names = names();
        assert_eq!(names[0], AUTO);
        let mut theme = Theme::named(AUTO).unwrap();
        let mut seen = vec![theme.name.clone()];
        for _ in 1..names.len() {
            theme = theme.next();
            seen.push(theme.name.clone());
        }
        // Even where every palette shows as ansi, cycling visits them all.
        assert_eq!(seen, names);
        assert_eq!(theme.next().name, AUTO);
        assert_eq!(theme.next().cycled(true).name, theme.name);
    }

    #[test]
    fn names_are_unique_and_light_palettes_are_known() {
        let mut names = names();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), BUILTIN.len() + 1);
        let light: Vec<_> = BUILTIN
            .iter()
            .filter(|palette| palette.is_light())
            .map(|palette| palette.name.as_ref())
            .collect();
        assert_eq!(
            light,
            [
                "latte",
                "tokyonight-day",
                "gruvbox-light",
                "rose-pine-dawn",
                "solarized-light"
            ]
        );
    }

    #[test]
    fn backgrounds_are_the_terminals_own() {
        for palette in &BUILTIN {
            assert_eq!(
                Theme::from_palette(palette.clone()).background,
                Color::Reset
            );
        }
    }

    #[test]
    fn a_theme_file_extends_a_palette_and_overrides_its_colours() {
        let theme = parse_theme(
            "midnight",
            "extends = \"nord\"\naccent = \"#ff9e64\"\nsurface = \"blue\"\nborder = \"244\"",
            &[],
        )
        .unwrap();
        let nord = Palette::named("nord").unwrap();
        assert_eq!(theme.name, "midnight");
        assert_eq!(theme.accent, rgb(0xff9e64));
        assert_eq!(theme.surface, Color::Blue);
        assert_eq!(theme.border, Color::Indexed(244));
        assert_eq!(theme.text, nord.text);
        assert!(theme.truecolor);

        // A later file can extend an earlier one.
        let child = parse_theme(
            "child",
            "extends = \"midnight\"",
            std::slice::from_ref(&theme),
        )
        .unwrap();
        assert_eq!(child.accent, theme.accent);

        // The terminal's own colours throughout make an ansi-style palette.
        let plain = parse_theme("plain", "extends = \"ansi\"\naccent = \"yellow\"", &[]).unwrap();
        assert!(!plain.truecolor);
    }

    #[test]
    fn a_bad_theme_file_says_what_is_wrong() {
        for (text, needle) in [
            ("extends = \"nope\"", "no theme called"),
            ("accent = \"#zzzzzz\"", "accent"),
            ("acent = \"red\"", "unknown field"),
            ("accent = ", "expected"),
        ] {
            let error = parse_theme("broken", text, &[]).unwrap_err();
            assert!(error.contains(needle), "{text}: {error}");
        }
        assert!(parse_theme(AUTO, "", &[]).is_err());
    }

    #[test]
    fn theme_files_are_read_in_name_order_and_bad_ones_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.toml"), "extends = \"a\"").unwrap();
        std::fs::write(dir.path().join("a.toml"), "accent = \"red\"").unwrap();
        std::fs::write(dir.path().join("c.toml"), "accent = 7.5").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "not a theme").unwrap();
        let (themes, problems) = read_theme_dir(dir.path());
        let names: Vec<_> = themes.iter().map(|theme| theme.name.as_ref()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(themes[1].accent, Color::Red);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("c.toml"), "{problems:?}");
    }

    #[test]
    fn terminal_background_replies_and_colorfgbg_are_understood() {
        assert_eq!(
            parse_osc_color("rgb:ffff/ffff/ffff"),
            Some(Color::Rgb(255, 255, 255))
        );
        assert_eq!(parse_osc_color("rgb:1e/1e/2e"), Some(rgb(0x1e1e2e)));
        assert_eq!(
            parse_osc_color("rgb:8/8/8"),
            Some(Color::Rgb(136, 136, 136))
        );
        assert_eq!(parse_osc_color("rgb:12345/0/0"), None);
        assert_eq!(parse_osc_color("#ffffff"), None);
        assert_eq!(colorfgbg_is_light("0;15"), Some(true));
        assert_eq!(colorfgbg_is_light("15;default;0"), Some(false));
        assert_eq!(colorfgbg_is_light("garbage"), None);
    }

    fn contrast(a: Color, b: Color) -> f64 {
        super::contrast_ratio(a, b)
    }

    fn truecolor_palettes() -> impl Iterator<Item = Palette> {
        BUILTIN.iter().filter(|palette| palette.truecolor).cloned()
    }

    #[test]
    fn body_text_meets_wcag_aa_and_muted_text_stays_legible() {
        for palette in truecolor_palettes() {
            let bg = palette.base;
            for (what, color, floor) in [
                ("text", palette.text, 4.5),
                ("subtle", palette.subtle, 4.5),
                ("muted", palette.muted, 3.0),
                // Directory names, highlights and status messages are text too.
                ("info", palette.info, 3.0),
                ("accent", palette.accent, 3.0),
                ("accent2", palette.accent2, 3.0),
                ("success", palette.success, 3.0),
                ("warning", palette.warning, 3.0),
                ("error", palette.error, 3.0),
            ] {
                let ratio = contrast(color, bg);
                assert!(
                    ratio >= floor,
                    "{} {what} is {ratio:.2}:1 on its background, needs {floor}",
                    palette.name
                );
            }
        }
    }

    #[test]
    fn text_on_filled_cells_is_readable() {
        for palette in truecolor_palettes() {
            let theme = Theme::from_palette(palette.clone());
            for (what, fill) in [
                ("size_huge", theme.size_huge),
                ("size_large", theme.size_large),
                ("size_medium", theme.size_medium),
                ("size_small", theme.size_small),
                ("size_tiny", theme.size_tiny),
                ("info", theme.info),
                ("success", theme.success),
                ("warning", theme.warning),
                ("error", theme.error),
            ] {
                let ratio = contrast(theme.ink_on(fill), fill);
                assert!(
                    ratio >= 3.0,
                    "{} text on {what} is {ratio:.2}:1, needs 3",
                    palette.name
                );
            }
        }
    }

    #[test]
    fn highlighted_rows_and_key_pills_are_readable() {
        for palette in truecolor_palettes() {
            let on_surface = [("text", palette.text, 4.5), ("subtle", palette.subtle, 3.0)];
            for (what, color, floor) in on_surface {
                let ratio = contrast(color, palette.surface);
                assert!(
                    ratio >= floor,
                    "{} {what} on surface is {ratio:.2}:1, needs {floor}",
                    palette.name
                );
            }
            let ratio = contrast(palette.accent, palette.border);
            assert!(
                ratio >= 3.0,
                "{} accent on border is {ratio:.2}:1, needs 3",
                palette.name
            );
        }
    }

    #[test]
    fn ink_on_picks_by_contrast_and_handles_terminal_colours() {
        let theme = Theme::from_palette(Palette::named("latte").unwrap());
        // Light ink on a dark fill, dark ink on a light one.
        assert_eq!(theme.ink_on(rgb(0x11111b)), theme.ink);
        assert_eq!(theme.ink_on(rgb(0xffffff)), theme.ink_alt);

        let ansi = Theme::from_palette(Palette::ANSI);
        assert_eq!(ansi.ink_on(Color::Yellow), Color::Black);
        assert_eq!(ansi.ink_on(Color::Green), Color::Black);
        assert_eq!(ansi.ink_on(Color::DarkGray), Color::White);
        assert_eq!(ansi.ink_on(Color::Red), Color::White);
    }
}
