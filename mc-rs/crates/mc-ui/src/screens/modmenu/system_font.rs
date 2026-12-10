//! The menu's text face on a system without Segoe UI (Linux and others): a sans-serif face the
//! system has, chosen once per process on the thread that reads the faces
//! ([`super::text::prewarm`]).
//!
//! * **Which family.** The first installed one of [`PREFERRED_FAMILIES`] (Segoe UI itself, its
//!   metric-compatible stand-in Selawik, then the two common faces closest to its look), else the
//!   face fontconfig gives for `sans-serif`: the desktop's own choice.
//! * **How it is found.** fontconfig's `fc-match` (every Linux desktop has it), found in the
//!   absolute folders of `PATH` and stopped after [`FC_MATCH_TIMEOUT`]. It substitutes silently
//!   (asked for a family that is not installed, it names another), so an answer counts only when
//!   its family is the one asked for. Without `fc-match`, or without an answer it can use, the
//!   standard font folders are searched for the usual file names of a few families
//!   ([`FOLDER_FAMILIES`]).
//! * **Weights.** Regular (400), semibold (600) and bold (700), upright and of normal width. A
//!   family without a semibold takes fontconfig's nearest (usually its bold); a missing weight
//!   falls back to the lighter one, as the Windows path does. A variable face is set to the
//!   weight on its `wght` axis.
//! * **Widths.** [`size_factor`] scales the drawn size so that a line of text is as wide as in
//!   Segoe UI, which every menu was laid out with (Noto Sans, for example, is about 5% wider).
//! * Only TrueType and OpenType (CFF) files of at most [`MAX_FONT_BYTES`] are used, read once and
//!   kept for the process (Windows maps Segoe UI's files for the process the same way). Nothing
//!   is linked: `fc-match` is a program, started with no shell.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ab_glyph::{Font, FontArc, FontRef, VariableFont};

/// The families tried before the desktop's own `sans-serif` face, the closest to Segoe UI first.
pub(crate) const PREFERRED_FAMILIES: [&str; 4] = ["Segoe UI", "Selawik", "Noto Sans", "Open Sans"];

/// fontconfig's name for the desktop's sans-serif face.
const SANS_SERIF: &str = "sans-serif";

/// The largest font file read (a CJK collection is about 20 MB).
pub(crate) const MAX_FONT_BYTES: u64 = 32 << 20;

/// How long one `fc-match` may take (a first run after a font install rebuilds its cache).
pub(crate) const FC_MATCH_TIMEOUT: Duration = Duration::from_secs(3);

/// What `fc-match` prints: the family names, the file, the face index and the font format, one
/// per line.
const FC_FORMAT: &str = "--format=%{family}\\n%{file}\\n%{index}\\n%{fontformat}\\n";

/// fontconfig's weight for regular, semibold ("demibold") and bold, and the OpenType `wght` of
/// each, in [`super::text::Weight`] order.
const WEIGHTS: [(u32, f32); 3] = [(80, 400.0), (180, 600.0), (200, 700.0)];

/// The smallest [`size_factor`]: a much wider face is drawn at most this much smaller.
pub(crate) const MIN_SIZE_FACTOR: f32 = 0.8;

/// The text [`size_factor`] measures: lower and upper case, digits and spaces.
pub(crate) const REFERENCE_TEXT: &str =
    "The quick brown fox jumps over the lazy dog. 0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// [`REFERENCE_TEXT`]'s width in ems in Segoe UI Regular (`segoeui.ttf`): the sum of the
/// characters' advances, without kerning.
pub(crate) const SEGOE_UI_REFERENCE_WIDTH: f32 = 41.9038;

/// One face of a font file: the file and the face's index in it (0 unless it is a collection).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct FaceFile {
    pub(crate) path: PathBuf,
    pub(crate) index: u32,
}

/// One family's faces for regular, semibold and bold. The regular one is always there; `None`
/// for another weight means the lighter one stands in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FamilyFiles {
    pub(crate) family: String,
    pub(crate) faces: [Option<FaceFile>; 3],
}

/// One answer of `fc-match`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Answer {
    /// Every name of the family (fontconfig lists them separated by commas).
    pub(crate) families: Vec<String>,
    pub(crate) file: PathBuf,
    /// The face index; for a named instance of a variable font, the instance is in the upper 16
    /// bits.
    pub(crate) index: u32,
    /// `TrueType`, `CFF`, `Type 1`, `PCF`, ... (empty from a fontconfig too old to say).
    pub(crate) format: String,
}

