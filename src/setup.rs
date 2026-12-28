//! Sets a game up once so it starts from the app menu and/or Steam, and undoes that.
//!
//! Launch-time fixes go into the entry's command or Steam's launch options as plain settings,
//! so they work without gamefix. What was changed is recorded under ~/.local/share/gamefix/games/.

use crate::check::{Problem, PygameFont, Report};
use crate::proton::{self, Advice};
use crate::scan::Game;
use crate::steam::{self, Steam};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Outcome {
    pub done: Vec<String>,
    pub not_fixed: Vec<String>,
}

/// Where the game should be startable from.
pub struct Targets {
    pub menu: bool,
    pub steam: bool,
}

const BWRAP: &str = "/usr/bin/bwrap";

/// Shell code that adds to `"$@"` a bwrap command hiding the command line of every program
/// started as `/proc/self/exe` (Steam's and Chrome's helpers), which old Unity mistakes for
/// itself. Everything else, Steam included, stays visible: a private PID namespace hid Steam
/// too, so Steamworks games hung and Steam lost track of them. The helpers' numbers change, so
/// they are looked up at each launch, by one grep: Steam preloads its overlay into everything
/// a launch starts, and running a program or two per process took 30-40 s.
/// The pattern is written so grep doesn't match its own command line (it holds the pattern as
/// an argument, and is gone by the time bwrap starts: Ubuntu 24.04's bwrap 0.9 then stopped with
/// "Can't mkdir parents for /proc/<pid>/cmdline"); a helper gone meanwhile is skipped too.
/// `bwrap` is the bwrap to start (`menu_bwrap`, BWRAP for Steam); `extra` is shell code adding
/// more bwrap arguments after the root's.
fn hide_helpers(bwrap: &Path, extra: &str) -> String {
    format!("set -- \"$@\" {} --dev-bind / /;{extra} for f in $(grep -lzx '/proc/self/[e]xe' /proc/[0-9]*/cmdline 2>/dev/null); do [ -e $f ] && set -- \"$@\" --ro-bind /dev/null $f; done;", sh_word(&bwrap.display().to_string()))
}

/// Shell code for `hide_helpers` showing the game `fonts` as /usr/share/fonts/gamefix-arial: an
/// empty /usr/share/fonts with the real one's contents bound back in at launch (bwrap takes the
/// sources from the real root) and the folder beside them. Works with any bwrap; overlays
/// would need 0.10, and Ubuntu 24.04 has 0.9.
fn font_folder(fonts: &Path) -> String {
    format!(" set -- \"$@\" --tmpfs /usr/share/fonts; for f in /usr/share/fonts/*; do set -- \"$@\" --ro-bind \"$f\" \"$f\"; done; set -- \"$@\" --ro-bind {} /usr/share/fonts/gamefix-arial;", sh_word(&fonts.display().to_string()))
}

const STORE_VERSION: &str = "It's the Microsoft Store (Xbox app) version, which needs Microsoft's Gaming Services. Proton doesn't have them, so it usually stops as it starts. The game's version from another store (Steam, GOG, Epic) doesn't need them.";

const STEAM_OPEN: &str = "Steam is open. Close it first (Steam → Exit): it rewrites its game list when it quits, which would undo the change.";

/// The game's own folder in ~/.local/share/gamefix/libs, made and recorded the first time
/// (an empty one left from before counts as new, so undo removes it too).
fn game_libs(game: &Game, record: &mut Vec<String>) -> Result<PathBuf, String> {
    let dir = data_home().join("gamefix/libs").join(slug(&game.name));
    let line = format!("created-dir\t{}", dir.display());
    if fs::read_dir(&dir).map(|mut d| d.next().is_none()).unwrap_or(true) && !record.contains(&line) {
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        record.push(line);
    }
    Ok(dir)
}

pub(crate) fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
}

/// File-name-safe form of a game's name. Letters of any alphabet stay ("ᗢ" is a game), and a
/// name with nothing usable falls back to a number, so records never collide on an empty name.
pub fn slug(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() { c.to_lowercase().next().unwrap_or(c) } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    if s.is_empty() { format!("game-{:08x}", name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))) } else { s }
}

pub fn record_path(game: &Game) -> PathBuf {
    record_for(&game.name)
}

fn record_for(name: &str) -> PathBuf {
    data_home().join("gamefix/games").join(format!("{}.log", slug(name)))
}

/// The Wine prefixes (their `drive_c` folders) the Windows program `program` runs in, as far as
/// gamefix knows: what a record of its setup names (a prefix of its own, an installed game's,
/// a Steam shortcut's compatdata) and Steam's for a Steam game. A record is the program's when
/// it installed it or its app-menu entry starts it.
pub fn known_prefixes(program: &Path, root: &Path) -> Vec<PathBuf> {
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let me = real(program);
    let named = |text: &str| text.contains(&*program.to_string_lossy()) || text.contains(&*me.to_string_lossy());
    let steam = Steam::find();
    let mut found = Vec::new();
    let records = fs::read_dir(data_home().join("gamefix/games")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "log"));
    for record in records {
        let text = fs::read_to_string(&record).unwrap_or_default();
        let lines: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
        let mine = lines.iter().any(|f| match f.as_slice() {
            ["installed-game", _, exe, ..] => real(Path::new(exe)) == me,
            ["created", entry] if entry.ends_with(".desktop") => fs::read_to_string(entry).unwrap_or_default().lines().any(|l| l.starts_with("Exec=") && named(l)),
            _ => false,
        });
        if !mine {
            continue;
        }
        for f in &lines {
            match f.as_slice() {
                ["game-prefix", p] | ["installed-game", p, ..] => found.push(PathBuf::from(p)),
                ["steam-shortcut", id, ..] => found.extend(id.parse().ok().zip(steam.as_ref()).map(|(id, s)| s.prefix(root, id))),
                _ => {}
            }
        }
    }
    if let (Some(appid), Some(s)) = (steam::installed_app(root), &steam) {
        found.push(s.prefix(root, appid));
    }
    // umu's prefixes hold drive_c themselves (and `pfx -> .`), Steam's keep it under pfx.
    let mut drives: Vec<PathBuf> = found.iter().flat_map(|p| [p.join("drive_c"), p.join("pfx/drive_c")]).filter(|d| d.is_dir()).map(|d| real(&d)).collect();
    drives.sort();
    drives.dedup();
    drives
}

/// Whether a game named this has been set up (has a record).
pub fn set_up_as(name: &str) -> bool {
    record_for(name).exists()
}

/// Points what gamefix keeps about games at a folder that moved from `from` to `to` (a launcher
/// moved it; the files are already there): the records, the app-menu entries and install
/// notes they name, links into the folder (a game's library links), and the Steam shortcuts
/// gamefix added (Steam closed, if one has to change). Only whole paths change: "Woodo" never
/// matches "Woodo 2". Says what changed.
pub fn relocate(from: &Path, to: &Path) -> Result<Vec<String>, String> {
    let records: Vec<(PathBuf, String)> = fs::read_dir(data_home().join("gamefix/games"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "log"))
        .filter_map(|p| fs::read_to_string(&p).ok().map(|t| (p, t)))
        // The game's folder is often only in the entries a record lists (Exec, Path, X-Gamefix-Game).
        .filter(|(_, t)| {
            repoint(t, from, to, false) != *t
                || t.lines().filter_map(|l| l.strip_prefix("created\t")).filter(|p| p.ends_with(".desktop")).any(|p| fs::read_to_string(p).is_ok_and(|e| repoint(&e, from, to, true) != e))
        })
        .collect();
    let lines = |kind: &str| -> Vec<Vec<String>> {
        records.iter().flat_map(|(_, t)| t.lines().filter_map(|l| l.strip_prefix(kind)?.strip_prefix('\t').map(|r| r.split('\t').map(String::from).collect())).collect::<Vec<_>>()).collect()
    };
    let shortcuts: Vec<(u32, PathBuf)> = lines("steam-shortcut").into_iter().filter_map(|f| Some((f.first()?.parse().ok()?, PathBuf::from(f.get(1)?)))).collect();
    // Launch options are a command line: a path that now has a space gets quoted. Exe and
    // StartDir are already in double quotes, the icon is a plain path.
    let change = |key: &str, s: &str| if key.eq_ignore_ascii_case("LaunchOptions") { repoint_command(s, from, to, sh_word) } else { repoint(s, from, to, false) };
    let due: Vec<&(u32, PathBuf)> = shortcuts.iter().filter(|(id, file)| steam::edit_shortcut(file, *id, &change, false).unwrap_or(false)).collect();
    if !due.is_empty() && Steam::find().is_some_and(|s| s.running()) {
        return Err(STEAM_OPEN.into());
    }
    let mut done = Vec::new();
    for (id, file) in due {
        if steam::edit_shortcut(file, *id, &change, true)? {
            done.push(format!("Pointed its Steam shortcut at {}.", to.display()));
        }
    }
    let mut texts: Vec<PathBuf> = lines("created").into_iter().filter_map(|f| f.into_iter().next()).map(|p| PathBuf::from(repoint(&p, from, to, false))).filter(|p| p.extension().is_some_and(|x| x == "desktop")).collect();
    texts.extend(lines("installed-game").into_iter().filter_map(|f| f.into_iter().next()).map(|p| PathBuf::from(repoint(&p, from, to, false)).join(INSTALL_NOTE)));
    for file in texts {
        let Ok(text) = fs::read_to_string(&file) else { continue };
        let new = if file.extension().is_some_and(|x| x == "desktop") { repoint_entry(&text, from, to) } else { repoint(&text, from, to, false) };
        if new != text {
            let tmp = file.with_extension("gamefix-tmp");
            fs::write(&tmp, &new).and_then(|()| fs::rename(&tmp, &file)).map_err(|e| format!("{}: {e}", file.display()))?;
            done.push(format!("Pointed {} at {}.", file.display(), to.display()));
        }
    }
    // Links gamefix made, alone or in folders of its own (a game's libs/), into the old place.
    let mut links: Vec<PathBuf> = lines("created").into_iter().filter_map(|f| f.into_iter().next()).map(|p| PathBuf::from(repoint(&p, from, to, false))).collect();
    for dir in lines("created-dir").into_iter().filter_map(|f| f.into_iter().next()) {
        links.extend(fs::read_dir(repoint(&dir, from, to, false)).into_iter().flatten().flatten().map(|e| e.path()));
    }
    let mut relinked = 0;
    for link in links {
        let Ok(target) = fs::read_link(&link) else { continue };
        let new = repoint(&target.display().to_string(), from, to, false);
        if new != target.display().to_string() {
            fs::remove_file(&link).and_then(|()| std::os::unix::fs::symlink(&new, &link)).map_err(|e| format!("{}: {e}", link.display()))?;
            relinked += 1;
        }
    }
    if relinked > 0 {
        done.push(format!("Pointed {relinked} links at the new place."));
    }
    for (file, text) in &records {
        let tmp = file.with_extension("gamefix-tmp");
        fs::write(&tmp, repoint(text, from, to, false)).and_then(|()| fs::rename(&tmp, file)).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    let named = records.iter().filter(|(_, t)| repoint(t, from, to, false) != *t).count();
    if named > 0 {
        done.push(format!("Pointed {named} of gamefix's game records at {}.", to.display()));
    }
    Ok(done)
}

/// A command line (`quote`: `sh_word` for launch options, `exec_arg` for menu entries) with the
/// folder `from` replaced by `to` word by word, each changed word quoted again: a move into a
/// folder with a space ("Downloaded Games") left `--filesystem=/…/Downloaded Games/simant`
/// bare in SimAnt's Exec, which then started nothing.
fn repoint_command(text: &str, from: &Path, to: &Path, quote: fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut last = 0;
    for (start, end, value) in command_words(text) {
        let new = repoint(&value, from, to, false);
        if new != value {
            out.push_str(&text[last..start]);
            out.push_str(&quote(&new));
            last = end;
        }
    }
    out + &text[last..]
}

/// A desktop entry with `from` replaced by `to`: Exec lines (Lobby's kept copy of one too) as
/// command lines, the rest (Path, Icon, X-Gamefix-Game) as plain values. An Exec value is
/// escaped twice: as a string (`\\` for a backslash, `\s` a space ...), then as a command line
/// (double quotes, a backslash before `"`, `` ` ``, `$`, `\`); the words are read and quoted at
/// the command line's level, the string escaping undone first and done again after.
fn repoint_entry(text: &str, from: &Path, to: &Path) -> String {
    fn quote(arg: &str) -> String {
        if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.=+:,%".contains(c)) {
            return arg.to_string();
        }
        let mut out = String::from("\"");
        for c in arg.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out + "\""
    }
    let unescape = |v: &str| {
        let mut out = String::new();
        let mut chars = v.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        }
        out
    };
    let mut out: Vec<String> = text
        .lines()
        .map(|l| match l.split_once('=') {
            Some((key, value)) if key.ends_with("Exec") && !key.starts_with("Try") => {
                let command = unescape(value);
                let new = repoint_command(&command, from, to, quote);
                if new == command { l.to_string() } else { format!("{key}={}", new.replace('\\', "\\\\")) }
            }
            _ => repoint(l, from, to, false),
        })
        .collect();
    if text.ends_with('\n') {
        out.push(String::new());
    }
    out.join("\n")
}

/// `text` with the folder `from` replaced by `to` where it's a whole path or the start of one:
/// followed by "/", a quote, a tab, ":" or ";" (LD_LIBRARY_PATH, WINEDLLOVERRIDES), a line's
/// end. In command lines (`words`: menu entries, launch options) a space ends a path too, as in
/// an unquoted `WINEPREFIX=/a/pfx umu-run`, unless a folder beside it is named on with that
/// space ("Woodo" and "Woodo 2"). Both spellings of the home folder (/var/home is /home).
fn repoint(text: &str, from: &Path, to: &Path, words: bool) -> String {
    let from_text = from.display().to_string().trim_end_matches('/').to_string();
    let mut spellings = vec![from_text.clone()];
    if let Some(rest) = from_text.strip_prefix("/var/home/") {
        spellings.push(format!("/home/{rest}"));
    } else if let Some(rest) = from_text.strip_prefix("/home/") {
        spellings.push(format!("/var/home/{rest}"));
    }
    let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let siblings: Vec<String> = if words {
        fs::read_dir(from.parent().unwrap_or(Path::new("/"))).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.len() > name.len() && n.starts_with(&format!("{name} "))).collect()
    } else {
        Vec::new()
    };
    let to = to.display().to_string();
    let mut out = text.to_string();
    for old in spellings {
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find(&old) {
            let tail = &rest[i + old.len()..];
            // Not inside a longer path that merely contains it (/var/home/x when replacing /home/x).
            let before_ok = !rest[..i].ends_with(|c: char| c.is_alphanumeric() || c == '/' || c == '_' || c == '-' || c == '.');
            let space = words && tail.starts_with(' ') && !siblings.iter().any(|s| tail.starts_with(&s[name.len()..]));
            let ends = space || tail.chars().next().is_none_or(|c| matches!(c, '/' | '"' | '\'' | '\n' | '\t' | '\\' | ';' | ':' | '\0'));
            result.push_str(&rest[..i]);
            result.push_str(if ends && before_ok { &to } else { &old });
            rest = tail;
        }
        result.push_str(rest);
        out = result;
    }
    out
}

/// Steam, or for app-menu entries alone on a system without it, umu's folder of compatibility
/// tools in its place (`Steam::umu_only`): umu-run runs Windows games without Steam, with the
/// GE-Proton gamefix downloads there.
fn steam_or_umu(targets: &Targets) -> Result<Steam, String> {
    match Steam::find() {
        Some(steam) => Ok(steam),
        None if !targets.steam => Ok(Steam::umu_only(&data_home())),
        None => Err("Steam isn't installed, or nobody has logged in to it yet. Without Steam, set it up for the app menu (without --steam).".into()),
    }
}

/// The wrapper a game's record names (`wrapper\t<word>\t<word>...`), if any.
fn recorded_wrapper(record: &Path) -> Option<Vec<String>> {
    let text = fs::read_to_string(record).ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix("wrapper\t"))?;
    Some(line.split('\t').map(String::from).collect())
}

/// Puts a command in front of the game's app-menu entries (`Exec=<wrapper> env ...`), or takes
/// it away (None): a launcher's sandbox (lobby's `<lobby> sandbox <id> --`), switched on or off
/// long after setup. Recorded, so setting the game up again keeps it; undo needs nothing more
/// (the entries go). Steam shortcuts stay as they are.
pub fn set_wrapper(record: &Path, wrapper: Option<&[String]>) -> Result<(), String> {
    let text = fs::read_to_string(record).map_err(|_| "That game wasn't set up by gamefix.".to_string())?;
    if wrapper.is_some_and(|w| w.is_empty() || w.iter().any(|word| word.contains(['\t', '\n', '\r']))) {
        return Err("A wrapper is one or more words without tabs or line breaks.".into());
    }
    let quoted = |words: &[String]| words.iter().map(|w| exec_arg(w)).collect::<Vec<_>>().join(" ") + " ";
    let old = recorded_wrapper(record).map(|w| quoted(&w));
    let new = wrapper.map(quoted).unwrap_or_default();
    for line in text.lines() {
        let Some(entry) = line.strip_prefix("created\t").filter(|p| p.ends_with(".desktop")) else { continue };
        let Ok(content) = fs::read_to_string(entry) else { continue };
        let rewritten: String = content
            .lines()
            .map(|l| match l.strip_prefix("Exec=") {
                Some(exec) => format!("Exec={new}{}\n", old.as_deref().and_then(|o| exec.strip_prefix(o)).unwrap_or(exec)),
                None => format!("{l}\n"),
            })
            .collect();
        fs::write(entry, rewritten).map_err(|e| format!("{entry}: {e}"))?;
    }
    let mut lines: Vec<String> = text.lines().filter(|l| !l.starts_with("wrapper\t")).map(String::from).collect();
    if let Some(words) = wrapper {
        lines.push(format!("wrapper\t{}", words.join("\t")));
    }
    write_record(record, &lines)?;
    refresh_menu();
    Ok(())
}

/// Writes a setup's record, one change a line. A line break inside one (a file name from the
/// download can hold one) would start a line of its own, which undo would act on: refused.
fn write_record(file: &Path, record: &[String]) -> Result<(), String> {
    if let Some(line) = record.iter().find(|l| l.contains(['\n', '\r'])) {
        return Err(format!("A name has a line break in it, which gamefix can't record safely: {}", line.escape_debug()));
    }
    fs::write(file, record.iter().map(|l| format!("{l}\n")).collect::<String>()).map_err(|e| e.to_string())
}

/// A name in the game's folder with a line break in it, if any: gamefix records paths one a
/// line, so such a game is refused before anything changes.
fn line_break_name(game: &Game) -> Option<PathBuf> {
    let broken = |p: &Path| p.to_string_lossy().contains(['\n', '\r']);
    if broken(&game.root) {
        return Some(game.root.clone());
    }
    game.files.iter().map(|f| game.full(f)).find(|p| broken(p))
}

