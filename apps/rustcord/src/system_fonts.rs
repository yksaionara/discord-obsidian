//! Finds a font installed on this PC by its family name, for the font a
//! theme or QuickCSS names (`font-family`, `--font-primary`, `--font-code`).
//!
//! Font files are read for their name tables only (each is mapped, read and
//! unmapped), and only when a theme asks for a font.

use std::path::{Path, PathBuf};

/// One face of a font family: a file, and the face's index in it (`.ttc`
/// collections hold several).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Face {
    pub path: PathBuf,
    pub index: u32,
    pub weight: u16,
    /// A variable font's lightest and heaviest weight: it draws any between.
    pub weights: Option<(u16, u16)>,
    pub italic: bool,
}

impl Face {
    /// The weight this face draws when `want` is asked for.
    pub fn drawn_weight(&self, want: u16) -> u16 {
        self.weights.map_or(self.weight, |(min, max)| want.clamp(min, max))
    }
}

/// The installed faces of one family.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Family {
    /// The name as the theme wrote it.
    pub name: String,
    pub faces: Vec<Face>,
}

impl Family {
    /// The face a browser picks for this weight and style (CSS Fonts' font
    /// matching): the style first, then the nearest weight in the direction
    /// CSS prefers. The family has at least one face.
    pub fn nearest(&self, weight: u16, italic: bool) -> &Face {
        let same_style = self.faces.iter().any(|f| f.italic == italic);
        self.faces.iter().filter(|f| !same_style || f.italic == italic).min_by_key(|f| weight_rank(weight, f.drawn_weight(weight))).expect("a family has a face")
    }
}

/// How far a face's weight is from the one asked for, CSS's way: 400–500
/// look up to 500, then down, then above 500; lighter ones look down first;
/// heavier ones look up first.
fn weight_rank(want: u16, have: u16) -> (u8, u16) {
    if (400..=500).contains(&want) {
        if (want..=500).contains(&have) {
            (0, have - want)
        } else if have < want {
            (1, want - have)
        } else {
            (2, have - 500)
        }
    } else if want < 400 {
        if have <= want { (0, want - have) } else { (1, have - want) }
    } else if have >= want {
        (0, have - want)
    } else {
        (1, want - have)
    }
}

/// Which of RustCord's own fonts a generic family or Discord's own font
/// stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// Message and UI text: gg sans, a sans-serif.
    Text,
    /// Code: gg mono, a monospace.
    Code,
}

/// The generic family that means the desktop's own font.
pub const DESKTOP: &str = "system-ui";

/// Linux: `system-ui` is the font picked in the desktop's settings
/// (elsewhere, RustCord's own).
fn is_desktop(name: &str, role: Use) -> bool {
    cfg!(target_os = "linux") && role == Use::Text && name.eq_ignore_ascii_case(DESKTOP)
}

/// Names that mean RustCord's own font.
fn is_default(name: &str, role: Use) -> bool {
    let own = ["gg sans", "gg sans normal", "rrsans", "whitney"];
    let generic: &[&str] = match role {
        Use::Text => &["sans-serif", "system-ui", "ui-sans-serif", "-apple-system", "blinkmacsystemfont", "inherit", "initial", "unset", "revert"],
        Use::Code => &["monospace", "ui-monospace", "gg mono", "gg sans mono", "rrsans mono", "inherit", "initial", "unset", "revert"],
    };
    own.iter().chain(generic).any(|n| n.eq_ignore_ascii_case(name))
}

/// What the other generic families are, as Chrome picks them on each system.
fn generic(name: &str) -> Option<&'static [&'static str]> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "serif" | "ui-serif" => &["Times New Roman", "Times", "Noto Serif", "DejaVu Serif", "Liberation Serif"],
        "monospace" | "ui-monospace" => &["Consolas", "Menlo", "Noto Sans Mono", "DejaVu Sans Mono", "Liberation Mono"],
        "cursive" => &["Comic Sans MS", "Apple Chancery", "URW Chancery L"],
        "fantasy" => &["Impact", "Papyrus"],
        "sans-serif" | "system-ui" | "ui-sans-serif" => &["Segoe UI", "Helvetica", "Noto Sans", "DejaVu Sans", "Liberation Sans"],
        _ => return None,
    })
}