impl Answer {
    /// `fc-match`'s output for [`FC_FORMAT`]. `None` for anything else.
    pub(crate) fn parse(text: &str) -> Option<Answer> {
        let mut lines = text.split('\n');
        let (families, file, index, format) =
            (lines.next()?, lines.next()?, lines.next()?, lines.next()?);
        if lines.any(|line| !line.trim().is_empty()) {
            return None;
        }
        let families: Vec<String> = families
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        if families.is_empty() || !file.starts_with('/') {
            return None;
        }
        Some(Answer {
            families,
            file: PathBuf::from(file),
            index: index.trim().parse().ok()?,
            format: format.trim().to_owned(),
        })
    }

    fn is_family(&self, family: &str) -> bool {
        self.families
            .iter()
            .any(|name| name.eq_ignore_ascii_case(family))
    }

    /// A TrueType or OpenType face (not a bitmap or Type 1 font, which the rasteriser cannot
    /// read).
    fn is_outline_font(&self) -> bool {
        match self.format.as_str() {
            "TrueType" | "CFF" => true,
            "" => has_font_extension(&self.file),
            _ => false,
        }
    }

    fn face(&self) -> FaceFile {
        FaceFile {
            path: self.file.clone(),
            // The named instance (upper bits) is not a face index: the weight is set on the
            // variable face's axis instead ([`load`]).
            index: self.index & 0xFFFF,
        }
    }
}