/// One argument of a desktop entry's Exec line, quoted by the spec's rules: inside double
/// quotes `"`, `` ` ``, `$` and `\` take a backslash, and string escaping then doubles every `\`.
pub fn exec_arg(arg: &str) -> String {
    let arg = arg.replace('%', "%%");
    if !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.=+:,".contains(c)) {
        return arg;
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' => out.push_str(&format!("\\\\{c}")),
            '\\' => out.push_str("\\\\\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Desktop entry string values can't hold newlines; the name and paths come from the game.
fn value(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', " ")
}

/// A Windows game's own icon, saved as a PNG in gamefix's icons folder for its menu entry and
/// Steam shortcut (recorded, so undo removes it); without one, the generic games icon.
fn windows_icon(game: &Game, program: &Path, record: &mut Vec<String>) -> String {
    let file = data_home().join("gamefix/icons").join(format!("{}.png", slug(&game.name)));
    let saved = crate::peicon::icon_png(program).is_some_and(|png| fs::create_dir_all(file.parent().unwrap()).and_then(|_| fs::write(&file, png)).is_ok());
    if !saved {
        return "applications-games".into();
    }
    record.push(format!("created\t{}", file.display()));
    file.display().to_string()
}

fn icon(game: &Game, main: &Path) -> String {
    let dir = game.root.join(main.parent().unwrap_or(Path::new("")));
    let stem = main.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let unity = dir.join(format!("{stem}_Data/Resources/UnityPlayer.png"));
    if unity.is_file() {
        return unity.display().to_string();
    }
    "applications-games".into()
}

pub fn setup(game: &Game, report: &Report, targets: &Targets) -> Result<Outcome, String> {
    if let Some(path) = line_break_name(game) {
        return Err(format!("A name in the game's folder has a line break in it, which gamefix can't record safely; rename it first: {}", path.display().to_string().escape_debug()));
    }
    // Before anything changes: setting a game up again undoes the last setup first.
    if let Some(Problem::Unfinished(files)) = report.problems.iter().find(|p| matches!(p, Problem::Unfinished(_))) {
        return Err(format!("This download isn't finished: {} isn't all there yet. Let it finish, then set it up again.", files[0].strip_prefix(&game.root).unwrap_or(&files[0]).display()));
    }
    // A shortcut in Flathub's Steam would start the game inside Steam's sandbox, without the
    // host's umu-run, runners and libraries the fixes use. Steam's own games still get theirs.
    if targets.steam && steam::installed_app(&game.root).is_none() && Steam::find().is_some_and(|s| s.is_flatpak()) {
        return Err("The only Steam here is the Flatpak one (from Flathub). A shortcut there starts the game inside Steam's sandbox, which can't reach what gamefix's fixes use (umu-run, runners, the game's libraries), so gamefix doesn't add shortcuts to it. Set it up for the app menu instead (without --steam).".into());
    }
    // A fix made before gamefix knew better goes; nothing new is made.
    if let Some(why) = &report.hands_off {
        // Another Proton is the one thing such a game may have (`switch_proton`): that stays.
        let record = fs::read_to_string(record_path(game)).unwrap_or_default();
        if record.lines().all(|l| l.starts_with("steam-compat\t")) {
            return Err(why.clone());
        }
        let mut done = undo(game)?;
        done.push(format!("Took back what gamefix had changed for it. {why}"));
        return Ok(Outcome { done, not_fixed: Vec::new() });
    }
    if record_path(game).exists() {
        if targets.steam && Steam::find().is_some_and(|s| s.running()) {
            return Err(STEAM_OPEN.into());
        }
        // A wrapper set on the entry (lobby's sandbox) stays through setting it up again.
        let wrapper = recorded_wrapper(&record_path(game));
        undo(game)?;
        // The report saw the game as the last setup left it: undo takes back the exec bit, the
        // converted launcher and case links, which this setup must then redo (Brownie Cove, set
        // up twice, got "Permission denied"). And before anything new is made: a runner's
        // setup undoing later removed the Python environment it had just installed.
        let system = crate::system::System::load();
        let mut fresh = crate::check::check(game, &system);
        // What a failed start showed (Lobby's log) holds for the fresh look too.
        if let Some(hint) = &report.hint {
            if fresh.apply_hint(game, &system, hint) {
                fresh.hint = Some(hint.clone());
            }
        }
        let outcome = setup(game, &fresh, targets)?;
        if let Some(words) = wrapper {
            set_wrapper(&record_path(game), Some(&words))?;
        }
        return Ok(outcome);
    }
    if report.problems.iter().any(|p| matches!(p, Problem::UnityDataMissing(_))) {
        return Err("The download lacks the game's data folder (see gamefix check): nothing to set up.".into());
    }
    if let Some(Problem::LinuxInstaller(file) | Problem::UdkInstaller(file) | Problem::RpgMakerPacked { file, .. }) = report.problems.iter().find(|p| matches!(p, Problem::LinuxInstaller(_) | Problem::UdkInstaller(_) | Problem::RpgMakerPacked { .. })) {
        return setup_unpacked(game, file, targets);
    }
    let Some((main, _)) = game.main() else {
        // A game another program runs: that program and the file to give it.
        let runner = report.problems.iter().find_map(|p| match p {
            Problem::Java { file, java: Some(java) } if file.extension().is_some_and(|e| e == "jar") => {
                let mut command = java_sound(vec![java.display().to_string(), "-jar".into()]);
                let mut setting = |s: String| {
                    command = match command[0].as_str() {
                        "env" => [vec!["env".into(), s], command[1..].to_vec()].concat(),
                        _ => [vec!["env".into(), s], command.clone()].concat(),
                    };
                };
                // Mesa reads the game's mismatched shaders as GLSL 1.30 (Aloisius); other drivers
                // ignore the setting.
                if crate::binary::jar_needs(&game.root.join(file)).shader.is_some() {
                    setting("force_glsl_version=130".into());
                }
                // A launcher inside the jar may start the game in a second `java` found on the
                // PATH (JarSplice: Dungeon Colony), which Homebrew's isn't on in menu entries.
                if let Some(dir) = java.parent().filter(|d| !matches!(d.to_str(), Some("/usr/bin" | "/bin"))) {
                    setting(format!("PATH={}:/usr/bin:/bin", dir.display()));
                }
                Some((command, file, "Java"))
            }
            // A Processing export's script runs plain `java`, which may be Homebrew's, off the
            // PATH menu entries get; and its exec bit is often lost.
            Problem::Java { file, java: Some(java) } => {
                let dir = java.parent().map(|d| d.display().to_string()).unwrap_or_default();
                Some((java_sound(vec!["env".into(), format!("PATH={dir}:/usr/bin:/bin"), "/bin/sh".into()]), file, "Java"))
            }
            Problem::Love { file, version, love: Some(love) } if !crate::check::old_love(version.as_deref()) => Some((love.clone(), file, "LÖVE")),
            // Flathub's Ruffle sees only the home folder; give it the game's folder too.
            Problem::Flash { file, ruffle: Some(ruffle) } => {
                let mut command = ruffle.clone();
                if command[0] == "flatpak" {
                    let dir = game.root.join(file).parent().map(|d| d.display().to_string()).unwrap_or_default();
                    command.insert(2, format!("--filesystem={dir}:ro"));
                }
                Some((command, file, "Ruffle"))
            }
            Problem::Tic { file, tic80: Some(tic80) } => {
                let mut command = tic80.clone();
                if command[0] == "flatpak" {
                    let dir = game.root.join(file).parent().map(|d| d.display().to_string()).unwrap_or_default();
                    command.insert(2, format!("--filesystem={dir}:ro"));
                }
                Some((command, file, "TIC-80"))
            }
            // Flathub's emulators see the game's folder (saves may go beside the image: mGBA's).
            Problem::Rom { file, console, emulator: Some(emulator) } => {
                let mut command = emulator.clone();
                if command[0] == "flatpak" {
                    let dir = game.root.join(file).parent().map(|d| d.display().to_string()).unwrap_or_default();
                    command.insert(2, format!("--filesystem={dir}"));
                }
                Some((command, file, crate::system::emulator_for(console).map_or("its emulator", |e| e.name)))
            }
            // ScummVM finds the game in its folder and starts it (`--auto-detect -p <folder>`).
            Problem::ScummVm { dir, scummvm: Some(scummvm) } => {
                let mut command = scummvm.clone();
                if command[0] == "flatpak" {
                    command.insert(2, format!("--filesystem={}:ro", game.root.join(dir).display()));
                }
                command.extend(["--auto-detect".to_string(), "-p".to_string()]);
                Some((command, dir, "ScummVM"))
            }
            // EasyRPG writes saves into the game's folder; Flathub's sees only the home folder.
            Problem::RpgMaker { dir, easyrpg: Some(easyrpg), .. } => {
                let mut command = easyrpg.clone();
                if command[0] == "flatpak" {
                    command.insert(2, format!("--filesystem={}", game.root.join(dir).display()));
                }
                command.push("--project-path".into());
                Some((command, dir, "EasyRPG Player"))
            }
            Problem::Mono { file, mono: Some(mono), .. } => Some((vec![mono.display().to_string()], file, "Mono")),
            // Flathub's DOSBox likewise, writable: DOS games keep their settings and saves in
            // their folder. Staging quits with the game; the original DOSBox needs -exit for that.
            Problem::Dos { file, dosbox: Some(dosbox) } => {
                let mut command = dosbox.clone();
                if command[0] == "flatpak" {
                    let dir = game.root.join(file).parent().map(|d| d.display().to_string()).unwrap_or_default();
                    command.insert(2, format!("--filesystem={dir}"));
                }
                command.push("-exit".into());
                Some((command, file, "DOSBox"))
            }
            _ => None,
        });
        // A game made for LÖVE 0.9 or 0.10: LÖVE's own build of that series, set up once.
        let old_love = report.problems.iter().find_map(|p| match p {
            Problem::Love { file, version: Some(v), .. } if crate::check::old_love(Some(v)) => crate::love::build_for(v).map(|b| (file, b)),
            _ => None,
        });
        let dotnet = report.problems.iter().find_map(|p| match p {
            Problem::Dotnet { file, version, .. } => Some((file, version)),
            _ => None,
        });
        let python = report.problems.iter().find_map(|p| match p {
            Problem::Python { file, v2: false, plan: Some(plan) } => Some((file, plan)),
            _ => None,
        });
        let disc = report.problems.iter().find_map(|p| match p {
            Problem::Disc { file, installer: Some(installer), .. } => Some(Installer::Disc { iso: game.root.join(file), inside: installer.clone() }),
            _ => None,
        });
        // A game another program runs comes first, as in the report: Tikotep's download carries
        // a 35 KB Windows .exe that only starts its jar.
        return match game.windows {
            _ if runner.is_some() => {
                let (command, file, name) = runner.unwrap();
                let mut extra = Extra::default();
                // The folder a Java game keeps its files in and may not make (Sheep Farm
                // Simulator); undo removes it only while it's still empty.
                if file.extension().is_some_and(|e| e == "jar") {
                    if let Some(dir) = crate::binary::jar_needs(&game.root.join(file)).home_dir {
                        let path = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(&dir);
                        if !path.exists() {
                            fs::create_dir(&path).map_err(|e| format!("Couldn't create {}: {e}", path.display()))?;
                            extra.record.push(format!("created-dir\t{}", path.display()));
                            extra.done.push(format!("Created ~/{dir}, the folder it keeps its files in."));
                        }
                    }
                }
                // A Mono game's native libraries: Steam's runtime for those it has, the others
                // fetched (Glanduff: SDL 1.2 from the runtime, libgdiplus from Fedora).
                let mut command = command;
                let mut not_fixed = Vec::new();
                if let Some(Problem::Mono { libs, .. }) = report.problems.iter().find(|p| matches!(p, Problem::Mono { mono: Some(_), .. })) {
                    let others: Vec<String> = libs.iter().filter(|(_, runtime)| !runtime).map(|(l, _)| l.clone()).collect();
                    let mut runtime = libs.iter().any(|(_, r)| *r);
                    if !others.is_empty() {
                        let dir = data_home().join("gamefix/libs").join(slug(&game.name));
                        if !dir.is_dir() {
                            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                            extra.record.push(format!("created-dir\t{}", dir.display()));
                        }
                        let fetched = crate::fetch::fetch(&others, 64, &dir);
                        extra.record.extend(fetched.files.iter().map(|f| format!("created\t{}", f.display())));
                        if !fetched.sources.is_empty() {
                            extra.done.push(format!("Fetched libraries the system lacks into ~/.local/share/gamefix/libs, from {} (at launch).", fetched.sources.join(", ")));
                            command = [vec!["env".into(), format!("LD_LIBRARY_PATH={}", dir.display())], command].concat();
                        }
                        if !fetched.missing.is_empty() {
                            not_fixed.push(format!("Libraries no Fedora, Debian or Ubuntu package has, which it may never use: {}.", fetched.missing.join(", ")));
                        }
                        runtime |= fetched.needs_runtime;
                    }
                    if let (true, Some(run)) = (runtime, &report.old_runtime) {
                        let at = if command[0] == "env" { 2 } else { 0 };
                        command.insert(at, run.display().to_string());
                        extra.done.push("Starts it with Steam's runtime for older games, which has missing libraries.".into());
                    }
                }
                let mut outcome = setup_runner(game, command, file, name, targets, extra)?;
                outcome.not_fixed.extend(not_fixed);
                Ok(outcome)
            }
            _ if old_love.is_some() => {
                let (file, build) = old_love.unwrap();
                let (command, note) = crate::love::runtime(build)?;
                let mut outcome = setup_runner(game, command, file, &format!("LÖVE {build}"), targets, Extra::default())?;
                outcome.done.splice(0..0, note);
                Ok(outcome)
            }
            _ if dotnet.is_some() => {
                let (file, version) = dotnet.unwrap();
                let (root, note) = crate::dotnet::runtime(version)?;
                let command = vec!["env".into(), format!("DOTNET_ROOT={}", root.display()), root.join("dotnet").display().to_string()];
                let mut outcome = setup_runner(game, command, file, &format!(".NET {}", crate::dotnet::channel(version)), targets, Extra::default())?;
                outcome.done.splice(0..0, note);
                Ok(outcome)
            }
            _ if python.is_some() => {
                let (file, plan) = python.unwrap();
                setup_python(game, file, plan, targets)
            }
            Some(i) => setup_windows(game, report, &game.files[i], targets),
            None if game.cd_installer.is_some() => setup_install(game, Installer::File(game.full(&game.files[game.cd_installer.unwrap()])), targets),
            None if disc.is_some() => setup_install(game, disc.unwrap(), targets),
            None if !report.installers.is_empty() => setup_install(game, Installer::File(game.root.join(&report.installers[0].0)), targets),
            None if report.problems.iter().any(|p| matches!(p, Problem::Disc { .. })) => Err("No installer was found on the disc image (see gamefix check).".into()),
            None if report.problems.iter().any(|p| matches!(p, Problem::Archive(_))) => Err("The game is still packed in an archive: unpack it, then set up the folder it makes.".into()),
            None if report.problems.iter().any(|p| matches!(p, Problem::Web(_))) => Err("It's a web game: play it on its itch.io page.".into()),
            None if report.problems.iter().any(|p| matches!(p, Problem::UnityWeb(_))) => Err("It's a Unity Web Player game, which nothing plays now (see gamefix check).".into()),
            None if report.problems.iter().any(|p| matches!(p, Problem::Source(..))) => Err("This is the game's source code: it has to be built first.".into()),
            None if report.problems.iter().any(|p| matches!(p, Problem::Package(_, "apk"))) => Err("It's an Android app; get the game's Linux or Windows download instead.".into()),
            None if report.problems.iter().any(|p| matches!(p, Problem::Package(..))) => Err("It's a package to install into the system; get the game's .tar.gz, .zip or AppImage download instead.".into()),
            None if runner_needed(report).is_some() => Err(runner_needed(report).unwrap()),
            None if game.alone.as_ref().is_some_and(|a| game.files.iter().any(|f| &f.path == a && matches!(f.binary, crate::binary::Binary::Script))) => Err("It's a script that starts something else: gamefix sets up games, not scripts. Set up the game it starts (its program or folder) instead.".into()),
            None => Err("No game program in this folder. If it's an installer, install the game first and set up the folder it installs to.".into()),
        };
    };
    if report.problems.iter().any(|p| matches!(p, Problem::WrongMachine(_))) {
        return Err("The program is built for a different processor; nothing can make it run here.".into());
    }
    // A text game runs in a terminal, which Steam doesn't open.
    let terminal = report.problems.iter().any(|p| matches!(p, Problem::Terminal { .. }));
    if terminal && targets.steam && !targets.menu {
        return Err("It's a text game that runs in a terminal, which Steam doesn't open: set it up for the app menu.".into());
    }
    let steam = if targets.steam && !terminal {
        let steam = Steam::find().ok_or("Steam isn't installed, or nobody has logged in to it yet.")?;
        if steam.running() {
            return Err(STEAM_OPEN.into());
        }
        Some(steam)
    } else {
        None
    };
    let program = game.full(main);
    // Launch-time settings, as (name, value).
    let mut env: Vec<(&str, String)> = Vec::new();
    // Whether to start it through hide_helpers, and what else bwrap does then.
    let mut use_bwrap = false;
    let mut bwrap_extra = String::new();
    // What those bwrap fixes said they do, taken back if the app menu can't have them.
    let mut bwrap_done: Vec<String> = Vec::new();
    // Steam's runtime for older games: Steam itself doesn't pass its libraries on to games.
    let mut old_runtime = None;
    // Libraries to load first, joined into one LD_PRELOAD.
    let mut preload: Vec<String> = Vec::new();
    let mut done = Vec::new();
    let mut not_fixed = Vec::new();
    let mut record = Vec::new();
    // Inside an AppImage only what's fixed at launch applies: the files there can't be changed.
    let inside = report.appimage.iter().flat_map(|(_, problems)| problems).filter(|p| {
        matches!(
            p,
            Problem::OwnLibstdcxx(Some(_)) | Problem::OwnHarfbuzz(_, Some(_), _) | Problem::Shadowed(.., Some(_)) | Problem::ExecStack(_) | Problem::DotnetIcu(_) | Problem::NwjsFonts(_) | Problem::OldPulse(_) | Problem::Alsa32(Some(_))
        )
    });
    // Arguments for the program itself, after it (Electron's --disable-gpu-sandbox).
    let mut game_args: Vec<String> = Vec::new();
    for problem in report.problems.iter().chain(inside) {
        match problem {
            Problem::OldElectron { electron, .. } => {
                game_args.push("--disable-gpu-sandbox".into());
                done.push(format!("Starts its Electron {electron} without the sandbox of its graphics process, which today's system calls stop (at launch)."));
            }
            Problem::NotExecutable(_) => {
                let mode = fs::metadata(&program).map_err(|e| e.to_string())?.permissions().mode();
                fs::set_permissions(&program, fs::Permissions::from_mode(mode | 0o111)).map_err(|e| e.to_string())?;
                record.push(format!("mode\t{:o}\t{}", mode & 0o7777, program.display()));
                done.push(format!("Marked {} as a program.", main.path.display()));
            }
            Problem::ExecStack(_) => {
                env.push(("GLIBC_TUNABLES", "glibc.rtld.execstack=2".into()));
                done.push("Lets its libraries that ask for an executable stack load (at launch).".into());
            }
            Problem::MissingFolders(_, folders) => {
                for folder in folders {
                    let path = game.root.join(folder);
                    fs::create_dir(&path).map_err(|e| format!("Couldn't create {}: {e}", path.display()))?;
                    record.push(format!("created-dir\t{}", path.display()));
                }
                done.push(format!("Created the folders its config names that the download lacks ({}).", folders.iter().map(|f| f.display().to_string()).collect::<Vec<_>>().join(", ")));
            }
            Problem::WindowsLineEndings(p) => {
                // The original goes outside the game's folder, where it would count as a script.
                let script = game.root.join(p);
                let text = fs::read(&script).map_err(|e| e.to_string())?;
                let backups = data_home().join("gamefix/backups").join(slug(&game.name));
                if !backups.is_dir() {
                    fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
                    record.push(format!("created-dir\t{}", backups.display()));
                }
                let backup = backups.join(p.file_name().unwrap_or_default());
                fs::copy(&script, &backup).map_err(|e| e.to_string())?;
                let fixed: Vec<u8> = text.iter().enumerate().filter(|&(i, &b)| !(b == b'\r' && text.get(i + 1) == Some(&b'\n'))).map(|(_, &b)| b).collect();
                fs::write(&script, fixed).map_err(|e| e.to_string())?;
                record.push(format!("replaced\t{}\t{}", backup.display(), script.display()));
                done.push(format!("Converted {} to Linux line endings (the original is kept in ~/.local/share/gamefix/backups).", p.display()));
            }
            Problem::SymbolClash(clashes) => {
                let paths: Vec<String> = Problem::preload(clashes).iter().map(|p| game.root.join(p).display().to_string()).collect();
                // LD_PRELOAD splits on spaces and colons, so such paths can't be listed in it.
                if paths.iter().any(|p| p.contains([' ', ':'])) {
                    not_fixed.push("Libraries getting the wrong functions: the game's path has a space or colon, which the fix can't handle; move the game to a folder without them.".into());
                } else {
                    preload.extend(paths);
                    done.push("Makes its libraries load first so they get their own functions (at launch).".into());
                }
            }
            Problem::OwnLibstdcxx(Some(path)) => {
                preload.push(path.clone());
                done.push("Loads the system's C++ library first, so the graphics driver doesn't crash the game (at launch).".into());
            }
            Problem::BundledLibstdcxx(Some(path)) => {
                preload.push(path.clone());
                done.push("Loads the system's C++ library first, so the graphics driver can load (at launch).".into());
            }
            Problem::DotnetRuntime(version) => match crate::dotnet::runtime(version) {
                Ok((root, note)) => {
                    env.push(("DOTNET_ROOT", root.display().to_string()));
                    done.extend(note);
                    done.push("Starts it with that .NET runtime (DOTNET_ROOT, at launch).".into());
                }
                Err(e) => not_fixed.push(e),
            },
            Problem::PygameMp3 { sdl20 } => {
                let dir = game_libs(game, &mut record)?;
                let mut files = Vec::new();
                let sdl = if *sdl20 { crate::fetch::fetch_debian("libSDL2-2.0.so.0", "bullseye", 64, &dir, &mut files) } else { None };
                let fetched = crate::fetch::fetch(&["libSDL2_mixer-2.0.so.0".to_string()], 64, &dir);
                files.extend(fetched.files);
                record.extend(files.iter().map(|f| format!("created\t{}", f.display())));
                let sources = fetched.sources.into_iter().chain(sdl.map(|s| format!("with {s}"))).collect::<Vec<_>>();
                let mixer = dir.join("libSDL2_mixer-2.0.so.0");
                if mixer.exists() && (!*sdl20 || dir.join("libSDL2-2.0.so.0").exists()) {
                    preload.push(mixer.display().to_string());
                    if !env.iter().any(|(k, _)| *k == "LD_LIBRARY_PATH") {
                        env.push(("LD_LIBRARY_PATH", dir.display().to_string()));
                    }
                    done.push(format!("Fetched a newer SDL_mixer, which plays MP3 ({}), into ~/.local/share/gamefix/libs, and loads it first (at launch).", sources.join(" ")));
                } else {
                    not_fixed.push(format!("Its MP3 music: a newer SDL_mixer{} couldn't be fetched (no network?).", if *sdl20 { " and SDL 2.0" } else { "" }));
                }
            }
            Problem::AllegroWebp(_) => {
                let dir = game_libs(game, &mut record)?;
                let fetched = crate::fetch::fetch(&["liballegro_image.so.5.2".to_string()], 64, &dir);
                record.extend(fetched.files.iter().map(|f| format!("created\t{}", f.display())));
                let image = dir.join("liballegro_image.so.5.2");
                if image.exists() {
                    // Only the add-on goes first; what it needs comes from the game's folders
                    // (its RPATH), then this one.
                    preload.push(image.display().to_string());
                    if !env.iter().any(|(k, _)| *k == "LD_LIBRARY_PATH") {
                        env.push(("LD_LIBRARY_PATH", dir.display().to_string()));
                    }
                    done.push(format!("Fetched an Allegro image add-on that reads WebP ({}) into ~/.local/share/gamefix/libs, and loads it first (at launch).", fetched.sources.join(", ")));
                } else {
                    not_fixed.push("Its WebP images: Fedora's Allegro image add-on couldn't be fetched (no network?).".into());
                }
            }
            Problem::BundledLibstdcxx(None) => not_fixed.push("Its bundled C++ library: the system's libstdc++.so.6 to preload wasn't found.".into()),
            Problem::OwnHarfbuzz(_, Some(path), false) => {
                preload.push(path.clone());
                done.push("Loads the system's HarfBuzz first, so its text libraries don't get the game's old copy (at launch).".into());
            }
            Problem::OwnHarfbuzz(_, Some(path), true) => {
                preload.push(path.clone());
                done.push("Loads the old pango from Steam's runtime, which doesn't use the game's old HarfBuzz (at launch).".into());
            }
            Problem::Shadowed(copy, user, _, Some(path)) => {
                preload.push(path.clone());
                let name = copy.file_name().unwrap_or_default().to_string_lossy();
                done.push(format!("Loads the system's newer {name} instead of the game's old one, so the system's {user} gets what it needs (at launch)."));
            }
            Problem::Shadowed(_, _, _, None) => not_fixed.push("An old library the game brings: the system's copy to preload wasn't found.".into()),
            Problem::OwnHarfbuzz(_, None, false) => not_fixed.push("Its built-in HarfBuzz: the system's libharfbuzz.so.0 to preload wasn't found.".into()),
            Problem::OwnHarfbuzz(_, None, true) => not_fixed.push("Its built-in HarfBuzz: Steam's runtime, whose old pango avoids it, wasn't found.".into()),
            Problem::OwnLibstdcxx(None) => not_fixed.push("Its built-in C++ library: the system's libstdc++.so.6 to preload wasn't found.".into()),
            Problem::UnityResolution(Some(run)) => {
                if old_runtime.is_none() {
                    old_runtime = Some(run.clone());
                }
                done.push("Starts it with Steam's runtime for older games, whose GTK 2 lets Unity's resolution window open (it started at 1x1 without).".into());
            }
            Problem::UnityResolution(None) => not_fixed.push("Unity's resolution window needs GTK 2, which only Steam's runtime has here: install Steam, then set it up again.".into()),
            Problem::Sdl2Mix(path) => {
                preload.push(path.clone());
                done.push("Loads the runtime's own SDL2, to match its SDL2 add-ons (at launch).".into());
            }
            Problem::DotnetIcu(_) => {
                env.push(("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1".into()));
                done.push("Lets its old .NET start without the ICU library (at launch).".into());
            }
            Problem::DotnetStatic(files) => {
                let dir = game.full(main).parent().map(Path::to_path_buf).unwrap_or_else(|| game.root.clone());
                for name in files {
                    let file = dir.join(name);
                    if !file.exists() {
                        fs::write(&file, b"").map_err(|e| e.to_string())?;
                        record.push(format!("created\t{}", file.display()));
                    }
                }
                done.push(format!("Made empty stand-ins for the {} static librar{} its .NET list names but the download left out.", files.len(), if files.len() == 1 { "y" } else { "ies" }));
            }
            Problem::PygameFont { missing: Some(_), font: None, .. } => not_fixed.push("Its fonts: pygame's default font is missing too, and there's no TrueType font on this system to stand in for it.".into()),
            Problem::PygameFont { program, missing, font } => {
                // The original goes outside the game's folder, like a replaced launcher.
                let file = game.root.join(program);
                let mut bytes = fs::read(&file).map_err(|e| e.to_string())?;
                crate::binary::bundle_without_pkg_resources(&mut bytes).map_err(|e| format!("Couldn't change {}: {e}", file.display()))?;
                let stand_in = match font {
                    Some(f) if missing.is_some() => Some((fs::read(f).map_err(|e| e.to_string())?, f.file_name().unwrap_or_default().to_string_lossy().into_owned())),
                    _ => None,
                };
                if let (Some(PygameFont::Bundle), Some((content, _))) = (missing, &stand_in) {
                    bytes = crate::binary::bundle_with(&bytes, &format!("pygame/{}", crate::check::PYGAME_FONT), content).map_err(|e| format!("Couldn't change {}: {e}", file.display()))?;
                }
                let backups = data_home().join("gamefix/backups").join(slug(&game.name));
                if !backups.is_dir() {
                    fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
                    record.push(format!("created-dir\t{}", backups.display()));
                }
                let backup = backups.join(file.file_name().unwrap_or_default());
                fs::copy(&file, &backup).map_err(|e| e.to_string())?;
                fs::write(&file, bytes).map_err(|e| e.to_string())?;
                record.push(format!("replaced\t{}\t{}", backup.display(), file.display()));
                done.push("Hid pkg_resources from the program's Python, so pygame opens its font file itself (the original program is kept in ~/.local/share/gamefix/backups).".into());
                match (missing, stand_in) {
                    (Some(PygameFont::Bundle), Some((_, name))) => done.push(format!("Packed a stand-in for pygame's missing default font ({name}) into the program.")),
                    (Some(PygameFont::Folder(dir)), Some((content, name))) => {
                        let target = game.root.join(dir).join(crate::check::PYGAME_FONT);
                        fs::write(&target, content).map_err(|e| e.to_string())?;
                        record.push(format!("created\t{}", target.display()));
                        done.push(format!("Added a stand-in for pygame's missing default font ({name}) to its pygame folder."));
                    }
                    _ => {}
                }
            }
            Problem::MissingLibs { bits, libs, later, in_old_runtime, misplaced } => {
                if let Some(run) = report.old_runtime.as_ref().filter(|_| !in_old_runtime.is_empty()) {
                    old_runtime = Some(run.clone());
                    done.push("Starts it with Steam's runtime for older games, which has missing libraries.".into());
                }
                // Just the libraries the system lacks, linked into a folder of their own: putting
                // the game's folders on LD_LIBRARY_PATH would put everything else in them first
                // too (Liberation Circuit's bundle holds its own glibc and an old libpulse).
                // Ones nothing here has are fetched there from Fedora's or Debian's packages.
                // Also what only plugins need: with the game's own folders first on the path, a
                // bundled library may load at start after all (Because's SDL needs libcaca).
                let others: Vec<String> = libs.keys().chain(later.keys()).filter(|l| !in_old_runtime.contains(*l) && !misplaced.contains_key(*l)).cloned().collect();
                let links = data_home().join("gamefix/libs").join(slug(&game.name));
                // LD_LIBRARY_PATH splits on colons.
                if (!misplaced.is_empty() || !others.is_empty()) && links.display().to_string().contains(':') {
                    not_fixed.push("Libraries the game needs: the home folder's path has a colon, which the fix can't handle.".into());
                } else if !misplaced.is_empty() || !others.is_empty() {
                    // An empty one left from before counts as new, so undo removes it too.
                    let new_dir = fs::read_dir(&links).map(|mut d| d.next().is_none()).unwrap_or(true);
                    fs::create_dir_all(&links).map_err(|e| e.to_string())?;
                    // Before what goes in it: undo goes backwards, so the folder is empty by then.
                    if new_dir {
                        record.push(format!("created-dir\t{}", links.display()));
                    }
                    for (lib, dir) in misplaced {
                        let link = links.join(lib);
                        let _ = fs::remove_file(&link);
                        // An unversioned name a game loads itself (LuaJIT's ffi.load "GLEW") points
                        // to the versioned copy it ships (libGLEW.so.1.11).
                        let dir = game.root.join(dir);
                        let target = Some(dir.join(lib)).filter(|t| t.exists()).or_else(|| {
                            fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&format!("{lib}."))))
                        });
                        std::os::unix::fs::symlink(target.unwrap_or(dir.join(lib)), &link).map_err(|e| e.to_string())?;
                        record.push(format!("created\t{}", link.display()));
                    }
                    if !misplaced.is_empty() {
                        done.push("Points Linux to the libraries the game ships itself (at launch, through links in ~/.local/share/gamefix/libs).".into());
                    }
                    if !others.is_empty() {
                        let fetched = crate::fetch::fetch(&others, *bits, &links);
                        record.extend(fetched.files.iter().map(|f| format!("created\t{}", f.display())));
                        if !fetched.sources.is_empty() {
                            done.push(format!("Fetched libraries the system lacks into ~/.local/share/gamefix/libs, from {} (at launch).", fetched.sources.join(", ")));
                        }
                        if !fetched.missing.is_empty() {
                            not_fixed.push(format!("Missing libraries no Fedora, Debian or Ubuntu package has: {}.", fetched.missing.join(", ")));
                        }
                        if fetched.needs_runtime && old_runtime.is_none() {
                            if let Some(run) = &report.old_runtime {
                                old_runtime = Some(run.clone());
                                done.push("Starts it with Steam's runtime for older games, which has libraries the fetched ones need.".into());
                            }
                        }
                    }
                    if fs::read_dir(&links).map(|mut d| d.next().is_some()).unwrap_or(false) && !env.iter().any(|(k, _)| *k == "LD_LIBRARY_PATH") {
                        env.push(("LD_LIBRARY_PATH", links.display().to_string()));
                    } else if new_dir && fs::remove_dir(&links).is_ok() {
                        record.retain(|r| r != &format!("created-dir\t{}", links.display()));
                    }
                }
            }
            Problem::UnitySingleInstance => {
                if Path::new(BWRAP).is_file() {
                    use_bwrap = true;
                    bwrap_done.push("Hides the browser helpers it would mistake for itself (at launch).".into());
                } else {
                    not_fixed.push("Old Unity \"Player is already running\": needs bwrap, which isn't installed. If it happens, close Steam before starting.".into());
                }
            }
            Problem::UnityShaders(n) => done.push(format!("Nothing to change for its first start, which stays black for a while (maybe minutes) while the graphics driver compiles its {n} shaders; the driver keeps them, so later starts are quick.")),
            Problem::UnityFont(_) => match arial_fonts() {
                Ok(_) if !Path::new(BWRAP).is_file() => not_fixed.push("Its text: the fix needs bwrap, which isn't installed.".into()),
                Ok(dir) => {
                    use_bwrap = true;
                    bwrap_extra.push_str(&font_folder(&dir));
                    bwrap_done.push("Shows it a copy of Liberation Sans named Arial in /usr/share/fonts, so its text appears (at launch).".into());
                }
                Err(e) => not_fixed.push(format!("Its text: {e}")),
            },
            // The entry's Terminal=true is handled above.
            Problem::Terminal { old_curses } => {
                if *old_curses {
                    env.push(("TERM", "xterm".into()));
                    done.push("Tells its old ncurses the terminal is a plain xterm, a description it can read (at launch).".into());
                }
            }
            Problem::UnityH264(_) => not_fixed.push("Its H.264 videos: Unity's Linux player can't play them; the Windows download with Proton can.".into()),
            Problem::WrongCase(files) => {
                let mut made = 0;
                for (file, wanted) in files {
                    let link = file.with_file_name(wanted);
                    if link.symlink_metadata().is_err() && std::os::unix::fs::symlink(file.file_name().unwrap_or_default(), &link).is_ok() {
                        record.push(format!("created\t{}", link.display()));
                        made += 1;
                    }
                }
                done.push(format!("Added {made} link{} under the names the game asks for, whose upper/lower case differs from its files' (Windows doesn't mind, Linux does).", if made == 1 { "" } else { "s" }));
            }
            Problem::NwjsFonts(_) => {
                env.push(("FONTCONFIG_FILE", plain_fonts()?.display().to_string()));
                done.push("Gives its NW.js a plain font list it can read (at launch; the first start takes longer).".into());
            }
            Problem::Alsa32(Some((pcm, ctl))) => {
                env.push(("ALSA_CONFIG_PATH", alsa_pulse32(pcm, ctl)?));
                done.push("Sends its 32-bit ALSA sound through Steam's runtime's PulseAudio plugin (at launch).".into());
            }
            Problem::JavaSound(plugin) => {
                env.push(("ALSA_CONFIG_PATH", java_sound_conf(plugin)?));
                done.push("Sends its Java's own sound to PipeWire (at launch).".into());
            }
            Problem::OldPulse(server) => {
                env.push(("PULSE_SERVER", server.clone()));
                done.push("Tells its old PulseAudio library where the sound server is (at launch).".into());
            }
            Problem::Alsa32(None) => not_fixed.push("Its 32-bit ALSA sound: needs Steam's runtime (install Steam), which has a plugin that works.".into()),
            Problem::KickFiles(files) => not_fixed.push(format!("Its missing Mono files ({}): only the developer can add them; the .exe with Proton works.", files.join(", "))),
            Problem::FnaLibs(libs) => not_fixed.push(format!("Its missing native libraries ({}): get FNA's fnalibs, or use the Windows download with Proton.", libs.join(", "))),
            Problem::NoLinuxBuild | Problem::UnityDataMissing(_) | Problem::LinuxInstaller(_) | Problem::UdkInstaller(_) | Problem::Unfinished(_) | Problem::OwnWindowsDlls(_) | Problem::StoreVersion | Problem::GamepadCrash(_) | Problem::UmuBlocked | Problem::MissingWindowsParts(_) | Problem::Source(..) | Problem::Web(_) | Problem::UnityWeb(_) | Problem::Damaged(_) | Problem::Package(..) | Problem::Flash { .. } | Problem::Tic { .. } | Problem::Rom { .. } | Problem::ScummVm { .. } | Problem::Mono { .. } | Problem::Dotnet { .. } | Problem::RpgMaker { .. } | Problem::RpgMakerPacked { .. } | Problem::RgssRtp(_) | Problem::Dos { .. } | Problem::Disc { .. } | Problem::CdFiles { .. } | Problem::Protected { .. } | Problem::Archive(_) | Problem::WrongMachine(_) | Problem::Love { .. } | Problem::Python { .. } | Problem::Java { .. } => {}
        }
    }
    if !preload.is_empty() {
        env.push(("LD_PRELOAD", preload.join(":")));
    }
    if report.pyinstaller && !env.iter().any(|(k, _)| *k == "GLIBC_TUNABLES") {
        env.push(("GLIBC_TUNABLES", "glibc.rtld.execstack=2".into()));
        done.push("Lets its packed libraries load even if they ask for an executable stack (at launch, in case).".into());
    }
    // What a packed program needs can't be read; the runtime only fills gaps, so it's safe.
    if report.packed && old_runtime.is_none() {
        if let Some(run) = &report.old_runtime {
            old_runtime = Some(run.clone());
            done.push("Starts it with Steam's runtime for older games, in case it needs libraries this system dropped (it's packed, so they can't be read).".into());
        }
    }
    // The developer's launcher script (see Game::launcher); else the program.
    let mut start = game.launcher().map(|l| game.full(l)).unwrap_or_else(|| program.clone());
    // A launcher that replaces LD_LIBRARY_PATH would drop the folder set here, or Steam's
    // runtime's (The Fate of Marcus' `run`: `LD_LIBRARY_PATH=:./lib64`, libFLAC.so.8 then not
    // found): start the program itself then, from the launcher's folder, with the game's
    // libraries the launcher pointed it to linked into that folder, only those the system lacks;
    // its whole folder first would hide newer system ones (Because's old libogg broke the
    // system's libsndfile).
    let mut launcher_dir = None;
    if start != program && crate::binary::sets_library_path(&start) && !crate::binary::keeps_library_path(&start) && (env.iter().any(|(k, _)| *k == "LD_LIBRARY_PATH") || old_runtime.is_some()) {
        let links = data_home().join("gamefix/libs").join(slug(&game.name));
        if !report.launcher_libs.is_empty() && !env.iter().any(|(k, _)| *k == "LD_LIBRARY_PATH") {
            if !links.is_dir() {
                fs::create_dir_all(&links).map_err(|e| e.to_string())?;
                record.push(format!("created-dir\t{}", links.display()));
            }
            env.push(("LD_LIBRARY_PATH", links.display().to_string()));
        }
        for (lib, dir) in &report.launcher_libs {
            let link = links.join(lib);
            if link.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(game.root.join(dir).join(lib), &link).map_err(|e| e.to_string())?;
                record.push(format!("created\t{}", link.display()));
            }
        }
        launcher_dir = start.parent().map(Path::to_path_buf);
        start = program.clone();
    }
    if start != program {
        let mode = fs::metadata(&start).map_err(|e| e.to_string())?.permissions().mode();
        if mode & 0o100 == 0 {
            fs::set_permissions(&start, fs::Permissions::from_mode(mode | 0o111)).map_err(|e| e.to_string())?;
            record.push(format!("mode\t{:o}\t{}", mode & 0o7777, start.display()));
        }
        done.push(format!("Starts it through its own launcher script, {}.", start.file_name().unwrap_or_default().to_string_lossy()));
    }
    // An Exodus bundle's program sits deep inside it; the launcher link at its top is meant to
    // be started from there, next to the game's data (Liberation Circuit).
    let exodus_top = start.ancestors().find(|d| d.join("exodus/bundles").is_dir() && start.starts_with(d.join("exodus")));
    let workdir = exodus_top.or(launcher_dir.as_deref()).or(start.parent()).unwrap_or(&game.root);
    let icon = icon(game, &main.path);

    // Steam's shortcuts get the system's bwrap: Ubuntu's rule for Steam carries over to what
    // Steam starts. The app menu's may be blocked there (`proton::menu_bwrap`).
    let wrap = use_bwrap.then(|| hide_helpers(Path::new(BWRAP), &bwrap_extra));
    let menu_wrap = match use_bwrap && targets.menu {
        true => match crate::proton::menu_bwrap() {
            Some(bwrap) => Some(hide_helpers(&bwrap, &bwrap_extra)),
            None => {
                let what: Vec<&str> = bwrap_done.iter().map(|d| if d.starts_with("Hides") { "The fix for old Unity's \"Player is already running\"" } else { "The fix for its text" }).collect();
                let steam = if targets.steam { " (the Steam shortcut has it: Steam's rule covers it)" } else { "" };
                not_fixed.push(format!("{} can't work from the app menu{steam}: {} bwrap, which this system's AppArmor (Ubuntu) stops. Run \"gamefix allow-sandbox\" once (it asks for your password), then set the game up again. Until then the menu entry starts it without.", what.join(" and ").replacen(" and The", " and the", 1), if what.len() > 1 { "they use" } else { "it uses" }));
                if !targets.steam {
                    bwrap_done.clear();
                }
                None
            }
        },
        false => None,
    };
    done.extend(bwrap_done);
    if targets.menu {
        let mut exec = Vec::new();
        if !env.is_empty() {
            exec.push("env".to_string());
            exec.extend(env.iter().map(|(k, v)| exec_arg(&format!("{k}={v}"))));
        }
        if let Some(run) = &old_runtime {
            exec.push(exec_arg(&run.display().to_string()));
        }
        if let Some(wrap) = &menu_wrap {
            exec.extend(["sh", "-c", &format!("{wrap} exec \"$@\" \"$0\"")].map(exec_arg));
        }
        exec.push(exec_arg(&start.display().to_string()));
        exec.extend(game_args.iter().map(|a| exec_arg(a)));
        let entry = write_entry(game, &exec, workdir, &icon, terminal)?;
        record.push(format!("created\t{}", entry.display()));
        done.push(format!("Added \"{}\" to the app menu, under Games{}.", game.name, if terminal { " (it opens in a terminal)" } else { "" }));
    }
    if terminal && targets.steam {
        not_fixed.push("Not added to Steam: it's a text game that runs in a terminal, which Steam doesn't open.".into());
    }

    if let (Some(steam), Some(appid)) = (&steam, steam::installed_app(&game.root)) {
        // A Steam game: its own launch options, keeping whatever was there.
        let file = steam.localconfig();
        let previous = steam::launch_options(&file, appid)?;
        let options = with_game_args(native_options(&env, old_runtime.as_deref(), wrap.as_deref(), previous.as_deref().unwrap_or("")), &game_args);
        if options != previous.clone().unwrap_or_default() {
            steam::set_launch_options(&file, appid, Some(&options))?;
            let previous = previous.map_or("-".to_string(), |p| format!("={p}"));
            record.push(format!("steam-launch\t{appid}\t{}\t{previous}", file.display()));
            done.push(format!("Set its launch options in Steam: {options}"));
        }
    } else if let Some(steam) = &steam {
        let file = steam.shortcuts();
        let shortcut = steam::Shortcut {
            name: &game.name,
            exe: &start,
            start_dir: workdir,
            icon: if icon.starts_with('/') { &icon } else { "" },
            launch_options: &with_game_args(native_options(&env, old_runtime.as_deref(), wrap.as_deref(), ""), &game_args),
        };
        let appid = steam::add_shortcut(&file, &shortcut)?;
        record.push(format!("steam-shortcut\t{appid}\t{}", file.display()));
        done.push(format!("Added \"{}\" to Steam as a non-Steam game.", game.name));
    }

    let record_file = record_path(game);
    fs::create_dir_all(record_file.parent().unwrap()).map_err(|e| e.to_string())?;
    write_record(&record_file, &record)?;
    if targets.menu {
        refresh_menu();
    }
    Ok(Outcome { done, not_fixed })
}