/// The answer to a theme's font list: the first family on this PC, or
/// RustCord's own font (`None`) when the list reaches a name that means it
/// or names nothing installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Family(Family),
    /// The list asks for RustCord's own font.
    Default,
    /// None of the names is installed.
    Missing,
}

/// Looks fonts up among the PC's; the font folders are read once, at the
/// first name that needs them.
pub struct Lookup {
    dirs: Vec<PathBuf>,
    installed: Option<Vec<Installed>>,
    /// Asks the desktop for its font: the names to try, best first.
    desktop: fn() -> Vec<String>,
}

impl Lookup {
    pub fn new() -> Self {
        Self::in_dirs(font_dirs())
    }

    fn in_dirs(dirs: Vec<PathBuf>) -> Self {
        Self { dirs, installed: None, desktop: desktop_font }
    }

    /// The theme's font list, in its order, as a browser reads it.
    pub fn find(&mut self, names: &[String], role: Use) -> Found {
        if names.is_empty() {
            return Found::Default;
        }
        for name in names {
            let desktop = if is_desktop(name, role) { (self.desktop)() } else { Vec::new() };
            if let Some(family) = desktop.iter().find_map(|n| pick(&fontconfig_faces(n), n)) {
                return Found::Family(family);
            }
            if desktop.is_empty() && is_default(name, role) {
                return Found::Default;
            }
            let installed = self.installed.get_or_insert_with(|| scan(&self.dirs));
            let candidates: Vec<&str> = match generic(name) {
                Some(list) => list.to_vec(),
                None => vec![name.as_str()],
            };
            let candidates = if desktop.is_empty() { candidates } else { desktop.iter().map(String::as_str).collect() };
            for candidate in candidates {
                if let Some(family) = pick(installed, candidate) {
                    return Found::Family(family);
                }
            }
        }
        Found::Missing
    }
}

/// The family called `name` among `installed`. Its normal width goes first:
/// condensed faces can share the name ("DejaVu Serif").
fn pick(installed: &[Installed], name: &str) -> Option<Family> {
    let mut faces: Vec<&Installed> = installed.iter().filter(|f| f.families.iter().any(|n| n.eq_ignore_ascii_case(name))).collect();
    faces.sort_by_key(|f| f.width.abs_diff(ttf_parser::Width::Normal.to_number()));
    (!faces.is_empty()).then(|| Family { name: name.to_string(), faces: faces.into_iter().map(|f| f.face.clone()).collect() })
}

/// A face and the family names it goes by.
struct Installed {
    face: Face,
    /// 5 is normal, less is condensed.
    width: u16,
    families: Vec<String>,
    /// It has the Latin letters, which fonts of symbols lack.
    letters: bool,
}

/// The font picked in the desktop's settings, as family names to try in
/// order: KDE's General font, or the interface font GNOME, Cinnamon, Xfce and
/// the others give through the desktop portal; then the installed font
/// fontconfig stands in for it, which is what the desktop's own programs
/// draw. Asks other programs, so not for the UI thread.
#[cfg(target_os = "linux")]
fn desktop_font() -> Vec<String> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let mut names = if desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE")) {
        kde_config_files().iter().filter_map(|f| std::fs::read_to_string(f).ok()).find_map(|s| kde_font(&s)).map_or_else(|| vec!["Noto Sans".into()], |f| vec![f])
    } else {
        portal_font().map(|f| pango_families(&f)).unwrap_or_default()
    };
    let asked = names.first().cloned().unwrap_or_else(|| DESKTOP.into());
    let matched = std::process::Command::new("fc-match").args(["--format", "%{family[0]}", "--"]).arg(fontconfig_name(&asked)).output();
    match matched {
        Ok(out) if out.status.success() => {
            let family = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !family.is_empty() && !names.contains(&family) {
                names.push(family);
            }
        }
        Ok(out) => log::warn!("fonts: fc-match failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
        Err(e) => log::info!("fonts: fc-match: {e}"),
    }
    log::info!("fonts: the desktop's font: {}", names.join(", "));
    names
}

#[cfg(not(target_os = "linux"))]
fn desktop_font() -> Vec<String> {
    Vec::new()
}