fn has_font_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["ttf", "otf", "ttc", "otc"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// A fontconfig pattern for `family` at fontconfig weight `weight`, upright and of normal width.
/// fontconfig's own separators in the name are escaped.
fn pattern(family: &str, weight: u32) -> String {
    let mut escaped = String::with_capacity(family.len() + 4);
    for c in family.chars() {
        if matches!(c, '\\' | '-' | ':' | ',') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    format!("{escaped}:weight={weight}:slant=0:width=100")
}

/// The family and faces to use, asking `fc_match` (a pattern in, its answer out): the first
/// installed one of [`PREFERRED_FAMILIES`], else fontconfig's `sans-serif` face. `None` when no
/// answer names an outline font.
pub(crate) fn find_with_fontconfig(
    fc_match: &mut dyn FnMut(&str) -> Option<Answer>,
) -> Option<FamilyFiles> {
    let usable =
        |answer: &Answer, family: &str| answer.is_family(family) && answer.is_outline_font();
    let mut chosen = None;
    for family in PREFERRED_FAMILIES {
        if let Some(answer) = fc_match(&pattern(family, WEIGHTS[0].0)) {
            if usable(&answer, family) {
                chosen = Some((family.to_owned(), answer));
                break;
            }
        }
    }
    let (family, regular) = match chosen {
        Some(chosen) => chosen,
        None => {
            // `sans-serif` is an alias: whatever family fontconfig gives is the answer.
            let answer = fc_match(&format!(
                "{SANS_SERIF}:weight={}:slant=0:width=100",
                WEIGHTS[0].0
            ))
            .filter(Answer::is_outline_font)?;
            (answer.families.first()?.clone(), answer)
        }
    };
    let mut faces = [Some(regular.face()), None, None];
    for (slot, &(weight, _)) in WEIGHTS.iter().enumerate().skip(1) {
        faces[slot] = fc_match(&pattern(&family, weight))
            .filter(|answer| usable(answer, &family))
            .map(|answer| answer.face());
    }
    Some(FamilyFiles { family, faces })
}

/// `fc-match` in an absolute folder of `path` (the `PATH` variable's value).
pub(crate) fn fc_match_program(path: Option<OsString>) -> Option<PathBuf> {
    std::env::split_paths(&path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("fc-match"))
        .find(|program| program.is_file())
}

/// Runs `program` (`fc-match`) for `pattern`, stopping it after `timeout`.
pub(crate) fn run_fc_match(program: &Path, pattern: &str, timeout: Duration) -> Option<Answer> {
    let mut child = Command::new(program)
        .arg(FC_FORMAT)
        .arg(pattern)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Ok(Some(_)) => return None,
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    // The answer is a few lines: it fits in the pipe, so the program never waited on it.
    let mut text = String::new();
    child
        .stdout
        .take()?
        .take(64 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    Answer::parse(&text)
}

/// A family's usual file names, lower case and without extension, for regular, semibold and
/// bold, and the names of its variable files (every weight).
type FolderFamily = (
    &'static str,
    [&'static [&'static str]; 3],
    &'static [&'static str],
);

/// The families [`find_in_folders`] looks for, in order: [`PREFERRED_FAMILIES`], then the
/// sans-serif faces distributions install most often.
pub(crate) const FOLDER_FAMILIES: [FolderFamily; 8] = [
    ("Segoe UI", [&["segoeui"], &["seguisb"], &["segoeuib"]], &[]),
    ("Selawik", [&["selawk"], &["selawksb"], &["selawkb"]], &[]),
    (
        "Noto Sans",
        [
            &["notosans-regular"],
            &["notosans-semibold"],
            &["notosans-bold"],
        ],
        &["notosans[wdth,wght]", "notosans[wght]", "notosans-vf"],
    ),
    (
        "Open Sans",
        [
            &["opensans-regular"],
            &["opensans-semibold"],
            &["opensans-bold"],
        ],
        &["opensans[wdth,wght]", "opensans[wght]", "opensans-vf"],
    ),
    (
        "DejaVu Sans",
        [&["dejavusans"], &[], &["dejavusans-bold"]],
        &[],
    ),
    (
        "Liberation Sans",
        [&["liberationsans-regular"], &[], &["liberationsans-bold"]],
        &[],
    ),
    (
        "Cantarell",
        [&["cantarell-regular"], &[], &["cantarell-bold"]],
        &["cantarell-vf"],
    ),
    (
        "Ubuntu",
        [
            &["ubuntu-r", "ubuntu-regular"],
            &["ubuntu-m", "ubuntu-medium"],
            &["ubuntu-b", "ubuntu-bold"],
        ],
        &["ubuntu[wdth,wght]"],
    ),
];

/// At most this many folder entries are looked at, and this deep.
const MAX_FOLDER_ENTRIES: usize = 50_000;
const MAX_FOLDER_DEPTH: usize = 6;

/// The standard font folders: `$XDG_DATA_HOME/fonts` (`~/.local/share/fonts`), `~/.fonts`, and
/// `fonts` in each of `$XDG_DATA_DIRS` (`/usr/local/share` and `/usr/share`). `var` reads an
/// environment variable. Relative folders are left out.
pub(crate) fn font_folders(var: &dyn Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let home = var("HOME").map(PathBuf::from);
    let data_home = var("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join(".local/share")));
    // A colon-separated list (the XDG rule, on every system); a value that is not text is
    // treated as unset.
    let data_dirs = var("XDG_DATA_DIRS")
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    let mut folders = Vec::new();
    folders.extend(data_home.map(|dir| dir.join("fonts")));
    folders.extend(home.map(|home| home.join(".fonts")));
    folders.extend(
        data_dirs
            .split(':')
            .filter(|dir| !dir.is_empty())
            .map(|dir| Path::new(dir).join("fonts")),
    );
    folders.retain(|dir| dir.is_absolute() || dir.starts_with("/"));
    let mut seen = std::collections::HashSet::new();
    folders.retain(|dir| seen.insert(dir.clone()));
    folders
}

/// The first of [`FOLDER_FAMILIES`] with a regular (or variable) file in `folders` and their
/// subfolders. Each file name counts once: the first found, in folder order.
pub(crate) fn find_in_folders(folders: &[PathBuf]) -> Option<FamilyFiles> {
    let wanted: std::collections::HashSet<&str> = FOLDER_FAMILIES
        .iter()
        .flat_map(|(_, weights, variable)| {
            weights
                .iter()
                .flat_map(|names| names.iter())
                .chain(variable.iter())
        })
        .copied()
        .collect();
    let mut found: HashMap<String, PathBuf> = HashMap::new();
    let mut budget = MAX_FOLDER_ENTRIES;
    let mut stack: Vec<(PathBuf, usize)> =
        folders.iter().rev().map(|dir| (dir.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subfolders = Vec::new();
        for entry in entries.flatten() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < MAX_FOLDER_DEPTH {
                    subfolders.push(path);
                }
                continue;
            }
            if !has_font_extension(&path) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let stem = stem.to_ascii_lowercase();
            if wanted.contains(stem.as_str()) {
                found.entry(stem).or_insert(path);
            }
        }
        subfolders.sort();
        stack.extend(subfolders.into_iter().rev().map(|dir| (dir, depth + 1)));
    }
    let file = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| found.get(*name))
            .map(|path| FaceFile {
                path: path.clone(),
                index: 0,
            })
    };
    FOLDER_FAMILIES
        .iter()
        .find_map(|(family, [regular, semibold, bold], variable)| {
            let variable = file(variable);
            let regular = file(regular).or_else(|| variable.clone())?;
            let bold = file(bold).or_else(|| variable.clone());
            let semibold = file(semibold)
                .or_else(|| variable.clone())
                .or_else(|| bold.clone());
            Some(FamilyFiles {
                family: (*family).to_owned(),
                faces: [Some(regular), semibold, bold],
            })
        })
}