/// A program from Flathub that runs a kind of game nothing on the system runs.
pub struct Runner {
    pub name: &'static str,
    pub app: &'static str,
}

/// The Flathub program this game needs and lacks, if setup has nothing else to start it with
/// (no Linux program, no Windows one, no other runner installed). Installing it is the
/// caller's to offer: it asks first.
pub fn missing_runner(game: &Game, report: &Report) -> Option<Runner> {
    // A ScummVM game's folder may carry GOG's Windows ScummVM or the DOS program.
    let scummvm = report.problems.iter().any(|p| matches!(p, Problem::ScummVm { .. }));
    if game.main().is_some() || (game.windows.is_some() && !scummvm) {
        return None;
    }
    let runnable = report.problems.iter().any(|p| match p {
        Problem::Java { java, .. } => java.is_some(),
        Problem::Love { love, version, .. } => love.is_some() || crate::check::old_love(version.as_deref()),
        Problem::Flash { ruffle, .. } => ruffle.is_some(),
        Problem::Tic { tic80, .. } => tic80.is_some(),
        Problem::Rom { emulator, .. } => emulator.is_some(),
        Problem::ScummVm { scummvm, .. } => scummvm.is_some(),
        Problem::RpgMaker { easyrpg, .. } => easyrpg.is_some(),
        Problem::Mono { mono, .. } => mono.is_some(),
        Problem::Dos { dosbox, .. } => dosbox.is_some(),
        _ => false,
    });
    if runnable {
        return None;
    }
    report.problems.iter().find_map(|p| match p {
        Problem::Love { love: None, .. } => Some(Runner { name: "LÖVE", app: "org.love2d.love2d" }),
        Problem::Flash { ruffle: None, .. } => Some(Runner { name: "Ruffle", app: "rs.ruffle.Ruffle" }),
        Problem::Tic { tic80: None, .. } => Some(Runner { name: "TIC-80", app: "com.tic80.TIC_80" }),
        Problem::Rom { emulator: None, console, .. } => crate::system::emulator_for(console).map(|e| Runner { name: e.name, app: e.app }),
        Problem::ScummVm { scummvm: None, .. } => Some(Runner { name: "ScummVM", app: "org.scummvm.ScummVM" }),
        Problem::RpgMaker { easyrpg: None, .. } => Some(Runner { name: "EasyRPG Player", app: "org.easyrpg.player" }),
        Problem::Dos { dosbox: None, .. } => Some(Runner { name: "DOSBox Staging", app: "io.github.dosbox-staging" }),
        _ => None,
    })
}

/// The Java to download for a Java game when none on the system fits it (None: one does, or
/// it isn't a Java game). Asking first is the caller's part, as for Flathub runners. 11 for
/// Nashorn and LWJGL 3 before 3.1, 21 for applets and Processing (the versions tested with
/// them), else 25, the newest long-term one, or the version its classes are built for when
/// that's newer (`JarNeeds::java_range`).
pub fn missing_java(game: &Game, report: &Report) -> Option<u32> {
    let (file, java) = report.problems.iter().find_map(|p| if let Problem::Java { file, java } = p { Some((file, java)) } else { None })?;
    let (want, min, max) = if file.extension().is_some_and(|e| e == "jar") { crate::binary::jar_needs(&game.root.join(file)).java_range() } else { (21, 8, 25) };
    // A Java the game brings (Processing's java/, install4j's jre/) is the one it was made with.
    let fits = java.as_ref().is_some_and(|j| j.starts_with(&game.root) || crate::system::System::java_major(j).map_or(max == u32::MAX && min <= 8, |v| (min..=max).contains(&v)));
    (!fits).then_some(want)
}

/// What setup says when a game's runner isn't installed and nothing installed it.
fn runner_needed(report: &Report) -> Option<String> {
    let then = "then set it up again.";
    report.problems.iter().find_map(|p| match p {
        Problem::Java { java: None, .. } => Some(format!("This is a Java game, and Java isn't installed. gamefix can download it: set it up from the right-click menu or in a terminal and answer yes, or install Java yourself and {then}")),
        Problem::Love { love: None, version, .. } if !crate::check::old_love(version.as_deref()) => Some(format!("This is a LÖVE game, and LÖVE isn't installed. Install LÖVE from Discover (it's on Flathub), {then}")),
        Problem::Flash { ruffle: None, .. } => Some(format!("This is a Flash game; it plays in Ruffle, which isn't installed. Install Ruffle from Discover (it's on Flathub), {then}")),
        Problem::Tic { tic80: None, .. } => Some(format!("This is a TIC-80 game; it plays in TIC-80, which isn't installed. Install TIC-80 from Discover (it's on Flathub), {then}")),
        Problem::Mono { mono: None, .. } => Some(format!("This is a .NET game built for Mono, and Mono isn't installed: {}, {then}", crate::distro::how_to_install(&crate::distro::MONO, "it"))),
        Problem::Rom { emulator: None, console, .. } => Some(match crate::system::emulator_for(console) {
            Some(e) => format!("This is {} {console} game; it plays in {}, which isn't installed. Install {} from Discover (it's on Flathub), {then}", crate::system::article(console), e.name, e.name),
            None => format!("This is {} {console} game; its emulators need the console's BIOS, which can't be downloaded legally (see gamefix check).", crate::system::article(console)),
        }),
        Problem::ScummVm { scummvm: None, .. } => Some(format!("This is a game ScummVM plays, and ScummVM isn't installed. Install ScummVM from Discover (it's on Flathub), {then}")),
        Problem::RpgMaker { easyrpg: None, .. } => Some(format!("This is an RPG Maker 2000/2003 game; it plays in EasyRPG Player, which isn't installed. Install EasyRPG Player from Discover (it's on Flathub), {then}")),
        Problem::Dos { dosbox: None, .. } => Some(format!("This is a DOS game; it runs in DOSBox Staging, which isn't installed. Install DOSBox Staging from Discover (it's on Flathub), {then}")),
        Problem::Python { v2: true, .. } => Some("This is a Python 2 game; Python 2 is gone from current systems (see gamefix check).".into()),
        Problem::Love { .. } => Some("This LÖVE game needs an older LÖVE than any gamefix can set up (see gamefix check).".into()),
        _ => None,
    })
}

/// Flathub's download size for an app, plus its runtime's when that isn't installed yet, as
/// flatpak prints them ("145.5 MB").
pub fn flathub_size(app: &str) -> Option<String> {
    let info = |r: &str| -> Option<String> {
        ["--user", "--system"].iter().find_map(|i| {
            let out = Command::new("flatpak").args(["remote-info", i, "flathub", r]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        })
    };
    let field = |text: &str, name: &str| text.lines().find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_string()));
    let text = info(app)?;
    let size = field(&text, "Download Size:")?;
    let runtime = field(&text, "Runtime:").map(|r| format!("runtime/{r}"));
    let installed = |r: &str| Command::new("flatpak").args(["info", r]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    match runtime.filter(|r| !installed(r)).and_then(|r| info(&r)).and_then(|t| field(&t, "Download Size:")) {
        Some(more) => Some(format!("{size}, plus {more} for the Flatpak runtime it needs")),
        None => Some(size),
    }
}

