//! Shared widgets (file picker, confirm, badges). Owned by Task 27.
//!
//! Quick reference for screen authors:
//!
//! * [`FilePicker`]: keep it in your screen `State` as `Option<FilePicker>`, call
//!   `show` every frame while it is `Some`, and set it back to `None` on a result.
//! * [`confirm`]: call every frame while the question is pending; it answers once.
//! * [`status_badge`]: a one-line coloured label.
//! * [`esc_pressed`]: use it for every modal you build yourself (F30).
//!
//! All modals use `egui::Modal`, so only the topmost one reacts to Escape. Everything
//! that is not egui drawing is a small pure function with unit tests at the bottom.

use eframe::egui::{self, Color32};
use rustabars::files::{self, Entry};
use rustabars::model::ExecStatus;
use std::path::{Component, Path, PathBuf};

// ------------------------------------------------------------------ Escape (F30)

/// True when Escape was pressed this frame. Consumes the key, so when two widgets ask
/// in the same frame only the first one closes. Prefer the `Modal` based helpers in
/// this file; use this for hand-built windows.
pub fn esc_pressed(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

/// Escape handling for a modal: only the topmost modal, and only when no popup
/// (combo box, menu) is open, so Escape first closes the popup. Backdrop clicks do
/// not close it (avoids losing typed input by accident). Use it for hand-built modals.
pub fn modal_closed<T>(ctx: &egui::Context, r: &egui::ModalResponse<T>) -> bool {
    r.is_top_modal && !r.any_popup_open && esc_pressed(ctx)
}

// ------------------------------------------------------------------ confirm

/// Yes/No modal. Call each frame while the question is pending; returns `Some(true)`
/// for Yes, `Some(false)` for No or Escape, `None` while undecided. `id` must be
/// unique per question on screen.
pub fn confirm(ctx: &egui::Context, id: &str, text: &str) -> Option<bool> {
    let mut answer = None;
    let r = egui::Modal::new(egui::Id::unique(("confirm", id))).show(ctx, |ui| {
        ui.set_max_width(380.0);
        ui.label(text);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button("Yes").clicked() {
                answer = Some(true);
            }
            if ui.button("No").clicked() {
                answer = Some(false);
            }
        });
    });
    if answer.is_none() && modal_closed(ctx, &r) {
        answer = Some(false);
    }
    answer
}

// ------------------------------------------------------------------ badges

/// Colours of one badge, in the React app's palette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BadgeColors {
    pub fill: Color32,
    pub border: Color32,
    pub text: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Execution status colours: the `statusColors` table of `FlowViewer.jsx`.
pub fn status_colors(s: ExecStatus) -> BadgeColors {
    let (fill, border, text) = match s {
        ExecStatus::Pending => (rgb(0x37, 0x41, 0x51), rgb(0x4B, 0x55, 0x63), rgb(0x9C, 0xA3, 0xAF)),
        ExecStatus::Running => (rgb(0x1E, 0x3A, 0x8A), rgb(0x3B, 0x82, 0xF6), rgb(0x93, 0xC5, 0xFD)),
        ExecStatus::Completed => (rgb(0x06, 0x4E, 0x3B), rgb(0x10, 0xB9, 0x81), rgb(0x6E, 0xE7, 0xB7)),
        ExecStatus::Failed | ExecStatus::Timeout => (rgb(0x7F, 0x1D, 0x1D), rgb(0xEF, 0x44, 0x44), rgb(0xFC, 0xA5, 0xA5)),
        ExecStatus::Cancelled => (rgb(0x78, 0x35, 0x0F), rgb(0xF5, 0x9E, 0x0B), rgb(0xFD, 0xE6, 0x8A)),
    };
    BadgeColors { fill, border, text }
}

/// "completed" -> "Completed"; "two_words" -> "Two words".
fn label_text(s: &str) -> String {
    let spaced = s.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn badge(ui: &mut egui::Ui, text: &str, c: BadgeColors) -> egui::Response {
    egui::Frame::new()
        .fill(c.fill)
        .stroke(egui::Stroke::new(1.0, c.border))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(egui::RichText::new(text).small().color(c.text)))
        .response
}

/// Coloured label for an execution status ("Running", "Completed", ...).
pub fn status_badge(ui: &mut egui::Ui, s: ExecStatus) {
    badge(ui, &label_text(s.as_str()), status_colors(s));
}

// ------------------------------------------------------------------ path helpers

