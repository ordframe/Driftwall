//! Reads a wallpaper folder. Everything in it is untrusted.

use std::fmt;
use std::io::Read;
use std::path::{Component, Path, PathBuf, Prefix};

use serde_json::{Value, json};

pub const JSON_FILE: &str = "wallpaper.json";
pub const WGSL_FILE: &str = "wallpaper.wgsl";
const JSON_LIMIT: u64 = 16 * 1024;
const WGSL_LIMIT: u64 = 64 * 1024;

/// One thing that is wrong. People paste these into an AI, so each one names the
/// file, the line and the fix.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub file: String,
    /// 1-based, 0 when the problem concerns the whole file.
    pub line: u32,
    pub column: u32,
    pub message: String,
    pub fix: String,
}

impl Problem {
    pub fn new(file: &str, line: u32, message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            line,
            column: 0,
            message: message.into(),
            fix: fix.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "file": self.file, "line": self.line, "column": self.column,
            "message": self.message, "fix": self.fix,
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let text = |key: &str| v[key].as_str().unwrap_or_default().to_string();
        let number = |key: &str| v[key].as_u64().unwrap_or(0) as u32;
        Self {
            file: text("file"),
            line: number("line"),
            column: number("column"),
            message: text("message"),
            fix: text("fix"),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut text = self.file.clone();
        for part in [self.line, self.column] {
            if part > 0 {
                text += &format!(":{part}");
            }
        }
        text += &format!(": error: {}\n  fix: {}", self.message, self.fix);
        // The text can quote the wallpaper. Keep control codes out of the terminal.
        text.retain(|c| c == '\n' || !c.is_control());
        f.write_str(&text)
    }
}

/// The checked content of `wallpaper.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub name: String,
    pub author: String,
    pub fps: u32,
    pub scale: f32,
    pub speed: f64,
    pub colors: [u32; 3],
}

/// The two files as text, with their sizes already limited.
#[derive(Clone, Debug, Hash)]
pub struct Source {
    pub json: String,
    pub wgsl: String,
}

impl Source {
    pub fn built_in() -> Self {
        Self {
            json: include_str!("../wallpapers/slow-tide/wallpaper.json").into(),
            wgsl: include_str!("../wallpapers/slow-tide/wallpaper.wgsl").into(),
        }
    }

    pub fn read(folder: &Path) -> Result<Self, Vec<Problem>> {
        match (
            read_text(folder, JSON_FILE, JSON_LIMIT),
            read_text(folder, WGSL_FILE, WGSL_LIMIT),
        ) {
            (Ok(json), Ok(wgsl)) => Ok(Self { json, wgsl }),
            (json, wgsl) => Err([json.err(), wgsl.err()].into_iter().flatten().collect()),
        }
    }
}

/// Turns what the user typed into a full path on a local drive.
pub fn local_folder(folder: &Path) -> Result<PathBuf, String> {
    let shown = folder.display();
    let network = |path: &Path| match path.components().next() {
        Some(Component::Prefix(p)) => {
            !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        }
        _ => false,
    };
    // Checked before the first access: opening a network path already contacts it.
    let refused = || format!("{shown} is not on a local drive. Copy the folder to this PC first");
    if network(folder) {
        return Err(refused());
    }
    let full = std::fs::canonicalize(folder).map_err(|e| format!("cannot open {shown}: {e}"))?;
    if network(&full) {
        return Err(refused());
    }
    if !full.is_dir() {
        return Err(format!(
            "{shown} is not a folder. Pass the folder that contains {JSON_FILE}"
        ));
    }
    // `\\?\C:\x` and `C:\x` are the same, the second one is readable.
    let text = full.to_string_lossy();
    Ok(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text)))
}