/// Installs an app from Flathub for this user (no password; the Flathub remote is added for
/// the user if only the system has it). Kept on undo, like the LÖVE builds: other games use it.
pub fn install_flatpak(app: &str) -> Result<(), String> {
    let flatpak = |args: &[&str]| -> Result<(), String> {
        let out = Command::new("flatpak").args(args).stdin(Stdio::null()).output().map_err(|e| format!("flatpak: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("flatpak failed").trim().to_string())
    };
    flatpak(&["remote-add", "--user", "--if-not-exists", "flathub", "https://dl.flathub.org/repo/flathub.flatpakrepo"])?;
    flatpak(&["install", "--user", "--noninteractive", "-y", "flathub", app])
}

/// A font list for old Chromium (NW.js) that can't handle the system's font rules: just the font
/// folders, with its own cache. Shared by every game that needs it, so undo leaves it.
fn plain_fonts() -> Result<PathBuf, String> {
    let file = data_home().join("gamefix/fonts.conf");
    if !file.exists() {
        fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
        let text = "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<!-- Written by gamefix for old NW.js games: the font folders without the system's rules. -->\n<fontconfig>\n  <dir>/usr/share/fonts</dir>\n  <dir>/usr/local/share/fonts</dir>\n  <dir prefix=\"xdg\">fonts</dir>\n  <cachedir prefix=\"xdg\">gamefix-fontconfig</cachedir>\n</fontconfig>\n";
        fs::write(&file, text).map_err(|e| e.to_string())?;
    }
    Ok(file)
}

/// ALSA settings for 32-bit games, as an ALSA_CONFIG_PATH value: a file of its own, not the
/// system's alsa.conf (which loads conf.d, where PipeWire becomes the default after anything
/// added to the path, and which old bundled ALSA libraries can't parse), making the default
/// device PulseAudio through the given plugins. Rewritten each time, as the plugins' paths
/// come from Steam's install.
fn alsa_pulse32(pcm: &Path, ctl: &Path) -> Result<String, String> {
    let file = data_home().join("gamefix/alsa32.conf");
    fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let text = format!(
        "# Written by gamefix for 32-bit games that play sound through ALSA: PipeWire's ALSA plugin\n# is 64-bit only here, so the default device goes to PulseAudio (which PipeWire serves).\npcm_type.pulse {{ lib \"{}\" }}\nctl_type.pulse {{ lib \"{}\" }}\npcm.!default {{ type pulse }}\nctl.!default {{ type pulse }}\n",
        pcm.display(),
        ctl.display()
    );
    fs::write(&file, text).map_err(|e| e.to_string())?;
    Ok(file.display().to_string())
}

/// Copies of the system's Liberation Sans named Arial (`~/.local/share/gamefix/fonts/arial`,
/// shared by every game and kept on undo, like the plain font list), for Unity players that
/// look for Arial by name in /usr/share/fonts only.
fn arial_fonts() -> Result<PathBuf, String> {
    let dir = data_home().join("gamefix/fonts/arial");
    let styles = [("Regular", "Arial", "ArialMT"), ("Bold", "Arial Bold", "Arial-BoldMT"), ("Italic", "Arial Italic", "Arial-ItalicMT"), ("BoldItalic", "Arial Bold Italic", "Arial-BoldItalicMT")];
    let mut sources = Vec::new();
    let mut todo = vec![(PathBuf::from("/usr/share/fonts"), 0)];
    while let Some((d, depth)) = todo.pop() {
        for entry in fs::read_dir(&d).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() && depth < 3 {
                todo.push((path, depth + 1));
            } else if let Some(style) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("LiberationSans-")).and_then(|n| n.strip_suffix(".ttf")) {
                sources.push((style.to_string(), path));
            }
        }
    }
    if !sources.iter().any(|(s, _)| s == "Regular") {
        return Err("it needs Liberation Sans (Fedora's liberation-sans-fonts), which isn't installed.".into());
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    for (style, full, ps) in styles {
        let target = dir.join(format!("{}.ttf", full.replace(' ', "")));
        let Some((_, source)) = sources.iter().find(|(s, _)| s == style) else { continue };
        if target.is_file() {
            continue;
        }
        let data = fs::read(source).map_err(|e| e.to_string())?;
        let font = crate::font::renamed(&data, &[(1, "Arial"), (4, full), (6, ps), (16, "Arial")]).ok_or(format!("couldn't read {}", source.display()))?;
        fs::write(&target, font).map_err(|e| e.to_string())?;
    }
    Ok(dir)
}

/// Java's own sound for a game gamefix starts with Java: the command with the ALSA setting in
/// front, when PipeWire's plugin is there (else, or if the setting can't be written, as it was).
/// Every Java game gets it: one carrying OpenAL may still play music through Java's own sound
/// (Double Down: Slick's easyogg, "Line ... not supported"), and OpenAL's sound doesn't go
/// through ALSA's settings (Mirrored, libGDX, played with it).
fn java_sound(command: Vec<String>) -> Vec<String> {
    let Some(conf) = crate::system::System::load().pipewire_alsa(64).and_then(|p| java_sound_conf(&p).ok()) else { return command };
    let setting = format!("ALSA_CONFIG_PATH={conf}");
    match command.first().map(String::as_str) {
        Some("env") => [vec!["env".into(), setting], command[1..].to_vec()].concat(),
        _ => [vec!["env".into(), setting], command].concat(),
    }
}

/// ALSA settings for Java's own sound, as an ALSA_CONFIG_PATH value: the system's alsa.conf,
/// then PipeWire's plugin named by path (Homebrew's ALSA library only looks in its own folder)
/// and the card's names (hw, plughw), which Java opens directly, sent to PipeWire. Tested:
/// Dial, Black & White and a tone at the expected level.
fn java_sound_conf(plugin: &Path) -> Result<String, String> {
    let file = data_home().join("gamefix/java-sound.conf");
    fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let card = |kind: &str, body: &str| format!("pcm.!{kind} {{\n\t@args [ CARD DEV SUBDEV ]\n\t@args.CARD {{ type string default \"0\" }}\n\t@args.DEV {{ type integer default 0 }}\n\t@args.SUBDEV {{ type integer default -1 }}\n{body}}}\n");
    let text = format!(
        "# Written by gamefix for Java games: Java's own sound opens the card (hw, plughw), which PipeWire holds;\n# these send it to PipeWire instead.\npcm_type.pipewire {{ lib \"{}\" }}\n{}{}",
        plugin.display(),
        card("hw", "\ttype pipewire\n\tplayback_node \"-1\"\n\tcapture_node \"-1\"\n"),
        card("plughw", "\ttype plug\n\tslave.pcm \"hw\"\n")
    );
    fs::write(&file, text).map_err(|e| e.to_string())?;
    Ok(format!("/usr/share/alsa/alsa.conf:{}", file.display()))
}

/// Writes the game's app-menu entry running `exec` (already quoted) in `workdir`; a text game
/// gets a terminal (`Terminal=true`: the desktop opens its own, Konsole on KDE).
fn write_entry(game: &Game, exec: &[String], workdir: &Path, icon: &str, terminal: bool) -> Result<PathBuf, String> {
    write_entry_as(game, &game.name, exec, workdir, icon, terminal)
}

/// An entry named otherwise than the download (an installed game's own name: Bookworm Deluxe,
/// not "Bookworm-Deluxe_Win_EN_ISO").
fn write_entry_as(game: &Game, name: &str, exec: &[String], workdir: &Path, icon: &str, terminal: bool) -> Result<PathBuf, String> {
    let entry_text = format!(
        "[Desktop Entry]\nType=Application\nName={}\nComment=Set up by gamefix\nExec={}\nPath={}\nIcon={}\nCategories=Game;\nTerminal={terminal}\nX-Gamefix-Game={}\n",
        value(name),
        exec.join(" "),
        value(&workdir.display().to_string()),
        value(icon),
        value(&game.root.display().to_string()),
    );
    let apps = data_home().join("applications");
    fs::create_dir_all(&apps).map_err(|e| e.to_string())?;
    let entry = apps.join(format!("gamefix-{}.desktop", slug(name)));
    fs::write(&entry, entry_text).map_err(|e| e.to_string())?;
    Ok(entry)
}

/// What a runner's setup did before writing the entries: record lines and messages, and
/// whether the game runs in a terminal.
#[derive(Default)]
struct Extra {
    record: Vec<String>,
    done: Vec<String>,
    terminal: bool,
}

/// A Python 3 game: what it imports that Python lacks installed from PyPI into a virtual
/// environment of its own (wheels only), then an entry running it with that Python, or
/// through the developer's script with that Python first on the PATH (End User's run.sh
/// sets up its bundled SDL first).
fn setup_python(game: &Game, file: &Path, plan: &crate::python::Plan, targets: &Targets) -> Result<Outcome, String> {
    let mut python = plan.python.clone().ok_or("Python 3 isn't installed.")?;
    if !plan.compile.is_empty() {
        return Err("Part of this Python game is Cython source that has to be compiled first (see gamefix check).".into());
    }
    if plan.terminal && targets.steam {
        return Err("It's a text game that runs in a terminal, which Steam doesn't open: set it up for the app menu.".into());
    }
    let mut extra = Extra { terminal: plan.terminal, ..Default::default() };
    if let Some((minor, _)) = &plan.older {
        if crate::python::build_info(*minor).is_none() {
            return Err(format!("This game's code needs Python 3.{minor} or older, which gamefix can't get (see gamefix check)."));
        }
        let (older, note) = crate::python::older_python(*minor)?;
        python = older;
        extra.done.extend(note);
    }
    for (wanted, real) in &plan.case_links {
        let link = game.root.join(wanted);
        std::os::unix::fs::symlink(real.file_name().unwrap_or_default(), &link).map_err(|e| format!("Couldn't link {}: {e}", link.display()))?;
        extra.record.push(format!("created\t{}", link.display()));
    }
    if !plan.case_links.is_empty() {
        extra.done.push(format!("Linked {} files under the upper/lower case its code uses.", plan.case_links.len()));
    }
    let mut bin = None;
    if !plan.packages.is_empty() {
        let dir = data_home().join("gamefix/python").join(slug(&game.name));
        // A leftover from a setup that failed half-way; undo has already run.
        let _ = fs::remove_dir_all(&dir);
        if let Err(e) = crate::python::install(&python, &dir, &plan.packages) {
            let _ = fs::remove_dir_all(&dir);
            return Err(e);
        }
        extra.record.push(format!("created-tree\t{}", dir.display()));
        extra.done.push(format!("Installed {} from PyPI into {}.", plan.packages.join(", "), dir.display()));
        bin = Some(dir.join("bin"));
    }
    match &plan.launcher {
        Some(script) => {
            let mut command = Vec::new();
            if let Some(bin) = &bin {
                command = vec!["env".into(), format!("PATH={}:/usr/bin:/bin", bin.display())];
            }
            command.push(crate::python::interpreter(&game.root.join(script)));
            setup_runner(game, command, script, "Python 3", targets, extra)
        }
        None => {
            let python = bin.map_or_else(|| python.display().to_string(), |b| b.join("python").display().to_string());
            setup_runner(game, vec![python], file, "Python 3", targets, extra)
        }
    }
}

/// A game another program runs (`java -jar`, LÖVE): an app-menu entry running it on the file.
fn setup_runner(game: &Game, command: Vec<String>, file: &Path, name: &str, targets: &Targets, extra: Extra) -> Result<Outcome, String> {
    let steam = if targets.steam {
        let steam = Steam::find().ok_or("Steam isn't installed, or nobody has logged in to it yet.")?;
        if steam.running() {
            return Err(STEAM_OPEN.into());
        }
        Some(steam)
    } else {
        None
    };
    if record_path(game).exists() {
        undo(game)?;
    }
    let mut done = extra.done;
    let mut not_fixed = Vec::new();
    let mut record = extra.record;
    // A Processing export with only 32-bit OpenGL parts, on 64-bit Java: JOGL also looks for
    // `<jar>-natives-linux-amd64.jar` next to its jars, and Maven Central keeps those.
    if crate::scan::processing_script(&game.root, file) && crate::scan::processing_notes(&game.root, file).1 {
        let lib = game.root.join(file.parent().unwrap_or(Path::new(""))).join("lib");
        match jogl_natives(&lib) {
            Ok((files, _)) if files.is_empty() => {}
            Ok((files, version)) => {
                record.extend(files.iter().map(|f| format!("created\t{}", f.display())));
                done.push(format!("Downloaded the 64-bit OpenGL parts it lacks (JOGL {version}, from Maven Central) into its lib folder."));
            }
            Err(e) => not_fixed.push(e),
        }
    }
    let file = game.root.join(file);
    let workdir = file.parent().unwrap_or(&game.root);
    let mut command = command;
    let mut tail = vec![file.display().to_string()];
    // An Eclipse jar-in-jar export: its inner jars unpacked, then the game's own main class
    // started with them on the class path (Java expands `<dir>/*`).
    if command.last().is_some_and(|a| a == "-jar") {
        if let Some(inner) = crate::binary::jar_in_jar(&file) {
            let dir = data_home().join("gamefix/jars").join(slug(&game.name));
            if !dir.is_dir() {
                fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                record.push(format!("created-dir\t{}", dir.display()));
            }
            let out = Command::new("unzip").args(["-q", "-o", "-j"]).arg(&file).args(&inner.jars).arg("-d").arg(&dir).output().map_err(|e| format!("unzip: {e}"))?;
            if !out.status.success() {
                return Err(format!("Couldn't unpack the jars inside {}: {}", file.display(), String::from_utf8_lossy(&out.stderr).trim()));
            }
            record.extend(inner.jars.iter().filter_map(|j| Path::new(j).file_name()).map(|n| format!("created\t{}", dir.join(n).display())));
            command.pop();
            command.extend(["-cp".into(), format!("{}:{}/*", file.display(), dir.display())]);
            tail = vec![inner.main_class];
            done.push(format!("Unpacked the {} jars packed inside it into ~/.local/share/gamefix/jars, which its own loader doesn't find on current Java.", inner.jars.len()));
        }
    }
    // A jar with only Windows natives: the Linux ones for the same versions from Maven Central,
    // on the class path beside it (libGDX and LWJGL 2 look for them there).
    if command.last().is_some_and(|a| a == "-jar") {
        let natives = crate::binary::missing_natives(&file);
        let main_class = Command::new("unzip").arg("-p").arg(&file).arg("META-INF/MANIFEST.MF").output().ok().and_then(|o| {
            String::from_utf8_lossy(&o.stdout).lines().find_map(|l| l.strip_prefix("Main-Class:").map(|v| v.trim().to_string()))
        });
        if let (false, Some(main_class)) = (natives.is_empty(), main_class) {
            let dir = data_home().join("gamefix/jars").join(slug(&game.name));
            if !dir.is_dir() {
                fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                record.push(format!("created-dir\t{}", dir.display()));
            }
            for path in &natives {
                let target = dir.join(path.rsplit('/').next().unwrap_or(path));
                let ok = Command::new("curl").args(["-sfL", "--max-time", "60", "-o"]).arg(&target).arg(format!("https://repo1.maven.org/maven2/{path}")).status().is_ok_and(|s| s.success());
                if !(ok && fs::read(&target).is_ok_and(|b| b.starts_with(b"PK\x03\x04"))) {
                    let _ = fs::remove_file(&target);
                    return Err(format!("Couldn't download {} from Maven Central (no network?).", path.rsplit('/').next().unwrap_or(path)));
                }
                record.push(format!("created\t{}", target.display()));
            }
            command.pop();
            command.extend(["-cp".into(), format!("{}:{}/*", file.display(), dir.display())]);
            tail = vec![main_class];
            done.push(format!("Downloaded the Linux parts of its libraries it lacks ({}, from Maven Central) into ~/.local/share/gamefix/jars.", natives.iter().filter_map(|n| n.rsplit('/').next()).collect::<Vec<_>>().join(", ")));
        }
    }
    if targets.menu {
        let exec: Vec<String> = command.iter().chain(&tail).map(|a| exec_arg(a)).collect();
        let entry = write_entry(game, &exec, workdir, "applications-games", extra.terminal)?;
        // Undo goes backwards: the entry first in the file is removed last.
        record.insert(0, format!("created\t{}", entry.display()));
        done.insert(0, format!("Added \"{}\" to the app menu, under Games (run with {name}).", game.name));
    }
    // A non-Steam shortcut to the runner itself, the rest as its launch options: Steam puts
    // those after the program. Not `%command% ...`: Steam drops %command% and appends its
    // launch chain and the program, so `run ...` came first and the shell failed on it.
    if let Some(steam) = &steam {
        let exe = program_path(&command[0]).ok_or(format!("{} isn't on the PATH, so Steam couldn't start it.", command[0]))?;
        let quote = |v: &str| if v.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.=+:,".contains(c)) { v.to_string() } else { format!("'{}'", v.replace('\'', "'\\''")) };
        let args: Vec<String> = command[1..].iter().chain(&tail).map(|a| quote(a)).collect();
        let line = args.join(" ");
        let shortcuts = steam.shortcuts();
        let shortcut = steam::Shortcut { name: &game.name, exe: &exe, start_dir: workdir, icon: "", launch_options: &line };
        let appid = steam::add_shortcut(&shortcuts, &shortcut)?;
        record.push(format!("steam-shortcut\t{appid}\t{}", shortcuts.display()));
        done.push(format!("Added \"{}\" to Steam as a non-Steam game (run with {name}).", game.name));
    }
    let record_file = record_path(game);
    fs::create_dir_all(record_file.parent().unwrap()).map_err(|e| e.to_string())?;
    write_record(&record_file, &record)?;
    if targets.menu {
        refresh_menu();
    }
    Ok(Outcome { done, not_fixed })
}

/// The folder an installer's game is unpacked into: its name without words like "Linux" and
/// "Installer" ("MazeBurrow_v0_7_LinuxInstaller" → "MazeBurrow_v0_7", "UDKInstall-RetroBikePrk.exe"
/// → "RetroBikePrk").
pub fn unpacked_name(installer: &Path) -> String {
    let name = installer.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let base = [".run", ".bin", ".exe"].iter().find_map(|e| name.strip_suffix(e)).unwrap_or(&name);
    let mut base = crate::scan::udk_title(base).to_string();
    loop {
        let lower = base.to_lowercase();
        let Some(word) = ["installer", "install", "setup", "linux64", "linux32", "linux", "x86_64", "x86", "64bit", "32bit"].iter().find(|w| lower.ends_with(*w)) else { break };
        base.truncate(base.len() - word.len());
        base = base.trim_end_matches(['_', '-', '.', ' ']).to_string();
    }
    if base.is_empty() || base == name { format!("{name} (unpacked)") } else { base }
}

/// A game still in its package, unpacked into a folder named after it beside it, then that set
/// up: a MojoSetup installer (its zip's `data/`, what the installer would copy), a UDK
/// installer (its whole zip, without running UnSetup), an RPG Maker
/// game disk or self-extractor (all of it, with 7-Zip). A folder already unpacked there (by the
/// self-extractor itself, or an earlier setup) is used as it is. The unpacked game is set up
/// under the download's name, so undo on the download finds it; undo leaves the folder, like
/// an installed Windows game: the game may keep its saves there.
fn setup_unpacked(game: &Game, file: &Path, targets: &Targets) -> Result<Outcome, String> {
    let installer = game.root.join(file);
    let dir = installer.parent().unwrap_or(&game.root);
    let rpg = crate::rpgmaker::packed(&installer).is_some();
    let dest = if rpg { crate::rpgmaker::unpacked_dir(&installer) } else { dir.join(unpacked_name(&installer)) };
    let runnable = |g: &Game| g.main.is_some() || g.windows.is_some() || g.portable.is_some();
    let earlier = dest.exists();
    if earlier && !crate::scan::scan(&dest).is_some_and(|g| runnable(&g)) {
        return Err(format!("{} is already there but holds no game program: move it away and set up again.", dest.display()));
    }
    if !earlier {
        let tmp = dir.join(format!(".gamefix-unpacking-{}", std::process::id()));
        let unpacked = if rpg {
            crate::rpgmaker::unpack(&installer, &tmp).map(|_| tmp.clone())
        } else {
            // MojoSetup's game is the zip's data/; UnSetup's is all of it (Binaries, Engine,
            // <name>Game), the installer itself a .NET program among them.
            let udk = matches!(crate::binary::identify(&installer), Some(crate::binary::Binary::Pe(_)));
            let (only, inside): (&[&str], &str) = if udk { (&[], "Binaries") } else { (&["data/*"], "data") };
            // unzip warns (exit 1) about the installer's program before the zip.
            let out = Command::new("unzip").args(["-q", "-o"]).arg(&installer).args(only).arg("-d").arg(&tmp).output().map_err(|e| format!("unzip: {e}"))?;
            if out.status.code().is_none_or(|c| c > 1) || !tmp.join(inside).is_dir() {
                Err(format!("Couldn't unpack the game from {}: {}", installer.display(), String::from_utf8_lossy(&out.stderr).trim()))
            } else if udk {
                Ok(tmp.clone())
            } else {
                Ok(tmp.join("data"))
            }
        };
        let moved = unpacked.and_then(|from| fs::rename(from, &dest).map_err(|e| e.to_string()));
        let _ = fs::remove_dir_all(&tmp);
        moved?;
    }
    let mut unpacked = crate::scan::scan(&dest).filter(runnable).ok_or("The unpacked game couldn't be read.")?;
    unpacked.name = game.name.clone();
    let report = crate::check::check(&unpacked, &crate::system::System::load());
    let mut outcome = setup(&unpacked, &report, targets)?;
    let record = record_path(&unpacked);
    let mut lines: Vec<String> = fs::read_to_string(&record).unwrap_or_default().lines().map(String::from).collect();
    lines.push(format!("installed-game\t{}", dest.display()));
    write_record(&record, &lines)?;
    outcome.done.insert(0, if earlier {
        format!("Set up the game already unpacked from {} in {}.", file.display(), dest.display())
    } else {
        format!("Unpacked the game from {} into {}.", file.display(), dest.display())
    });
    Ok(outcome)
}

/// A program's full path: as given when it has a slash, else the first match on the PATH.
fn program_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return Some(PathBuf::from(name));
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// The name of the folder an install's Wine prefix gets: the game's, when the game is in it;
/// "<game> (Windows setup)" when the installer put the game elsewhere, often beside it under
/// the game's own name (Mycopunk's repack: the game in E:\Mycopunk, its prefix "Mycopunk 2",
/// which read like a second copy).
/// The installed game's Windows folder (its prefix): the game's name when the game is inside,
/// else ".<name> (Windows setup)", hidden: its drive links (Z: is the whole system, D: onwards
/// each drive) sent Dolphin's file search in the games folder through every drive, and Dolphin
/// never goes into hidden folders. Lobby gives older ones the same name.
fn setup_folder_name(name: &str, game_inside: bool) -> String {
    let base = folder_name(name);
    if game_inside { base } else { format!(".{base} (Windows setup)") }
}

/// What a Windows game is installed from.
enum Installer {
    /// A disc image and the installer's path on it.
    Disc { iso: PathBuf, inside: String },
    File(PathBuf),
}

/// A game's name as a folder name: as it is, but for slashes and control characters
/// ("Harry Potter", like the user's other game folders).
fn folder_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c == '/' || c.is_control() { ' ' } else { c }).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    if clean.is_empty() { "Game".into() } else { clean }
}

fn games_folder_file() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")).join("gamefix/games-folder")
}

/// Where installed Windows games go, each in a folder named after it: what
/// `gamefix games-folder <path>` set, else ~/Games.
pub fn games_folder() -> PathBuf {
    fs::read_to_string(games_folder_file()).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Games"))
}

/// Sets the games folder. It has to be on a Linux drive: a Wine prefix needs links (its drives
/// are links named "c:"), Unix permissions and case-sensitive names, which NTFS (here through
/// ntfs-3g, "fuseblk"), FAT and exFAT drives don't give it properly.
pub fn set_games_folder(path: &Path) -> Result<Vec<String>, String> {
    let path = fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !path.is_dir() {
        return Err(format!("{} isn't a folder.", path.display()));
    }
    let kind = std::process::Command::new("stat").args(["-f", "-c", "%T"]).arg(&path).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if ["fuse", "fuseblk", "ntfs", "ntfs3", "msdos", "vfat", "exfat"].contains(&kind.as_str()) {
        return Err(format!("{} is on a Windows-format drive ({kind}), which can't hold Wine's files properly: pick a folder on a Linux drive.", path.display()));
    }
    let probe = path.join(format!(".gamefix-check-{}-c:", std::process::id()));
    std::os::unix::fs::symlink("drive_c", &probe).map_err(|_| format!("{} is on a drive that can't hold Wine's files: pick a folder on a Linux drive.", path.display()))?;
    let _ = fs::remove_file(&probe);
    let file = games_folder_file();
    fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(&file, format!("{}\n", path.display())).map_err(|e| e.to_string())?;
    Ok(vec![format!("Windows games gamefix installs now go into {}, each in a folder named after it.", path.display())])
}

/// Removes the link setup_install gave an installer to start from: a link to its folder, or a
/// folder of links to its files (the links only, never what they point to).
fn remove_links(link: &Path) {
    if fs::symlink_metadata(link).is_ok_and(|m| m.is_dir()) {
        for entry in fs::read_dir(link).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_symlink()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let _ = fs::remove_dir(link);
    } else {
        let _ = fs::remove_file(link);
    }
}

/// In a folder setup_install installed a game into: what from, the program, its name.
const INSTALL_NOTE: &str = "gamefix-install.txt";

/// The top folder an install made around its program: from the program's folder up while each
/// was created at or after `since` (Unix time), stopping below a drive's top, the prefix,
/// Windows' own folders (Program Files, users ...) and a Games folder (C:\Games\Harry Potter).
/// None when the program's own folder is older or the drive doesn't keep creation times
/// (ntfs-3g): an older folder could hold other games, and a launcher may delete what this names.
fn install_folder(exe: &Path, prefix: &Path, drives: &[PathBuf], since: i64) -> Option<PathBuf> {
    let new = |dir: &Path| {
        fs::metadata(dir).and_then(|m| m.created()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).is_some_and(|t| t.as_secs() as i64 >= since)
    };
    let windows_own = ["drive_c", "pfx", "program files", "program files (x86)", "programdata", "users", "windows", "appdata", "local", "locallow", "roaming", "documents", "my documents", "desktop", "saved games", "games"];
    let stop = |dir: &Path| {
        dir == prefix
            || dir.parent().is_none()
            || drives.iter().any(|d| d == dir)
            || dir.file_name().is_some_and(|n| windows_own.contains(&n.to_string_lossy().to_lowercase().as_str()))
    };
    let mut folder = exe.parent()?;
    if stop(folder) || !new(folder) {
        return None;
    }
    while let Some(up) = folder.parent().filter(|up| !stop(up) && new(up)) {
        folder = up;
    }
    Some(folder.to_path_buf())
}

/// The install note's `folder` line: from the prefix when inside it, like `program`.
fn folder_line(folder: &Path, prefix: &Path) -> String {
    format!("folder\t{}\n", folder.strip_prefix(prefix).unwrap_or(folder).display())
}

