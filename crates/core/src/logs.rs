//! Game logs for the Logs tab: which logs an instance has, reading them (incrementally while the game runs) with a
//! level per line, and spotting common problems so the UI can say what went wrong and offer a fix.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::instance::Instance;

/// The first read of a large log only returns its tail.
const MAX_READ: u64 = 4 * 1024 * 1024;
const GAME_OUTPUT: &str = "logs/game-output.log";

#[derive(Debug, Clone, Serialize)]
pub struct LogSource {
    /// Path relative to the instance folder, with forward slashes; also the id the UI sends back.
    pub id: String,
    pub name: String,
    pub kind: &'static str, // "game", "latest", "log", "crash"
    pub size: u64,
    /// Unix seconds.
    pub modified: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct Line {
    pub text: String,
    pub level: Level,
}

/// Something recognisable in a log, with what the user can do about it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Problem {
    pub kind: &'static str,
    pub title: String,
    pub detail: String,
    /// Index of the line it was found on, within the returned chunk.
    pub line: usize,
    pub action: Option<Action>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Install a missing mod from Modrinth (mod ids usually match the project slug).
    InstallProject { project_id: String, name: String },
    /// The fix is in the instance settings (memory, Java, loader version).
    OpenSettings,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogChunk {
    /// Byte range of the file the lines cover; pass `end` back as the next `offset` to follow the log.
    pub start: u64,
    pub end: u64,
    pub size: u64,
    /// The start of the file was skipped because it's large.
    pub truncated: bool,
    pub lines: Vec<Line>,
    pub problems: Vec<Problem>,
}

fn unix(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// The launcher's game output first, then the game's own logs, then crash reports (newest first).
pub fn list(instance: &Instance) -> Vec<LogSource> {
    let mut out = Vec::new();
    let mut push = |rel: String, name: String, kind: &'static str| {
        if let Ok(meta) = std::fs::metadata(instance.dir.join(&rel)) {
            out.push(LogSource { id: rel, name, kind, size: meta.len(), modified: unix(meta.modified()) });
        }
    };
    push(GAME_OUTPUT.into(), "Game output".into(), "game");
    push("minecraft/logs/latest.log".into(), "latest.log".into(), "latest");
    let mut dated = Vec::new();
    for (dir, kind, ext) in [("minecraft/logs", "log", ".log"), ("minecraft/crash-reports", "crash", ".txt")] {
        let Ok(entries) = std::fs::read_dir(instance.dir.join(dir)) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(ext) || name == "latest.log" {
                continue;
            }
            if let Ok(meta) = e.metadata() {
                dated.push(LogSource { id: format!("{dir}/{name}"), name, kind, size: meta.len(), modified: unix(meta.modified()) });
            }
        }
    }
    // The game names both kinds by date, so name order is newest-first and doesn't depend on file times.
    dated.sort_by(|a, b| (a.kind != "crash").cmp(&(b.kind != "crash")).then_with(|| b.name.cmp(&a.name)));
    out.extend(dated);
    out
}

/// Resolves a source id, refusing anything that isn't one of the instance's listed logs.
fn resolve(instance: &Instance, id: &str) -> Result<PathBuf> {
    if !list(instance).iter().any(|s| s.id == id) {
        bail!("no log `{id}` in {}", instance.config.name);
    }
    Ok(instance.dir.join(id))
}

/// Reads from `offset` to the end. Offset 0 reads the whole log (or its last few MB); a later offset returns only
/// complete lines added since, so following a growing log never splits a line. A log that shrank (cleared, or a
/// new game run) starts over.
pub fn read(instance: &Instance, id: &str, offset: u64) -> Result<LogChunk> {
    let path = resolve(instance, id)?;
    read_path(&path, offset)
}