/// Turns what the user typed into an absolute, lexically cleaned path: trims spaces,
/// expands a leading `~` with `home`, resolves relative input against `base`, drops
/// `.` and applies `..` (never above the root). Returns `None` for empty input.
/// Symlinks are not resolved here ([`files::browse`] canonicalizes).
pub fn normalize_path(input: &str, base: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let joined = match (input, home) {
        ("~", Some(h)) => h.to_path_buf(),
        (s, Some(h)) if s.starts_with("~/") => h.join(&s[2..]),
        (s, _) => base.join(s), // `join` keeps `s` as is when it is absolute
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // At the root, `pop` does nothing: ".." stays at "/".
                if out.parent().is_some() {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Some(out)
}

/// Parent directory, or the path itself at the root.
pub fn parent_dir(p: &Path) -> PathBuf {
    p.parent().map_or_else(|| p.to_path_buf(), Path::to_path_buf)
}

/// Extension filter: an empty filter accepts everything; otherwise the file's
/// extension must equal one of `exts` (given without the dot), case-insensitive.
pub fn matches_filter(name: &str, exts: &[String]) -> bool {
    if exts.is_empty() {
        return true;
    }
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// A plain file name for save mode: non-empty, no path separator or NUL, not `.`/`..`.
pub fn valid_file_name(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\0'])
}

/// True when a screen was away for at least a frame: `seen` is the egui frame it last drew in
/// (`ctx.cumulative_frame_nr()`), `frame` the current one. Coming back is a fresh mount, so the
/// screen resets its forms and modals. One frame of slack covers a repaint pass.
pub fn remounted(seen: Option<u64>, frame: u64) -> bool {
    seen.is_some_and(|f| frame > f + 1)
}

/// "2026-12-08 12:34:56.789" -> "2026-12-08 12:34" (UTC, as stored).
pub fn short_time(ts: &str) -> &str {
    ts.get(..16).unwrap_or(ts)
}

/// "1.5 KB" style size for the listing.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

// ------------------------------------------------------------------ FilePicker

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    Open,
    Save,
    Folder,
}

/// `YYYY-MM-DD` (UTC) of a Unix timestamp (days-to-civil algorithm).
pub fn civil_date(unix_secs: u64) -> String {
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Today's date, `YYYY-MM-DD` (UTC).
pub fn today_utc() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    civil_date(secs)
}

/// Outcome of a [`FilePicker`]: drop the picker on either variant.
#[derive(Debug, Clone, PartialEq)]
pub enum PickResult {
    Chosen(PathBuf),
    Cancelled,
}

/// In-app modal file browser over [`files::browse`] (no dotfiles, dirs first).
///
/// ```ignore
/// // open
/// st.picker = Some(FilePicker::open(home).with_filter(&["json"]));
/// // every frame
/// if let Some(p) = st.picker.as_mut() {
///     match p.show(ctx) {
///         Some(PickResult::Chosen(path)) => { st.picker = None; /* use path */ }
///         Some(PickResult::Cancelled) => st.picker = None,
///         None => {}
///     }
/// }
/// ```
pub struct FilePicker {
    mode: Mode,
    id: egui::Id,
    dir: PathBuf,
    entries: Vec<Entry>,
    /// Text of the path field (what the user edits).
    path_text: String,
    /// Save mode: the file name to write.
    name: String,
    /// Open mode: the highlighted file.
    selected: Option<PathBuf>,
    filter: Vec<String>,
    /// Last navigation or validation error, shown in red.
    error: Option<String>,
    /// Save mode: an existing file waiting for the user's "Overwrite?" answer.
    confirm_overwrite: Option<PathBuf>,
}

/// Save mode asks before returning a path that already exists.
fn needs_overwrite_confirm(mode: Mode, exists: bool) -> bool {
    mode == Mode::Save && exists
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

impl FilePicker {
    fn new(mode: Mode, start: PathBuf, name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut p = Self {
            mode,
            id: egui::Id::unique(("file_picker", n)),
            dir: PathBuf::new(),
            entries: Vec::new(),
            path_text: String::new(),
            name: name.to_string(),
            selected: None,
            filter: Vec::new(),
            error: None,
            confirm_overwrite: None,
        };
        // Fall back to the nearest existing ancestor, then to "/".
        let start = start.ancestors().find(|a| a.is_dir()).unwrap_or(Path::new("/")).to_path_buf();
        p.navigate(&start);
        p
    }

    /// Pick an existing file, starting in `start`.
    pub fn open(start: PathBuf) -> Self {
        Self::new(Mode::Open, start, "")
    }

    /// Pick a path to write: choose a directory and type a file name.
    pub fn save(start: PathBuf, default_name: &str) -> Self {
        Self::new(Mode::Save, start, default_name)
    }

    /// Pick a directory.
    #[allow(dead_code)] // no screen picks folders yet
    pub fn folder(start: PathBuf) -> Self {
        Self::new(Mode::Folder, start, "")
    }

    /// Only list files with one of these extensions (no dot, case-insensitive).
    /// Directories are always listed.
    pub fn with_filter(mut self, exts: &[&str]) -> Self {
        self.filter = exts.iter().map(|e| e.trim_start_matches('.').to_string()).collect();
        self
    }

    /// Lists `dir`; on failure keeps the old listing and records the error.
    fn navigate(&mut self, dir: &Path) {
        let resolved = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        match files::browse(&resolved) {
            Ok(entries) => {
                self.entries = entries;
                self.dir = resolved;
                self.path_text = self.dir.display().to_string();
                self.selected = None;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    /// Handles Enter in the path field: a directory navigates, a file selects it.
    fn go_to_text(&mut self) {
        let Some(p) = normalize_path(&self.path_text, &self.dir, home_dir().as_deref()) else {
            return;
        };
        if p.is_dir() {
            self.navigate(&p);
        } else if self.mode != Mode::Folder && p.exists() {
            let file = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            self.navigate(&parent_dir(&p));
            if self.mode == Mode::Save {
                self.name = file;
            } else {
                self.selected = Some(p);
            }
        } else if self.mode == Mode::Save && p.parent().is_some_and(Path::is_dir) {
            let file = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            self.navigate(&parent_dir(&p));
            self.name = file;
        } else {
            self.error = Some("Path not found".into());
        }
    }

    /// The path the Choose button would return now, if the state allows it.
    fn choice(&self) -> Option<PathBuf> {
        match self.mode {
            Mode::Open => self.selected.clone(),
            Mode::Folder => Some(self.dir.clone()),
            Mode::Save => valid_file_name(&self.name).then(|| self.dir.join(self.name.trim())),
        }
    }

    /// Shows the modal. Returns `Some` exactly once, when the user chooses or cancels
    /// (button, double-click on a file, or Escape).
    pub fn show(&mut self, ctx: &egui::Context) -> Option<PickResult> {
        let mut result = None;
        let mut goto: Option<PathBuf> = None;
        let title = match self.mode {
            Mode::Open => "Open file",
            Mode::Save => "Save file",
            Mode::Folder => "Choose folder",
        };
        let r = egui::Modal::new(self.id).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading(title);
            ui.horizontal(|ui| {
                if ui.button("Up").on_hover_text("Parent directory").clicked() {
                    goto = Some(parent_dir(&self.dir));
                }
                let resp = ui.add(egui::TextEdit::singleline(&mut self.path_text).desired_width(f32::INFINITY));
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.go_to_text();
                }
            });
            if let Some(e) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
                for e in &self.entries {
                    if !e.is_dir && !matches_filter(&e.name, &self.filter) {
                        continue;
                    }
                    if e.is_dir {
                        if ui.selectable_label(false, format!("{}/", e.name)).double_clicked() {
                            goto = Some(e.path.clone());
                        }
                    } else if self.mode != Mode::Folder {
                        let selected = self.selected.as_ref() == Some(&e.path);
                        let size = e.size.map(human_size).unwrap_or_default();
                        let resp = ui.selectable_label(selected, format!("{}    {size}", e.name));
                        if resp.clicked() {
                            self.selected = Some(e.path.clone());
                            self.name = e.name.clone();
                        }
                        if resp.double_clicked() && self.mode == Mode::Open {
                            result = Some(PickResult::Chosen(e.path.clone()));
                        }
                    }
                }
            });
            if self.mode == Mode::Save {
                ui.horizontal(|ui| {
                    ui.label("File name");
                    ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(f32::INFINITY));
                });
            }
            ui.separator();
            if let Some(target) = self.confirm_overwrite.clone() {
                let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ui.label(format!("Overwrite {name}?"));
                ui.horizontal(|ui| {
                    if ui.button("Yes").clicked() {
                        self.confirm_overwrite = None;
                        result = Some(PickResult::Chosen(target));
                    }
                    if ui.button("No").clicked() {
                        self.confirm_overwrite = None;
                    }
                });
                return;
            }
            ui.horizontal(|ui| {
                let label = if self.mode == Mode::Folder { "Select this folder" } else { "Choose" };
                let choice = self.choice();
                if ui.add_enabled(choice.is_some(), egui::Button::new(label)).clicked()
                    && let Some(path) = choice
                {
                    if needs_overwrite_confirm(self.mode, path.exists()) {
                        self.confirm_overwrite = Some(path);
                    } else {
                        result = Some(PickResult::Chosen(path));
                    }
                }
                if ui.button("Cancel").clicked() {
                    result = Some(PickResult::Cancelled);
                }
            });
        });
        if let Some(d) = goto {
            self.navigate(&d);
        }
        if result.is_none() && modal_closed(ctx, &r) {
            // Escape first backs out of the overwrite question, then cancels the picker.
            if self.confirm_overwrite.take().is_none() {
                result = Some(PickResult::Cancelled);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remount_needs_a_gap_of_frames() {
        assert!(!remounted(None, 10));
        assert!(!remounted(Some(10), 10) && !remounted(Some(10), 11));
        assert!(remounted(Some(10), 12));
    }

    #[test]
    fn short_time_trims_fraction() {
        assert_eq!(short_time("2026-12-08 12:34:56.789"), "2026-12-08 12:34");
        assert_eq!(short_time("bad"), "bad");
    }

    #[test]
    fn civil_date_known_days() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(951_782_400), "2000-02-29");
        assert_eq!(civil_date(1_704_067_199), "2023-12-31");
        assert_eq!(civil_date(1_704_067_200), "2024-01-01");
        assert_eq!(civil_date(1_796_688_000), "2026-12-08");
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn overwrite_confirm_only_for_existing_in_save_mode() {
        assert!(needs_overwrite_confirm(Mode::Save, true));
        assert!(!needs_overwrite_confirm(Mode::Save, false));
        assert!(!needs_overwrite_confirm(Mode::Open, true));
        assert!(!needs_overwrite_confirm(Mode::Folder, true));
    }

    #[test]
    fn normalize_absolute_and_relative() {
        let base = p("/home/u/work");
        assert_eq!(normalize_path("/etc/hosts", &base, None), Some(p("/etc/hosts")));
        assert_eq!(normalize_path("  sub/dir  ", &base, None), Some(p("/home/u/work/sub/dir")));
        assert_eq!(normalize_path("", &base, None), None);
        assert_eq!(normalize_path("   ", &base, None), None);
    }

    #[test]
    fn normalize_dots_and_root() {
        let base = p("/a/b");
        assert_eq!(normalize_path("../c/./d", &base, None), Some(p("/a/c/d")));
        assert_eq!(normalize_path("/a/b/../../..", &base, None), Some(p("/")));
        assert_eq!(normalize_path("/x//y/", &base, None), Some(p("/x/y")));
    }

    #[test]
    fn normalize_tilde() {
        let home = p("/home/u");
        let base = p("/tmp");
        assert_eq!(normalize_path("~", &base, Some(&home)), Some(p("/home/u")));
        assert_eq!(normalize_path("~/docs", &base, Some(&home)), Some(p("/home/u/docs")));
        // Without a home dir, "~" is an ordinary relative name.
        assert_eq!(normalize_path("~/docs", &base, None), Some(p("/tmp/~/docs")));
        // "~user" is not expanded.
        assert_eq!(normalize_path("~user", &base, Some(&home)), Some(p("/tmp/~user")));
    }

    #[test]
    fn parent_dir_stops_at_root() {
        assert_eq!(parent_dir(Path::new("/a/b")), p("/a"));
        assert_eq!(parent_dir(Path::new("/a")), p("/"));
        assert_eq!(parent_dir(Path::new("/")), p("/"));
    }

    #[test]
    fn filter_matching() {
        let none: Vec<String> = vec![];
        let json = vec!["json".to_string()];
        let two = vec!["md".to_string(), "txt".to_string()];
        assert!(matches_filter("anything", &none));
        assert!(matches_filter("a.json", &json));
        assert!(matches_filter("A.JSON", &json));
        assert!(!matches_filter("a.jsonl", &json));
        assert!(!matches_filter("json", &json));
        assert!(!matches_filter("a.tar.gz", &json));
        assert!(matches_filter("n.txt", &two) && matches_filter("n.MD", &two));
    }

    #[test]
    fn with_filter_strips_dots() {
        let f = FilePicker::open(p("/")).with_filter(&[".json", "txt"]);
        assert_eq!(f.filter, vec!["json".to_string(), "txt".to_string()]);
    }

    #[test]
    fn file_name_validation() {
        assert!(valid_file_name("report.pdf"));
        assert!(valid_file_name(" a b "));
        assert!(!valid_file_name(""));
        assert!(!valid_file_name("  "));
        assert!(!valid_file_name("."));
        assert!(!valid_file_name(".."));
        assert!(!valid_file_name("a/b"));
        assert!(!valid_file_name("a\0b"));
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(human_size(u64::MAX), "16777216.0 TB");
    }

    #[test]
    fn labels() {
        assert_eq!(label_text("completed"), "Completed");
        assert_eq!(label_text("two_words"), "Two words");
        assert_eq!(label_text(""), "");
    }

    #[test]
    fn every_enum_value_has_distinct_text_colour_where_expected() {
        for &s in ExecStatus::ALL {
            let c = status_colors(s);
            assert_ne!(c.fill, c.text);
        }
        // Failed and timeout share the red palette, as in the React app.
        assert_eq!(status_colors(ExecStatus::Failed), status_colors(ExecStatus::Timeout));
    }

    #[test]
    fn picker_lists_filters_and_navigates() {
        let dir = std::env::temp_dir().join(format!("rustabars-widgets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.json"), "{}").unwrap();
        std::fs::write(dir.join("b.txt"), "x").unwrap();

        let mut open = FilePicker::open(dir.clone());
        assert_eq!(open.dir, dir.canonicalize().unwrap());
        assert_eq!(open.entries.len(), 3);
        assert_eq!(open.choice(), None);
        open.selected = Some(dir.join("a.json"));
        assert_eq!(open.choice(), Some(dir.join("a.json")));

        // Missing start falls back to the nearest existing ancestor.
        let fb = FilePicker::open(dir.join("nope/deeper"));
        assert_eq!(fb.dir, dir.canonicalize().unwrap());

        // Typing a directory navigates; a bad path sets an error and keeps the listing.
        let mut nav = FilePicker::open(dir.clone());
        nav.path_text = "sub".into();
        nav.go_to_text();
        assert!(nav.dir.ends_with("sub"));
        nav.path_text = "/definitely/not/here".into();
        nav.go_to_text();
        assert!(nav.dir.ends_with("sub") && nav.error.is_some());

        // Save mode: needs a valid name; typing a file path splits dir and name.
        let mut save = FilePicker::save(dir.clone(), "out.json");
        assert_eq!(save.choice(), Some(save.dir.join("out.json")));
        save.name = "bad/name".into();
        assert_eq!(save.choice(), None);
        save.path_text = dir.join("new.json").display().to_string();
        save.go_to_text();
        assert_eq!(save.name, "new.json");
        assert_eq!(save.choice(), Some(dir.canonicalize().unwrap().join("new.json")));

        // Folder mode returns the current directory.
        let folder = FilePicker::folder(dir.clone());
        assert_eq!(folder.choice(), Some(dir.canonicalize().unwrap()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Runs one headless frame, optionally with Escape pressed.
    fn frame(ctx: &egui::Context, esc: bool, f: impl FnOnce(&egui::Context)) {
        let mut input = egui::RawInput::default();
        if esc {
            input.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
        let mut f = Some(f);
        let mut out = ctx.run_ui(input, |ui| {
            if let Some(f) = f.take() {
                f(ui.ctx());
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn escape_cancels_confirm() {
        let ctx = egui::Context::default();
        // Frame 1 registers the modal; without input nothing is answered.
        frame(&ctx, false, |c| assert_eq!(confirm(c, "q", "Sure?"), None));
        frame(&ctx, true, |c| assert_eq!(confirm(c, "q", "Sure?"), Some(false)));
    }

    #[test]
    fn escape_cancels_picker() {
        let ctx = egui::Context::default();
        let mut picker = FilePicker::save(p("/"), "x");
        frame(&ctx, false, |c| assert_eq!(picker.show(c), None));
        frame(&ctx, true, |c| assert_eq!(picker.show(c), Some(PickResult::Cancelled)));
    }
}