/// A Windows game that has to be installed first (a disc image, an installer): runs the
/// installer once with Proton (umu-run, with the Proton Steam will use) in a prefix of its own
/// in ~/Games, then adds the installed program to Steam, with launch options pointing Steam at
/// that prefix (its registry and saves are there). Undo leaves the installed game.
fn setup_install(game: &Game, installer: Installer, targets: &Targets) -> Result<Outcome, String> {
    // Steam's Protons install it and run it from the app menu too; without Steam, umu's folder.
    let steam = steam_or_umu(targets)?;
    if targets.steam && steam.running() {
        return Err(STEAM_OPEN.into());
    }
    let source = match &installer {
        Installer::Disc { iso, .. } => iso.clone(),
        Installer::File(file) => file.clone(),
    };
    // A game an earlier setup installed from the same disc or installer (undo leaves it) is
    // used again: its folder in ~/Games names its source in gamefix-install.txt.
    let games = games_folder();
    let home_games = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Games");
    let earlier = [&games, &home_games].into_iter().flat_map(|g| fs::read_dir(g).into_iter().flatten().flatten()).find_map(|entry| {
        let text = fs::read_to_string(entry.path().join(INSTALL_NOTE)).ok()?;
        let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('\t').map(String::from));
        let exe = entry.path().join(field("program")?);
        (Path::new(&field("source")?) == source && exe.is_file()).then(|| (entry.path(), exe, field("name").unwrap_or_else(|| game.name.clone())))
    });
    // A repack unpacks with ISDone's 32-bit unarc.dll, which only GE-Proton's WoW64 gives the
    // memory it expects (repack.rs).
    let repack = match &installer {
        Installer::File(file) => crate::repack::find(file),
        Installer::Disc { .. } => None,
    };
    if record_path(game).exists() {
        undo(game)?;
    }
    let mut done = Vec::new();
    let mut not_fixed = Vec::new();
    // The game then runs with the same GE: its prefix isn't switched between Protons.
    let (tool, tool_dir) = match &repack {
        Some(_) => {
            let ge = match steam.ge_for(earlier.as_ref().map(|(prefix, ..)| prefix.as_path())) {
                Some(ge) => ge,
                None => {
                    let ge = proton::fetch_ge(&steam).map_err(|e| format!("{e} This repack's installer needs GE-Proton (its unpacker fails under Valve's Protons); ProtonUp-Qt (Flathub) can install it."))?;
                    done.push(format!("Downloaded {ge} into Steam's compatibility tools (undo leaves it: other games can use it)."));
                    ge
                }
            };
            let dir = steam.tool_dir(&ge).ok_or(format!("Couldn't find where {ge} is installed."))?;
            done.push(format!("It's a repack (FreeArc archives unpacked by unarc.dll): it installs with {ge} in WoW64 mode, the only Proton whose memory layout its unpacker copes with, and the game runs with it too."));
            (ge, dir)
        }
        None => {
            let tool = game_proton(&steam, earlier.as_ref().map(|(prefix, ..)| prefix.as_path()), &mut done, &mut not_fixed)?;
            let dir = steam.tool_dir(&tool).ok_or(format!("Couldn't find where {tool} is installed."))?;
            (tool, dir)
        }
    };
    let (prefix, exe, name) = match earlier {
        Some((prefix, exe, name)) => {
            // Installed before notes named the game's folder: found now, the prefix having been
            // made at the install's start.
            let note = prefix.join(INSTALL_NOTE);
            if let Ok(text) = fs::read_to_string(&note) {
                let since = fs::metadata(&prefix).and_then(|m| m.created()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|t| t.as_secs() as i64);
                if let Some(folder) = since.filter(|_| !text.lines().any(|l| l.starts_with("folder\t"))).and_then(|since| install_folder(&exe, &prefix, &[], since)) {
                    let _ = fs::write(&note, format!("{}{}", text, folder_line(&folder, &prefix)));
                }
            }
            (prefix, exe, name)
        }
        None => {
            if proton::umu_blocked() {
                return Err("This system's AppArmor (Ubuntu) stops the sandbox Proton runs in for programs it has no rule for, so the installer can't run. Run \"gamefix allow-sandbox\" once (it asks for your password), then set it up again.".into());
            }
            let umu = proton::umu_run(&mut done)?;
            let free = |base: &str| (1..).map(|n| games.join(if n == 1 { base.to_string() } else { format!("{base} {n}") })).find(|d| !d.exists()).unwrap();
            let prefix = games.join(format!(".gamefix-installing-{}", std::process::id()));
            fs::create_dir_all(&prefix).map_err(|e| format!("Couldn't make {}: {e}", prefix.display()))?;
            // Its real path (/var/home, not /home, on Bazzite), as the installed program's will be.
            let prefix = fs::canonicalize(&prefix).map_err(|e| e.to_string())?;
            // A disc is unpacked beside the prefix, each disc of a game on several into its own
            // folder (not /tmp, which is memory: two CDs are 1.4 GB).
            let mut discs = Vec::new();
            let (setup, unpacked) = match &installer {
                Installer::Disc { iso, inside } => {
                    let dir = games.join(format!(".gamefix-disc-{}", std::process::id()));
                    let _ = fs::remove_dir_all(&dir);
                    for (n, disc) in crate::disc::set(iso).iter().enumerate() {
                        let to = dir.join((n + 1).to_string());
                        if let Err(e) = crate::disc::unpack(disc, &to) {
                            let _ = fs::remove_dir_all(&dir);
                            let _ = fs::remove_dir_all(&prefix);
                            return Err(e);
                        }
                        discs.push((to, crate::disc::volume_id(disc)));
                    }
                    if discs.len() > 1 {
                        done.push(format!("It's on {} discs: the installer finds each in its own CD drive, as if they'd all been put in.", discs.len()));
                    }
                    (dir.join("1").join(inside), Some(dir))
                }
                Installer::File(file) => (file.clone(), None),
            };
            // The computer's drives as D:, E: ... and Z: hidden while it runs, so its Browse
            // lists them by name; the installer started from its own drive's path, so Wine
            // names it by that drive's letter, else from a link in C:.
            let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let mut drives = crate::drives::letter(&prefix);
            let roots = drives.roots();
            // The discs as CD drives. Wine reads which drives are CDs from the registry when
            // the prefix starts, so that's written in a run of its own first (which also makes
            // the prefix).
            let cds = drives.add_discs(&discs);
            for letter in &cds {
                let _ = std::process::Command::new(&umu)
                    .args(["reg", "add", "HKLM\\Software\\Wine\\Drives", "/v", letter, "/d", "cdrom", "/f"])
                    .env("WINEPREFIX", &prefix)
                    .env("PROTONPATH", &tool_dir)
                    .env("GAMEID", "umu-0")
                    .env("PROTON_SET_GAME_DRIVE", "0")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            if !cds.is_empty() {
                crate::disc::wait_for_prefix(&prefix);
            }
            // A repack's unfinished optional parts left out: it offers every archive there is,
            // so it gets a folder of links to the rest.
            let link = prefix.join("drive_c/gamefix-setup");
            let start = match repack.as_ref().filter(|r| !r.unfinished.is_empty()) {
                Some(r) => (|| {
                    fs::create_dir_all(&link).ok()?;
                    for entry in fs::read_dir(setup.parent()?).ok()?.flatten() {
                        if !r.unfinished.contains(&entry.path()) {
                            std::os::unix::fs::symlink(entry.path(), link.join(entry.file_name())).ok()?;
                        }
                    }
                    let left_out: Vec<String> = r.unfinished.iter().filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned())).collect();
                    done.push(format!("Left the download's unfinished optional parts out of the installer's choices: {}.", left_out.join(", ")));
                    Some(link.join(setup.file_name()?))
                })(),
                // Started from its CD drive, as Windows' autorun would.
                None if !cds.is_empty() => Some(setup.clone()),
                None => drives.on_drive(&setup).or_else(|| {
                    fs::create_dir_all(prefix.join("drive_c")).ok()?;
                    std::os::unix::fs::symlink(setup.parent()?, &link).ok()?;
                    Some(link.join(setup.file_name()?))
                }),
            };
            let start = start.unwrap_or_else(|| setup.clone());
            let mut command = std::process::Command::new(&umu);
            if repack.is_some() {
                // Inno Setup's log says whether it finished: an unpack error can end it quietly.
                command.arg(&start).arg("/LOG=C:\\gamefix-install.log").env("PROTON_USE_WOW64", "1");
            } else {
                command.arg(&start);
            }
            let status = command
                .current_dir(start.parent().unwrap_or(Path::new("/")))
                .env("WINEPREFIX", &prefix)
                .env("PROTONPATH", &tool_dir)
                .env("GAMEID", "umu-0")
                // No S: drive (umu points it at the whole disk the installer is on): installers
                // that pick the drive with the most free space chose it, and Harry Potter went
                // into the user's Downloads/Games. They get their own C: only.
                .env("PROTON_SET_GAME_DRIVE", "0")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
            // Watched while it runs: umu-run only returns once the installer and what it
            // started have ended, and a hung .NET setup would keep it from returning.
            let (status, stopped_dotnet) = match status {
                Ok(mut child) => {
                    let stopped = crate::disc::wait_for_installer(&prefix, &mut child);
                    (child.wait(), stopped)
                }
                Err(e) => (Err(e), false),
            };
            if stopped_dotnet {
                done.push("Stopped Microsoft's .NET setup that the installer started: it hangs under Proton, and Wine Mono stands in for .NET.".into());
            }
            drives.finish();
            remove_links(&link);
            let finished = fs::read(prefix.join("drive_c/gamefix-install.log")).ok().map(|log| String::from_utf8_lossy(&log).contains("Installation process succeeded"));
            if let Some(dir) = unpacked {
                let _ = fs::remove_dir_all(dir);
            }
            status.map_err(|e| format!("Couldn't start the installer with umu-run: {e}"))?;
            let (exe, name) = match crate::disc::installed_program_on(&prefix.join("pfx"), &game.name, &roots, started) {
                crate::disc::Installed::Program(exe, name) => (exe, name),
                crate::disc::Installed::Unknown => {
                    let target = free(&folder_name(&game.name));
                    let prefix = if fs::rename(&prefix, &target).is_ok() { target } else { prefix };
                    return Err(format!("The installer made shortcuts, but gamefix couldn't find the program they start. The installed game's Windows folder is {}.", prefix.display()));
                }
                crate::disc::Installed::Nothing => {
                    // Only Wine's own files: the prefix was made just now, for this.
                    let _ = fs::remove_dir_all(&prefix);
                    return Err("The installer finished, but it installed no game (was it cancelled?). Nothing was changed.".into());
                }
            };
            // Named after the game now that its name is known (Bookworm Deluxe, not the download's).
            let named = free(&setup_folder_name(&name, exe.starts_with(&prefix)));
            let renamed = fs::rename(&prefix, &named).is_ok();
            let exe = match exe.strip_prefix(&prefix) {
                Ok(rel) if renamed => named.join(rel),
                _ => exe,
            };
            let prefix = if renamed { named } else { prefix };
            // The program's path from the prefix when it's inside, else as it is (a game the
            // installer put on another drive stays there).
            let program = exe.strip_prefix(&prefix).unwrap_or(&exe);
            if finished == Some(false) {
                not_fixed.push(format!("The installer's log ({}) doesn't say it finished: it may have stopped at an unpack error. Install it again if the game doesn't start.", prefix.join("drive_c/gamefix-install.log").display()));
            }
            if let Some(checked) = crate::repack::check(&exe) {
                let some = |files: &[String]| files.iter().take(3).cloned().collect::<Vec<_>>().join(", ") + if files.len() > 3 { " ..." } else { "" };
                if !checked.differ.is_empty() {
                    not_fixed.push(format!("{} of the {} files the repack's fitgirl.md5 lists don't match ({}): the unpack went wrong. Install it again; if that happens again, check the download with its \"Verify BIN files\" helper.", checked.differ.len(), checked.listed, some(&checked.differ)));
                } else if !checked.missing.is_empty() {
                    not_fixed.push(format!("{} of the {} files the repack's fitgirl.md5 lists aren't there ({}): the install didn't finish, or those are optional parts left out.", checked.missing.len(), checked.listed, some(&checked.missing)));
                } else {
                    done.push(format!("Checked the {} files the repack's fitgirl.md5 lists: all there and matching.", checked.listed));
                }
            }
            // The game's whole folder, for a launcher that moves, sandboxes or removes it: the
            // top folder the installer made around the program, inside the prefix or out.
            let folder = install_folder(&exe, &prefix, &roots, started).map(|f| folder_line(&f, &prefix));
            let note = format!("source\t{}\nprogram\t{}\nname\t{name}\n{}", source.display(), program.display(), folder.unwrap_or_default());
            fs::write(prefix.join(INSTALL_NOTE), note).map_err(|e| e.to_string())?;
            done.push(if exe.starts_with(&prefix) {
                format!("Installed it with {tool} into {}.", prefix.display())
            } else {
                format!("Installed it with {tool}: the game is in {}, its Windows settings in {}.", exe.parent().and_then(Path::parent).unwrap_or(&exe).display(), prefix.display())
            });
            (prefix.clone(), exe, name)
        }
    };
    let record_file = record_path(game);
    fs::create_dir_all(record_file.parent().unwrap()).map_err(|e| e.to_string())?;
    let mut record = vec![format!("installed-game\t{}\t{}\t{name}", prefix.display(), exe.display())];
    write_record(&record_file, &record)?;
    if targets.steam && steam.running() {
        return Err(format!("Steam was opened while it installed. Close Steam and set it up again: the installed game in {} is used, not installed twice.", prefix.display()));
    }
    if let Some(crate::binary::Binary::Pe(pe)) = crate::binary::identify(&exe) {
        if let Some(what) = pe.protection {
            not_fixed.push(format!("The installed program is protected by {what}, which Wine/Proton can't run: it won't start from Steam as it is."));
        }
    }
    if proton::store_version(&exe) {
        not_fixed.push(STORE_VERSION.into());
    }
    let own = proton::ignored_dlls(&exe);
    let mut env = vec![("STEAM_COMPAT_DATA_PATH", prefix.display().to_string())];
    let umu = crate::umu::find(&prefix, &exe);
    let fixes_tool = umu.as_ref().and_then(|u| protonfixes_tool(&steam, u, Some(&prefix), &mut done, &mut not_fixed));
    if let (Some(umu), Some(_)) = (&umu, &fixes_tool) {
        env.extend(umu.env());
    }
    add_overrides(&mut env, &own);
    add_no_gamepad(&mut env, proton::gilrs_crash(&exe).as_deref(), &mut done);
    // Windows parts the installed program needs that Proton lacks (an XNA game whose installer
    // only got as far as .NET: Clean'em Up), into the install's prefix.
    let mut parts = proton::missing_parts(&exe);
    // Not what's in the prefix already (set up again: Kenshi's mfc100).
    let bits64 = matches!(crate::binary::identify(&exe), Some(crate::binary::Binary::Pe(pe)) if pe.bits == 64);
    parts.retain(|(dll, provider)| ![prefix.join("drive_c"), prefix.join("pfx/drive_c")].iter().any(|d| proton::in_prefix(d, dll, provider, bits64)));
    if let Some(version) = parts.iter().find_map(|(_, p)| if let proton::Provider::OldXna(v) = p { Some(*v) } else { None }) {
        not_fixed.push(format!("XNA {version}, which it's made with: nothing installs it any more (Microsoft took it down; winetricks has 3.1 and 4.0), so it won't start until a copy of xnafx{}_redist.msi is installed into its prefix.", version.replace('.', "")));
    }
    let mut components: Vec<&str> = parts.iter().filter_map(|(_, p)| if let proton::Provider::Component(c) = p { Some(*c) } else { None }).collect();
    components.dedup();
    winetricks_into(steam.tool_dir(&tool).as_deref(), &prefix, &components, exe.parent().unwrap_or(&prefix), &mut done, &mut not_fixed);
    // The installed game's folder: the one up to three above the program that holds the
    // installer's uninstaller or a repack's _Redist (Mycopunk's steam_emu.ini is three
    // folders below its program), else the program's own.
    let game_folder = exe.ancestors().skip(1).take(4).find(|d| d.join("_Redist").is_dir() || fs::read_dir(d).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy().to_lowercase().starts_with("unins"))).or(exe.parent());
    if game_folder.is_some_and(|f| rune_emulator(f, 0)) {
        add_rune(&mut env, &own, &mut done);
    }
    // Unreal's launcher (an installed game's shortcut often points to it: Witch Cabin Cleanup's
    // WCC.exe) only checks for Microsoft's VC++ runtime and refuses Proton's, then starts the
    // game's program, which runs on it: started directly, as setup_windows does for downloads.
    let (start, args): (PathBuf, Vec<String>) = match crate::binary::unreal_bootstrap(&exe) {
        Some((target, own)) => {
            done.push(format!("Starts {} directly, as Unreal's launcher would after checking for Microsoft's VC++ runtime (newer launchers refuse the one Proton brings).", target.strip_prefix(exe.parent().unwrap_or(&prefix)).unwrap_or(&target).display()));
            (target, own.split_whitespace().map(String::from).collect())
        }
        None => (exe.clone(), Vec::new()),
    };
    let workdir = start.parent().unwrap_or(&prefix);
    let icon = windows_icon(game, &exe, &mut record);
    let fixed = fixes_tool.is_some();
    let tool = fixes_tool.unwrap_or(tool);
    if targets.menu {
        let umu_run = proton::umu_run(&mut done)?;
        let exec = umu_command(&umu_run, steam.tool_dir(&tool).as_deref(), &env, &start, &args);
        let entry = write_entry_as(game, &name, &exec.iter().map(|a| exec_arg(a)).collect::<Vec<_>>(), workdir, &icon, false)?;
        // Undo goes backwards: the entry first in the file is removed last.
        record.insert(0, format!("created\t{}", entry.display()));
        done.push(format!("Added \"{name}\" to the app menu, under Games, run with {tool} in that folder's Wine prefix."));
        if proton::umu_blocked() {
            not_fixed.push("This system's AppArmor (Ubuntu) stops the sandbox Proton runs in, so the app-menu entry can't start the game yet: run \"gamefix allow-sandbox\" once (it asks for your password). A Steam shortcut (--steam) works without it.".into());
        }
    }
    if targets.steam {
        let line = if args.is_empty() { launch_options(&env, &[], "") } else { shortcut_options(&env, &args) };
        let shortcuts = steam.shortcuts();
        let shortcut = steam::Shortcut { name: &name, exe: &start, start_dir: workdir, icon: if icon.starts_with('/') { &icon } else { "" }, launch_options: &line };
        let appid = steam::add_shortcut(&shortcuts, &shortcut)?;
        record.push(format!("steam-shortcut\t{appid}\t{}", shortcuts.display()));
        let config = steam.config();
        let previous = steam::compat_tool(&config, appid)?;
        steam::set_compat_tool(&config, appid, Some(&tool))?;
        record.push(format!("steam-compat\t{appid}\t{}\t{}", config.display(), previous.map_or("-".to_string(), |p| format!("={p}"))));
        done.push(format!("Added \"{name}\" to Steam as a non-Steam game, run with {tool} in that folder's Wine prefix."));
    }
    write_record(&record_file, &record)?;
    if targets.menu {
        refresh_menu();
    }
    if let Some(umu) = umu.as_ref().filter(|_| fixed) {
        done.push(protonfixes_done(umu, &tool));
    }
    if !own.is_empty() {
        done.push(format!("Wine uses the game's own {} instead of its built-in copy, as Windows would.", dll_files(&own)));
    }
    Ok(Outcome { done, not_fixed })
}

/// JOGL's 64-bit native jars for the version an export carries (from its jars' manifests),
/// downloaded next to them: `gluegen-rt-natives-linux-amd64.jar`, `jogl-all-natives-linux-amd64.jar`.
/// Maven Central names some releases with a suffix (Rainbeats' 2.1.5 is 2.1.5-01 there).
fn jogl_natives(lib: &Path) -> Result<(Vec<PathBuf>, String), String> {
    let mut created = Vec::new();
    let mut version = String::new();
    for (artifact, group) in [("gluegen-rt", "org/jogamp/gluegen"), ("jogl-all", "org/jogamp/jogl")] {
        let target = lib.join(format!("{artifact}-natives-linux-amd64.jar"));
        if target.exists() {
            continue;
        }
        let manifest = std::process::Command::new("unzip").arg("-p").arg(lib.join(format!("{artifact}.jar"))).arg("META-INF/MANIFEST.MF").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let v = manifest.lines().find_map(|l| l.strip_prefix("Implementation-Version:")).map(|v| v.trim().to_string()).ok_or(format!("Its {artifact}.jar doesn't say which JOGL version it is, so its 64-bit parts couldn't be fetched."))?;
        let fetched = [v.clone(), format!("{v}-01")].iter().any(|v| {
            let url = format!("https://repo1.maven.org/maven2/{group}/{artifact}/{v}/{artifact}-{v}-natives-linux-amd64.jar");
            let ok = std::process::Command::new("curl").args(["-sfL", "--max-time", "60", "-o"]).arg(&target).arg(&url).status().is_ok_and(|s| s.success());
            let zip = fs::read(&target).is_ok_and(|b| b.starts_with(b"PK\x03\x04"));
            if !(ok && zip) {
                let _ = fs::remove_file(&target);
            }
            ok && zip
        });
        if !fetched {
            return Err(format!("JOGL {v}'s 64-bit parts weren't found on Maven Central; 64-bit Java can't draw it with OpenGL."));
        }
        created.push(target);
        version = v;
    }
    Ok((created, version))
}

/// A Proton a Steam game could be switched to.
#[derive(Debug, PartialEq)]
pub struct ProtonChoice {
    /// Steam's internal name, for `switch_proton`.
    pub tool: String,
    /// As Steam's list names it.
    pub label: String,
    /// ProtonDB's reports say it runs with this one.
    pub suggested: bool,
    /// What to tell the person before they pick it.
    pub warnings: Vec<String>,
}

/// Valve's before anything else for a game with anti-cheat, which isn't tested on other builds of
/// Wine; ProtonDB's pick first otherwise. Newest first within each.
fn ordered_protons(tools: Vec<String>, current: Option<&str>, suggested: Option<&str>, prefix: Option<(u32, u32)>, anticheat: bool) -> Vec<ProtonChoice> {
    let valve = |t: &str| t.starts_with("proton_");
    let mut choices: Vec<ProtonChoice> = tools
        .into_iter()
        .filter(|t| Some(t.as_str()) != current)
        .map(|tool| {
            let mut warnings = Vec::new();
            if let (Some((major, _)), Some((made, _))) = (steam::tool_version(&tool), prefix) {
                if major < made {
                    warnings.push("It's older than the Proton that made this game's Windows setup: going back can break that setup, saves included. Back them up first.".to_string());
                }
            }
            if anticheat && !valve(&tool) {
                warnings.push("It isn't made by Valve: the game's anti-cheat wasn't tested on it.".to_string());
            }
            ProtonChoice { label: steam::tool_label(&tool), suggested: suggested == Some(tool.as_str()), warnings, tool }
        })
        .collect();
    // Experimental and Hotfix (no version) count as newest.
    choices.sort_by_key(|c| std::cmp::Reverse(steam::tool_version(&c.tool).unwrap_or((u32::MAX, 0))));
    choices.sort_by_key(|c| (!valve(&c.tool) && anticheat, !c.suggested || anticheat, !valve(&c.tool)));
    choices
}

/// The Protons a Steam game's Windows build could be switched to, for when it won't start on the
/// one it has. This is the one thing gamefix changes for a game with anti-cheat: it's Steam's own
/// setting and leaves what the game loads of its own alone (`check::hands_off`). The person picks
/// (a failed start may have nothing to do with Proton). Err says why there are none.
pub fn proton_choices(game: &Game, report: &Report) -> Result<Vec<ProtonChoice>, String> {
    let appid = steam::installed_app(&game.root).ok_or("It isn't a Steam game: Steam's Proton setting doesn't start it.")?;
    if game.main().is_some() {
        return Err("This is its Linux build: setting a Proton would make Steam swap in the Windows build instead.".into());
    }
    if game.windows.is_none() {
        return Err("gamefix doesn't see a Windows program here for Proton to run.".into());
    }
    if let Some(hint) = proton::hint(appid).filter(|h| h.advice == Advice::AntiCheat) {
        return Err(format!("Its anti-cheat stops it under Proton ({}). Another Proton wouldn't get past that.", hint.reason()));
    }
    let anticheat = proton::anticheat(&game.root);
    if let Some((what, _)) = anticheat.iter().find(|(_, works)| !works) {
        return Err(format!("It uses {what}, an anti-cheat that doesn't run under Proton. Another Proton wouldn't get past that."));
    }
    let steam = Steam::find().ok_or("Steam isn't installed, or nobody has logged in to it yet.")?;
    let suggested = proton::hint(appid).and_then(|h| match h.advice {
        Advice::Ge => steam.newest_ge(),
        Advice::Official(version) => Some(steam::official_name(&version)),
        _ => None,
    });
    let mut tools = steam.tools();
    // Steam fetches one of Valve's by itself when a game is set to it.
    tools.extend(suggested.clone().filter(|s| !tools.contains(s)));
    let current = steam::compat_tool(&steam.config(), appid).ok().flatten();
    let compat = steam.prefix(&game.root, appid);
    let made = compat.parent().and_then(|d| fs::read_to_string(d.join("version")).ok()).and_then(|v| steam::tool_version(v.trim()));
    Ok(ordered_protons(tools, current.as_deref(), suggested.as_deref(), made, report.hands_off.is_some() || !anticheat.is_empty()))
}

/// Sets a Steam game to one of `proton_choices`, as Properties → Compatibility does; undo puts
/// back what it had.
pub fn switch_proton(game: &Game, report: &Report, tool: &str) -> Result<Vec<String>, String> {
    let choices = proton_choices(game, report)?;
    let choice = choices.iter().find(|c| c.tool == tool).ok_or_else(|| format!("{tool} isn't one of the Protons this game can be switched to."))?;
    let steam = Steam::find().ok_or("Steam isn't installed, or nobody has logged in to it yet.")?;
    if steam.running() {
        return Err(STEAM_OPEN.into());
    }
    let appid = steam::installed_app(&game.root).ok_or("It isn't a Steam game.")?;
    let config = steam.config();
    let previous = steam::compat_tool(&config, appid)?;
    let file = record_path(game);
    fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let mut record: Vec<String> = fs::read_to_string(&file).unwrap_or_default().lines().map(String::from).collect();
    record.push(format!("steam-compat\t{appid}\t{}\t{}", config.display(), previous.map_or("-".to_string(), |p| format!("={p}"))));
    write_record(&file, &record)?;
    steam::set_compat_tool(&config, appid, Some(tool))?;
    Ok(vec![format!("Set it to run with {} in Steam. Undo puts back what it had.", choice.label)])
}

/// A Windows-only game, run with Proton by Steam, like ticking "Force the use of a specific
/// Steam Play compatibility tool" in its properties. A Steam game gets the Proton ProtonDB's
/// reports say runs it (Steam's own choice stays when there's none); a download becomes a
/// non-Steam shortcut with GE-Proton (`game_proton`). Games whose anti-cheat stops them are left alone.
/// ClickOnce's files carry ".deploy" (`scan::clickonce`) until Windows' ClickOnce service
/// installs them under their real names; Wine has no such service and setup.exe only
/// downloads prerequisites from links Microsoft took down. So the program's folder is mirrored
/// in ~/.local/share/gamefix/clickonce/<slug> as links named without ".deploy" (the game's
/// files stay as they are; what it writes beside itself lands there, and undo keeps a folder
/// that isn't empty). ClickOnce's own manifests are left out: Wine would read
/// `<name>.exe.manifest` as the program's side-by-side manifest. The folder; each link and
/// folder is recorded.
fn clickonce_links(game: &Game, program: &Path, record: &mut Vec<String>) -> Result<PathBuf, String> {
    let source = program.parent().ok_or("ClickOnce program without a folder")?;
    let farm = data_home().join("gamefix/clickonce").join(slug(&game.name));
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let dir = farm.join(&rel);
        if !dir.is_dir() {
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            record.push(format!("created-dir\t{}", dir.display()));
        }
        for entry in fs::read_dir(source.join(&rel)).map_err(|e| e.to_string())?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(rel.join(&name));
                continue;
            }
            let lower = name.to_lowercase();
            if lower.ends_with(".manifest") || lower.ends_with(".application") {
                continue;
            }
            let link = dir.join(name.strip_suffix(".deploy").unwrap_or(&name));
            if link.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(entry.path(), &link).map_err(|e| format!("{}: {e}", link.display()))?;
                record.push(format!("created\t{}", link.display()));
            }
        }
    }
    Ok(farm)
}