fn read_path(path: &Path, offset: u64) -> Result<LogChunk> {
    let mut file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let size = file.metadata()?.len();
    let mut start = if offset > size { 0 } else { offset };
    let mut truncated = false;
    if start == 0 && size > MAX_READ {
        start = size - MAX_READ;
        truncated = true;
    }
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((size - start) as usize);
    file.read_to_end(&mut bytes)?;
    if truncated {
        // Start at a line boundary.
        let skip = bytes.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
        bytes.drain(..skip);
        start += skip as u64;
    }
    // Leave a trailing partial line for the next read while the game is still writing it.
    let complete = if offset > 0 { bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1) } else { bytes.len() };
    bytes.truncate(complete);
    let end = start + bytes.len() as u64;
    let text = String::from_utf8_lossy(&bytes);
    let lines = classify(&text);
    let problems = analyze(&lines);
    Ok(LogChunk { start, end, size, truncated, lines, problems })
}

/// Empties the launcher's game output or `latest.log` (crash reports are kept).
pub fn clear(instance: &Instance, id: &str) -> Result<()> {
    let path = resolve(instance, id)?;
    if id != GAME_OUTPUT && !id.ends_with("/latest.log") {
        bail!("only the game output and latest.log can be cleared");
    }
    std::fs::write(path, b"").context("the game may still be writing to this log")?;
    Ok(())
}

fn level_tag(line: &str) -> Option<Level> {
    // Log4j lines look like `[12:00:01] [Render thread/WARN]: ...`; the tag sits near the start.
    let head = &line[..line.len().min(120)];
    let close = head.find("]:").or_else(|| head.find("] "))?;
    let tag = &head[..close];
    let level = tag.rsplit(['/', ' ', '[']).next()?;
    Some(match level {
        "ERROR" | "FATAL" | "SEVERE" => Level::Error,
        "WARN" | "WARNING" => Level::Warn,
        "INFO" => Level::Info,
        "DEBUG" | "TRACE" => Level::Debug,
        _ => return None,
    })
}

fn looks_like_exception(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("at ")
        || t.starts_with("Caused by:")
        || t.starts_with("Exception in thread")
        || (t.split(':').next().is_some_and(|head| !head.contains(' ') && head.contains('.') && (head.ends_with("Exception") || head.ends_with("Error"))))
}

/// A level per line. Lines without a tag (stack traces, mod lists, wrapped messages) take the level of the line
/// they continue, and a stack trace makes the message it belongs to an error.
pub fn classify(text: &str) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut current = Level::Other;
    for raw in text.lines() {
        let text = raw.trim_end_matches('\r').replace('\t', "    ");
        let level = match level_tag(&text) {
            Some(l) => {
                current = l;
                l
            }
            // A blank line ends a message (stack traces have none), as in crash reports' sections.
            None if text.trim().is_empty() => {
                current = Level::Other;
                Level::Other
            }
            None if looks_like_exception(&text) => {
                current = Level::Error;
                Level::Error
            }
            None => current,
        };
        out.push(Line { text, level });
    }
    out
}

/// Text between the first `open` and the next `close` after it.
fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = s.find(open)? + open.len();
    let end = s[start..].find(close)? + start;
    Some(&s[start..end])
}

/// Incremental problem detector that inspects log lines in a single streaming pass without buffering the file.
#[derive(Debug, Default)]
pub struct Analyzer {
    out: Vec<Problem>,
    description: Option<(usize, String)>,
    line: usize,
}

impl Analyzer {
    fn push_problem(&mut self, p: Problem) {
        let dup = self.out.iter().any(|o| o.kind == p.kind && (o.kind != "missing_mod" || o.action == p.action));
        if !dup {
            self.out.push(p);
        }
    }