/// The faces of one family from fontconfig's index, which spares reading
/// every font file on the PC at each start. Empty without fontconfig.
#[cfg(target_os = "linux")]
fn fontconfig_faces(name: &str) -> Vec<Installed> {
    let listed = std::process::Command::new("fc-list").args(["--format", "%{file}\n"]).arg(format!(":family={}", fontconfig_name(name))).output();
    let Ok(listed) = listed else { return Vec::new() };
    let files: std::collections::BTreeSet<&str> = std::str::from_utf8(&listed.stdout).unwrap_or_default().lines().collect();
    let mut faces = Vec::new();
    files.into_iter().map(Path::new).filter(|f| is_font_file(f)).for_each(|f| read_faces(f, &mut faces));
    faces
}

#[cfg(not(target_os = "linux"))]
fn fontconfig_faces(_: &str) -> Vec<Installed> {
    Vec::new()
}

/// A family name in a fontconfig pattern, where some characters mean more.
#[cfg(any(target_os = "linux", test))]
fn fontconfig_name(name: &str) -> String {
    name.chars().flat_map(|c| matches!(c, '\\' | '-' | ':' | ',' | '=').then_some('\\').into_iter().chain([c])).collect()
}

/// KDE's settings files, the user's own first, then the distribution's.
#[cfg(target_os = "linux")]
fn kde_config_files() -> Vec<PathBuf> {
    let user = directories::BaseDirs::new().map(|b| b.config_dir().to_path_buf());
    let system = std::env::var("XDG_CONFIG_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/etc/xdg".into());
    user.into_iter().chain(system.split(':').map(PathBuf::from)).map(|d| d.join("kdeglobals")).collect()
}

/// The General font in a `kdeglobals`: `font=` under `[General]`, a family
/// name followed by Qt's size, weight and the rest.
#[cfg(any(target_os = "linux", test))]
fn kde_font(config: &str) -> Option<String> {
    let mut general = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            general = line == "[General]";
        } else if let Some(("font", value)) = line.split_once('=').filter(|_| general).map(|(k, v)| (k.trim(), v)) {
            let family = value.split(',').next().unwrap_or_default().trim().trim_matches('"');
            return (!family.is_empty()).then(|| family.to_string());
        }
    }
    None
}

/// GNOME's interface font ("Ubuntu Sans 11") from the desktop portal.
#[cfg(target_os = "linux")]
fn portal_font() -> Option<String> {
    const INTERFACE: &str = "org.gnome.desktop.interface";
    type Settings = std::collections::HashMap<String, std::collections::HashMap<String, zbus::zvariant::OwnedValue>>;
    let read = || -> zbus::Result<Settings> {
        let bus = zbus::blocking::connection::Builder::session()?.method_timeout(std::time::Duration::from_secs(3)).build()?;
        let portal = zbus::blocking::Proxy::new(&bus, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Settings")?;
        portal.call("ReadAll", &(&[INTERFACE][..],))
    };
    match read() {
        Ok(mut settings) => String::try_from(settings.get_mut(INTERFACE)?.remove("font-name")?).ok(),
        Err(e) => {
            log::info!("fonts: the desktop portal gave no font: {e}");
            None
        }
    }
}

/// The families a Pango font description ("Noto Sans Medium 11") may mean:
/// all of it without the size, then without its last words, as those may be
/// the style.
#[cfg(any(target_os = "linux", test))]
fn pango_families(description: &str) -> Vec<String> {
    let mut words: Vec<&str> = description.split_whitespace().collect();
    if words.len() > 1 && words.last().is_some_and(|w| w.trim_end_matches("px").parse::<f32>().is_ok()) {
        words.pop();
    }
    (1..=words.len()).rev().map(|n| words[..n].join(" ").trim_end_matches(',').to_string()).filter(|n| !n.is_empty()).collect()
}

/// The names of the installed fonts text can be written in, for the settings; None while
/// they are looked for, which reads every font file, so on a thread of its own.
pub fn names(ctx: &eframe::egui::Context) -> Option<&'static [String]> {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    static ASKED: std::sync::Once = std::sync::Once::new();
    ASKED.call_once(|| {
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new().name("rustcord-font-names".into()).spawn(move || {
            let _ = NAMES.set(listed(&scan(&font_dirs())));
            ctx.request_repaint();
        });
    });
    NAMES.get().map(Vec::as_slice)
}