fn setup_windows(game: &Game, report: &Report, exe: &crate::scan::Found, targets: &Targets) -> Result<Outcome, String> {
    // Steam's Protons are used for app-menu entries too; without Steam, umu's folder.
    let steam = steam_or_umu(targets)?;
    if targets.steam && steam.running() {
        return Err(STEAM_OPEN.into());
    }
    let appid = steam::installed_app(&game.root);
    if appid.is_some() && !targets.steam {
        return Err("It's a Steam game: start it from Steam, or set it up in Steam (add --steam).".into());
    }
    let own: Vec<String> = report.problems.iter().find_map(|p| if let Problem::OwnWindowsDlls(d) = p { Some(d.clone()) } else { None }).unwrap_or_default();
    let gilrs: Option<String> = report.problems.iter().find_map(|p| if let Problem::GamepadCrash(v) = p { Some(v.clone()) } else { None });
    let mut components: Vec<&str> = report.problems.iter().flat_map(|p| match p {
        Problem::MissingWindowsParts(parts) => parts.iter().filter_map(|(_, p)| if let proton::Provider::Component(c) = p { Some(*c) } else { None }).collect(),
        _ => Vec::new(),
    }).collect();
    components.dedup();
    let old_xna = report.problems.iter().find_map(|p| match p {
        Problem::MissingWindowsParts(parts) => parts.iter().find_map(|(_, p)| if let proton::Provider::OldXna(v) = p { Some(*v) } else { None }),
        _ => None,
    });
    let hint = appid.and_then(proton::hint);
    let mut done = Vec::new();
    let mut not_fixed = Vec::new();
    if let Some(version) = old_xna {
        not_fixed.push(format!("XNA {version}, which it's made with: nothing installs it any more (Microsoft took it down; winetricks has 3.1 and 4.0), so it won't start until a copy of xnafx{}_redist.msi is installed into its prefix.", version.replace('.', "")));
    }
    if let Some(hint) = hint.as_ref().filter(|h| h.advice == Advice::AntiCheat) {
        not_fixed.push(format!("Its anti-cheat stops it under Proton ({}). Nothing on this side gets past that, so nothing was changed.", hint.reason()));
        return Ok(Outcome { done, not_fixed });
    }
    let anticheat = proton::anticheat(&game.root);
    if let Some((what, _)) = anticheat.iter().find(|(_, works)| !works) {
        not_fixed.push(format!("It uses {what}, an anti-cheat that doesn't run under Proton. Nothing on this side gets past that, so nothing was changed."));
        return Ok(Outcome { done, not_fixed });
    }
    if report.problems.iter().any(|p| matches!(p, Problem::StoreVersion)) {
        not_fixed.push(STORE_VERSION.into());
    }
    for (what, _) in &anticheat {
        not_fixed.push(format!("It uses {what}: that runs under Proton only if the game's developer turned it on. If it won't start or can't go online, nothing on this side can change that."));
    }
    if record_path(game).exists() {
        undo(game)?;
    }
    let advised = match hint.as_ref().map(|h| &h.advice) {
        Some(Advice::Ge) => match steam.ge_for(appid.and_then(|id| steam.prefix(&game.root, id).parent().map(Path::to_path_buf)).as_deref()) {
            Some(tool) => Some(tool),
            None => match proton::fetch_ge(&steam) {
                Ok(tool) => {
                    done.push(format!("Downloaded {tool} into Steam's compatibility tools (undo leaves it: other games can use it)."));
                    Some(tool)
                }
                Err(e) => {
                    not_fixed.push(format!("{e} ProtonDB's reports say it runs with GE-Proton; ProtonUp-Qt (Flathub) can install that."));
                    None
                }
            },
        },
        Some(Advice::Official(version)) => Some(steam::official_name(version)),
        _ => None,
    };
    if let Some(appid) = appid {
        let options = proton::options(appid, &proton::gpu_makers());
        let mut record = Vec::new();
        if let (Some(tool), Some(hint)) = (advised, &hint) {
            let config = steam.config();
            let previous = steam::compat_tool(&config, appid)?;
            steam::set_compat_tool(&config, appid, Some(&tool))?;
            record.push(format!("steam-compat\t{appid}\t{}\t{}", config.display(), previous.map_or("-".to_string(), |p| format!("={p}"))));
            done.push(format!("Set it to run with {tool} in Steam: {}.", hint.reason()));
            // Steam fetches one of Valve's Protons a game is set to by itself (tested: Cookard, 8.0).
            if let Advice::Official(version) = &hint.advice {
                if !steam.tools().contains(&tool) {
                    done.push(format!("Steam downloads Proton {version} the first time it starts the game."));
                }
            }
        }
        let mut env: Vec<(&str, String)> = options.iter().flat_map(|o| o.env.iter().map(|(k, v)| (k.as_str(), v.clone()))).collect();
        add_overrides(&mut env, &own);
        let mut gamepad = Vec::new();
        add_no_gamepad(&mut env, gilrs.as_deref(), &mut gamepad);
        let args = options.as_ref().map(|o| o.args.clone()).unwrap_or_default();
        let file = steam.localconfig();
        let previous = steam::launch_options(&file, appid)?;
        let line = launch_options(&env, &args, previous.as_deref().unwrap_or(""));
        if line != previous.clone().unwrap_or_default() {
            steam::set_launch_options(&file, appid, Some(&line))?;
            done.push(match &previous {
                Some(p) if !p.trim().is_empty() => format!("Changed its launch options in Steam to {line} (they were {p})."),
                _ => format!("Set its launch options in Steam to {line}."),
            });
            record.push(format!("steam-launch\t{appid}\t{}\t{}", file.display(), previous.map_or("-".to_string(), |p| format!("={p}"))));
            if let Some(o) = &options {
                done.push(format!("  {}: on ProtonDB these fixed it for {} players, where Steam's default Proton failed for {}.", o.text(), o.reports, o.of));
            }
            if !own.is_empty() {
                done.push(format!("  WINEDLLOVERRIDES={}: Wine uses the game's own {} instead of its built-in copy, as Windows would.", proton::overrides(&own), dll_files(&own)));
            }
            done.extend(gamepad.into_iter().map(|g| format!("  {g}")));
        }
        install_components(&steam, game, appid, &components, &mut done, &mut not_fixed, &mut record);
        if record.is_empty() {
            if not_fixed.is_empty() {
                not_fixed.push("ProtonDB's reports don't name a Proton or launch options that run it better than Steam's own setup, so nothing was changed.".into());
            }
            return Ok(Outcome { done, not_fixed });
        }
        let record_file = record_path(game);
        fs::create_dir_all(record_file.parent().unwrap()).map_err(|e| e.to_string())?;
        write_record(&record_file, &record)?;
        return Ok(Outcome { done, not_fixed });
    }
    let program = game.full(exe);
    let umu = crate::umu::find(&game.root, &program);
    let prefix = data_home().join("gamefix/prefixes").join(slug(&game.name));
    let fixes_tool = umu.as_ref().and_then(|u| protonfixes_tool(&steam, u, Some(&prefix), &mut done, &mut not_fixed));
    let proton = match &fixes_tool {
        Some(tool) => tool.clone(),
        None => game_proton(&steam, Some(&prefix), &mut done, &mut not_fixed)?,
    };
    // GOG's own way of starting it, when gamefix picked GOG's program.
    let gog = crate::gog::read(&game.root).filter(|g| g.program == program);
    let workdir = gog.as_ref().and_then(|g| g.workdir.clone()).unwrap_or_else(|| program.parent().unwrap_or(&game.root).to_path_buf());
    let args = gog.as_ref().map(|g| g.args.clone()).unwrap_or_default();
    // Unreal's launcher only checks Microsoft's VC++ runtime, then starts the game's program.
    // Newer ones want a newer build than Proton's own (Starship Troopers: 14.42.34438, Wine's
    // is 14.42.34433), and a Proton update puts Wine's back over an installed one: the game's
    // program, started directly, runs on Wine's.
    // The icon players know, from the program they'd start (an Unreal launcher's has it too).
    let shown = program.clone();
    let (program, workdir, args) = match crate::binary::unreal_bootstrap(&program) {
        Some((target, own)) => {
            done.push(format!("Starts {} directly, as Unreal's launcher would after checking for Microsoft's VC++ runtime (newer launchers refuse the one Proton brings).", target.strip_prefix(&game.root).unwrap_or(&target).display()));
            let dir = target.parent().unwrap_or(&game.root).to_path_buf();
            (target, dir, own.split_whitespace().map(String::from).chain(args).collect())
        }
        None => (program, workdir, args),
    };
    // A ClickOnce program runs from links named without ".deploy" (`clickonce_links`).
    let mut links_record = Vec::new();
    let (program, workdir) = if program.to_string_lossy().to_lowercase().ends_with(".exe.deploy") {
        let farm = clickonce_links(game, &program, &mut links_record)?;
        done.push(format!("Runs its ClickOnce package from ~/.local/share/gamefix/clickonce/{}, links to its files under the names they'd have once installed (without \".deploy\"); Windows' ClickOnce installer doesn't work under Wine.", slug(&game.name)));
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        (farm.join(&name[..name.len() - ".deploy".len()]), farm)
    } else {
        (program, workdir)
    };
    let file = steam.shortcuts();
    let mut env = Vec::new();
    if let (Some(umu), Some(_)) = (&umu, &fixes_tool) {
        env.extend(umu.env());
    }
    let mut own_prefix = None;
    // RPG Maker XP's runtime package, in a prefix of gamefix's own that Steam is pointed to.
    match report.problems.iter().find_map(|p| if let Problem::RgssRtp(kind) = p { Some(*kind) } else { None }) {
        Some("XP") => {
            let umu = proton::umu_run(&mut done)?;
            let tool_dir = steam.tool_dir(&proton).ok_or(format!("Couldn't find where {proton} is installed."))?;
            let (prefix, notes, problem) = crate::rpgmaker::xp_prefix(&umu, &tool_dir, &proton)?;
            done.extend(notes);
            not_fixed.extend(problem);
            done.push("Has Steam run it in the RPG Maker XP prefix, ~/.local/share/gamefix/prefixes/rpg-maker-xp (STEAM_COMPAT_DATA_PATH in its launch options).".into());
            env.push(("STEAM_COMPAT_DATA_PATH", prefix.display().to_string()));
        }
        Some(kind) => not_fixed.push(format!("RPG Maker {kind}'s runtime package: gamefix installs only XP's so far; install it into the game's Proton prefix ({}).", crate::rpgmaker::RTP_PAGE)),
        None => {}
    }
    if let Some((gog, helper)) = gog.as_ref().and_then(|g| Some((g, g.helper.as_ref()?))).filter(|_| !env.iter().any(|(k, _)| *k == "STEAM_COMPAT_DATA_PATH")) {
        match gog_prefix(&steam, &proton, game, gog, helper) {
            Ok((prefix, note)) => {
                done.push(note);
                env.push(("STEAM_COMPAT_DATA_PATH", prefix.display().to_string()));
                own_prefix = Some(prefix);
            }
            Err(e) => not_fixed.push(e),
        }
    }
    // An app-menu entry runs it with umu-run, which needs a prefix of its own: the game's in
    // gamefix's prefixes folder, which a Steam shortcut made with it uses too, so both share
    // the game's settings and saves.
    if targets.menu && !env.iter().any(|(k, _)| *k == "STEAM_COMPAT_DATA_PATH") {
        let dir = data_home().join("gamefix/prefixes").join(slug(&game.name));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // Its real path (/var/home, not /home, on Bazzite), as Steam will be given it.
        let dir = fs::canonicalize(&dir).map_err(|e| e.to_string())?;
        env.push(("STEAM_COMPAT_DATA_PATH", dir.display().to_string()));
        own_prefix = Some(dir);
    }
    add_overrides(&mut env, &own);
    add_no_gamepad(&mut env, gilrs.as_deref(), &mut done);
    if rune_emulator(&game.root, 0) {
        add_rune(&mut env, &own, &mut done);
    }
    let mut record = links_record;
    if let Some(prefix) = &own_prefix {
        record.push(format!("game-prefix\t{}", prefix.display()));
    }
    let icon = windows_icon(game, &shown, &mut record);
    if targets.menu {
        let umu_run = proton::umu_run(&mut done)?;
        let exec = umu_command(&umu_run, steam.tool_dir(&proton).as_deref(), &env, &program, &args);
        let entry = write_entry(game, &exec.iter().map(|a| exec_arg(a)).collect::<Vec<_>>(), &workdir, &icon, false)?;
        // Undo goes backwards: the entry first in the file is removed last.
        record.insert(0, format!("created\t{}", entry.display()));
        done.push(format!("Added \"{}\" to the app menu, under Games (run with {proton} through umu-run).", game.name));
        if proton::umu_blocked() {
            not_fixed.push("This system's AppArmor (Ubuntu) stops the sandbox Proton runs in, so the app-menu entry can't start the game yet: run \"gamefix allow-sandbox\" once (it asks for your password). A Steam shortcut (--steam) works without it.".into());
        }
    }
    let mut shortcut_id = None;
    if targets.steam {
        let line = shortcut_options(&env, &args);
        let steam_icon = if icon.starts_with('/') { icon.as_str() } else { "" };
        let shortcut = steam::Shortcut { name: &game.name, exe: &program, start_dir: &workdir, icon: steam_icon, launch_options: &line };
        let appid = steam::add_shortcut(&file, &shortcut)?;
        record.push(format!("steam-shortcut\t{appid}\t{}", file.display()));
        let config = steam.config();
        let previous = steam::compat_tool(&config, appid)?;
        steam::set_compat_tool(&config, appid, Some(&proton))?;
        record.push(format!("steam-compat\t{appid}\t{}\t{}", config.display(), previous.map_or("-".to_string(), |p| format!("={p}"))));
        shortcut_id = Some(appid);
    }
    match (&own_prefix, shortcut_id) {
        (Some(prefix), _) => {
            winetricks_into(steam.tool_dir(&proton).as_deref(), prefix, &components, &game.root, &mut done, &mut not_fixed);
        }
        (None, Some(appid)) => install_components(&steam, game, appid, &components, &mut done, &mut not_fixed, &mut record),
        (None, None) => {}
    }

    let record_file = record_path(game);
    fs::create_dir_all(record_file.parent().unwrap()).map_err(|e| e.to_string())?;
    write_record(&record_file, &record)?;
    if targets.menu {
        refresh_menu();
        if let Some(prefix) = &own_prefix {
            done.push(format!("Its Wine prefix (its settings and saves) is {} (undo leaves it).", prefix.display()));
        }
    }
    if targets.steam {
        done.push(format!("Added \"{}\" to Steam as a non-Steam game.", game.name));
    }
    match umu.as_ref().filter(|_| fixes_tool.is_some()) {
        Some(umu) => done.push(protonfixes_done(umu, &proton)),
        None => done.push(format!("Set it to run with Proton ({proton}).")),
    }
    if !own.is_empty() {
        done.push(format!("Set WINEDLLOVERRIDES={} for it: Wine uses the game's own {} instead of its built-in copy, as Windows would.", proton::overrides(&own), dll_files(&own)));
    }
    if gog.as_ref().is_some_and(|g| g.program == program) {
        done.push(format!("Starts it the way GOG Galaxy does: {}{}.", program.strip_prefix(&game.root).unwrap_or(&program).display(), if args.is_empty() { String::new() } else { format!(" {}", args.join(" ")) }));
    }
    Ok(Outcome { done, not_fixed })
}

/// GOG's first-run helper (what Galaxy runs once after installing: Beyond Good and Evil's puts
/// Creative's eax.dll into Windows' system folder and writes Ubisoft's registry keys), run
/// silently with Galaxy's arguments into a Wine prefix of the game's own,
/// ~/.local/share/gamefix/prefixes/<slug>, which its shortcut then uses. Run once per prefix (a
/// `gog-helper` file there names it). Undo leaves the prefix: the game's settings and saves
/// are in it.
fn gog_prefix(steam: &Steam, tool: &str, game: &Game, gog: &crate::gog::Info, helper: &Path) -> Result<(PathBuf, String), String> {
    let name = helper.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let failed = |what: &str| format!("GOG's first-run helper ({name}) couldn't be run: {what}. It sets up what the game expects from Windows; the game may not start without it.");
    let dir = data_home().join("gamefix/prefixes").join(slug(&game.name));
    fs::create_dir_all(&dir).map_err(|e| failed(&e.to_string()))?;
    // Its real path (/var/home, not /home, on Bazzite), as Steam will be given it.
    let dir = fs::canonicalize(&dir).map_err(|e| failed(&e.to_string()))?;
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let shown = fs::canonicalize(&home).ok().and_then(|h| dir.strip_prefix(h).ok().map(|d| format!("~/{}", d.display()))).unwrap_or_else(|| dir.display().to_string());
    if fs::read_to_string(dir.join("gog-helper")).is_ok_and(|t| t.trim() == name) {
        return Ok((dir, format!("Its Steam shortcut uses the game's own Wine prefix, {shown}, where GOG's first-run helper ran before.")));
    }
    let mut fetched = Vec::new();
    let umu = proton::umu_run(&mut fetched).map_err(|e| failed(&e))?;
    let tool_dir = steam.tool_dir(tool).ok_or_else(|| failed(&format!("{tool} wasn't found")))?;
    let game_dir = format!("Z:{}", gog.dir.display()).replace('/', "\\");
    let status = Command::new(&umu)
        .arg(helper)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/Language=English", "/LANG=english", "/galaxyclient", "/nodesktopshortcut"])
        .arg(format!("/DIR={game_dir}"))
        .arg(format!("/ProductId={}", gog.id))
        .current_dir(helper.parent().unwrap_or(&gog.dir))
        .env("WINEPREFIX", &dir)
        .env("PROTONPATH", &tool_dir)
        .env("GAMEID", "umu-0")
        .env("PROTON_SET_GAME_DRIVE", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    crate::disc::wait_for_prefix(&dir);
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => return Err(failed(&format!("it ended with {s}"))),
        Err(e) => return Err(failed(&format!("umu-run: {e}"))),
    }
    fs::write(dir.join("gog-helper"), format!("{name}\n")).map_err(|e| failed(&e.to_string()))?;
    Ok((dir, fetched.into_iter().map(|f| f + " ").collect::<String>() + &format!("Ran GOG's first-run helper ({name}) with {tool} into a Wine prefix of the game's own, {shown}, which its Steam shortcut uses (undo leaves it: the game's settings and saves are there).")))
}

/// Windows components (winetricks) for a game run in a prefix of gamefix's own, which
/// protontricks doesn't know, or a Steam prefix on a system without protontricks: umu-run's
/// winetricks into that prefix (`prefix` is the folder holding `pfx`), with the Proton in
/// `tool_dir`. Whether all of them went in.
fn winetricks_into(tool_dir: Option<&Path>, prefix: &Path, components: &[&str], game_root: &Path, done: &mut Vec<String>, not_fixed: &mut Vec<String>) -> bool {
    let mut all = true;
    // XNA goes in by its own installer: winetricks' recipes install Microsoft's .NET first
    // (dotnet20sp2 for 3.1, dotnet40 for 4.0), which hung in GE-Proton's prefix with nothing
    // running, and XNA doesn't need it: on Wine Mono ColorLogic (XNA 3.1) plays.
    let (xna, components): (Vec<&str>, Vec<&str>) = components.iter().partition(|c| matches!(**c, "xna31" | "xna40"));
    for component in xna {
        match proton::umu_run(done).map_err(|e| e.to_string()).and_then(|umu| install_xna(&umu, tool_dir, prefix, component, game_root)) {
            Ok(note) => done.push(note),
            Err(e) => {
                all = false;
                not_fixed.push(e);
            }
        }
    }
    if components.is_empty() {
        return all;
    }
    let list = components.join(" ");
    let installed = proton::umu_run(done).ok().zip(tool_dir).is_some_and(|(umu, tool_dir)| {
        let status = Command::new(umu).arg("winetricks").arg("-q").args(proton::winetricks_args(Some(tool_dir), &components)).env("WINEPREFIX", prefix).env("PROTONPATH", tool_dir).env("GAMEID", "umu-0").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        crate::disc::wait_for_prefix(prefix);
        status.is_ok_and(|s| s.success())
    });
    if installed {
        done.push(format!("Installed {list} into its Wine prefix (winetricks; undo leaves them, they're harmless)."));
    } else {
        not_fixed.push(format!("Installing {list} with winetricks failed; `WINEPREFIX={} umu-run winetricks {list}` in a terminal shows why.", prefix.display()));
    }
    all && installed
}

/// The Proton that last ran in a Steam prefix (`compatdata`: the folder holding `pfx`): Proton
/// writes its own fonts folder as the second line of `config_info` there.
fn prefix_proton(compatdata: &Path) -> Option<PathBuf> {
    let info = fs::read_to_string(compatdata.join("config_info")).ok()?;
    Path::new(info.lines().nth(1)?.trim()).ancestors().find(|d| d.join("proton").is_file()).map(Path::to_path_buf)
}

/// Microsoft's XNA redistributable (`component`: xna31 or xna40) into `prefix` with msiexec,
/// quietly: the copy the game ships (ColorLogic's Setup/xnafx31_redist.msi) when there is one,
/// else the one winetricks downloads (its link and SHA-256, `proton::xna_download`), kept in
/// ~/.cache/gamefix. What was done, or why not.
fn install_xna(umu: &Path, tool_dir: Option<&Path>, prefix: &Path, component: &str, game_root: &Path) -> Result<String, String> {
    let version = if component == "xna31" { "3.1" } else { "4.0" };
    let file = format!("xnafx{}_redist.msi", version.replace('.', ""));
    let failed = |why: &str| format!("Installing XNA {version} (Microsoft's {file}) failed: {why}.");
    let native = prefix.join(format!("pfx/drive_c/Program Files (x86)/Common Files/Microsoft Shared/XNA/Framework/v{version}/XnaNative.dll"));
    if native.is_file() {
        return Ok(format!("XNA {version} is already in its Wine prefix."));
    }
    let mut todo = vec![(game_root.to_path_buf(), 0)];
    let mut shipped = None;
    while let Some((dir, depth)) = todo.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() && depth < 3 {
                todo.push((path, depth + 1));
            } else if entry.file_name().to_string_lossy().eq_ignore_ascii_case(&file) {
                shipped = Some(path);
            }
        }
    }
    let (msi, source) = match shipped {
        Some(msi) => (msi, "the copy the game brings"),
        None => {
            let (url, sha) = proton::xna_download(component).ok_or_else(|| failed("winetricks, which says where to get it, wasn't found"))?;
            let cache = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/gamefix");
            let msi = cache.join(&file);
            let matches = |p: &Path| Command::new("sha256sum").arg(p).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next() == Some(sha.as_str()));
            if !matches(&msi) {
                fs::create_dir_all(&cache).map_err(|e| failed(&e.to_string()))?;
                let part = msi.with_extension("part");
                let ok = Command::new("curl").args(["-sfL", "--retry", "3", "--max-time", "600", "-o"]).arg(&part).arg(&url).status().is_ok_and(|s| s.success());
                if !ok || !matches(&part) {
                    let _ = fs::remove_file(&part);
                    return Err(failed(if ok { "the download doesn't match its checksum" } else { "the download failed (no network?)" }));
                }
                fs::rename(&part, &msi).map_err(|e| failed(&e.to_string()))?;
            }
            (msi, "downloaded from Microsoft's archived page, as winetricks does")
        }
    };
    let wine = |args: &[&str]| {
        let mut command = Command::new(umu);
        command.args(args).current_dir(msi.parent().unwrap_or(Path::new("/"))).env("WINEPREFIX", prefix).env("GAMEID", "umu-0");
        if let Some(dir) = tool_dir {
            command.env("PROTONPATH", dir);
        }
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()
    };
    // XNA 4.0's installer quits at its launch check (NotWinFx4ClientAction) unless the registry
    // says .NET 4's client profile is there; Wine Mono doesn't say so, but runs XNA 4.0 games
    // (Clean'em Up). Passing NETFRAMEWORK4CLIENT=1 to msiexec didn't get past it.
    if component == "xna40" {
        let key = r"HKLM\Software\Microsoft\NET Framework Setup\NDP\v4\Client";
        let _ = wine(&["reg", "add", key, "/v", "Install", "/t", "REG_DWORD", "/d", "1", "/f", "/reg:32"]);
        let _ = wine(&["reg", "add", key, "/v", "Version", "/t", "REG_SZ", "/d", "4.0.30319", "/f", "/reg:32"]);
    }
    let mut command = Command::new(umu);
    command.args(["msiexec", "/i"]).arg(msi.file_name().unwrap_or_default()).arg("/quiet").current_dir(msi.parent().unwrap_or(Path::new("/"))).env("WINEPREFIX", prefix).env("GAMEID", "umu-0");
    if let Some(dir) = tool_dir {
        command.env("PROTONPATH", dir);
    }
    let status = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    crate::disc::wait_for_prefix(prefix);
    match status {
        Ok(s) if s.success() && native.is_file() => Ok(format!("Installed XNA {version} into its Wine prefix ({source}; undo leaves it).")),
        Ok(s) if s.success() => Err(failed("the installer ended without putting XnaNative.dll in place")),
        Ok(s) => Err(failed(&format!("the installer ended with {s}"))),
        Err(e) => Err(failed(&format!("umu-run: {e}"))),
    }
}