    pub fn push_line(&mut self, raw: &str) {
        let i = self.line;
        self.line += 1;
        let t = raw.trim_end_matches(['\r', '\n']);
        // Fabric and Quilt: "Mod 'A' (a) requires ... mod 'Loom API' (loom-api), which is missing!"
        if t.contains("which is missing")
            && let Some(rest) = t.find("requires").map(|p| &t[p..])
            && let Some(name) = between(rest, "mod '", "'")
            && let Some(id) = between(rest, &format!("'{name}' ("), ")")
        {
            let needed_by = between(t, "Mod '", "'").map(|m| format!("{m} needs it, but it isn't installed.")).unwrap_or_else(|| "Another mod needs it, but it isn't installed.".into());
            self.push_problem(Problem {
                kind: "missing_mod",
                title: format!("Missing mod: {name}"),
                detail: needed_by,
                line: i,
                action: Some(Action::InstallProject { project_id: id.to_string(), name: name.to_string() }),
            });
        } else if t.contains("java.lang.OutOfMemoryError") {
            self.push_problem(Problem {
                kind: "out_of_memory",
                title: "The game ran out of memory".into(),
                detail: "Give it more memory in Settings (most modpacks need 4-8 GB), or remove some mods.".into(),
                line: i,
                action: Some(Action::OpenSettings),
            });
        } else if t.contains("Could not reserve enough space for") || t.contains("Invalid maximum heap size") {
            self.push_problem(Problem {
                kind: "memory_too_high",
                title: "Java couldn't get the memory it was given".into(),
                detail: "The maximum memory is more than this PC can spare. Lower it in Settings.".into(),
                line: i,
                action: Some(Action::OpenSettings),
            });
        } else if let Some(v) = between(t, "Unsupported class file major version ", " ").or_else(|| t.split("Unsupported class file major version ").nth(1)) {
            self.push_problem(Problem {
                kind: "java_version",
                title: "A mod or the loader is too old for this Java".into(),
                detail: format!("Something was built for an older Java (class file version {}). Update the mod loader version in Settings, or update the mod.", v.trim()),
                line: i,
                action: Some(Action::OpenSettings),
            });
        } else if t.contains("has been compiled by a more recent version of the Java Runtime") {
            self.push_problem(Problem {
                kind: "java_too_old",
                title: "A mod needs a newer Java".into(),
                detail: "Use the bundled Java in Settings, or a newer custom Java.".into(),
                line: i,
                action: Some(Action::OpenSettings),
            });
        } else if t.contains("Duplicate mods found") || t.contains("Found duplicate mod") || t.contains("duplicate mod ids") {
            self.push_problem(Problem {
                kind: "duplicate_mod",
                title: "The same mod is installed twice".into(),
                detail: "Remove one of the copies from the Mods tab.".into(),
                line: i,
                action: None,
            });
        } else if let Some(id) = between(t, "Mixin apply for mod ", " failed").or_else(|| between(t, "Mixin apply failed", " -> ").map(|_| "")) {
            self.push_problem(Problem {
                kind: "mixin",
                title: if id.is_empty() { "A mod failed to load".into() } else { format!("The mod {id} failed to load") },
                detail: "It probably doesn't support this Minecraft or loader version. Update or disable it.".into(),
                line: i,
                action: None,
            });
        } else if t.contains("WGL: The driver does not appear to support OpenGL") || t.contains("GLFW error 65542") {
            self.push_problem(Problem {
                kind: "graphics_driver",
                title: "The graphics driver doesn't support OpenGL".into(),
                detail: "Update your graphics driver from your GPU maker's website.".into(),
                line: i,
                action: None,
            });
        } else if t.contains("Incompatible mods found") || t.contains("Some of your mods are incompatible") {
            self.push_problem(Problem {
                kind: "incompatible",
                title: "Some mods don't work together or with this version".into(),
                detail: "The lines below say which. Update, remove or disable those mods.".into(),
                line: i,
                action: None,
            });
        } else if let Some(d) = t.strip_prefix("Description: ") {
            self.description = Some((i, d.trim().to_string()));
        } else if let Some((at, d)) = self.description.take() {
            // A crash report: the line after the description block is the exception.
            if looks_like_exception(t) || t.contains("Exception") || t.contains("Error") {
                self.push_problem(Problem { kind: "crash", title: format!("The game crashed: {d}"), detail: t.trim().to_string(), line: at, action: None });
            } else {
                self.description = Some((at, d));
            }
        }
        if let Some(mods) = t.trim().strip_prefix("Suspected Mod").and_then(|r| r.split_once(':')).map(|(_, m)| m.trim())
            && !mods.is_empty()
            && mods != "None"
        {
            self.push_problem(Problem {
                kind: "suspected",
                title: format!("Suspected mod: {mods}"),
                detail: "The crash happened inside this mod. Try updating or disabling it.".into(),
                line: i,
                action: None,
            });
        }
    }