/// The bytes of a font file of at most [`MAX_FONT_BYTES`].
fn read_font_file(path: &Path) -> Option<Vec<u8>> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FONT_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_FONT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (!bytes.is_empty() && bytes.len() as u64 <= MAX_FONT_BYTES).then_some(bytes)
}

/// Set a variable face's `wght` axis to `weight` (within the axis' range). Other faces are left
/// as they are.
fn set_weight(font: &mut FontRef<'static>, weight: f32) {
    if let Some(axis) = font
        .variations()
        .into_iter()
        .find(|axis| &axis.tag == b"wght")
    {
        font.set_variation(b"wght", weight.clamp(axis.min_value, axis.max_value));
    }
}

/// The regular, semibold and bold faces of `files`, read with `read` and kept for the process
/// (one read per file). `None` when the regular face cannot be read or parsed; another weight
/// that cannot be falls back to the lighter one.
pub(crate) fn load_with(
    files: &FamilyFiles,
    read: &mut dyn FnMut(&Path) -> Option<Vec<u8>>,
) -> Option<[FontArc; 3]> {
    let mut kept: HashMap<PathBuf, &'static [u8]> = HashMap::new();
    let mut open = |face: &FaceFile, weight: f32| -> Option<FontArc> {
        let bytes = match kept.get(&face.path) {
            Some(bytes) => *bytes,
            None => {
                let bytes: &'static [u8] = Box::leak(read(&face.path)?.into_boxed_slice());
                kept.insert(face.path.clone(), bytes);
                bytes
            }
        };
        let mut font = FontRef::try_from_slice_and_index(bytes, face.index).ok()?;
        set_weight(&mut font, weight);
        Some(FontArc::new(font))
    };
    let regular = open(files.faces[0].as_ref()?, WEIGHTS[0].1)?;
    let semibold = files.faces[1]
        .as_ref()
        .and_then(|face| open(face, WEIGHTS[1].1))
        .unwrap_or_else(|| regular.clone());
    let bold = files.faces[2]
        .as_ref()
        .and_then(|face| open(face, WEIGHTS[2].1))
        .unwrap_or_else(|| semibold.clone());
    Some([regular, semibold, bold])
}

/// The factor `regular`'s sizes are drawn at so that [`REFERENCE_TEXT`] is as wide as in Segoe
/// UI: below 1 for a wider face (at least [`MIN_SIZE_FACTOR`]), never above 1, and exactly 1
/// within one percent.
pub(crate) fn size_factor(regular: &FontArc) -> f32 {
    let width = reference_width(regular);
    if !width.is_finite() || width <= 0.0 {
        return 1.0;
    }
    let factor = (SEGOE_UI_REFERENCE_WIDTH / width).clamp(MIN_SIZE_FACTOR, 1.0);
    if factor > 0.99 {
        1.0
    } else {
        factor
    }
}

/// [`REFERENCE_TEXT`]'s width in ems: the sum of its characters' advances, without kerning.
pub(crate) fn reference_width(font: &FontArc) -> f32 {
    let em = font.units_per_em().unwrap_or(1000.0);
    REFERENCE_TEXT
        .chars()
        .map(|c| font.h_advance_unscaled(font.glyph_id(c)))
        .sum::<f32>()
        / em
}