/// The command an app-menu entry starts a Windows game with: umu-run with the prefix, the
/// Proton (Steam's tool folder; else umu fetches GE-Proton itself) and the game's id for
/// protonfixes (UMU_ID is GAMEID under umu-run), then the launch settings Steam would get.
/// Where umu-run looks up a Proton given by name: Steam's compatibilitytools.d in the data
/// folder (umu's STEAM_COMPAT).
fn umu_tools() -> PathBuf {
    data_home().join("Steam/compatibilitytools.d")
}

/// Words of a command line with where each starts and ends and its value unquoted: double
/// quotes (menu entries' Exec, with backslash escapes) and single quotes (Steam's launch options,
/// which sh reads).
fn command_words(text: &str) -> Vec<(usize, usize, String)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut words = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].1.is_whitespace() {
            i += 1;
            continue;
        }
        let start = chars[i].0;
        let mut value = String::new();
        let mut quote: Option<char> = None;
        while i < chars.len() && (quote.is_some() || !chars[i].1.is_whitespace()) {
            let c = chars[i].1;
            match (quote, c) {
                (None, '"' | '\'') => quote = Some(c),
                (Some(q), _) if c == q => quote = None,
                (q, '\\') if q != Some('\'') && i + 1 < chars.len() => {
                    i += 1;
                    value.push(chars[i].1);
                }
                _ => value.push(c),
            }
            i += 1;
        }
        let end = chars.get(i).map_or(text.len(), |c| c.0);
        words.push((start, end, value));
    }
    words
}

/// `text` with every word naming the old runtime's run.sh somewhere it no longer is (a Steam
/// library that moved, or Steam's stub since November 2026) replaced by `new`, quoted by
/// `quote`; None when there's none.
fn repoint_runtime(text: &str, new: &str, quote: fn(&str) -> String) -> Option<String> {
    let stale = |p: &str| p != new && crate::system::runtime_run(p) && !Path::new(p).parent().is_some_and(crate::system::real_runtime);
    let mut out = String::new();
    let mut last = 0;
    for (start, end, value) in command_words(text) {
        if stale(&value) {
            out.push_str(&text[last..start]);
            out.push_str(&quote(new));
            last = end;
        }
    }
    (last > 0).then(|| out + &text[last..])
}