    pub fn finish(mut self) -> Vec<Problem> {
        // Named missing mods say more than the loader's generic "incompatible" line; and fixes go first.
        if self.out.iter().any(|p| p.kind == "missing_mod") {
            self.out.retain(|p| p.kind != "incompatible");
        }
        self.out.sort_by_key(|p| p.action.is_none());
        self.out
    }
}

/// Recognises the problems players hit most often. Each kind is reported once, missing mods once per mod.
pub fn analyze(lines: &[Line]) -> Vec<Problem> {
    let mut analyzer = Analyzer::default();
    for line in lines {
        analyzer.push_line(&line.text);
    }
    analyzer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_carry_over_to_stack_traces() {
        let lines = classify(
            "[12:00:01] [main/INFO]: Loading 3 mods:\n\t- sodium 0.6\n[12:00:02] [Render thread/WARN]: odd\njava.lang.IllegalStateException: boom\n\tat a.b.C.d(C.java:1)\n[12:00:03] [main/DEBUG]: x\nplain",
        );
        let levels: Vec<Level> = lines.iter().map(|l| l.level).collect();
        assert_eq!(levels, [Level::Info, Level::Info, Level::Warn, Level::Error, Level::Error, Level::Debug, Level::Debug]);
        assert_eq!(lines[1].text, "    - sodium 0.6");
        let report = classify("java.lang.NullPointerException: x\n\tat a.B.c(B.java:1)\n\n-- System Details --");
        assert_eq!(report.iter().map(|l| l.level).collect::<Vec<_>>(), [Level::Error, Level::Error, Level::Other, Level::Other]);
    }

    #[test]
    fn spots_missing_mods_memory_and_crashes() {
        let text = "\t - Mod 'Calm Chunks' (calm-chunks) requires version 2.0.0 or later of mod 'Loom API' (loom-api), which is missing!\n\
                    \t - Mod 'Better Sprint' (better-sprint) requires any version of mod 'Loom API' (loom-api), which is missing!\n\
                    \t - Mod 'X' (x) requires any version of mod 'Config Screens' (config-screens), which is missing!\n\
                    java.lang.OutOfMemoryError: Java heap space\n\
                    Description: Rendering overlay\n\njava.lang.NullPointerException: sprite is null\n\
                    Suspected Mods: Ore Glow (ore-glow)";
        let problems = analyze(&classify(text));
        let kinds: Vec<&str> = problems.iter().map(|p| p.kind).collect();
        assert_eq!(kinds, ["missing_mod", "missing_mod", "out_of_memory", "crash", "suspected"]);
        assert_eq!(problems[0].action, Some(Action::InstallProject { project_id: "loom-api".into(), name: "Loom API".into() }));
        assert_eq!(problems[0].detail, "Calm Chunks needs it, but it isn't installed.");
        assert_eq!(problems[3].title, "The game crashed: Rendering overlay");
        assert!(problems[3].detail.starts_with("java.lang.NullPointerException"));
    }

    #[test]
    fn follows_a_growing_log_by_whole_lines() {
        let path = std::env::temp_dir().join(format!("ferro-log-{}.log", uuid::Uuid::new_v4().simple()));
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let first = read_path(&path, 0).unwrap();
        assert_eq!(first.lines.len(), 2);
        std::fs::write(&path, "one\ntwo\nthree\nfou").unwrap();
        let next = read_path(&path, first.end).unwrap();
        assert_eq!(next.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["three"]);
        std::fs::write(&path, "new run\n").unwrap();
        let restarted = read_path(&path, next.end).unwrap();
        assert_eq!((restarted.start, restarted.lines[0].text.as_str()), (0, "new run"));
        std::fs::remove_file(path).unwrap();
    }
}
