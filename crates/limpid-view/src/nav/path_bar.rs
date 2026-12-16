//! The bar along the top that names the file the page shows, in the style of
//! the status bar below.

use super::{
    prompt,
    status::{self, Rule},
};
use crate::{paint::Canvas, text::Fonts, theme::Theme};
use std::path::Path;

/// What the bar says: the directory in the muted colour, then the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathLabel {
    /// Everything up to and including the last separator.
    pub dir: String,
    pub name: String,
    /// What an agent page is called, shown ahead of its path.
    pub about: Option<About>,
}

/// The title of an agent page and the project it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct About {
    pub title: String,
    pub project: Option<String>,
}

/// A character made visible: one that draws nothing or moves the text about
/// is spelled out instead of sent to the screen.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hostile = c.is_control()
            || matches!(
                c,
                '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{feff}'
            );
        if hostile {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

impl PathLabel {
    /// The file at `path`, absolute, with the home directory written `~`.
    /// A path that is not valid UTF-8 shows with replacement characters.
    pub fn of_file(path: &Path, home: Option<&Path>) -> Self {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let text = limpid_core::file_refs::absolute_label(&absolute, home);
        let split = text.rfind(std::path::is_separator).map_or(0, |at| at + 1);
        Self {
            dir: visible(&text[..split]),
            name: visible(&text[split..]),
            about: None,
        }
    }

    /// The same, for an agent page with this title and project.
    pub fn with_about(mut self, title: &str, project: Option<&str>) -> Self {
        self.about = Some(About {
            title: visible(title),
            project: project.map(visible),
        });
        self
    }

    /// A page imported over the bridge: the file it was made from is on
    /// another machine and its path is not known here, so the bar names the
    /// instance and page instead of the local copy.
    pub fn of_remote(instance: Option<&str>, page_id: Option<&str>) -> Self {
        match (instance, page_id) {
            (Some(instance), Some(page_id)) => Self {
                dir: visible(&format!("remote {instance} \u{b7} ")),
                name: visible(page_id),
                about: None,
            },
            (None, Some(page_id)) | (Some(page_id), None) => Self {
                dir: "remote \u{b7} ".to_owned(),
                name: visible(page_id),
                about: None,
            },
            (None, None) => Self {
                dir: String::new(),
                name: "remote page".to_owned(),
                about: None,
            },
        }
    }
}

/// Ems of room below which a path after a title is left out.
const LEAST_PATH: f32 = 6.0;

/// Paint the bar into the top `rows` pixel rows of `canvas`.
pub fn paint(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    theme: &Theme,
    scale: f32,
    rows: u32,
    label: &PathLabel,
) {
    let scale = status::sane_scale(scale);
    if rows == 0 || rows > canvas.height() {
        return;
    }
    let text_y = status::paint_surface(canvas, theme, scale, 0.0, rows as f32, Rule::Below);
    let pad = status::BAR_PAD * scale;
    let room = canvas.width() as f32 - 2.0 * pad;
    if room <= 0.0 {
        return;
    }
    let size = status::font_size(theme) * scale;
    let line = (size, size * 1.3);
    let mut x = pad;
    let mut room = room;
    // The path's cut end never hides the title: it has what the title and
    // project leave, and goes when that is too little to read.
    if let Some(about) = &label.about {
        let gap = 2.0 * pad;
        let mut draw = |text: &str, color| {
            let block = prompt::shape_start_in(fonts, theme, line, text, color, room);
            canvas.draw_text(fonts, &block, x, text_y, color);
            let used = prompt::extent(&block) + gap;
            x += used;
            room -= used;
        };
        draw(&about.title, theme.ink);
        if let Some(project) = &about.project {
            draw(project, theme.teal);
        }
        if room < LEAST_PATH * size {
            return;
        }
    }
    let name_color = match label.about {
        Some(_) => theme.muted,
        None => theme.ink,
    };
    let text = format!("{}{}", label.dir, label.name);
    let block = prompt::shape_end_split_in(
        fonts,
        theme,
        line,
        (&text, label.dir.len()),
        (theme.muted, name_color),
        room,
    );
    canvas.draw_text(fonts, &block, x, text_y, name_color);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path written the Unix way, as this platform writes it: on Windows
    /// `/` becomes `\` and an absolute path gets a drive, `C:`.
    fn native(path: &str) -> String {
        if !cfg!(windows) {
            return path.to_owned();
        }
        let drive = if path.starts_with('/') { "C:" } else { "" };
        format!("{drive}{}", path.replace('/', "\\"))
    }

    fn label(path: &str, home: Option<&str>) -> PathLabel {
        let home = home.map(native);
        PathLabel::of_file(Path::new(&native(path)), home.as_deref().map(Path::new))
    }

    #[test]
    fn should_write_the_home_directory_as_a_tilde_when_the_file_is_under_it() {
        let label = label("/home/me/notes/plan.md", Some("/home/me"));
        assert_eq!(
            (label.dir.as_str(), label.name.as_str()),
            (native("~/notes/").as_str(), "plan.md")
        );
    }

    #[test]
    fn should_show_the_whole_path_when_the_file_is_outside_home() {
        let label = label("/srv/notes/plan.md", Some("/home/me"));
        assert_eq!(label.dir, native("/srv/notes/"));
        assert_eq!(label.name, "plan.md");
        let near = self::label("/home/mean/plan.md", Some("/home/me"));
        assert_eq!(
            near.dir,
            native("/home/mean/"),
            "a sibling of home is not under it"
        );
    }

    #[test]
    fn should_show_no_home_prefix_when_no_home_is_known() {
        assert_eq!(label("/home/me/a.md", None).dir, native("/home/me/"));
    }

    #[test]
    fn should_have_an_empty_directory_part_when_the_file_is_at_the_root() {
        let label = label("/a.md", None);
        assert_eq!(
            (label.dir.as_str(), label.name.as_str()),
            (native("/").as_str(), "a.md")
        );
    }

    #[test]
    fn should_make_a_relative_path_absolute_when_labelling() {
        let label = label("sub/a.md", None);
        assert!(Path::new(&label.dir).is_absolute(), "{}", label.dir);
        let tail = "/sub/".replace('/', std::path::MAIN_SEPARATOR_STR);
        assert!(label.dir.ends_with(&tail), "{}", label.dir);
        assert_eq!(label.name, "a.md");
    }

    #[cfg(windows)]
    #[test]
    fn should_split_at_either_separator_when_the_path_is_a_share_or_mixed() {
        let share = PathLabel::of_file(Path::new(r"\\server\share\dir\plan.md"), None);
        assert_eq!(
            (share.dir.as_str(), share.name.as_str()),
            (r"\\server\share\dir\", "plan.md")
        );
        let mixed = PathLabel::of_file(Path::new(r"C:\notes/Zoë plan.md"), None);
        assert_eq!(
            (mixed.dir.as_str(), mixed.name.as_str()),
            (r"C:\notes/", "Zoë plan.md")
        );
    }

    #[test]
    fn should_spell_out_control_characters_when_a_path_holds_them() {
        let label = label("/tmp/a\nb\x1b[31m/c\u{202e}d\u{7}.md", None);
        for text in [&label.dir, &label.name] {
            assert!(
                !text.chars().any(|c| c.is_control() || c == '\u{202e}'),
                "{text:?}"
            );
        }
        assert!(label.dir.contains("\\u{a}"));
        assert!(label.name.contains("\\u{202e}"));
    }

    #[cfg(unix)]
    #[test]
    fn should_show_a_path_that_is_not_utf8_with_replacement_characters() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};
        let path = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff\xfe/na\xc3me.md"));
        let label = PathLabel::of_file(&path, None);
        assert_eq!(label.dir, "/tmp/\u{fffd}\u{fffd}/");
        assert!(label.name.starts_with("na") && label.name.ends_with("me.md"));
    }

    #[test]
    fn should_name_the_instance_and_page_when_the_page_is_remote() {
        let label = PathLabel::of_remote(Some("box"), Some("p1"));
        assert_eq!(
            (label.dir.as_str(), label.name.as_str()),
            ("remote box \u{b7} ", "p1")
        );
        assert_eq!(PathLabel::of_remote(None, None).name, "remote page");
        assert_eq!(PathLabel::of_remote(None, Some("p1")).name, "p1");
        let hostile = PathLabel::of_remote(Some("a\nb"), Some("\u{7}"));
        assert!(!hostile.dir.contains('\n') && !hostile.name.contains('\u{7}'));
    }

    fn painted(label: &PathLabel, width: u32, scale: f32, theme: &Theme) -> Vec<u32> {
        let rows = status::rows(theme, scale);
        let mut pixels = vec![0; (width * (rows + 3)) as usize];
        let mut canvas = Canvas::new(&mut pixels, width, rows + 3);
        paint(&mut canvas, &mut Fonts::new(), theme, scale, rows, label);
        pixels
    }

    fn first_and_last(pixels: &[u32], color: u32, width: u32) -> Option<(u32, u32)> {
        let columns = pixels
            .iter()
            .enumerate()
            .filter(|(_, pixel)| **pixel == color)
            .map(|(at, _)| at as u32 % width);
        Some((columns.clone().min()?, columns.max()?))
    }

    #[test]
    fn should_paint_the_directory_muted_then_the_name_strong_in_both_themes() {
        for theme in [Theme::dark(), Theme::light()] {
            let label = label("/srv/notes/plan.md", None);
            let pixels = painted(&label, 600, 1.0, &theme);
            let (muted_first, muted_last) =
                first_and_last(&pixels, theme.muted.to_pixel(), 600).expect("muted text");
            let (ink_first, ink_last) =
                first_and_last(&pixels, theme.ink.to_pixel(), 600).expect("strong text");
            assert!(muted_first < ink_first, "directory before the name");
            assert!(
                muted_last < ink_first + 4,
                "the muted part ends where the name starts"
            );
            assert!(ink_last > muted_last);
            assert!(muted_first >= 12, "the bar's own padding");
        }
    }

    fn agent_label() -> PathLabel {
        label("/home/me/.cache/limpid/0c9f.md", Some("/home/me"))
            .with_about("Max zoom\nsetting", Some("limpid"))
    }

    #[test]
    fn should_paint_title_then_project_then_path_when_the_page_is_an_agents() {
        for theme in [Theme::dark(), Theme::light()] {
            let label = agent_label();
            assert_eq!(label.about.as_ref().unwrap().title, "Max zoom\\u{a}setting");
            let pixels = painted(&label, 900, 1.0, &theme);
            let of = |color: crate::theme::Color| {
                first_and_last(&pixels, color.to_pixel(), 900).expect("text")
            };
            let (title, project, path) = (of(theme.ink), of(theme.teal), of(theme.muted));
            assert!(title.1 < project.0, "{title:?} {project:?}");
            assert!(project.1 < path.0, "{project:?} {path:?}");
            assert!(first_and_last(&pixels, theme.faint.to_pixel(), 900).is_none());
        }
    }

    #[test]
    fn should_give_up_the_path_then_the_project_before_the_title_when_narrow() {
        let theme = Theme::dark();
        let shows = |width: u32, color: crate::theme::Color| {
            let pixels = painted(&agent_label(), width, 1.0, &theme);
            let found = first_and_last(&pixels, color.to_pixel(), width);
            assert!(found.is_none_or(|(_, last)| last < width - 11), "{width}");
            found.is_some()
        };
        assert!(shows(420, theme.muted), "a cut path");
        assert!(shows(420, theme.faint), "its ellipsis");
        assert!(shows(300, theme.teal));
        assert!(!shows(300, theme.muted));
        assert!(shows(120, theme.ink));
        assert!(!shows(120, theme.teal));
        for width in 0..300 {
            painted(&agent_label(), width, 1.0, &theme);
        }
    }

    #[test]
    fn should_cut_from_the_left_with_an_ellipsis_when_the_path_is_too_long() {
        let theme = Theme::dark();
        let long = label(
            "/srv/a/very/deep/tree/of/directories/that/goes/on/plan.md",
            None,
        );
        let short = label("/plan.md", None);
        let narrow = painted(&long, 220, 1.0, &theme);
        let name_only = painted(&short, 220, 1.0, &theme);
        // The name keeps its place at the right end of the text, strong.
        let (_, narrow_last) = first_and_last(&narrow, theme.ink.to_pixel(), 220).unwrap();
        assert!(narrow_last <= 220 - 12);
        let faint = first_and_last(&narrow, theme.faint.to_pixel(), 220);
        assert!(faint.is_some(), "an ellipsis in the faint colour");
        assert!(
            first_and_last(&name_only, theme.faint.to_pixel(), 220).is_none(),
            "no ellipsis when it fits"
        );
    }

    #[test]
    fn should_stay_inside_its_rows_and_width_when_the_path_is_hostile_or_the_bar_tiny() {
        let theme = Theme::dark();
        let hostile = label(
            &format!("/{}/{}.md", "d\u{301}".repeat(400), "n".repeat(300)),
            None,
        );
        for scale in [1.0, 2.0, 3.0] {
            for width in [0, 1, 11, 24, 25, 60, 300] {
                let rows = status::rows(&theme, scale);
                let mut pixels = vec![7u32; (width.max(1) * (rows + 3)) as usize];
                let mut canvas = Canvas::new(&mut pixels, width, rows + 3);
                paint(
                    &mut canvas,
                    &mut Fonts::new(),
                    &theme,
                    scale,
                    rows,
                    &hostile,
                );
                let guard = (width * rows) as usize;
                assert!(
                    pixels[guard..(width * (rows + 3)) as usize]
                        .iter()
                        .all(|p| *p == 7),
                    "nothing below the bar at width {width}"
                );
            }
        }
        // Rows beyond the canvas, and none, paint nothing and do not panic.
        let mut pixels = vec![0u32; 100];
        let mut canvas = Canvas::new(&mut pixels, 10, 10);
        paint(&mut canvas, &mut Fonts::new(), &theme, 1.0, 11, &hostile);
        paint(&mut canvas, &mut Fonts::new(), &theme, 1.0, 0, &hostile);
        assert!(pixels.iter().all(|p| *p == 0));
    }
}