/// The system's faces for the menu and their size factor, or `None` (the Minecraft font). Logs
/// what was chosen, by file name only.
pub(crate) fn load_system_faces() -> Option<([FontArc; 3], f32)> {
    let started = Instant::now();
    let program = fc_match_program(std::env::var_os("PATH"));
    let from_fontconfig = program.as_ref().and_then(|program| {
        find_with_fontconfig(&mut |pattern| run_fc_match(program, pattern, FC_MATCH_TIMEOUT))
    });
    let files =
        from_fontconfig.or_else(|| find_in_folders(&font_folders(&|name| std::env::var_os(name))));
    let Some(files) = files else {
        mc_core::tracing::info!(
            fontconfig = program.is_some(),
            "no system font for the menus: they use the Minecraft font"
        );
        return None;
    };
    let Some(fonts) = load_with(&files, &mut |path| read_font_file(path)) else {
        mc_core::tracing::info!(family = %files.family, "the menus' system font could not be read: they use the Minecraft font");
        return None;
    };
    let factor = size_factor(&fonts[0]);
    let names = files.faces.each_ref().map(|face| {
        face.as_ref()
            .and_then(|face| face.path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    mc_core::tracing::info!(
        family = %files.family,
        files = ?names,
        size_factor = factor,
        ms = started.elapsed().as_secs_f64() * 1000.0,
        "menu font"
    );
    Some((fonts, factor))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real face (Inter, the logo's font, from this crate's assets) to stand in for a system
    /// font in tests.
    const FONT: &[u8] = include_bytes!("../../../assets/fonts/inter/Inter_28pt-Regular.ttf");
    const BOLD_FONT: &[u8] = include_bytes!("../../../assets/fonts/inter/Inter_28pt-SemiBold.ttf");

    fn answer(family: &str, file: &str, index: u32, format: &str) -> Answer {
        Answer {
            families: family.split(',').map(str::to_owned).collect(),
            file: PathBuf::from(file),
            index,
            format: format.to_owned(),
        }
    }

    /// A stand-in `fc-match`: `installed` maps a family to its files by fontconfig weight; a
    /// family not installed is answered with `default`, as fontconfig substitutes.
    fn fake_fc_match<'a>(
        installed: &[(&str, &[(u32, &str)])],
        sans_serif: &'static str,
        asked: &'a mut Vec<String>,
    ) -> impl FnMut(&str) -> Option<Answer> + 'a {
        let installed: Vec<(String, Vec<(u32, String)>)> = installed
            .iter()
            .map(|(family, files)| {
                (
                    (*family).to_owned(),
                    files.iter().map(|(w, f)| (*w, (*f).to_owned())).collect(),
                )
            })
            .collect();
        move |pattern: &str| {
            asked.push(pattern.to_owned());
            let (family, rest) = pattern.split_once(":weight=")?;
            let family = family.replace('\\', "");
            let weight: u32 = rest.split(':').next()?.parse().ok()?;
            let family = if family == SANS_SERIF {
                sans_serif.to_owned()
            } else {
                family
            };
            let (name, files) = installed
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&family))
                .or_else(|| installed.iter().find(|(name, _)| name == sans_serif))?;
            // fontconfig's nearest weight.
            let (_, file) = files.iter().min_by_key(|(w, _)| w.abs_diff(weight))?;
            Some(answer(name, file, 0, "TrueType"))
        }
    }

    #[test]
    fn an_answer_is_parsed_from_fc_match_output() {
        let text = "Open Sans,Open Sans Semibold\n/usr/share/fonts/truetype/open-sans/OpenSans-Semibold.ttf\n0\nTrueType\n";
        let parsed = Answer::parse(text).expect("parsed");
        assert_eq!(parsed.families, ["Open Sans", "Open Sans Semibold"]);
        assert!(parsed.is_family("open sans"));
        assert!(parsed.is_outline_font());
        assert_eq!(parsed.index, 0);
        // A named instance of a variable font: the instance is not a face index.
        let variable =
            Answer::parse("Cantarell\n/usr/share/fonts/c/Cantarell-VF.otf\n262144\nCFF\n")
                .expect("parsed");
        assert_eq!(variable.face().index, 0);
        // Not fc-match's answer: refused.
        for bad in [
            "",
            "Noto Sans\n",
            "Noto Sans\nrelative/NotoSans.ttf\n0\nTrueType\n",
            "Noto Sans\n/a.ttf\nzero\nTrueType\n",
            "\n/a.ttf\n0\nTrueType\n",
            "Noto Sans\n/a.ttf\n0\nTrueType\nextra\n",
        ] {
            assert_eq!(Answer::parse(bad), None, "{bad:?}");
        }
        // Bitmap and Type 1 fonts are not outline fonts; an old fontconfig's empty format falls
        // back to the file's extension.
        assert!(!answer("Fixed", "/f/fixed.pcf.gz", 0, "PCF").is_outline_font());
        assert!(!answer("Nimbus", "/f/n.pfb", 0, "Type 1").is_outline_font());
        assert!(answer("Noto Sans", "/f/NotoSans-Regular.TTF", 0, "").is_outline_font());
        assert!(!answer("Noto Sans", "/f/NotoSans-Regular.pfb", 0, "").is_outline_font());
    }

    #[test]
    fn patterns_escape_fontconfig_separators() {
        assert_eq!(
            pattern("Noto Sans", 80),
            "Noto Sans:weight=80:slant=0:width=100"
        );
        assert_eq!(
            pattern("A-B:C,D\\", 200),
            "A\\-B\\:C\\,D\\\\:weight=200:slant=0:width=100"
        );
    }

    #[test]
    fn the_first_installed_preferred_family_wins_with_its_own_weights() {
        let mut asked = Vec::new();
        let mut fc = fake_fc_match(
            &[
                (
                    "DejaVu Sans",
                    &[(80, "/f/DejaVuSans.ttf"), (200, "/f/DejaVuSans-Bold.ttf")],
                ),
                (
                    "Open Sans",
                    &[
                        (80, "/f/OpenSans-Regular.ttf"),
                        (180, "/f/OpenSans-Semibold.ttf"),
                        (200, "/f/OpenSans-Bold.ttf"),
                    ],
                ),
                (
                    "Noto Sans",
                    &[
                        (80, "/f/NotoSans-Regular.ttf"),
                        (200, "/f/NotoSans-Bold.ttf"),
                    ],
                ),
            ],
            "DejaVu Sans",
            &mut asked,
        );
        let files = find_with_fontconfig(&mut fc).expect("found");
        drop(fc);
        // Segoe UI and Selawik are answered with the substitute (DejaVu Sans): not counted.
        assert_eq!(files.family, "Noto Sans");
        let names = files.faces.map(|face| face.map(|face| face.path));
        assert_eq!(
            names,
            [
                Some(PathBuf::from("/f/NotoSans-Regular.ttf")),
                // No semibold: fontconfig's nearest, the bold.
                Some(PathBuf::from("/f/NotoSans-Bold.ttf")),
                Some(PathBuf::from("/f/NotoSans-Bold.ttf")),
            ]
        );
        assert_eq!(
            asked,
            [
                "Segoe UI:weight=80:slant=0:width=100",
                "Selawik:weight=80:slant=0:width=100",
                "Noto Sans:weight=80:slant=0:width=100",
                "Noto Sans:weight=180:slant=0:width=100",
                "Noto Sans:weight=200:slant=0:width=100",
            ]
        );
    }

    #[test]
    fn without_a_preferred_family_the_desktops_sans_serif_face_is_used() {
        let mut asked = Vec::new();
        let mut fc = fake_fc_match(
            &[(
                "Cantarell",
                &[
                    (80, "/f/Cantarell-Regular.otf"),
                    (200, "/f/Cantarell-Bold.otf"),
                ],
            )],
            "Cantarell",
            &mut asked,
        );
        let files = find_with_fontconfig(&mut fc).expect("found");
        drop(fc);
        assert_eq!(files.family, "Cantarell");
        assert_eq!(
            files.faces[2].as_ref().map(|face| face.path.clone()),
            Some(PathBuf::from("/f/Cantarell-Bold.otf"))
        );
        assert_eq!(asked[4], "sans-serif:weight=80:slant=0:width=100");
        assert_eq!(asked.len(), 7);
    }

    #[test]
    fn no_usable_answer_finds_nothing() {
        // No fc-match answer at all, and a bitmap font as the only sans-serif face.
        assert_eq!(find_with_fontconfig(&mut |_| None), None);
        let mut bitmap = |_: &str| Some(answer("Fixed", "/f/fixed.pcf.gz", 0, "PCF"));
        assert_eq!(find_with_fontconfig(&mut bitmap), None);
    }

    #[test]
    fn a_weight_answered_by_another_family_is_left_out() {
        // A family whose bold fontconfig answers with another family's file (a substitute).
        let mut fc = |pattern: &str| {
            if pattern.starts_with("Noto Sans:weight=80") {
                Some(answer(
                    "Noto Sans",
                    "/f/NotoSans-Regular.ttf",
                    0,
                    "TrueType",
                ))
            } else if pattern.starts_with("Noto Sans") {
                Some(answer(
                    "DejaVu Sans",
                    "/f/DejaVuSans-Bold.ttf",
                    0,
                    "TrueType",
                ))
            } else {
                Some(answer("DejaVu Sans", "/f/DejaVuSans.ttf", 0, "TrueType"))
            }
        };
        let files = find_with_fontconfig(&mut fc).expect("found");
        assert_eq!(files.family, "Noto Sans");
        assert_eq!(files.faces[1], None);
        assert_eq!(files.faces[2], None);
    }

    #[test]
    fn the_standard_font_folders_follow_the_xdg_variables() {
        let vars = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(*value))
            }
        };
        let defaults = font_folders(&vars(&[("HOME", "/home/a")]));
        assert_eq!(
            defaults,
            [
                PathBuf::from("/home/a/.local/share/fonts"),
                PathBuf::from("/home/a/.fonts"),
                PathBuf::from("/usr/local/share/fonts"),
                PathBuf::from("/usr/share/fonts"),
            ]
        );
        let custom = font_folders(&vars(&[
            ("HOME", "/home/a"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_DATA_DIRS", "/opt/share:relative:/usr/share"),
        ]));
        assert_eq!(
            custom,
            [
                PathBuf::from("/data/fonts"),
                PathBuf::from("/home/a/.fonts"),
                PathBuf::from("/opt/share/fonts"),
                PathBuf::from("/usr/share/fonts"),
            ]
        );
    }

    #[test]
    fn the_folders_give_the_first_family_with_a_regular_face() {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("home");
        let system = root.path().join("system");
        std::fs::create_dir_all(system.join("truetype/dejavu")).unwrap();
        std::fs::create_dir_all(system.join("truetype/noto")).unwrap();
        std::fs::create_dir_all(home.join("deep")).unwrap();
        for (path, bytes) in [
            (system.join("truetype/dejavu/DejaVuSans.ttf"), FONT),
            (
                system.join("truetype/dejavu/DejaVuSans-Bold.ttf"),
                BOLD_FONT,
            ),
            (system.join("truetype/noto/NotoSans-Bold.ttf"), BOLD_FONT),
            (home.join("deep/notes.txt"), b"not a font".as_slice()),
        ] {
            std::fs::write(path, bytes).unwrap();
        }
        // Noto Sans has no regular face: DejaVu Sans, which has no semibold (its bold stands in).
        let files = find_in_folders(&[home.clone(), system.clone()]).expect("found");
        assert_eq!(files.family, "DejaVu Sans");
        assert_eq!(
            files.faces[1].as_ref().map(|face| face.path.clone()),
            Some(system.join("truetype/dejavu/DejaVuSans-Bold.ttf"))
        );
        // A regular Noto Sans in the home folder: it comes first in the families' order.
        std::fs::write(home.join("deep/NotoSans-Regular.TTF"), FONT).unwrap();
        let files = find_in_folders(&[home.clone(), system.clone()]).expect("found");
        assert_eq!(files.family, "Noto Sans");
        assert_eq!(
            files.faces[0].as_ref().map(|face| face.path.clone()),
            Some(home.join("deep/NotoSans-Regular.TTF"))
        );
        // A variable file serves every weight.
        let only_variable = root.path().join("variable");
        std::fs::create_dir_all(&only_variable).unwrap();
        std::fs::write(only_variable.join("Cantarell-VF.otf"), FONT).unwrap();
        let files = find_in_folders(std::slice::from_ref(&only_variable)).expect("found");
        assert_eq!(files.family, "Cantarell");
        assert!(files
            .faces
            .iter()
            .all(|face| face.as_ref().map(|face| &face.path)
                == Some(&only_variable.join("Cantarell-VF.otf"))));
        // Nothing usable.
        assert_eq!(find_in_folders(&[root.path().join("missing")]), None);
    }

    #[test]
    fn loading_reads_each_file_once_and_falls_back_to_lighter_weights() {
        let files = FamilyFiles {
            family: "Test".to_owned(),
            faces: [
                Some(FaceFile {
                    path: PathBuf::from("/f/regular.ttf"),
                    index: 0,
                }),
                None,
                Some(FaceFile {
                    path: PathBuf::from("/f/bold.ttf"),
                    index: 0,
                }),
            ],
        };
        let mut reads = Vec::new();
        let fonts = load_with(&files, &mut |path| {
            reads.push(path.to_path_buf());
            Some(
                if path.ends_with("bold.ttf") {
                    BOLD_FONT
                } else {
                    FONT
                }
                .to_vec(),
            )
        })
        .expect("loaded");
        assert_eq!(reads.len(), 2);
        let advance = |font: &FontArc| font.h_advance_unscaled(font.glyph_id('W'));
        // The missing semibold is the regular face; the bold its own.
        assert_eq!(advance(&fonts[1]), advance(&fonts[0]));
        assert_ne!(advance(&fonts[2]), advance(&fonts[0]));
        // A regular face that cannot be read or parsed: nothing.
        assert!(load_with(&files, &mut |_| None).is_none());
        assert!(load_with(&files, &mut |_| Some(b"not a font".to_vec())).is_none());
        // A bold face that cannot be parsed: the lighter one stands in.
        let fonts = load_with(&files, &mut |path| {
            Some(if path.ends_with("bold.ttf") {
                b"junk".to_vec()
            } else {
                FONT.to_vec()
            })
        })
        .expect("loaded");
        assert_eq!(advance(&fonts[2]), advance(&fonts[0]));
    }

    #[test]
    fn a_wider_face_is_drawn_smaller_to_keep_segoe_uis_widths() {
        let font = FontArc::try_from_slice(FONT).expect("font");
        let width = reference_width(&font);
        // Inter is wider than Segoe UI.
        assert!(width > SEGOE_UI_REFERENCE_WIDTH * 1.01, "{width}");
        let factor = size_factor(&font);
        assert!(
            (factor * width - SEGOE_UI_REFERENCE_WIDTH).abs() < 0.01,
            "{factor}"
        );
        assert!((MIN_SIZE_FACTOR..1.0).contains(&factor));
    }

    /// The constant is Segoe UI's own measure, where Windows has the font.
    #[test]
    fn the_reference_width_is_segoe_uis() {
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        let Ok(bytes) = std::fs::read(PathBuf::from(windir).join("Fonts").join("segoeui.ttf"))
        else {
            eprintln!("SKIP: Segoe UI is not installed");
            return;
        };
        let font = FontArc::try_from_vec(bytes).expect("font");
        let width = reference_width(&font);
        assert!((width - SEGOE_UI_REFERENCE_WIDTH).abs() < 0.0001, "{width}");
        assert_eq!(size_factor(&font), 1.0);
    }

    /// The real `fc-match` and font folders of the machine, where fontconfig is installed.
    #[test]
    fn the_systems_fontconfig_gives_a_usable_face() {
        let Some(program) = fc_match_program(std::env::var_os("PATH")) else {
            eprintln!("SKIP: no fc-match");
            return;
        };
        let files =
            find_with_fontconfig(&mut |pattern| run_fc_match(&program, pattern, FC_MATCH_TIMEOUT));
        let Some(files) = files else {
            eprintln!("SKIP: fontconfig has no outline sans-serif face");
            return;
        };
        let fonts = load_with(&files, &mut |path| read_font_file(path)).expect("loads");
        assert!(fonts[0].glyph_id('A').0 != 0, "{files:?}");
        let factor = size_factor(&fonts[0]);
        assert!((MIN_SIZE_FACTOR..=1.0).contains(&factor), "{factor}");
        eprintln!("{} {:?} factor {factor}", files.family, files.faces);
    }

    /// A stand-in `fc-match`: a shell script with `body`, in `dir`.
    #[cfg(unix)]
    fn stand_in(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join("fc-match");
        std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    #[cfg(unix)]
    #[test]
    fn fc_match_is_run_with_the_format_and_pattern_and_found_on_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Answers only for the exact arguments the lookup passes.
        let program = stand_in(
            dir.path(),
            "[ \"$1\" = '--format=%{family}\\n%{file}\\n%{index}\\n%{fontformat}\\n' ] || exit 2\n\
             [ \"$2\" = 'Noto Sans:weight=80:slant=0:width=100' ] || exit 3\n\
             printf 'Noto Sans\\n/f/NotoSans-Regular.ttf\\n0\\nTrueType\\n'",
        );
        let path = std::env::join_paths(["relative", dir.path().to_str().unwrap()]).unwrap();
        assert_eq!(fc_match_program(Some(path)), Some(program.clone()));
        assert_eq!(fc_match_program(Some(OsString::from("relative"))), None);
        let answer =
            run_fc_match(&program, &pattern("Noto Sans", 80), FC_MATCH_TIMEOUT).expect("answered");
        assert_eq!(answer.file, PathBuf::from("/f/NotoSans-Regular.ttf"));
        // Another pattern: the stand-in fails, so no answer.
        assert_eq!(
            run_fc_match(&program, &pattern("Open Sans", 80), FC_MATCH_TIMEOUT),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_fc_match_is_stopped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = stand_in(dir.path(), "exec sleep 5");
        let started = Instant::now();
        assert_eq!(
            run_fc_match(&program, "sans-serif", Duration::from_millis(200)),
            None
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }
}
