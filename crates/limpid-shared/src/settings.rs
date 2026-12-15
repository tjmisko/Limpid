use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub highlight: Highlight,
    pub questions: Questions,
    pub reply: Reply,
    pub feedback: Feedback,
    pub clipboard: Clipboard,
    pub style: Style,
    pub view: View,
    pub editor: Editor,
    pub math: Math,
    pub events: Events,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Highlight {
    pub grammars: Vec<String>,
    pub theme: String,
}

impl Default for Highlight {
    fn default() -> Self {
        Self {
            grammars: [
                "rust",
                "python",
                "typescript",
                "tsx",
                "bash",
                "json",
                "toml",
                "yaml",
                "go",
                "c",
                "cpp",
                "lua",
                "sql",
                "html",
                "css",
                "markdown",
            ]
            .map(str::to_owned)
            .to_vec(),
            theme: "default".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Questions {
    pub headings: Vec<String>,
}

impl Default for Questions {
    fn default() -> Self {
        Self {
            headings: ["Questions", "Open questions", "Questions for you"]
                .map(str::to_owned)
                .to_vec(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Reply {
    pub command: String,
}

impl Default for Reply {
    fn default() -> Self {
        Self {
            command: "limpid-core send".into(),
        }
    }
}

/// Optional command receiving exported feedback on stdin.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Feedback {
    pub export_hook: String,
}

/// The system clipboard's commands, each run by the shell. Empty detects:
/// `wl-copy`/`wl-paste` on Wayland, then `xclip` or `xsel` on X11,
/// `pbcopy`/`pbpaste` on macOS, and the native API on Windows.
#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Clipboard {
    /// Reads the text to copy on stdin.
    pub copy: String,
    /// Prints the clipboard's text on stdout.
    pub paste: String,
}

impl Clipboard {
    /// Make these the commands every clipboard use in this process runs.
    pub fn apply(&self) {
        limpid_platform::clipboard::configure(limpid_platform::clipboard::Commands {
            copy: self.copy.clone(),
            paste: self.paste.clone(),
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RailMode {
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewTheme {
    Auto,
    Dark,
    Light,
}

/// The font size in CSS px when neither `view.font_size` nor `style.font_size`
/// is set.
pub const DEFAULT_FONT_SIZE: u32 = 20;

/// The native viewer's look and feel.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct View {
    /// Family name, or `sans-serif` / `serif` / `monospace`.
    pub font: String,
    pub mono_font: String,
    /// CSS px at scale 1. When set it wins over `style.font_size`; `None`
    /// falls back to that key and then to `DEFAULT_FONT_SIZE`.
    pub font_size: Option<u32>,
    pub line_height: f32,
    /// Width of the page column, in px.
    pub content_width: u32,
    /// Width of the contents rail, in px.
    pub rail_width: u32,
    pub rail: RailMode,
    /// Show the open file's path on a bar along the top edge to start with.
    /// `f8` toggles it for the window.
    pub path_bar: bool,
    /// Wrap long code lines instead of scrolling the block.
    pub code_wrap: bool,
    pub theme: ViewTheme,
    /// Ctrl-d / Ctrl-u move this fraction of the viewport.
    pub scroll_fraction: f32,
    /// Optional key remaps: action name to key name (`j`, `ctrl+d`, `shift+g`).
    /// The viewer owns the action names and rejects ones it does not know.
    pub keys: BTreeMap<String, String>,
    /// How often an open page checks its file for changes, in milliseconds.
    /// `0` turns watching off.
    pub watch_interval_ms: u64,
    /// `"remember"` starts a window at the zoom last used; a number starts
    /// every window at that factor.
    pub zoom: ZoomSetting,
    /// What `gf` runs for a file limpid does not render, split on whitespace
    /// (no shell) with `{path}`, `{line}` and `{col}` filled in. `None` uses
    /// the system opener.
    pub open_command: Option<String>,
}

/// How a new window picks its starting zoom.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum ZoomSetting {
    #[default]
    Remember,
    Fixed(f32),
}

impl<'de> Deserialize<'de> for ZoomSetting {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = ZoomSetting;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("\"remember\" or a number")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<ZoomSetting, E> {
                if value == "remember" {
                    return Ok(ZoomSetting::Remember);
                }
                Err(E::custom(format!(
                    "view.zoom must be \"remember\" or a number, got \"{value}\""
                )))
            }

            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<ZoomSetting, E> {
                Ok(ZoomSetting::Fixed(value as f32))
            }

            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<ZoomSetting, E> {
                Ok(ZoomSetting::Fixed(value as f32))
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<ZoomSetting, E> {
                Ok(ZoomSetting::Fixed(value as f32))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl Default for View {
    fn default() -> Self {
        Self {
            font: "sans-serif".into(),
            mono_font: "monospace".into(),
            font_size: None,
            line_height: 1.65,
            content_width: 860,
            rail_width: 220,
            rail: RailMode::Auto,
            path_bar: false,
            code_wrap: false,
            theme: ViewTheme::Auto,
            scroll_fraction: 0.5,
            keys: BTreeMap::new(),
            watch_interval_ms: 300,
            zoom: ZoomSetting::Remember,
            open_command: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorInit {
    /// Start nvim with the user's own configuration.
    User,
    /// Start nvim with limpid's minimal init only.
    Clean,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorMode {
    #[default]
    Native,
    Nvim,
}

/// The embedded editor.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Editor {
    pub mode: EditorMode,
    /// Binary name or path.
    pub command: String,
    pub init: EditorInit,
    /// Kill the idle editor after this long with no box open.
    pub idle_seconds: u64,
}

impl Default for Editor {
    fn default() -> Self {
        Self {
            mode: EditorMode::Native,
            command: "nvim".into(),
            init: EditorInit::User,
            idle_seconds: 300,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MathBackend {
    Auto,
    Latex,
    Typst,
    Mathjax,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LatexEngine {
    Auto,
    Pdflatex,
    Latex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SvgConverter {
    Auto,
    Dvisvgm,
    Pdftocairo,
}

/// How the native viewer turns math into pictures.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Math {
    pub backend: MathBackend,
    pub latex: LatexEngine,
    pub svg: SvgConverter,
    /// Typst binary name or path.
    pub typst: String,
    /// How long one math helper run may take, in seconds.
    pub timeout_seconds: f64,
}

impl Default for Math {
    fn default() -> Self {
        Self {
            backend: MathBackend::Auto,
            latex: LatexEngine::Auto,
            svg: SvgConverter::Auto,
            typst: "typst".into(),
            timeout_seconds: 60.0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Events {
    pub sockets: Vec<String>,
}

impl Settings {
    /// The font size in CSS px: `view.font_size` when set, else a positive
    /// `style.font_size`, else `DEFAULT_FONT_SIZE`.
    pub fn font_size(&self) -> u32 {
        self.view
            .font_size
            .or(self.style.font_size.filter(|size| *size > 0))
            .unwrap_or(DEFAULT_FONT_SIZE)
    }

    pub fn parse(source: &str) -> Result<Self, toml::de::Error> {
        let settings: Self = toml::from_str(source)?;
        settings.check_ranges()?;
        Ok(settings)
    }

    /// Reject values outside the documented ranges, naming the key and range.
    fn check_ranges(&self) -> Result<(), toml::de::Error> {
        fn within<T: PartialOrd + std::fmt::Display + Copy>(
            key: &str,
            value: T,
            low: T,
            high: T,
        ) -> Result<(), toml::de::Error> {
            // A NaN fails both comparisons, so it is rejected too.
            if value >= low && value <= high {
                return Ok(());
            }
            Err(serde::de::Error::custom(format!(
                "{key} must be between {low} and {high}, got {value}"
            )))
        }
        let view = &self.view;
        if let Some(size) = view.font_size {
            within("view.font_size", size, 6, 72)?;
        }
        if let ZoomSetting::Fixed(zoom) = view.zoom {
            within("view.zoom", zoom, 0.5, 3.0)?;
        }
        within("view.line_height", view.line_height, 1.0, 3.0)?;
        within("view.content_width", view.content_width, 100, 4000)?;
        within("view.rail_width", view.rail_width, 100, 4000)?;
        within("view.scroll_fraction", view.scroll_fraction, 0.05, 1.0)?;
        within("editor.idle_seconds", self.editor.idle_seconds, 0, 86400)?;
        within(
            "math.timeout_seconds",
            self.math.timeout_seconds,
            0.1,
            3600.0,
        )?;
        let style = &self.style;
        if let Some(value) = style.line_height {
            within("style.line_height", value, 1.0, 3.0)?;
        }
        if let Some(value) = style.content_width {
            within("style.content_width", value, 100, 4000)?;
        }
        if let Some(value) = style.focus_alpha {
            within("style.focus_alpha", value, 0.0, 1.0)?;
        }
        if let Some(value) = style.selection_alpha {
            within("style.selection_alpha", value, 0.0, 1.0)?;
        }
        for (key, value) in style.colors() {
            let Some(text) = value else { continue };
            if !is_hex_colour(text) {
                return Err(serde::de::Error::custom(format!(
                    "style.{key} must be a colour like #7cdec7, got {text:?}"
                )));
            }
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        match std::fs::read_to_string(path) {
            Ok(source) => Ok(Self::parse(&source)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(Box::new(error)),
        }
    }

    pub fn load_from(config_dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        Self::load(&config_dir.join("config.toml"))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Style {
    /// Older spelling of `view.font_size`, which wins when both are set.
    /// `0` counts as unset.
    pub font_size: Option<u32>,
    /// Unused: it styled the HTML pages Limpid no longer writes. Still
    /// accepted, so a config that sets it keeps loading.
    pub css: Option<String>,
    /// Overrides `view.line_height` when set.
    pub line_height: Option<f32>,
    /// Overrides `view.content_width` when set, in px.
    pub content_width: Option<u32>,
    /// Page colour tokens as `#rrggbb`, `None` keeps the scheme's own.
    pub bg: Option<String>,
    pub surface: Option<String>,
    pub raised: Option<String>,
    pub rule: Option<String>,
    pub ink: Option<String>,
    pub muted: Option<String>,
    pub faint: Option<String>,
    pub teal: Option<String>,
    pub blue: Option<String>,
    pub amber: Option<String>,
    /// Alpha of the focus band, 0 to 1.
    pub focus_alpha: Option<f32>,
    /// Alpha of the selection band, 0 to 1.
    pub selection_alpha: Option<f32>,
}

/// `#rrggbb`, the only colour form the style keys take.
fn is_hex_colour(text: &str) -> bool {
    text.len() == 7
        && text.starts_with('#')
        && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl Style {
    /// The colour keys by name, for validation and for the viewer.
    pub fn colors(&self) -> [(&'static str, &Option<String>); 10] {
        [
            ("bg", &self.bg),
            ("surface", &self.surface),
            ("raised", &self.raised),
            ("rule", &self.rule),
            ("ink", &self.ink),
            ("muted", &self.muted),
            ("faint", &self.faint),
            ("teal", &self.teal),
            ("blue", &self.blue),
            ("amber", &self.amber),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_overrides() {
        let settings = Settings::parse("[reply]\ncommand = 'limpid-core send'\n").unwrap();
        assert_eq!(settings.reply.command, "limpid-core send");
        let settings =
            Settings::parse("[clipboard]\ncopy = 'pbcopy'\npaste = 'pbpaste'\n").unwrap();
        assert_eq!(settings.clipboard.copy, "pbcopy");
        assert_eq!(settings.clipboard.paste, "pbpaste");
        assert_eq!(Settings::default().clipboard, Clipboard::default());
        assert!(Settings::parse("[clipboard]\nprogram = 'x'\n").is_err());
        assert_eq!(settings.highlight.theme, "default");
        assert_eq!(settings.style.font_size, None);
        assert_eq!(settings.font_size(), 20);
        assert_eq!(settings.style.css, None);
    }

    #[test]
    fn should_still_load_a_config_that_names_a_stylesheet_when_nothing_uses_it() {
        let settings = Settings::parse("[style]\nfont_size = 20\ncss = 'mine.css'\n").unwrap();
        assert_eq!(settings.style.font_size, Some(20));
        assert_eq!(settings.style.css.as_deref(), Some("mine.css"));
    }

    #[test]
    fn unknown_key_names_are_reported() {
        for source in [
            "wat = 1",
            "[highlight]\ngrmmars = []",
            "[autoopen]\npie = true",
        ] {
            let error = Settings::parse(source).unwrap_err().to_string();
            assert!(
                error.contains(
                    source
                        .split_whitespace()
                        .next()
                        .unwrap_or("wat")
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                ) || error.contains("grmmars")
                    || error.contains("pie"),
                "{error}"
            );
        }
    }

    #[test]
    fn should_use_native_viewer_defaults_when_sections_are_absent() {
        let settings = Settings::parse("").unwrap();
        assert_eq!(settings.view.font, "sans-serif");
        assert_eq!(settings.view.mono_font, "monospace");
        assert_eq!(settings.view.font_size, None);
        assert_eq!(settings.font_size(), 20);
        assert_eq!(settings.view.line_height, 1.65);
        assert_eq!(settings.view.content_width, 860);
        assert_eq!(settings.view.rail_width, 220);
        assert_eq!(settings.view.rail, RailMode::Auto);
        assert!(!settings.view.path_bar);
        assert!(!settings.view.code_wrap);
        assert_eq!(settings.view.theme, ViewTheme::Auto);
        assert_eq!(settings.view.scroll_fraction, 0.5);
        assert!(settings.view.keys.is_empty());
        assert_eq!(settings.editor.mode, EditorMode::Native);
        assert_eq!(settings.editor.command, "nvim");
        assert_eq!(settings.editor.init, EditorInit::User);
        assert_eq!(settings.editor.idle_seconds, 300);
        assert_eq!(settings.math.backend, MathBackend::Auto);
        assert_eq!(settings.math.latex, LatexEngine::Auto);
        assert_eq!(settings.math.svg, SvgConverter::Auto);
        assert_eq!(settings.math.typst, "typst");
        assert_eq!(settings.math.timeout_seconds, 60.0);
        assert_eq!(settings.view.watch_interval_ms, 300);
    }

    #[test]
    fn should_send_events_to_no_socket_when_the_section_is_absent() {
        assert!(Settings::parse("").unwrap().events.sockets.is_empty());
    }

    #[test]
    fn should_keep_every_socket_in_order_when_events_lists_several() {
        let settings =
            Settings::parse("[events]\nsockets = ['~/a.sock', '/run/b.sock']\n").unwrap();
        assert_eq!(settings.events.sockets, ["~/a.sock", "/run/b.sock"]);
    }

    #[test]
    fn should_refuse_an_unknown_key_when_it_is_in_events() {
        assert!(Settings::parse("[events]\nsocket = '/run/a.sock'\n").is_err());
    }

    #[test]
    fn should_parse_every_native_viewer_key_when_all_are_set() {
        let settings = Settings::parse(
            "[view]\nfont = 'Inter'\nmono_font = 'Fira Code'\nfont_size = 19\nline_height = 1.4\n\
             content_width = 700\nrail_width = 180\nrail = 'off'\ncode_wrap = true\ntheme = 'light'\n\
             scroll_fraction = 0.25\n[view.keys]\nnext_block = 'n'\nhalf_down = 'ctrl+d'\n\
             [editor]\nmode = 'nvim'\ncommand = '/opt/nvim'\ninit = 'clean'\nidle_seconds = 10\n\
             [math]\nbackend = 'typst'\nlatex = 'pdflatex'\nsvg = 'dvisvgm'\ntypst = '/bin/typst'\n",
        )
        .unwrap();
        assert_eq!(settings.view.font, "Inter");
        assert_eq!(settings.view.mono_font, "Fira Code");
        assert_eq!(settings.view.font_size, Some(19));
        assert_eq!(settings.view.line_height, 1.4);
        assert_eq!(settings.view.content_width, 700);
        assert_eq!(settings.view.rail_width, 180);
        assert_eq!(settings.view.rail, RailMode::Off);
        assert!(settings.view.code_wrap);
        assert_eq!(settings.view.theme, ViewTheme::Light);
        assert_eq!(settings.view.scroll_fraction, 0.25);
        assert_eq!(settings.view.keys["next_block"], "n");
        assert_eq!(settings.view.keys["half_down"], "ctrl+d");
        assert_eq!(settings.editor.mode, EditorMode::Nvim);
        assert_eq!(settings.editor.command, "/opt/nvim");
        assert_eq!(settings.editor.init, EditorInit::Clean);
        assert_eq!(settings.editor.idle_seconds, 10);
        assert_eq!(settings.math.backend, MathBackend::Typst);
        assert_eq!(settings.math.latex, LatexEngine::Pdflatex);
        assert_eq!(settings.math.svg, SvgConverter::Dvisvgm);
        assert_eq!(settings.math.typst, "/bin/typst");
    }

    #[test]
    fn should_keep_other_defaults_when_one_native_key_is_set() {
        let settings = Settings::parse("[view]\nrail = 'on'\n").unwrap();
        assert_eq!(settings.view.rail, RailMode::On);
        assert_eq!(settings.view.content_width, 860);
        assert_eq!(settings.editor.command, "nvim");
        assert_eq!(settings.editor.mode, EditorMode::Native);
    }

    #[test]
    fn should_name_the_key_when_a_native_section_has_an_unknown_key() {
        for (source, name) in [
            ("[view]\nfontt = 'x'", "fontt"),
            ("[editor]\nidle = 1", "idle"),
            ("[math]\nengine = 'x'", "engine"),
        ] {
            let error = Settings::parse(source).unwrap_err().to_string();
            assert!(error.contains(name), "{error}");
        }
    }

    #[test]
    fn should_reject_unknown_enum_values_when_parsing_native_keys() {
        for source in [
            "[view]\nrail = 'sideways'",
            "[view]\ntheme = 'sepia'",
            "[editor]\ninit = 'wild'",
            "[math]\nbackend = 'katex'",
            "[math]\nlatex = 'xelatex'",
            "[math]\nsvg = 'inkscape'",
        ] {
            assert!(Settings::parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn should_start_with_the_path_bar_when_the_setting_is_true() {
        let settings = Settings::parse("[view]\npath_bar = true\n").unwrap();
        assert!(settings.view.path_bar);
    }

    #[test]
    fn should_reject_wrong_value_types_when_parsing_native_keys() {
        for source in [
            "[view]\nfont_size = 'big'",
            "[view]\nfont_size = -3",
            "[view]\ncode_wrap = 'yes'",
            "[view]\npath_bar = 'yes'",
            "[view.keys]\nnext_block = 5",
        ] {
            assert!(Settings::parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn should_turn_watching_off_when_the_interval_is_zero() {
        let settings = Settings::parse("[view]\nwatch_interval_ms = 0\n").unwrap();
        assert_eq!(settings.view.watch_interval_ms, 0);
    }

    #[test]
    fn should_name_the_section_when_a_config_still_has_mermaid_settings() {
        for source in [
            "[mermaid]\n",
            "[mermaid]\nenabled = false\n",
            "[mermaid]\ntimeout_seconds = 7\nhelper_window = 'never'\n",
        ] {
            let error = Settings::parse(source).unwrap_err().to_string();
            assert!(error.contains("mermaid"), "{source}: {error}");
        }
    }

    fn font_size_of(source: &str) -> u32 {
        Settings::parse(source).unwrap().font_size()
    }

    #[test]
    fn should_use_view_font_size_when_it_equals_the_default_and_style_differs() {
        assert_eq!(
            font_size_of("[view]\nfont_size = 20\n[style]\nfont_size = 17\n"),
            20
        );
    }

    #[test]
    fn should_use_view_font_size_when_style_font_size_is_also_set() {
        assert_eq!(
            font_size_of("[view]\nfont_size = 22\n[style]\nfont_size = 17\n"),
            22
        );
    }

    #[test]
    fn should_use_style_font_size_when_view_font_size_is_unset() {
        assert_eq!(font_size_of("[style]\nfont_size = 17\n"), 17);
    }

    #[test]
    fn should_use_the_default_font_size_when_neither_key_is_set() {
        assert_eq!(font_size_of(""), 20);
    }

    #[test]
    fn should_use_the_default_font_size_when_style_font_size_is_zero() {
        assert_eq!(font_size_of("[style]\nfont_size = 0\n"), 20);
    }

    #[test]
    fn should_reject_view_font_size_when_out_of_range_despite_style_font_size() {
        for source in [
            "[view]\nfont_size = 5\n[style]\nfont_size = 17\n",
            "[view]\nfont_size = 73\n[style]\nfont_size = 17\n",
        ] {
            assert!(Settings::parse(source).is_err(), "{source}");
        }
        assert_eq!(font_size_of("[view]\nfont_size = 6\n"), 6);
        assert_eq!(font_size_of("[view]\nfont_size = 72\n"), 72);
    }

    fn range_error(source: &str) -> String {
        Settings::parse(source).unwrap_err().to_string()
    }

    #[test]
    fn should_accept_each_range_boundary_when_values_sit_on_the_edge() {
        for source in [
            "[view]\nfont_size = 6",
            "[view]\nfont_size = 72",
            "[view]\nline_height = 1.0",
            "[view]\nline_height = 3.0",
            "[view]\ncontent_width = 100",
            "[view]\ncontent_width = 4000",
            "[view]\nrail_width = 100",
            "[view]\nrail_width = 4000",
            "[view]\nscroll_fraction = 0.05",
            "[view]\nscroll_fraction = 1.0",
            "[editor]\nidle_seconds = 0",
            "[editor]\nidle_seconds = 86400",
            "[math]\ntimeout_seconds = 0.1",
            "[math]\ntimeout_seconds = 3600",
        ] {
            assert!(Settings::parse(source).is_ok(), "{source}");
        }
    }

    #[test]
    fn should_remember_zoom_when_unset() {
        assert_eq!(Settings::default().view.zoom, ZoomSetting::Remember);
        assert_eq!(
            Settings::parse("").unwrap().view.zoom,
            ZoomSetting::Remember
        );
    }

    #[test]
    fn should_remember_zoom_when_set_to_remember() {
        let settings = Settings::parse("[view]\nzoom = 'remember'").unwrap();
        assert_eq!(settings.view.zoom, ZoomSetting::Remember);
    }

    #[test]
    fn should_fix_zoom_when_set_to_a_number() {
        let settings = Settings::parse("[view]\nzoom = 1.25").unwrap();
        assert_eq!(settings.view.zoom, ZoomSetting::Fixed(1.25));
    }

    #[test]
    fn should_parse_open_command_when_set_and_default_to_none_when_absent() {
        let settings =
            Settings::parse("[view]\nopen_command = \"wezterm start -- nvim +{line} {path}\"")
                .unwrap();
        assert_eq!(
            settings.view.open_command.as_deref(),
            Some("wezterm start -- nvim +{line} {path}")
        );
        assert_eq!(Settings::parse("").unwrap().view.open_command, None);
    }

    #[test]
    fn should_accept_an_integer_zoom_as_a_float() {
        let settings = Settings::parse("[view]\nzoom = 1").unwrap();
        assert_eq!(settings.view.zoom, ZoomSetting::Fixed(1.0));
    }

    #[test]
    fn should_reject_zoom_when_out_of_range() {
        for source in [
            "[view]\nzoom = 0.49",
            "[view]\nzoom = 3.01",
            "[view]\nzoom = 0",
            "[view]\nzoom = -1",
            "[view]\nzoom = nan",
        ] {
            let error = Settings::parse(source).unwrap_err().to_string();
            assert!(error.contains("view.zoom"), "{source}: {error}");
        }
        assert!(Settings::parse("[view]\nzoom = 0.5").is_ok());
        assert!(Settings::parse("[view]\nzoom = 3.0").is_ok());
    }

    #[test]
    fn should_reject_zoom_when_the_string_is_not_remember() {
        for source in [
            "[view]\nzoom = 'auto'",
            "[view]\nzoom = ''",
            "[view]\nzoom = true",
        ] {
            assert!(Settings::parse(source).is_err(), "{source}");
        }
        let error = Settings::parse("[view]\nzoom = 'auto'")
            .unwrap_err()
            .to_string();
        assert!(error.contains("view.zoom"), "{error}");
    }

    #[test]
    fn should_name_key_and_range_when_a_value_is_out_of_range() {
        for (source, key, range) in [
            ("[view]\nfont_size = 5", "view.font_size", "6 and 72"),
            ("[view]\nfont_size = 73", "view.font_size", "6 and 72"),
            ("[view]\nfont_size = 0", "view.font_size", "6 and 72"),
            ("[view]\nline_height = 0.9", "view.line_height", "1 and 3"),
            ("[view]\nline_height = 3.1", "view.line_height", "1 and 3"),
            (
                "[view]\ncontent_width = 99",
                "view.content_width",
                "100 and 4000",
            ),
            (
                "[view]\ncontent_width = 4001",
                "view.content_width",
                "100 and 4000",
            ),
            ("[view]\nrail_width = 0", "view.rail_width", "100 and 4000"),
            (
                "[view]\nrail_width = 4001",
                "view.rail_width",
                "100 and 4000",
            ),
            (
                "[view]\nscroll_fraction = 0.0",
                "view.scroll_fraction",
                "0.05 and 1",
            ),
            (
                "[view]\nscroll_fraction = 1.5",
                "view.scroll_fraction",
                "0.05 and 1",
            ),
            (
                "[editor]\nidle_seconds = 86401",
                "editor.idle_seconds",
                "0 and 86400",
            ),
            (
                "[math]\ntimeout_seconds = 0",
                "math.timeout_seconds",
                "0.1 and 3600",
            ),
            (
                "[math]\ntimeout_seconds = -5",
                "math.timeout_seconds",
                "0.1 and 3600",
            ),
        ] {
            let error = range_error(source);
            assert!(error.contains(key), "{source}: {error}");
            assert!(error.contains(range), "{source}: {error}");
        }
    }

    #[test]
    fn should_reject_non_finite_numbers_when_a_range_is_checked() {
        for source in [
            "[view]\nline_height = nan",
            "[view]\nline_height = inf",
            "[view]\nscroll_fraction = nan",
            "[math]\ntimeout_seconds = nan",
            "[math]\ntimeout_seconds = inf",
        ] {
            assert!(Settings::parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn should_read_the_math_timeout_when_it_is_set() {
        let settings = Settings::parse("[math]\ntimeout_seconds = 12.5").unwrap();
        assert_eq!(settings.math.timeout_seconds, 12.5);
    }

    #[test]
    fn should_parse_the_style_keys_when_all_are_set() {
        let settings = Settings::parse(
            "[style]\nline_height = 1.8\ncontent_width = 700\nbg = '#000000'\nteal = '#00ff00'\nfocus_alpha = 0.2\nselection_alpha = 0.4\n",
        )
        .unwrap();
        assert_eq!(settings.style.line_height, Some(1.8));
        assert_eq!(settings.style.content_width, Some(700));
        assert_eq!(settings.style.bg.as_deref(), Some("#000000"));
        assert_eq!(settings.style.focus_alpha, Some(0.2));
        assert_eq!(Settings::parse("").unwrap().style.teal, None);
    }

    #[test]
    fn should_name_the_key_when_a_style_value_is_invalid() {
        for (source, key) in [
            ("[style]\nbg = 'red'\n", "style.bg"),
            ("[style]\nink = '#12345'\n", "style.ink"),
            ("[style]\nline_height = 0.5\n", "style.line_height"),
            ("[style]\ncontent_width = 10\n", "style.content_width"),
            ("[style]\nfocus_alpha = 1.5\n", "style.focus_alpha"),
            ("[style]\nselection_alpha = -0.1\n", "style.selection_alpha"),
        ] {
            assert!(range_error(source).contains(key), "{source}");
        }
    }
}