/// One name for each family that has letters (a font of symbols would make the way back
/// unreadable), in the alphabet's order. A family's own name comes first in its files.
fn listed(installed: &[Installed]) -> Vec<String> {
    let mut names: Vec<String> = installed.iter().filter(|i| i.letters).filter_map(|i| i.families.first().cloned()).collect();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    names
}

/// Where fonts are installed: for everyone, for this user, and RustCord's
/// own `fonts` folder.
fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    dirs.extend(crate::paths::config_dir().map(|d| d.join("fonts")));
    let home = directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf());
    if cfg!(windows) {
        dirs.push(std::env::var_os("SystemRoot").map_or_else(|| "C:\\Windows".into(), PathBuf::from).join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Microsoft\\Windows\\Fonts"));
        }
    } else if cfg!(target_os = "macos") {
        dirs.extend(["/System/Library/Fonts", "/Library/Fonts"].map(PathBuf::from));
        dirs.extend(home.map(|h| h.join("Library/Fonts")));
    } else {
        dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        if let Some(h) = home {
            dirs.extend([h.join(".local/share/fonts"), h.join(".fonts")]);
        }
    }
    dirs
}

/// Every face in the font files under these folders (and their subfolders,
/// a few levels down).
fn scan(dirs: &[PathBuf]) -> Vec<Installed> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, u8)> = dirs.iter().map(|d| (d.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if depth < 4 {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if is_font_file(&path) {
                read_faces(&path, &mut out);
            }
        }
    }
    out
}

/// A kind of font file egui can draw.
fn is_font_file(path: &Path) -> bool {
    let ext = path.extension().and_then(|x| x.to_str()).map(str::to_ascii_lowercase);
    matches!(ext.as_deref(), Some("ttf" | "otf" | "ttc" | "otc"))
}

/// How many faces a font file holds (up to 64, more than real ones do): none
/// when a damaged one claims more than fit into it.
pub fn face_count(data: &[u8]) -> u32 {
    let count = ttf_parser::fonts_in_collection(data).unwrap_or(1);
    if count as usize <= data.len() / 4 { count.min(64) } else { 0 }
}