fn read_text(folder: &Path, file: &str, limit: u64) -> Result<String, Problem> {
    let path = folder.join(file);
    let problem = |message: String, fix: &str| Problem::new(file, 0, message, fix);
    let unreadable = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => problem(
            "the file is missing".into(),
            "A wallpaper is a folder with wallpaper.json and wallpaper.wgsl.",
        ),
        _ => problem(
            format!("cannot read the file: {e}"),
            "Check that the file can be opened.",
        ),
    };
    // Opening a device or pipe could block, so look at the type first.
    if !std::fs::metadata(&path).map_err(unreadable)?.is_file() {
        return Err(problem(
            "this is not a file".into(),
            "Replace it with a text file.",
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(limit + 1).read_to_end(&mut bytes))
        .map_err(unreadable)?;
    if bytes.len() as u64 > limit {
        return Err(problem(
            format!("the file is larger than {} KB", limit / 1024),
            "Make it smaller. Wallpapers contain no embedded data.",
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| problem("the file is not UTF-8 text".into(), "Save it as UTF-8."))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

const FIELDS: [&str; 7] = [
    "format",
    "name",
    "author",
    "fps",
    "renderScale",
    "speed",
    "colors",
];

/// Line of `"key":`, or 1 when the key is missing.
fn line_of_key(text: &str, key: &str) -> u32 {
    let quoted = format!("\"{key}\"");
    text.match_indices(&quoted)
        .find(|(at, _)| text[at + quoted.len()..].trim_start().starts_with(':'))
        .map_or(1, |(at, _)| text[..at].matches('\n').count() as u32 + 1)
}

impl Settings {
    pub fn parse(text: &str) -> Result<Self, Vec<Problem>> {
        let value: Value = serde_json::from_str(text).map_err(|e| {
            vec![Problem {
                column: e.column() as u32,
                ..Problem::new(
                    JSON_FILE,
                    e.line() as u32,
                    format!("this is not valid JSON: {e}"),
                    "Use double quotes, a comma between fields, no comma after the last one, and no comments.",
                )
            }]
        })?;
        let Some(object) = value.as_object() else {
            return Err(vec![Problem::new(
                JSON_FILE,
                1,
                "the file must contain one JSON object",
                "Start with { and end with }.",
            )]);
        };

        let mut problems = Vec::new();
        let mut wrong = |key: &str, rule: &str, fix: &str| {
            let message = match object.get(key) {
                Some(_) => format!("\"{key}\" must be {rule}"),
                None => format!("\"{key}\" is missing, it must be {rule}"),
            };
            problems.push(Problem::new(
                JSON_FILE,
                line_of_key(text, key),
                message,
                fix,
            ));
        };

        if object.get("format").and_then(Value::as_u64) != Some(1) {
            wrong("format", "the number 1", "Write \"format\": 1");
        }
        let mut label = |key: &str| {
            let text = object.get(key).and_then(Value::as_str).unwrap_or_default();
            let good = !text.trim().is_empty()
                && text.chars().count() <= 100
                && !text.chars().any(char::is_control);
            if !good {
                wrong(
                    key,
                    "a text of 1 to 100 characters",
                    &format!("Write \"{key}\": \"...\" in one line."),
                );
            }
            text.to_string()
        };
        let (name, author) = (label("name"), label("author"));

        let fps = object.get("fps").and_then(Value::as_u64).unwrap_or(0);
        if !(10..=60).contains(&fps) {
            wrong("fps", "a whole number from 10 to 60", "Write \"fps\": 30");
        }
        let mut number = |key: &str, low: f64, high: f64, example: &str| {
            let v = object.get(key).and_then(Value::as_f64).unwrap_or(f64::NAN);
            if !(low..=high).contains(&v) {
                wrong(
                    key,
                    &format!("a number from {low:?} to {high:?}"),
                    &format!("Write \"{key}\": {example}"),
                );
            }
            v
        };
        let scale = number("renderScale", 0.25, 1.0, "0.5");
        let speed = number("speed", 0.0, 3.0, "1.0");

        let colors: Option<[u32; 3]> = object
            .get("colors")
            .and_then(Value::as_array)
            .and_then(|list| list.iter().map(hex_color).collect::<Option<Vec<_>>>())
            .and_then(|list| list.try_into().ok());
        if colors.is_none() {
            wrong(
                "colors",
                "a list of exactly three hex colors",
                "Write \"colors\": [\"#071326\", \"#14506B\", \"#6FC3B2\"]",
            );
        }

        for key in object.keys().filter(|k| !FIELDS.contains(&k.as_str())) {
            let short: String = key.chars().take(40).collect();
            problems.push(Problem::new(
                JSON_FILE,
                line_of_key(text, key),
                format!("\"{short}\" is not a field of the format"),
                format!("Remove it. The fields are {}.", FIELDS.join(", ")),
            ));
        }

        match colors {
            Some(colors) if problems.is_empty() => Ok(Self {
                name,
                author,
                fps: fps as u32,
                scale: scale as f32,
                speed,
                colors,
            }),
            _ => Err(problems),
        }
    }
}

fn hex_color(v: &Value) -> Option<u32> {
    let digits = v.as_str()?.strip_prefix('#')?;
    let good = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit());
    good.then(|| u32::from_str_radix(digits, 16).ok())?
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r##"{
  "format": 1,
  "name": "Test",
  "author": "Me",
  "fps": 30,
  "renderScale": 0.5,
  "speed": 1,
  "colors": ["#071326", "#14506B", "#6fc3b2"]
}"##;

    /// Line and message of the only problem.
    fn problem(from: &str, to: &str) -> (u32, String) {
        assert!(GOOD.contains(from));
        let found = Settings::parse(&GOOD.replace(from, to)).unwrap_err();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(!found[0].fix.is_empty());
        (found[0].line, found[0].message.clone())
    }

    #[test]
    fn good_settings_are_read() {
        let s = Settings::parse(GOOD).unwrap();
        assert_eq!((s.fps, s.scale, s.speed), (30, 0.5, 1.0));
        assert_eq!(s.colors, [0x071326, 0x14506B, 0x6FC3B2]);
    }

    #[test]
    fn problems_name_the_line() {
        assert_eq!(problem("\"format\": 1", "\"format\": 2").0, 2);
        assert_eq!(problem("\"Test\"", "\"\"").0, 3);
        assert_eq!(problem("30", "61").0, 5);
        assert_eq!(problem("30", "29.5").0, 5);
        assert_eq!(problem("0.5", "0.2").0, 6);
        assert_eq!(problem("\"speed\": 1", "\"speed\": \"1\"").0, 7);
        assert_eq!(problem(", \"#6fc3b2\"", "").0, 8);
        assert_eq!(problem("#6fc3b2", "#6fc").0, 8);
        assert_eq!(problem("#6fc3b2", "#+fc3b2").0, 8);
    }

    #[test]
    fn missing_and_unknown_fields_are_reported() {
        assert!(problem("  \"fps\": 30,\n", "").1.contains("missing"));
        let (line, text) = problem("\"fps\": 30,", "\"fps\": 30, \"url\": 1,");
        assert!(line == 5 && text.contains("url"));
    }

    #[test]
    fn broken_json_is_reported_with_its_line() {
        assert_eq!(problem("\"Me\",", "\"Me\"").0, 5);
        assert!(Settings::parse("[]").is_err());
        assert!(Settings::parse("").is_err());
        assert!(Settings::parse(&"[".repeat(10_000)).is_err());
    }

    #[test]
    fn network_folders_are_refused_without_contacting_them() {
        for path in [r"\\server\share\x", r"\\?\UNC\server\share", r"\\.\pipe\x"] {
            assert!(
                local_folder(Path::new(path))
                    .unwrap_err()
                    .contains("local drive")
            );
        }
    }

    #[test]
    fn terminal_control_codes_are_removed() {
        let shown = Problem::new("a", 1, "x\u{1b}[2Jy", "z").to_string();
        assert!(!shown.contains('\u{1b}'));
    }

    #[test]
    fn large_and_missing_files_are_refused() {
        let folder = std::env::temp_dir().join(format!("driftwall-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(JSON_FILE), vec![b' '; JSON_LIMIT as usize + 1]).unwrap();
        let found = Source::read(&folder).unwrap_err();
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(found[0].message.contains("larger"));
        assert!(found[1].message.contains("missing"));
    }
}