/// Points what gamefix wrote that starts games through Steam's old runtime at where the runtime
/// is now: app-menu entries always; the Steam shortcuts and Steam games' launch options gamefix
/// set, while Steam is closed (else at a later start). Steam's update of 2026-11-14 left a stub
/// in ubuntu12_32/steam-runtime, whose run.sh starts games without the runtime's libraries, and
/// the scout tool's copy moves with its Steam library. Runs whenever gamefix does; a launcher
/// can call it at start. Says what changed.
pub fn repair_runtime() -> Vec<String> {
    let Some(runtime) = crate::system::OldRuntime::find() else { return Vec::new() };
    let new = runtime.run.display().to_string();
    let mut changed = Vec::new();
    for entry in fs::read_dir(data_home().join("applications")).into_iter().flatten().flatten() {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().starts_with("gamefix-") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let mut any = false;
        let rewritten: String = text
            .lines()
            .map(|line| {
                let fixed = line.strip_prefix("Exec=").and_then(|exec| repoint_runtime(exec, &new, exec_arg)).map(|e| format!("Exec={e}"));
                any |= fixed.is_some();
                fixed.unwrap_or_else(|| line.to_string()) + "\n"
            })
            .collect();
        if any && fs::write(&path, rewritten).is_ok() {
            changed.push(path.display().to_string());
        }
    }
    if Steam::find().is_some_and(|s| !s.running()) {
        let records = fs::read_dir(data_home().join("gamefix/games")).into_iter().flatten().flatten().filter_map(|e| fs::read_to_string(e.path()).ok());
        for record in records {
            for line in record.lines() {
                let fields: Vec<&str> = line.split('\t').collect();
                let (Some(kind), Some(Ok(appid)), Some(file)) = (fields.first(), fields.get(1).map(|a| a.parse::<u32>()), fields.get(2)) else { continue };
                let file = Path::new(file);
                match *kind {
                    "steam-shortcut" => {
                        let change = |_: &str, s: &str| repoint_runtime(s, &new, sh_word).unwrap_or_else(|| s.to_string());
                        if steam::edit_shortcut(file, appid, &change, true).unwrap_or(false) {
                            changed.push(format!("{} (shortcut {appid})", file.display()));
                        }
                    }
                    "steam-launch" => {
                        let Ok(Some(options)) = steam::launch_options(file, appid) else { continue };
                        if let Some(fixed) = repoint_runtime(&options, &new, sh_word) {
                            if steam::set_launch_options(file, appid, Some(&fixed)).is_ok() {
                                changed.push(format!("{} (app {appid})", file.display()));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if changed.iter().any(|c| c.ends_with(".desktop")) {
        refresh_menu();
    }
    changed
}

/// A Proton as an entry names it for umu-run: by its folder's name when it's in umu's tools
/// folder (GE-Proton: that folder stays where it is when a Steam library moves), else by its path.
fn entry_proton(tool_dir: &Path) -> String {
    let canonical = |p: &Path| fs::canonicalize(p).ok();
    match (tool_dir.parent().and_then(canonical), canonical(&umu_tools()), tool_dir.file_name()) {
        (Some(parent), Some(tools), Some(name)) if parent == tools => name.to_string_lossy().into_owned(),
        _ => tool_dir.display().to_string(),
    }
}

/// App-menu entries gamefix made whose Proton isn't where they say any more: Steam moves its
/// own Protons along with a library (moving the user's to another drive broke 23 entries).
/// Each is pointed at the Proton of the same folder name where Steam has it now. Runs whenever
/// gamefix does; a launcher can call it at start. Returns the entries it changed.
pub fn repair_protons() -> Vec<PathBuf> {
    let Some(steam) = Steam::find() else { return Vec::new() };
    let find = |name: &str| {
        steam.libraries().into_iter().map(|l| l.join("steamapps/common").join(name)).chain([steam.root.join("compatibilitytools.d").join(name), umu_tools().join(name)]).find(|d| d.join("toolmanifest.vdf").is_file())
    };
    let mut changed = Vec::new();
    for entry in fs::read_dir(data_home().join("applications")).into_iter().flatten().flatten() {
        let path = entry.path();
        if !entry.file_name().to_string_lossy().starts_with("gamefix-") {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let mut moved = false;
        let rewritten: String = text
            .lines()
            .map(|line| {
                let fixed = line.strip_prefix("Exec=").and_then(|exec| {
                    let (start, end, value) = exec_token(exec, "PROTONPATH=")?;
                    let old = Path::new(&value);
                    if !old.is_absolute() || old.is_dir() {
                        return None;
                    }
                    let new = find(&old.file_name()?.to_string_lossy())?;
                    Some(format!("Exec={}{}{}", &exec[..start], exec_arg(&format!("PROTONPATH={}", entry_proton(&new))), &exec[end..]))
                });
                moved |= fixed.is_some();
                fixed.unwrap_or_else(|| line.to_string()) + "\n"
            })
            .collect();
        if moved && fs::write(&path, rewritten).is_ok() {
            changed.push(path);
        }
    }
    if !changed.is_empty() {
        refresh_menu();
    }
    changed
}

/// The argument of an Exec line starting with `prefix` (`PROTONPATH=`): where it is in the line
/// and what follows the prefix, its quotes taken off. An argument with escapes in it (exec_arg's
/// backslashes) isn't one gamefix would rewrite, so it's left out.
fn exec_token(exec: &str, prefix: &str) -> Option<(usize, usize, String)> {
    let bytes = exec.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b' ' {
            i += 1;
            continue;
        }
        let start = i;
        let quoted = bytes[i] == b'"';
        if quoted {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(bytes.len());
        } else {
            while i < bytes.len() && bytes[i] != b' ' {
                i += 1;
            }
        }
        let token = &exec[start..i];
        let inner = if quoted { token.trim_start_matches('"').trim_end_matches('"') } else { token };
        if let Some(value) = inner.strip_prefix(prefix) {
            return (!value.contains('\\')).then(|| (start, i, value.replace("%%", "%")));
        }
    }
    None
}

fn umu_command(umu_run: &Path, tool_dir: Option<&Path>, env: &[(&str, String)], program: &Path, args: &[String]) -> Vec<String> {
    let get = |key: &str| env.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
    let mut command = vec!["env".to_string()];
    command.extend(get("STEAM_COMPAT_DATA_PATH").map(|p| format!("WINEPREFIX={p}")));
    command.push(format!("PROTONPATH={}", tool_dir.map_or("GE-Proton".to_string(), entry_proton)));
    command.push(format!("GAMEID={}", get("UMU_ID").unwrap_or_else(|| "umu-0".into())));
    command.extend(env.iter().filter(|(k, _)| !["STEAM_COMPAT_DATA_PATH", "UMU_ID"].contains(k)).map(|(k, v)| format!("{k}={v}")));
    command.push(umu_run.display().to_string());
    command.push(program.display().to_string());
    command.extend(args.iter().cloned());
    command
}

/// Launch options with arguments for the program after it: Steam puts the program last in
/// whatever it runs, so they go through `sh -c 'exec "$@" <args>' sh %command%`, as for Windows
/// shortcuts (`shortcut_options`). Unchanged when there are none, or they're already there.
fn with_game_args(options: String, args: &[String]) -> String {
    if args.is_empty() || options.contains("exec \"$@\"") {
        return options;
    }
    let script = format!("exec \"$@\" {}", args.iter().map(|a| sh_word(a)).collect::<Vec<_>>().join(" "));
    let wrapped = format!("sh -c {} sh %command%", sh_word(&script));
    if options.contains("%command%") {
        options.replacen("%command%", &wrapped, 1)
    } else {
        // Bare game arguments (or nothing) were all there was: they stay after the program.
        format!("{wrapped} {options}").trim_end().to_string()
    }
}

/// A non-Steam shortcut's launch options. Steam drops `%command%` from them and puts its launch
/// helpers and the program at the very end (seen in its console log), so arguments for the
/// program can't follow `%command%`: `sh -c 'exec "$@" <arguments>' sh %command%` puts them
/// after it.
fn shortcut_options(env: &[(&str, String)], args: &[String]) -> String {
    if args.is_empty() {
        return launch_options(env, &[], "");
    }
    let script = format!("exec \"$@\" {}", args.iter().map(|a| if a.is_empty() { "''".to_string() } else { sh_word(a) }).collect::<Vec<_>>().join(" "));
    settings(env, "").into_iter().chain([format!("sh -c {} sh %command%", sh_word(&script))]).collect::<Vec<_>>().join(" ")
}

/// Installs winetricks components into the game's Proton prefix with protontricks (the host's,
/// else Flathub's); on a system with neither, with umu-run's winetricks and the Proton that last
/// ran in the prefix (another one would convert it). The prefix only exists once Steam has started the game, so before that
/// it says to start it once and set it up again. Undo leaves them: a prefix can't be cleanly
/// rolled back, and they're harmless there.
fn install_components(steam: &Steam, game: &Game, appid: u32, components: &[&str], done: &mut Vec<String>, not_fixed: &mut Vec<String>, record: &mut Vec<String>) {
    if components.is_empty() {
        return;
    }
    let list = components.join(" ");
    if !steam.prefix(&game.root, appid).is_dir() {
        not_fixed.push(format!("The Windows parts it needs ({list}) go into its Proton prefix, which Steam makes the first time it starts the game: start it once (it may fail), close Steam, then run gamefix setup again."));
        return;
    }
    let args = proton::winetricks_args(None, components);
    let run = |mut command: Command| command.arg(appid.to_string()).arg("-q").args(&args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
    let installed = match Command::new("protontricks").arg("--version").output() {
        Ok(_) => run(Command::new("protontricks")),
        Err(_) if Command::new("flatpak").args(["info", "com.github.Matoking.protontricks"]).output().is_ok_and(|o| o.status.success()) => {
            let mut flatpak = Command::new("flatpak");
            flatpak.args(["run", "com.github.Matoking.protontricks"]);
            run(flatpak)
        }
        Err(_) => {
            let compatdata = steam.prefix(&game.root, appid);
            let compatdata = compatdata.parent().unwrap_or(&compatdata);
            match prefix_proton(compatdata) {
                Some(tool_dir) => {
                    if winetricks_into(Some(&tool_dir), compatdata, components, &game.root, done, not_fixed) {
                        record.push(format!("installed\t{appid}\t{list}"));
                    }
                }
                None => not_fixed.push(format!("The Windows parts it needs ({list}) weren't installed: this system has no protontricks, and which Proton made the game's prefix couldn't be read. Protontricks (on Flathub) can install them: `protontricks {appid} {list}`.")),
            }
            return;
        }
    };
    if installed {
        record.push(format!("installed\t{appid}\t{list}"));
        done.push(format!("Installed {list} into its Proton prefix (protontricks; undo leaves them, they're harmless)."));
    } else {
        not_fixed.push(format!("Installing {list} with protontricks failed; `protontricks {appid} {list}` in a terminal shows why."));
    }
}

/// The Proton a game that isn't Steam's runs with: GE-Proton, the one that made its prefix
/// (`Steam::ge_for`), else the newest installed, else the latest downloaded (the user's
/// choice). Valve's Protons can't play most game videos outside Steam: their GStreamer has no libav (Experimental 11.0's libgstlibav.so needs
/// libavcodec.so.58, which neither it nor steamrt4 has), so no H.264, MPEG-2 or WMV; Steam
/// covers its own games by converting their videos on Valve's side. Corrupted Boundary (Unreal
/// 4) sat on a black screen waiting on an MPEG-2 intro; GE ships FFmpeg. protonfixes only runs
/// in GE too. A prefix Valve's Proton already made (`steam::made_by`) keeps Valve's: switching
/// would upgrade it under the game.
fn game_proton(steam: &Steam, prefix: Option<&Path>, done: &mut Vec<String>, not_fixed: &mut Vec<String>) -> Result<String, String> {
    if prefix.and_then(steam::made_by).is_some_and(|m| !m.starts_with("GE-Proton")) {
        if let Some(valve) = steam.proton() {
            return Ok(valve);
        }
    }
    if let Some(ge) = steam.ge_for(prefix) {
        return Ok(ge);
    }
    match proton::fetch_ge(steam) {
        Ok(ge) => {
            done.push(if steam.stands_in() {
                format!("Downloaded {ge} into {} (undo leaves it: other games can use it). Without Steam, Windows games run with it through umu-run.", steam.root.join("compatibilitytools.d").display())
            } else {
                format!("Downloaded {ge} into Steam's compatibility tools (undo leaves it: other games can use it). Games that aren't Steam's run with it: Valve's Protons can't play most game videos outside Steam.")
            });
            Ok(ge)
        }
        Err(e) => {
            if steam.stands_in() {
                return Err(format!("{e} Without Steam, Windows games need GE-Proton: set it up again once the download can go through."));
            }
            let valve = steam.proton().ok_or(format!("{e} No other Proton is installed in Steam either: install Proton Experimental (Library → Tools), or GE-Proton with ProtonUp-Qt (Flathub), then set it up again."))?;
            not_fixed.push(format!("{e} It runs with {valve} for now, which can't play most game videos outside Steam; ProtonUp-Qt (Flathub) can install GE-Proton."));
            Ok(valve)
        }
    }
}

/// Whether setting this game up would download GE-Proton first (about 560 MB), for a launcher
/// to ask before: a game that isn't Steam's, set up with Proton (a Windows program, an
/// installer or a disc), no GE installed, and no prefix Valve's Proton made already.
pub fn missing_ge(game: &Game, report: &Report) -> bool {
    let with_proton = game.main().is_none() && (game.windows.is_some() || game.cd_installer.is_some() || !report.installers.is_empty() || report.problems.iter().any(|p| matches!(p, Problem::Disc { installer: Some(_), .. })));
    let valve_prefix = steam::made_by(&data_home().join("gamefix/prefixes").join(slug(&game.name))).is_some_and(|m| !m.starts_with("GE-Proton"));
    with_proton && !valve_prefix && steam::installed_app(&game.root).is_none() && Steam::find().unwrap_or_else(|| Steam::umu_only(&data_home())).newest_ge().is_none()
}

/// A Proton whose protonfixes has a fix for this game: the GE-Proton that made its prefix, else
/// the newest installed, else another installed one carrying it (UMU-Proton), else the latest
/// GE-Proton, downloaded. Valve's Protons have no protonfixes.
fn protonfixes_tool(steam: &Steam, umu: &crate::umu::Game, prefix: Option<&Path>, done: &mut Vec<String>, not_fixed: &mut Vec<String>) -> Option<String> {
    let has_fix = |tool: &str| steam.tool_dir(tool).is_some_and(|dir| umu.fixed_by(&dir));
    if let Some(tool) = steam.ge_for(prefix).filter(|t| has_fix(t)).or_else(|| steam.newest_ge().filter(|t| has_fix(t))).or_else(|| steam.tools().into_iter().rev().find(|t| has_fix(t))) {
        return Some(tool);
    }
    match proton::fetch_ge(steam) {
        Ok(tool) => {
            done.push(format!("Downloaded {tool} into Steam's compatibility tools (undo leaves it: other games can use it)."));
            if has_fix(&tool) {
                return Some(tool);
            }
            not_fixed.push(format!("protonfixes has a fix for this game ({}, {}), but {tool}'s copy doesn't have it yet.", umu.title, umu.id));
        }
        Err(e) => not_fixed.push(format!("{e} protonfixes, part of GE-Proton, has a fix for this game ({}, {}); ProtonUp-Qt (Flathub) can install GE-Proton.", umu.title, umu.id)),
    }
    None
}

fn protonfixes_done(umu: &crate::umu::Game, tool: &str) -> String {
    let env: Vec<String> = umu.env().iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("Set it to run with {tool}: its protonfixes has a fix for this game ({}, {}), which {} in its launch options point it to.", umu.title, umu.id, env.join(" "))
}

/// Adds WINEDLLOVERRIDES making Wine use the game's own copies of these DLLs to the settings.
fn add_overrides(env: &mut Vec<(&str, String)>, dlls: &[String]) {
    if dlls.is_empty() {
        return;
    }
    add_override(env, proton::overrides(dlls));
}

fn add_override(env: &mut Vec<(&str, String)>, value: String) {
    match env.iter_mut().find(|(k, _)| *k == "WINEDLLOVERRIDES") {
        Some((_, v)) => *v = format!("{v};{value}"),
        None => env.push(("WINEDLLOVERRIDES", value)),
    }
}

/// A game cracked with RUNE's Steam emulator: a `steam_emu.ini` naming RUNE in its folder (it
/// loads through the game's version.dll and steamclient64.dll, or replaces steam_api64.dll).
/// Wine has to load those DLLs instead of its own, and Proton's lsteamclient, which passes
/// steamclient calls on to the real Steam, has to stay out: the settings the user found make
/// such games (Borderlands 4, Mycopunk) start.
fn rune_emulator(folder: &Path, depth: usize) -> bool {
    fs::read_dir(folder).into_iter().flatten().flatten().any(|entry| {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => depth < 5 && rune_emulator(&path, depth + 1),
            Ok(t) if t.is_file() && entry.file_name().eq_ignore_ascii_case("steam_emu.ini") => fs::read(&path).is_ok_and(|text| String::from_utf8_lossy(&text).to_lowercase().contains("rune")),
            _ => false,
        }
    })
}

/// RUNE's settings (`rune_emulator`) added to a Windows game's (`own`: the DLLs it already
/// sends to the game's copies).
fn add_rune(env: &mut Vec<(&str, String)>, own: &[String], done: &mut Vec<String>) {
    let dlls: Vec<String> = ["version", "steamclient64"].iter().filter(|d| !own.iter().any(|o| o == *d)).map(|d| d.to_string()).collect();
    add_overrides(env, &dlls);
    env.push(("PROTON_DISABLE_LSTEAMCLIENT", "1".into()));
    done.push("It's cracked with RUNE's Steam emulator: set Wine to load the game's version.dll and steamclient64.dll (WINEDLLOVERRIDES) and kept Proton's Steam client out (PROTON_DISABLE_LSTEAMCLIENT=1).".into());
}

/// A game whose controller code crashes on Wine's (`proton::gilrs_crash`): Wine's controller
/// service turned off, so it starts without controllers.
fn add_no_gamepad(env: &mut Vec<(&str, String)>, gilrs: Option<&str>, done: &mut Vec<String>) {
    let Some(version) = gilrs else { return };
    add_override(env, proton::NO_GAMEPAD.into());
    done.push(format!("Its controller code (gilrs {version}) crashes under Wine once a controller is connected: turned Wine's controller service off for it ({}), so it plays with keyboard and mouse.", proton::NO_GAMEPAD));
}

fn dll_files(dlls: &[String]) -> String {
    dlls.iter().map(|d| format!("{d}.dll")).collect::<Vec<_>>().join(", ")
}

/// Steam runs launch options with `sh -c`, `%command%` standing for its launch helpers and the
/// game. What gamefix adds fits around options already there (`gamemoderun %command%`, or bare
/// game arguments like `-insecure`), and a setting the options already have is left as it is.
fn fit_options(existing: &str, command: &str) -> String {
    let existing = existing.trim();
    if existing.contains("%command%") {
        existing.replacen("%command%", command, 1)
    } else if existing.is_empty() {
        command.to_string()
    } else {
        format!("{command} {existing}")
    }
}

/// `env` as shell settings, leaving out those the options already have. Steam itself preloads
/// its overlay, so LD_PRELOAD adds to it instead of replacing it.
fn settings(env: &[(&str, String)], existing: &str) -> Vec<String> {
    let words: Vec<&str> = existing.split_whitespace().collect();
    env.iter()
        .filter(|(k, _)| matches!(*k, "LD_PRELOAD" | "LD_LIBRARY_PATH") || !words.iter().any(|w| w.starts_with(&format!("{k}="))))
        // The value quoted on its own: it can hold the game's folder, whose name is the
        // download's (a `$(...)` or `"` in it would otherwise run, or end the quotes).
        .map(|(k, v)| if matches!(*k, "LD_PRELOAD" | "LD_LIBRARY_PATH") { format!("{k}=\"${{{k}:+${k}:}}\"{}", sh_word(v)) } else { format!("{k}={}", sh_word(v)) })
        .collect()
}

fn sh_word(v: &str) -> String {
    if v.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.=+:,".contains(c)) { v.to_string() } else { format!("'{}'", v.replace('\'', "'\\''")) }
}

/// A Windows game's options from ProtonDB: settings first, game arguments right after
/// `%command%`, leaving out arguments the options already have.
fn launch_options(env: &[(&str, String)], args: &[String], existing: &str) -> String {
    let words: Vec<&str> = existing.split_whitespace().collect();
    let settings = settings(env, existing);
    let args: Vec<&String> = args.iter().filter(|a| !words.contains(&a.split(' ').next().unwrap_or(""))).collect();
    if settings.is_empty() && args.is_empty() {
        return existing.to_string();
    }
    let command = args.iter().fold("%command%".to_string(), |c, a| format!("{c} {a}"));
    settings.into_iter().chain([fit_options(existing, &command)]).collect::<Vec<_>>().join(" ")
}

/// A Linux build's options: the settings exported, the wrappers (Steam's old runtime's run.sh,
/// then the helper hiding) gathered in `"$@"` right before `%command%`. Steam keeps a game's
/// options when it's switched to its Windows build, where these fixes get in Proton's way
/// (Particle Fleet's Windows build ended up inside bwrap and played badly), so they only
/// apply without STEAM_COMPAT_PROTON, which Steam sets for every Proton launch and for no native
/// one (tested: Cookard, Moonlighter in the Steam Linux Runtime).
fn native_options(env: &[(&str, String)], runtime: Option<&Path>, wrap: Option<&str>, existing: &str) -> String {
    let settings = settings(env, existing);
    let runtime = runtime.map(|r| r.display().to_string()).filter(|r| !existing.contains(r.as_str()));
    if settings.is_empty() && runtime.is_none() && wrap.is_none() {
        return existing.to_string();
    }
    let mut fixes = Vec::new();
    if !settings.is_empty() {
        fixes.push(format!("export {};", settings.join(" ")));
    }
    if let Some(run) = &runtime {
        fixes.push(format!("set -- {};", sh_word(run)));
    }
    fixes.extend(wrap.map(str::to_string));
    let command = if runtime.is_some() || wrap.is_some() { "\"$@\" %command%" } else { "%command%" };
    format!("[ -n \"$STEAM_COMPAT_PROTON\" ] || {{ {} }}; {}", fixes.join(" "), fit_options(existing, command))
}

/// Whether undoing this game's setup changes Steam's files.
pub fn touches_steam(game: &Game) -> bool {
    fs::read_to_string(record_path(game)).is_ok_and(|r| r.lines().any(|l| l.starts_with("steam-")))
}

/// Reverses a setup, newest change first. Returns what was undone.
pub fn undo(game: &Game) -> Result<Vec<String>, String> {
    let record_file = record_path(game);
    let record = fs::read_to_string(&record_file).map_err(|_| format!("{} wasn't set up by gamefix.", game.name))?;
    if record.lines().any(|l| l.starts_with("steam-")) && Steam::find().is_some_and(|s| s.running()) {
        return Err(STEAM_OPEN.into());
    }
    let mut undone = Vec::new();
    for line in record.lines().rev() {
        match line.splitn(4, '\t').collect::<Vec<_>>().as_slice() {
            ["steam-launch", appid, file, previous] => {
                let previous = previous.strip_prefix('=');
                steam::set_launch_options(Path::new(file), appid.parse().map_err(|_| "bad record")?, previous)?;
                undone.push(format!("Restored its launch options in Steam ({})", previous.unwrap_or("none")));
                continue;
            }
            ["steam-compat", appid, file, previous] => {
                let previous = previous.strip_prefix('=');
                steam::set_compat_tool(Path::new(file), appid.parse().map_err(|_| "bad record")?, previous)?;
                undone.push(format!("Restored its compatibility tool in Steam ({})", previous.unwrap_or("none")));
                continue;
            }
            _ => {}
        }
        let parts: Vec<&str> = line.splitn(3, '\t').collect();
        match parts.as_slice() {
            ["created", path] => {
                if fs::remove_file(path).is_ok() {
                    undone.push(format!("Removed {path}"));
                }
            }
            ["created-dir", path] => {
                if fs::remove_dir(path).is_ok() {
                    undone.push(format!("Removed {path}"));
                }
            }
            // A folder gamefix filled through another program (pip's thousands of files), only
            // ever inside gamefix's own data folder.
            ["created-tree", path] if Path::new(path).starts_with(data_home().join("gamefix")) => {
                if fs::remove_dir_all(path).is_ok() {
                    undone.push(format!("Removed {path}"));
                }
            }
            ["replaced", backup, path] => {
                if fs::copy(backup, path).is_ok() && fs::remove_file(backup).is_ok() {
                    undone.push(format!("Restored {path}"));
                }
            }
            ["mode", mode, path] => {
                if let Ok(mode) = u32::from_str_radix(mode, 8) {
                    if fs::set_permissions(path, fs::Permissions::from_mode(mode)).is_ok() {
                        undone.push(format!("Restored the permissions of {path}"));
                    }
                }
            }
            ["game-prefix", prefix] => undone.push(format!("Left its Wine prefix in {prefix}: the game's settings and saves are there. Delete that folder to remove them.")),
            ["installed-game", prefix, ..] => undone.push(format!("Left the installed game in {prefix}: delete that folder to remove it.")),
            ["steam-shortcut", appid, file] => {
                if let Ok(appid) = appid.parse() {
                    if steam::remove_shortcut(Path::new(file), appid)? {
                        undone.push(format!("Removed it from Steam ({file})"));
                    }
                }
            }
            _ => {}
        }
    }
    fs::remove_file(&record_file).map_err(|e| e.to_string())?;
    refresh_menu();
    Ok(undone)
}

/// KDE notices new entries by itself, but only after a while; this makes it immediate.
fn refresh_menu() {
    let _ = Command::new("kbuildsycoca6").arg("--noincremental").output();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_args_in_launch_options() {
        let args = vec!["--disable-gpu-sandbox".to_string()];
        assert_eq!(with_game_args("A=1 %command%".into(), &args), "A=1 sh -c 'exec \"$@\" --disable-gpu-sandbox' sh %command%");
        assert_eq!(with_game_args(String::new(), &args), "sh -c 'exec \"$@\" --disable-gpu-sandbox' sh %command%");
        assert_eq!(with_game_args("A=1 %command%".into(), &[]), "A=1 %command%");
    }

    #[test]
    fn runtime_words() {
        let words = command_words(r#"env A=1 "/run/media/u/New Volume/ubuntu12_32/steam-runtime/run.sh" 'x y' /g/game"#);
        assert_eq!(words.iter().map(|w| w.2.as_str()).collect::<Vec<_>>(), ["env", "A=1", "/run/media/u/New Volume/ubuntu12_32/steam-runtime/run.sh", "x y", "/g/game"]);
        // A run.sh that isn't there any more is pointed at the new one, quoted as the file needs.
        let new = "/s/lib/steamapps/common/SteamLinuxRuntime/steam-runtime/run.sh";
        assert_eq!(repoint_runtime("env X=1 /nowhere/ubuntu12_32/steam-runtime/run.sh /g/game", new, exec_arg).as_deref(), Some("env X=1 /s/lib/steamapps/common/SteamLinuxRuntime/steam-runtime/run.sh /g/game"));
        assert_eq!(repoint_runtime("'/old lib/steamapps/common/SteamLinuxRuntime/steam-runtime/run.sh' %command%", "/new lib/x/steam-runtime/run.sh", sh_word).as_deref(), Some("'/new lib/x/steam-runtime/run.sh' %command%"));
        // Nothing else is touched.
        assert_eq!(repoint_runtime("env X=1 /g/run.sh %command%", new, sh_word), None);
        assert_eq!(repoint_runtime(&format!("{new} %command%"), new, sh_word), None);
    }

    #[test]
    fn setup_folder_names() {
        assert_eq!(setup_folder_name("Bookworm Deluxe", true), "Bookworm Deluxe");
        assert_eq!(setup_folder_name("Mycopunk", false), ".Mycopunk (Windows setup)");
        assert_eq!(setup_folder_name("A/B", false), ".A B (Windows setup)");
        assert_eq!(setup_folder_name(".hidden", false), ".hidden (Windows setup)");
    }

    #[test]
    fn moved_paths_with_spaces_are_quoted() {
        let (from, to) = (Path::new("/home/u/Downloads/simant"), Path::new("/home/u/Downloads/Downloaded Games/simant"));
        // SimAnt's entry: bare words that now hold a space get quoted; Path stays a plain value.
        let entry = "[Desktop Entry]\nExec=flatpak run --filesystem=/home/u/Downloads/simant io.github.dosbox-staging -conf /home/u/Downloads/simant/a.conf %%f\nPath=/home/u/Downloads/simant\n";
        let new = repoint_entry(entry, from, to);
        assert_eq!(new, "[Desktop Entry]\nExec=flatpak run \"--filesystem=/home/u/Downloads/Downloaded Games/simant\" io.github.dosbox-staging -conf \"/home/u/Downloads/Downloaded Games/simant/a.conf\" %%f\nPath=/home/u/Downloads/Downloaded Games/simant\n");
        let exec = new.lines().nth(1).unwrap().strip_prefix("Exec=").unwrap();
        let words: Vec<String> = command_words(exec).into_iter().map(|w| w.2).collect();
        assert_eq!(words[2], "--filesystem=/home/u/Downloads/Downloaded Games/simant");
        // A word already quoted, with characters both escapings touch: stays one word, text kept.
        let entry = "Exec=env \"WINEPREFIX=/g/a\\\\$b c\" x\n";
        let new = repoint_entry(entry, Path::new("/g"), Path::new("/h h"));
        assert_eq!(new, "Exec=env \"WINEPREFIX=/h h/a\\\\$b c\" x\n");
        // Untouched lines stay byte for byte.
        assert_eq!(repoint_entry("Exec=\"/other/x\" \\s\nName=A\n", from, to), "Exec=\"/other/x\" \\s\nName=A\n");
        // Steam launch options: single quotes.
        assert_eq!(repoint_command("STEAM_COMPAT_DATA_PATH=/home/u/Downloads/simant/pfx %command%", from, to, sh_word), "'STEAM_COMPAT_DATA_PATH=/home/u/Downloads/Downloaded Games/simant/pfx' %command%");
        assert_eq!(repoint_command("A='/home/u/Downloads/simant/x y' %command%", from, to, sh_word), "'A=/home/u/Downloads/Downloaded Games/simant/x y' %command%");
    }

    #[test]
    fn repoints_whole_paths_only() {
        let (from, to) = (Path::new("/run/media/u/Games/Woodo"), Path::new("/mnt/new/Woodo"));
        // Records: tab-separated; a longer name beside it stays.
        assert_eq!(repoint("created\t/run/media/u/Games/Woodo/run.sh\n", from, to, false), "created\t/mnt/new/Woodo/run.sh\n");
        assert_eq!(repoint("x\t/run/media/u/Games/Woodo 2/a\t/run/media/u/Games/Woodoo\n", from, to, false), "x\t/run/media/u/Games/Woodo 2/a\t/run/media/u/Games/Woodoo\n");
        // Menu entries: an unquoted path ends at a space; library paths at a colon.
        assert_eq!(repoint("Exec=env WINEPREFIX=/run/media/u/Games/Woodo umu-run x", from, to, true), "Exec=env WINEPREFIX=/mnt/new/Woodo umu-run x");
        assert_eq!(repoint("LD_LIBRARY_PATH=/run/media/u/Games/Woodo:/usr/lib", from, to, true), "LD_LIBRARY_PATH=/mnt/new/Woodo:/usr/lib");
        assert_eq!(repoint("\"/run/media/u/Games/Woodo/Woodo.exe\"", from, to, true), "\"/mnt/new/Woodo/Woodo.exe\"");
        // Both spellings of home, never inside a longer path.
        let (from, to) = (Path::new("/var/home/u/G/x"), Path::new("/var/home/u/H/x"));
        assert_eq!(repoint("a /home/u/G/x/b /var/home/u/G/x", from, to, false), "a /var/home/u/H/x/b /var/home/u/H/x");
        assert_eq!(repoint("/srv/home/u/G/x/b", Path::new("/home/u/G/x"), to, false), "/srv/home/u/G/x/b");
    }

    #[test]
    fn protons_in_the_order_to_try_them() {
        let tools = || ["proton_9", "GE-Proton11-11", "proton_experimental", "proton_11", "GE-Proton11-7", "proton_513"].map(String::from).to_vec();
        let order = |c: &[ProtonChoice]| c.iter().map(|c| c.tool.clone()).collect::<Vec<_>>();
        // With anti-cheat Valve's come first, even past ProtonDB's pick, and the others say why.
        let held = ordered_protons(tools(), Some("proton_11"), Some("GE-Proton11-11"), Some((11, 0)), true);
        assert_eq!(order(&held), ["proton_experimental", "proton_9", "proton_513", "GE-Proton11-11", "GE-Proton11-7"]);
        assert!(held[3].suggested && held[3].warnings.iter().any(|w| w.contains("isn't made by Valve")));
        assert!(held[0].warnings.is_empty());
        // Older than what made the prefix: said so.
        assert!(held[1].warnings.iter().any(|w| w.contains("older")) && held[2].warnings.iter().any(|w| w.contains("older")));
        // Without it, ProtonDB's pick first.
        let free = ordered_protons(tools(), None, Some("GE-Proton11-11"), None, false);
        assert_eq!(order(&free)[..3], ["GE-Proton11-11", "proton_experimental", "proton_11"]);
        assert!(free.iter().all(|c| c.warnings.is_empty()));
        assert_eq!(free[1].label, "Proton Experimental");
        assert_eq!((steam::tool_label("proton_513"), steam::tool_label("proton_11")), ("Proton 5.13".to_string(), "Proton 11.0".to_string()));
        assert_eq!((steam::tool_version("GE-Proton11-7"), steam::tool_version("11.0-100")), (Some((11, 7)), Some((11, 0))));
    }

    #[test]
    fn wrappers_on_entries() {
        let dir = std::env::temp_dir().join(format!("gamefix-wrapper-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (entry, record) = (dir.join("gamefix-g.desktop"), dir.join("g.log"));
        let exec = "env WINEPREFIX=/p /usr/bin/umu-run \"/g/My Game.exe\"";
        fs::write(&entry, format!("[Desktop Entry]\nName=G\nExec={exec}\nPath=/g\n")).unwrap();
        fs::write(&record, format!("created\t{}\ngame-prefix\t/p\n", entry.display())).unwrap();
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        super::set_wrapper(&record, Some(&words(&["/home/x/lobby", "sandbox", "my game", "--"]))).unwrap();
        assert!(fs::read_to_string(&entry).unwrap().contains(&format!("\nExec=/home/x/lobby sandbox \"my game\" -- {exec}\nPath=/g\n")));
        assert_eq!(super::recorded_wrapper(&record).unwrap(), words(&["/home/x/lobby", "sandbox", "my game", "--"]));
        // Replaced, not stacked; then taken away.
        super::set_wrapper(&record, Some(&words(&["/l", "sandbox", "g", "--"]))).unwrap();
        assert!(fs::read_to_string(&entry).unwrap().contains(&format!("\nExec=/l sandbox g -- {exec}\n")));
        super::set_wrapper(&record, None).unwrap();
        assert!(fs::read_to_string(&entry).unwrap().contains(&format!("\nExec={exec}\n")));
        assert!(super::recorded_wrapper(&record).is_none() && fs::read_to_string(&record).unwrap().contains("game-prefix"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rune_emulator_settings() {
        let dir = std::env::temp_dir().join(format!("gamefix-rune-{}", std::process::id()));
        fs::create_dir_all(dir.join("Game_Data/Plugins/x86_64")).unwrap();
        assert!(!super::rune_emulator(&dir, 0));
        fs::write(dir.join("Game_Data/Plugins/x86_64/steam_emu.ini"), "### =-RUNE- -==\n[Settings]\n").unwrap();
        assert!(super::rune_emulator(&dir, 0));
        fs::remove_dir_all(&dir).unwrap();
        let mut env = vec![("WINEDLLOVERRIDES", "version=n,b".to_string())];
        super::add_rune(&mut env, &["version".to_string()], &mut Vec::new());
        assert_eq!(super::launch_options(&env, &[], ""), "WINEDLLOVERRIDES='version=n,b;steamclient64=n,b' PROTON_DISABLE_LSTEAMCLIENT=1 %command%");
    }

    #[test]
    fn umu_commands() {
        let env = vec![("UMU_ID", "umu-1207658746".to_string()), ("STORE", "gog".to_string()), ("STEAM_COMPAT_DATA_PATH", "/p/bge".to_string()), ("WINEDLLOVERRIDES", "d3d9=n,b".to_string())];
        let command = umu_command(Path::new("/usr/bin/umu-run"), Some(Path::new("/s/GE-Proton11-7")), &env, Path::new("/g/BGE/CheckApplication.exe"), &["-x".to_string()]);
        assert_eq!(command, ["env", "WINEPREFIX=/p/bge", "PROTONPATH=/s/GE-Proton11-7", "GAMEID=umu-1207658746", "STORE=gog", "WINEDLLOVERRIDES=d3d9=n,b", "/usr/bin/umu-run", "/g/BGE/CheckApplication.exe", "-x"]);
        // No Proton found in Steam, no fix: umu fetches GE-Proton, no protonfixes id.
        let command = umu_command(Path::new("/usr/bin/umu-run"), None, &[], Path::new("/g/game.exe"), &[]);
        assert_eq!(command, ["env", "PROTONPATH=GE-Proton", "GAMEID=umu-0", "/usr/bin/umu-run", "/g/game.exe"]);
    }

    #[test]
    fn exec_tokens() {
        let exec = "env WINEPREFIX=/p \"PROTONPATH=/s/common/Proton - Experimental\" GAMEID=umu-0 /usr/bin/umu-run /g/x.exe";
        let (start, end, value) = super::exec_token(exec, "PROTONPATH=").unwrap();
        assert_eq!((&exec[start..end], value.as_str()), ("\"PROTONPATH=/s/common/Proton - Experimental\"", "/s/common/Proton - Experimental"));
        let exec = "env PROTONPATH=GE-Proton11-11 GAMEID=umu-0 /usr/bin/umu-run /g/x.exe";
        assert_eq!(super::exec_token(exec, "PROTONPATH=").unwrap().2, "GE-Proton11-11");
        assert!(super::exec_token("env GAMEID=umu-0 umu-run x", "PROTONPATH=").is_none());
    }

    #[test]
    fn installer_folder_names() {
        assert_eq!(unpacked_name(Path::new("/g/MazeBurrow_v0_7_LinuxInstaller")), "MazeBurrow_v0_7");
        assert_eq!(unpacked_name(Path::new("/g/game-linux-x86_64-setup.run")), "game");
        assert_eq!(unpacked_name(Path::new("/g/Installer")), "Installer (unpacked)");
        assert_eq!(unpacked_name(Path::new("/g/UDKInstall-RetroBikePrk.exe")), "RetroBikePrk");
    }

    #[test]
    fn slugs_keep_any_alphabet() {
        assert_eq!(slug("Final Shot"), "final-shot");
        assert_eq!(slug("ᗢ"), "ᗢ");
        assert!(slug("!!!").starts_with("game-"));
    }

    #[test]
    fn launch_options_fit_around_existing_ones() {
        let hh = hide_helpers(Path::new(BWRAP), "");
        let env = [("GLIBC_TUNABLES", "glibc.rtld.execstack=2".to_string())];
        let native = |fixes: &str, rest: &str| format!("[ -n \"$STEAM_COMPAT_PROTON\" ] || {{ {fixes} }}; {rest}");
        assert_eq!(native_options(&env, None, None, ""), native("export GLIBC_TUNABLES=glibc.rtld.execstack=2;", "%command%"));
        assert_eq!(native_options(&[], None, Some(hh.as_str()), "STEAM_COMPAT_LAUNCHER_SERVICE=proton %command%"), native(&hh, "STEAM_COMPAT_LAUNCHER_SERVICE=proton \"$@\" %command%"));
        assert_eq!(native_options(&env, None, None, "-insecure"), native("export GLIBC_TUNABLES=glibc.rtld.execstack=2;", "%command% -insecure"));
        assert_eq!(native_options(&[], None, None, "-insecure"), "-insecure");
        assert_eq!(native_options(&env, None, None, "GLIBC_TUNABLES=x %command%"), "GLIBC_TUNABLES=x %command%");
        // From ProtonDB's table: arguments right after %command%, nothing the options already have.
        let wined3d = [("PROTON_USE_WINED3D", "1".to_string())];
        let args = ["-force-d3d11".to_string(), "--rendering-driver vulkan".to_string()];
        assert_eq!(launch_options(&wined3d, &args, ""), "PROTON_USE_WINED3D=1 %command% -force-d3d11 --rendering-driver vulkan");
        assert_eq!(launch_options(&wined3d, &args[..1], "gamemoderun %command% -skipintro"), "PROTON_USE_WINED3D=1 gamemoderun %command% -force-d3d11 -skipintro");
        assert_eq!(launch_options(&wined3d, &args[..1], "PROTON_USE_WINED3D=0 %command% -force-d3d11"), "PROTON_USE_WINED3D=0 %command% -force-d3d11");
        // Steam doesn't pass its old runtime's libraries on to games: its run.sh goes in front.
        let run = Path::new("/home/a b/.local/share/Steam/ubuntu12_32/steam-runtime/run.sh");
        let libs = [("LD_LIBRARY_PATH", "/x/libs".to_string())];
        assert_eq!(native_options(&libs, Some(run), None, ""), native(&format!("export LD_LIBRARY_PATH=\"${{LD_LIBRARY_PATH:+$LD_LIBRARY_PATH:}}\"/x/libs; set -- '{}';", run.display()), "\"$@\" %command%"));
        assert_eq!(native_options(&[], Some(run), Some(hh.as_str()), "gamemoderun %command%"), native(&format!("set -- '{}'; {hh}", run.display()), "gamemoderun \"$@\" %command%"));
        assert_eq!(native_options(&[], Some(run), None, "'/home/a b/.local/share/Steam/ubuntu12_32/steam-runtime/run.sh' %command%"), "'/home/a b/.local/share/Steam/ubuntu12_32/steam-runtime/run.sh' %command%");
    }

    /// Run the way Steam runs them, the fixes apply to a native launch and stay out of a Proton one.
    #[test]
    fn native_options_step_aside_for_proton() {
        let run = Path::new("/a b/run.sh");
        let hh = hide_helpers(Path::new(BWRAP), "");
        let env = [("LD_PRELOAD", "/x.so".to_string())];
        let line = native_options(&env, Some(run), Some(hh.as_str()), "gamemoderun %command% -insecure").replace("gamemoderun", "printf '%s|' \"$LD_PRELOAD\"").replace("%command%", "game");
        let out = |proton: bool| {
            let mut sh = std::process::Command::new("sh");
            sh.arg("-c").arg(&line).env_remove("LD_PRELOAD").env_remove("STEAM_COMPAT_PROTON");
            if proton {
                sh.env("STEAM_COMPAT_PROTON", "1");
            }
            String::from_utf8_lossy(&sh.output().unwrap().stdout).into_owned()
        };
        assert!(out(false).starts_with("/x.so|/a b/run.sh|/usr/bin/bwrap|--dev-bind|/|/|"), "{}", out(false));
        assert!(out(false).ends_with("|game|-insecure|"));
        assert_eq!(out(true), "|game|-insecure|");
    }

    /// A downloaded game's folder name is anyone's text: in launch options it stays a value,
    /// never shell code, whatever it holds.
    #[test]
    fn launch_options_keep_folder_names_as_text() {
        let dir = std::env::temp_dir().join(format!("gamefix-quote-{}", std::process::id()));
        let hostile = format!("{}/a \"$(touch {}/ran)`touch {}/ran`'b/lib.so", dir.display(), dir.display(), dir.display());
        fs::create_dir_all(&dir).unwrap();
        for env in [vec![("LD_PRELOAD", hostile.clone())], vec![("LD_LIBRARY_PATH", hostile.clone())], vec![("STEAM_COMPAT_DATA_PATH", hostile.clone())]] {
            let key = env[0].0;
            for line in [native_options(&env, None, None, ""), launch_options(&env, &[], ""), shortcut_options(&env, &["-x".to_string()])] {
                // The program Steam starts reads it from its environment.
                let script = line.replace("%command%", &format!("sh -c 'printf %s \"${key}\"'"));
                let out = std::process::Command::new("sh").arg("-c").arg(&script).env_remove(key).env_remove("STEAM_COMPAT_PROTON").output().unwrap();
                assert_eq!(String::from_utf8_lossy(&out.stdout), hostile, "{line}");
            }
        }
        let ran = dir.join("ran").exists();
        fs::remove_dir_all(&dir).unwrap();
        assert!(!ran);
    }

    /// Steam drops `%command%` and appends its helpers and the program; the arguments must
    /// still come after the program.
    #[test]
    fn shortcut_arguments_follow_the_program() {
        let args = vec![r".\videos\cdv.avi".to_string(), "it's two".to_string(), String::new()];
        let line = shortcut_options(&[("STEAM_COMPAT_DATA_PATH", "/a b".to_string())], &args);
        assert!(line.starts_with("STEAM_COMPAT_DATA_PATH='/a b' sh -c "), "{line}");
        let steam = format!("{} sh -c 'printf \"%s|\" \"$STEAM_COMPAT_DATA_PATH\" \"$@\"' x game.exe", line.replace("%command%", ""));
        let out = std::process::Command::new("sh").arg("-c").arg(&steam).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), r"/a b|game.exe|.\videos\cdv.avi|it's two||");
        assert_eq!(shortcut_options(&[("A", "1".to_string())], &[]), "A=1 %command%");
    }

    /// The snippet must hide exactly the /proc/self/exe helpers and run the command after it.
    #[test]
    fn hide_helpers_runs_the_command() {
        use std::os::unix::process::CommandExt;
        let mut helper = std::process::Command::new("sleep").arg0("/proc/self/exe").arg("5").spawn().unwrap();
        // The helper's command line can still be empty for a moment after spawn returns.
        let cmdline = format!("/proc/{}/cmdline", helper.id());
        let started = std::time::Instant::now();
        while !fs::read(&cmdline).is_ok_and(|c| c.starts_with(b"/proc/self/exe\0")) {
            assert!(started.elapsed().as_secs() < 4, "the helper never started");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let hh = hide_helpers(Path::new(BWRAP), "");
        let out = std::process::Command::new("sh").arg("-c").arg(format!("{hh} printf '%s ' \"$@\"")).output().unwrap();
        helper.kill().ok();
        let out = String::from_utf8_lossy(&out.stdout);
        assert!(out.starts_with("/usr/bin/bwrap --dev-bind / / "));
        assert!(out.contains(&format!(" --ro-bind /dev/null /proc/{}/cmdline ", helper.id())), "{out}");
        // The font folder: an empty /usr/share/fonts, the real one's entries bound back, ours.
        let out = std::process::Command::new("sh").arg("-c").arg(format!("{} printf '%s|' \"$@\"", hide_helpers(Path::new("/b w/bwrap"), &font_folder(Path::new("/a b's"))))).output().unwrap();
        let out = String::from_utf8_lossy(&out.stdout);
        assert!(out.starts_with("/b w/bwrap|--dev-bind|/|/|--tmpfs|/usr/share/fonts|"), "{out}");
        assert!(out.contains("|--ro-bind|/a b's|/usr/share/fonts/gamefix-arial|"), "{out}");
        if let Some(first) = fs::read_dir("/usr/share/fonts").into_iter().flatten().flatten().next() {
            let p = first.path().display().to_string();
            assert!(out.contains(&format!("|--ro-bind|{p}|{p}|")), "{out}");
        }
    }
}