/// The faces in one font file.
fn read_faces(path: &Path, out: &mut Vec<Installed>) {
    let Ok(file) = std::fs::File::open(path) else { return };
    // SAFETY: the mapping is only read here and dropped before returning; a
    // font file being replaced meanwhile gives a parse error at worst.
    let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else { return };
    for index in 0..face_count(&map) {
        let Ok(face) = ttf_parser::Face::parse(&map, index) else { continue };
        let mut families: Vec<String> = Vec::new();
        for name in face.names() {
            if name.name_id == ttf_parser::name_id::TYPOGRAPHIC_FAMILY || name.name_id == ttf_parser::name_id::FAMILY {
                if let Some(n) = name.to_string() {
                    if !families.iter().any(|f| f.eq_ignore_ascii_case(&n)) {
                        families.push(n);
                    }
                }
            }
        }
        if families.is_empty() {
            continue;
        }
        let weights = face.variation_axes().into_iter().find(|a| a.tag == ttf_parser::Tag::from_bytes(b"wght")).map(|a| (a.min_value as u16, a.max_value as u16)).filter(|(min, max)| min <= max);
        let letters = "aZ".chars().all(|c| face.glyph_index(c).is_some());
        let width = face.width().to_number();
        let face = Face { path: path.to_path_buf(), index, weight: face.weight().to_number(), weights, italic: face.is_italic() };
        out.push(Installed { face, width, families, letters });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn family(faces: &[(u16, bool)]) -> Family {
        Family { name: "x".into(), faces: faces.iter().map(|&(weight, italic)| Face { path: PathBuf::new(), index: 0, weight, weights: None, italic }).collect() }
    }

    #[test]
    fn faces_are_matched_as_css_does() {
        let f = family(&[(300, false), (400, false), (700, false), (400, true)]);
        assert_eq!(f.nearest(400, false).weight, 400);
        // 500 looks down before up; 600 looks up first.
        assert_eq!(f.nearest(500, false).weight, 400);
        assert_eq!(f.nearest(600, false).weight, 700);
        assert_eq!(f.nearest(900, false).weight, 700);
        assert_eq!(f.nearest(200, false).weight, 300);
        // Italic wins over weight; without an italic, the upright face.
        assert!(f.nearest(700, true).italic);
        assert!(!family(&[(400, false)]).nearest(400, true).italic);
    }

    /// Fedora's, GNOME's and Ubuntu's fonts are one file with every weight.
    #[test]
    fn a_variable_font_draws_the_weight_asked_for() {
        let mut f = family(&[(400, false), (400, true)]);
        for face in &mut f.faces {
            face.weights = Some((100, 800));
        }
        for (want, drawn) in [(400, 400), (600, 600), (700, 700), (900, 800)] {
            assert_eq!(f.nearest(want, false).drawn_weight(want), drawn);
            assert!(!f.nearest(want, false).italic);
        }
        assert!(f.nearest(700, true).italic);
        // Without the axis, a face draws its own weight.
        assert_eq!(family(&[(400, false)]).nearest(700, false).drawn_weight(700), 400);
    }

    #[test]
    fn normal_width_goes_first() {
        let face = |width, path: &str| Installed { face: Face { path: path.into(), index: 0, weight: 400, weights: None, italic: false }, width, families: vec!["DejaVu Serif".into()], letters: true };
        let f = pick(&[face(3, "condensed"), face(5, "normal")], "dejavu serif").unwrap();
        assert_eq!(f.nearest(400, false).path, Path::new("normal"));
        assert!(pick(&[face(5, "normal")], "Other").is_none());
    }

    #[test]
    fn fontconfig_names_are_escaped() {
        assert_eq!(fontconfig_name("Noto Sans"), "Noto Sans");
        assert_eq!(fontconfig_name("A-B:C"), "A\\-B\\:C");
    }

    #[test]
    fn kdes_general_font() {
        let config = "[KDE]\nfont=No\n\n[General]\nColorScheme=BreezeDark\nfixed=Hack,10\nfont=Iranian Sans,10,-1,5,400,0,0,0,0,0,0,0,0,0,0,1\n[WM]\nfont=No\n";
        assert_eq!(kde_font(config).as_deref(), Some("Iranian Sans"));
        assert_eq!(kde_font("[General]\nColorScheme=BreezeDark\n[WM]\nfont=No\n"), None);
        assert_eq!(kde_font("[General]\nfont=\n"), None);
    }

    #[test]
    fn gnomes_interface_font() {
        assert_eq!(pango_families("Ubuntu Sans 11"), ["Ubuntu Sans", "Ubuntu"]);
        assert_eq!(pango_families("Noto Sans Medium 10.5")[..2], ["Noto Sans Medium", "Noto Sans"]);
        assert_eq!(pango_families("Cantarell, 11"), ["Cantarell"]);
        assert_eq!(pango_families("Inter"), ["Inter"]);
        assert!(pango_families("").is_empty());
    }

    #[test]
    fn rustcords_own_font_and_generics() {
        // (No font folders: nothing is installed.)
        let mut fonts = Lookup::in_dirs(Vec::new());
        let mut find = |list: &[&str], role| fonts.find(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>(), role);
        assert_eq!(find(&[], Use::Text), Found::Default);
        assert_eq!(find(&["gg sans", "Arial"], Use::Text), Found::Default);
        assert_eq!(find(&["Not A Font", "sans-serif"], Use::Text), Found::Default);
        assert_eq!(find(&["Not A Font"], Use::Text), Found::Missing);
        // A monospace is the default for code, not for text.
        assert_eq!(find(&["monospace"], Use::Code), Found::Default);
        assert_eq!(find(&["monospace"], Use::Text), Found::Missing);
    }

    #[cfg(windows)]
    #[test]
    fn finds_an_installed_family() {
        let mut fonts = Lookup::new();
        let names = vec!["Not A Font".to_string(), "arial".to_string()];
        let Found::Family(arial) = fonts.find(&names, Use::Text) else { panic!("Arial is installed on Windows") };
        assert_eq!(arial.name, "arial");
        let regular = arial.nearest(400, false);
        assert_eq!((regular.weight, regular.italic), (400, false));
        assert!(regular.path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("arial.ttf")), "{:?}", regular.path);
        let bold_italic = arial.nearest(700, true);
        assert_eq!((bold_italic.weight, bold_italic.italic), (700, true));
        // Generic families map to the system's font.
        let Found::Family(serif) = fonts.find(&["serif".to_string()], Use::Text) else { panic!("Times New Roman is installed on Windows") };
        assert_eq!(serif.name, "Times New Roman");
    }
}
