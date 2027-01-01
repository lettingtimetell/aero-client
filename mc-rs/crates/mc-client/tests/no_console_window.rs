//! No shipped program may start a console program that brings a console window with it.
//!
//! The released client is a windowed program (its `windowed` feature), and so is `Aero
//! Client.exe`: neither has a console. A console program that one of them starts gets a console
//! window of its own from Windows, a terminal flashing up over the game, unless the start passes
//! `CREATE_NO_WINDOW` (or `DETACHED_PROCESS`, no console at all). The server address lookup's
//! `nslookup` did that on every server-list ping and every join to a server on the default port
//! (on Windows the lookup now asks the system's DNS client and starts no program).
//!
//! This test reads the sources of every crate those programs are built from and fails on a
//! process start in code that runs on Windows outside tests, unless the program has a window of
//! its own ([`WINDOWED_PROGRAMS`], [`WINDOWED_BINDINGS`]) or the command itself gets one of those
//! creation flags: `.creation_flags(..)` with the flag in its argument, in the chain on the start,
//! or (for a start bound with `let [mut] name =`) in a later statement of the same function that
//! begins with `name`, or through `no_window(&mut name, ..)`, a same-file helper that sets such a
//! flag. `Command` imported under another name counts too. It reads code, not comments or
//! strings, and follows `cfg` attributes: test code and code for other systems are left out. A
//! file that only tests compile counts as shipped unless it begins with `#![cfg(test)]` (the
//! `#[cfg(test)]` on its `mod` line is in another file); a file that only other systems compile,
//! by the `cfg` on its `mod` line, is named in [`OTHER_SYSTEMS_ONLY`] with that line, which the
//! test checks is still there. On Windows a second test reads the
//! programs' own headers: the windowed ones must be windowed, and console programs such as `cmd`
//! must read as console programs.
//!
//! What it does not see, short of a real parser, and errs about toward flagging where it can: a
//! flag passed through a variable (flagged), a command moved to another binding or handed to
//! another function before its flags are set (flagged), a `.creation_flags(..)` call nested inside
//! another call of a statement that begins with the command's name (passes), and a start through a
//! re-export or a macro that hides `Command` (unseen).

use std::ops::Range;
use std::path::{Path, PathBuf};

/// Crates no shipped program is built from: the developer launcher.
const NOT_SHIPPED: [&str; 1] = ["mc-launcher"];

/// What a `Command::new` may start without the flag, as the call writes it: Windows programs with
/// a window of their own (the GUI subsystem), which never open a console.
const WINDOWED_PROGRAMS: [&str; 2] = ["\"rundll32.exe\"", "\"explorer.exe\""];

/// The one windowed program started through a variable, pinned to where it is: `ShellUi`'s
/// `open_folder` starts `explorer`, bound from `explorer_path()`, Explorer by its full path. As
/// (file, function, variable, the call it is bound from).
const WINDOWED_BINDINGS: [(&str, &str, &str, &str); 1] = [(
    "mc-client/src/packaged.rs",
    "open_folder",
    "explorer",
    "explorer_path()",
)];

/// Files that only other systems compile: the `cfg` that keeps each out of a Windows build is on
/// its `mod` line, in its parent's file, where this check does not look. `mc-shell`'s `desktop`
/// starts Linux's dialog programs (`zenity`, `kdialog`) for the packaged start; `mc-video`'s
/// `ffmpeg` `process` and `writer` start `ffmpeg` for Linux's replay exports; `mc-ui`'s
/// `system_font` starts `fc-match` for the menus' face where there is no Segoe UI (a Windows build
/// compiles it for its tests only). As (file, parent file, the parent's declaration of it with
/// that `cfg`): a declaration that no longer reads so fails the test rather than let the file's
/// starts pass unchecked.
const OTHER_SYSTEMS_ONLY: [(&str, &str, &str); 4] = [
    (
        "mc-shell/src/desktop.rs",
        "mc-shell/src/lib.rs",
        "#[cfg(target_os = \"linux\")]\nmod desktop;",
    ),
    (
        "mc-video/src/ffmpeg/process.rs",
        "mc-video/src/ffmpeg/mod.rs",
        "#[cfg(target_os = \"linux\")]\nmod process;",
    ),
    (
        "mc-video/src/ffmpeg/writer.rs",
        "mc-video/src/ffmpeg/mod.rs",
        "#[cfg(target_os = \"linux\")]\npub(crate) mod writer;",
    ),
    (
        "mc-ui/src/screens/modmenu/system_font.rs",
        "mc-ui/src/screens/modmenu/mod.rs",
        "#[cfg(any(not(windows), test))]\n#[cfg_attr(windows, allow(dead_code))]\nmod system_font;",
    ),
];

/// How the code starts a program.
const COMMAND: &str = "Command::new";

/// The other ways to start a program. Nothing uses them; a use needs the same care as a
/// `Command` and a rule here.
const OTHER_STARTS: [&str; 3] = ["CreateProcess", "ShellExecute", "WinExec"];

/// The creation flags that keep a console program's console out of sight: a console without a
/// window, or no console at all. Others (`CREATE_NEW_CONSOLE`, none) leave a window.
const NO_WINDOW_FLAGS: [&str; 2] = ["CREATE_NO_WINDOW", "DETACHED_PROCESS"];

#[test]
fn no_shipped_code_starts_a_console_program_with_a_window() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates folder");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates)
        .expect("the crates folder")
        .flatten()
    {
        if !NOT_SHIPPED.iter().any(|name| entry.file_name() == *name) {
            rust_files(&entry.path().join("src"), &mut files);
        }
    }
    files.sort();
    let lookup = Path::new("mc-client")
        .join("src")
        .join("net")
        .join("ping.rs");
    assert!(
        files.iter().any(|file| file.ends_with(&lookup)),
        "no sources under {}",
        crates.display()
    );

    let sources: Vec<(String, String)> = files
        .iter()
        .map(|file| {
            let name = file.strip_prefix(crates).unwrap_or(file).display();
            let text = std::fs::read_to_string(file).expect("a source file");
            (name.to_string(), text)
        })
        .collect();
    // A name given to `Command` in one file can be used in another.
    let aliases: Vec<String> = sources
        .iter()
        .flat_map(|(_, text)| command_aliases(&code_of(text)))
        .collect();
    let path_of = |name: &str| name.replace('\\', "/");
    // The files only other systems compile are still declared that way by their parents.
    for (file, parent, declaration) in OTHER_SYSTEMS_ONLY {
        let declared = sources
            .iter()
            .find(|(name, _)| path_of(name) == parent)
            .is_some_and(|(_, text)| text.replace("\r\n", "\n").contains(declaration));
        assert!(
            declared,
            "{parent} no longer declares {file} for other systems only ({declaration:?}): \
             check the starts in {file} and update OTHER_SYSTEMS_ONLY"
        );
    }
    let mut checked = 0;
    let mut problems = Vec::new();
    for (name, text) in &sources {
        if OTHER_SYSTEMS_ONLY
            .iter()
            .any(|&(file, _, _)| path_of(name) == file)
        {
            continue;
        }
        let found = check(name, text, &aliases);
        checked += found.checked;
        problems.extend(found.problems);
    }
    assert!(
        checked > 0,
        "no process start found, so nothing was checked"
    );
    assert!(
        problems.is_empty(),
        "a process start that may open a console window beside the windowed client: start a \
         console program with `creation_flags(CREATE_NO_WINDOW)` (as `mc-update`'s `no_window` \
         starts the client's self-test), or list a program with a window of its own in \
         WINDOWED_PROGRAMS\n{}",
        problems.join("\n")
    );
}

/// Windows' own "open" gets links and files with an extension only. Folders go through
/// `open_external_folder` to Explorer itself.
#[test]
fn windows_open_gets_links_and_files_never_a_folder() {
    const OPEN: &str = "open_external_target(";
    let mut files = Vec::new();
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    rust_files(&sources, &mut files);
    let mut opened = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).expect("a source file");
        let code = code_of(&text);
        for (at, _) in code.match_indices(OPEN) {
            if code[..at].ends_with("fn ") || !shipped_on_windows(&text, &code, at) {
                continue;
            }
            let open = at + OPEN.len() - 1;
            let close = closing(&code, open).expect("the call's end");
            opened.push(code[open + 1..close].to_owned());
        }
    }
    opened.sort();
    assert_eq!(
        opened,
        [
            "&file",                        // a screenshot, checked to be a PNG
            "std::path::Path::new(&*link)", // a web link, in `open_external_link`
        ],
        "a new use of `open_external_target`: give a folder to `open_external_folder` instead"
    );
}

/// The check on small sources: the address lookup's old `nslookup` start is found and passes with
/// the flag, and windowed programs, tests, other systems' code, comments and strings are told
/// apart from code that ships.
#[test]
fn the_check_finds_a_console_start_and_only_that() {
    let cases = [
        // The address lookup's old start, a console window on every ping and join, and the same
        // start with the flag.
        (
            r#"async fn srv(query: String) {
                let lookup = spawn_blocking(move || {
                    let output = Command::new("nslookup").arg(&query).output().ok()?;
                });
            }"#,
            1,
        ),
        (
            r#"async fn srv(query: String) {
                let lookup = spawn_blocking(move || {
                    let mut command = Command::new("nslookup");
                    #[cfg(windows)]
                    {
                        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                        command.creation_flags(CREATE_NO_WINDOW);
                    }
                });
            }"#,
            0,
        ),
        // Creation flags that still give the console a window don't count.
        (
            r#"fn run() {
                let mut command = Command::new("cmd");
                command.creation_flags(CREATE_NEW_CONSOLE);
            }"#,
            1,
        ),
        // A helper of the same file may set the flags, if it does.
        (
            "fn no_window(c: &mut Command) { c.creation_flags(CREATE_NO_WINDOW); }
             fn run(exe: &Path) { let mut c = Command::new(exe); no_window(&mut c); }",
            0,
        ),
        (
            "fn no_window(c: &mut Command) { c.creation_flags(DETACHED_PROCESS); }
             fn run(exe: &Path) { let mut c = Command::new(exe); no_window(&mut c); }",
            0,
        ),
        (
            "fn no_window(c: &mut Command) {}
             fn run(exe: &Path) { let mut c = Command::new(exe); no_window(&mut c); }",
            1,
        ),
        (
            "fn no_window(c: &mut Command) { c.creation_flags(0); }
             fn run(exe: &Path) { let mut c = Command::new(exe); no_window(&mut c); }",
            1,
        ),
        // A program with a window of its own.
        (
            r#"fn open(url: &str) { Command::new("rundll32.exe").arg(url); }"#,
            0,
        ),
        // Tests and other systems' code are not in a shipped Windows build...
        (
            r#"#[cfg(test)] mod tests { #[test] fn t() { Command::new("cmd"); } }"#,
            0,
        ),
        (
            r#"mod tests { #[test] fn t() { Command::new("cmd"); } }"#,
            0,
        ),
        (
            r#"#[cfg(all(test, windows))] mod tests { fn t() { Command::new("reg"); } }"#,
            0,
        ),
        (r#"#[cfg(unix)] fn date() { Command::new("date"); }"#, 0),
        (
            r#"#[cfg(all(unix, not(target_os = "macos")))] fn os() { Command::new("uname"); }"#,
            0,
        ),
        (
            r#"fn open() { #[cfg(target_os = "macos")] let c = { Command::new("open") }; }"#,
            0,
        ),
        (r#"#![cfg(test)] fn helper() { Command::new("cmd"); }"#, 0),
        // ...but code that only leaves tests or a feature out is.
        (r#"#[cfg(not(test))] fn open() { Command::new("cmd"); }"#, 1),
        (
            r#"#[cfg(any(test, feature = "x"))] fn open() { Command::new("cmd"); }"#,
            1,
        ),
        // Comments and strings are not code, and their braces close nothing.
        (
            r#"fn f() { let s = "}"; let c = '{'; Command::new("cmd"); } // Command::new("x")"#,
            1,
        ),
        (
            r#"#[cfg(test)] mod t { const S: &str = r"}"; fn f() { Command::new("cmd"); } }"#,
            0,
        ),
        // A flag named only in a comment or a string is not set.
        (
            r#"fn run() {
                // creation_flags(CREATE_NO_WINDOW)
                let note = ".creation_flags(CREATE_NO_WINDOW)";
                Command::new("cmd");
            }"#,
            1,
        ),
        // A start that doesn't name its program, and the other ways to start one.
        (r#"fn f(names: [&str; 1]) { names.map(Command::new); }"#, 1),
        (r#"fn f() { unsafe { CreateProcessW(); } }"#, 1),
        // A flag set in the start's own chain covers it, and so does one set on its binding, under
        // any name and type.
        (
            r#"fn f() { let _ = Command::new("cmd").creation_flags(CREATE_NO_WINDOW).output(); }"#,
            0,
        ),
        (
            r#"fn f() {
                let mut e: std::process::Command = std::process::Command::new("cmd");
                #[cfg(windows)]
                e.arg("/C").creation_flags(DETACHED_PROCESS);
            }"#,
            0,
        ),
        // A flag covers only the command it is set on: an aliased import, a second start in a
        // function that flags its first, a flag named but not passed, a name bound again.
        (
            r#"use std::process::Command as Cmd;
            fn f(query: &str) { let _ = Cmd::new("nslookup").arg(query).output(); }"#,
            1,
        ),
        (
            r#"fn f(query: &str) {
                let mut quiet = Command::new("nslookup");
                quiet.arg(query).creation_flags(CREATE_NO_WINDOW);
                let _ = Command::new("cmd").arg("/C").arg("ver").output();
            }"#,
            1,
        ),
        (
            r#"fn f() {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                let mut c = Command::new("cmd");
                c.creation_flags(0);
                let _ = c.output();
            }"#,
            1,
        ),
        (
            r#"fn f() {
                let mut c = Command::new("nslookup");
                c.creation_flags(CREATE_NO_WINDOW);
                let mut c = Command::new("cmd");
                let _ = c.output();
            }"#,
            1,
        ),
        // A variable is no windowed program, whatever its name...
        (
            r#"fn f() { let explorer = "cmd.exe"; let _ = Command::new(explorer).output(); }"#,
            1,
        ),
    ];
    let mut wrong = Vec::new();
    for (source, expected) in cases {
        let found = check("case.rs", source, &[]);
        if found.problems.len() != expected {
            wrong.push(format!(
                "{expected} expected: {:#?}\n{source}",
                found.problems
            ));
        }
    }
    // ...except Explorer by its full path, in the one function that starts it so.
    let open_folder = "fn open_folder(&self, folder: &Path) {
        let Some(explorer) = explorer_path() else { return; };
        let _ = Command::new(explorer).arg(folder).spawn();
    }";
    for (file, expected) in [
        ("mc-client/src/packaged.rs", 0),
        ("mc-client/src/other.rs", 1),
    ] {
        let found = check(file, open_folder, &[]);
        if found.problems.len() != expected {
            wrong.push(format!(
                "{expected} expected in {file}: {:#?}",
                found.problems
            ));
        }
    }
    // A name given to `Command` in another file, and `Command` behind a type alias.
    let elsewhere = r#"fn f() { let _ = Cmd::new("cmd").output(); }"#;
    let found = check("case.rs", elsewhere, &["Cmd::new".to_owned()]);
    if found.problems.len() != 1 {
        wrong.push(format!(
            "1 expected with an outside alias: {:#?}",
            found.problems
        ));
    }
    let typed = r#"type Cmd = std::process::Command;
        fn f() { let _ = Cmd::new("cmd").output(); }"#;
    let found = check("case.rs", typed, &[]);
    if found.problems.len() != 1 {
        wrong.push(format!(
            "1 expected with a type alias: {:#?}",
            found.problems
        ));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}

/// The programs [`WINDOWED_PROGRAMS`] lets the client start as they are have a window of their
/// own (the Windows GUI subsystem, 2), and so does Explorer, which [`WINDOWED_BINDINGS`] starts by
/// its full path; console programs such as `cmd`, `reg` and `nslookup` (3) are told apart from
/// them, which is why a start of one needs `CREATE_NO_WINDOW`. Read from the programs' PE headers.
#[cfg(windows)]
#[test]
fn the_windowed_programs_are_windowed_and_console_programs_are_not() {
    const GUI: u16 = 2;
    const CONSOLE: u16 = 3;
    let Some(windows) = std::env::var_os("SystemRoot").map(PathBuf::from) else {
        eprintln!("skip: SystemRoot is not set");
        return;
    };
    let system = windows.join("System32");
    let named = WINDOWED_PROGRAMS
        .iter()
        .map(|program| match program.trim_matches('"') {
            "explorer.exe" => windows.join("explorer.exe"),
            other => system.join(other),
        });
    // `explorer_path()` is `%SystemRoot%\explorer.exe`.
    let bound = WINDOWED_BINDINGS
        .iter()
        .map(|_| windows.join("explorer.exe"));
    for file in named.chain(bound) {
        assert_eq!(pe_subsystem(&file), Some(GUI), "{}", file.display());
    }
    for console in ["nslookup.exe", "cmd.exe", "reg.exe"] {
        let file = system.join(console);
        assert_eq!(pe_subsystem(&file), Some(CONSOLE), "{}", file.display());
    }
}

/// The `Subsystem` field of the PE image at `path`: 2 for a windowed program, 3 for a console
/// program. `None` when the file is missing or not a PE image.
#[cfg(windows)]
fn pe_subsystem(path: &Path) -> Option<u16> {
    let image = std::fs::read(path).ok()?;
    let u32_at = |at: usize| Some(u32::from_le_bytes(image.get(at..at + 4)?.try_into().ok()?));
    if !image.starts_with(b"MZ") {
        return None;
    }
    let pe = usize::try_from(u32_at(0x3C)?).ok()?;
    if image.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    // The signature (4 bytes) and the COFF header (20), then the optional header, which holds
    // `Subsystem` at offset 68 in both its 32- and 64-bit forms.
    let at = pe + 4 + 20 + 68;
    Some(u16::from_le_bytes(image.get(at..at + 2)?.try_into().ok()?))
}

/// Every `.rs` file under `dir`.
fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// What [`check`] found in one source file.
#[derive(Default)]
struct Found {
    /// Process starts in code that a shipped Windows build runs.
    checked: usize,
    /// Those that may open a console window, as `file:line: what`.
    problems: Vec<String>,
}

/// Check the source `text` of the file `name`; `aliases` are names given to `Command` elsewhere,
/// as `Alias::new`.
fn check(name: &str, text: &str, aliases: &[String]) -> Found {
    let mut found = Found::default();
    let code = code_of(text);
    let mut aliases = aliases.to_vec();
    aliases.extend(command_aliases(&code));
    aliases.retain(|alias| alias != COMMAND);
    aliases.sort();
    aliases.dedup();
    let commands: Vec<&str> = std::iter::once(COMMAND)
        .chain(aliases.iter().map(String::as_str))
        .collect();
    let starts = commands.iter().copied().chain(OTHER_STARTS);
    if !starts.clone().any(|start| code.contains(start)) {
        return found;
    }
    if code.matches('{').count() != code.matches('}').count() {
        // Every brace outside comments and literals has its pair: the file was misread.
        found
            .problems
            .push(format!("{name}: unreadable, its braces don't pair up"));
        return found;
    }
    for start in starts {
        for (at, _) in code.match_indices(start) {
            if !begins_a_name(&code, at) || !shipped_on_windows(text, &code, at) {
                continue;
            }
            found.checked += 1;
            let after = at + start.len();
            let problem = if !commands.contains(&start) {
                Some(format!("starts a program with {start}"))
            } else {
                match program(text, &code, after) {
                    None => Some("starts a program it doesn't name".to_owned()),
                    Some(program) if WINDOWED_PROGRAMS.contains(&program) => None,
                    Some(program) if windowed_binding(name, &code, at, program) => None,
                    Some(_) if hides_the_console(&code, at, after) => None,
                    Some(program) => Some(format!("starts {program} without CREATE_NO_WINDOW")),
                }
            };
            if let Some(problem) = problem {
                let line = text[..at].matches('\n').count() + 1;
                found.problems.push(format!("{name}:{line}: {problem}"));
            }
        }
    }
    found
}

/// The names `code` gives `Command` (`use ...::Command as Alias`, `type Alias = ...Command;`), as
/// `Alias::new`, the way a start through them is written.
fn command_aliases(code: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    for (at, _) in code.match_indices("Command") {
        let rest = &code[at + "Command".len()..];
        if !begins_a_name(code, at) || rest.starts_with(is_name_char) {
            continue;
        }
        // `Command as Alias`.
        let renamed = rest
            .trim_start()
            .strip_prefix("as")
            .filter(|tail| tail.starts_with(char::is_whitespace))
            .map(|tail| leading_name(tail.trim_start()));
        // `type Alias = path::Command;`.
        let typed = || {
            if !rest.trim_start().starts_with(';') {
                return None;
            }
            let head = code[statement_start(code, at)..at].trim();
            let alias = head
                .trim_end_matches(|c: char| is_name_char(c) || c == ':')
                .trim_end()
                .strip_suffix('=')?
                .trim_end()
                .strip_prefix("type")
                .filter(|alias| alias.starts_with(char::is_whitespace))?
                .trim();
            Some(alias).filter(|alias| alias.chars().all(is_name_char))
        };
        if let Some(alias) = renamed.or_else(typed) {
            if !alias.is_empty() && alias != "_" {
                aliases.push(format!("{alias}::new"));
            }
        }
    }
    aliases
}

/// Whether `c` can be part of a name.
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The name at the start of `text` (empty when there is none).
fn leading_name(text: &str) -> &str {
    &text[..text.find(|c: char| !is_name_char(c)).unwrap_or(text.len())]
}

/// Whether `at` begins a name rather than continuing one (as in `MyCommand::new`).
fn begins_a_name(code: &str, at: usize) -> bool {
    !code[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
}

/// The program that the `Command::new` ending at `after` is given, as written; `None` when it is
/// not called there (`names.map(Command::new)`).
fn program<'a>(text: &'a str, code: &str, after: usize) -> Option<&'a str> {
    let open = after + code[after..].len() - code[after..].trim_start().len();
    if !code[open..].starts_with('(') {
        return None;
    }
    Some(text[open + 1..closing(code, open)?].trim())
}

/// Whether the start at `at` is one of the [`WINDOWED_BINDINGS`]: in its file and function, of its
/// variable, bound from its call.
fn windowed_binding(name: &str, code: &str, at: usize, program: &str) -> bool {
    let file = name.replace('\\', "/");
    let Some((function, body)) = function_at(code, at) else {
        return false;
    };
    WINDOWED_BINDINGS
        .iter()
        .any(|&(path, in_function, variable, call)| {
            file.ends_with(path)
                && function == in_function
                && program == variable
                && code[body.clone()].contains(call)
        })
}

/// Whether the command started at `at` (its `::new` ends at `after`) gets creation flags that hide
/// its console: a `.creation_flags(..)` naming one of [`NO_WINDOW_FLAGS`] in its argument, in the
/// chain on the start itself, or, when the start is bound with `let [mut] name =`, in a later
/// statement of the same function that begins with `name`, or through `no_window(&mut name, ..)`,
/// a same-file helper that sets such a flag; before `name` is bound again.
fn hides_the_console(code: &str, at: usize, after: usize) -> bool {
    let open = after + code[after..].len() - code[after..].trim_start().len();
    let Some(close) = closing(code, open) else {
        return false;
    };
    if chain_hides_the_console(code, close + 1) {
        return true;
    }
    let Some(variable) = binding(code, at) else {
        return false;
    };
    let Some((_, body)) = function_at(code, at) else {
        return false;
    };
    // Up to where `variable` is bound again, if it is.
    let end = code[close..body.end]
        .match_indices("let")
        .map(|(offset, _)| close + offset)
        .find(|&rebound| {
            begins_a_name(code, rebound) && let_binds(&code[rebound..]) == Some(variable)
        })
        .unwrap_or(body.end);
    let flagged = code[close..end]
        .match_indices(".creation_flags(")
        .map(|(offset, _)| close + offset)
        .any(|call| {
            statement_begins_with(code, call, variable)
                && sets_a_no_window_flag(code, call + ".creation_flags".len())
        });
    let helped = code[close..end]
        .match_indices("no_window(")
        .map(|(offset, _)| close + offset)
        .any(|call| {
            begins_a_name(code, call)
                && code[call + "no_window(".len()..]
                    .trim_start()
                    .strip_prefix("&mut")
                    .filter(|rest| rest.starts_with(char::is_whitespace))
                    .is_some_and(|rest| leading_name(rest.trim_start()) == variable)
        })
        && helper_hides_the_console(code);
    flagged || helped
}

/// Whether the method chain that starts at `at` (`.arg(..)?.creation_flags(..)...`) sets a flag
/// that hides the console.
fn chain_hides_the_console(code: &str, mut at: usize) -> bool {
    loop {
        let rest = code[at..].trim_start_matches(|c: char| c.is_whitespace() || c == '?');
        let Some(method) = rest.strip_prefix('.') else {
            return false;
        };
        let name = leading_name(method);
        let args = method[name.len()..].trim_start();
        if !args.starts_with('(') {
            return false;
        }
        let open = code.len() - args.len();
        if name == "creation_flags" && sets_a_no_window_flag(code, open) {
            return true;
        }
        let Some(close) = closing(code, open) else {
            return false;
        };
        at = close + 1;
    }
}

/// Whether the argument list opening at `open` names one of [`NO_WINDOW_FLAGS`].
fn sets_a_no_window_flag(code: &str, open: usize) -> bool {
    let Some(close) = closing(code, open) else {
        return false;
    };
    code[open + 1..close]
        .split(|c: char| !is_name_char(c))
        .any(|word| NO_WINDOW_FLAGS.contains(&word))
}

/// Whether a same-file `no_window` helper sets a flag that hides the console.
fn helper_hides_the_console(code: &str) -> bool {
    code.match_indices("fn no_window(")
        .filter_map(|(start, _)| Some(start + code[start..].find('{')?))
        .filter_map(|brace| Some(brace..closing(code, brace)?))
        .any(|body| {
            code[body.clone()]
                .match_indices(".creation_flags(")
                .any(|(offset, _)| {
                    sets_a_no_window_flag(code, body.start + offset + ".creation_flags".len())
                })
        })
}

/// The name the statement holding `at` binds the started command to: `let [mut] name [: T] =`
/// right before the start (a path such as `std::process::` aside).
fn binding(code: &str, at: usize) -> Option<&str> {
    let head = code[statement_start(code, at)..at]
        .trim_end_matches(|c: char| is_name_char(c) || c == ':')
        .trim();
    let rest = head.strip_suffix('=')?;
    let name = let_binds(rest)?;
    // Nothing but a type may follow the name: `let mut c: Command =`.
    let offset = name.as_ptr() as usize - rest.as_ptr() as usize;
    let after_name = rest[offset + name.len()..].trim();
    (after_name.is_empty() || after_name.starts_with(':')).then_some(name)
}

/// The name `text`, which begins with `let`, binds: `let [mut] name`; `None` for `_` and patterns.
fn let_binds(text: &str) -> Option<&str> {
    let rest = text
        .strip_prefix("let")
        .filter(|rest| rest.starts_with(char::is_whitespace))?
        .trim_start();
    let rest = match rest.strip_prefix("mut") {
        Some(tail) if tail.starts_with(char::is_whitespace) => tail.trim_start(),
        _ => rest,
    };
    let name = leading_name(rest);
    (!name.is_empty() && name != "_").then_some(name)
}

/// Whether the statement holding `at` begins with the name `variable` (its attributes aside).
fn statement_begins_with(code: &str, at: usize, variable: &str) -> bool {
    let mut head = code[statement_start(code, at)..at].trim_start();
    while let Some(attribute) = head.strip_prefix('#') {
        let Some(close) = attribute.find(']') else {
            return false;
        };
        head = attribute[close + 1..].trim_start();
    }
    head.strip_prefix(variable)
        .is_some_and(|rest| !rest.starts_with(is_name_char))
}

/// The name and the body (its braces included) of the innermost function around `at`.
fn function_at(code: &str, at: usize) -> Option<(&str, Range<usize>)> {
    let (brace, name) = open_blocks(code, at).into_iter().rev().find_map(|brace| {
        let mut words = code[statement_start(code, brace)..brace]
            .split(|c: char| !is_name_char(c))
            .filter(|word| !word.is_empty());
        words.find(|&word| word == "fn")?;
        Some((brace, words.next()?))
    })?;
    Some((name, brace..closing(code, brace)? + 1))
}

/// Whether the code at `at` is in a shipped Windows build: no attribute of its file, of an item
/// or block around it, or of its statement makes it test code or leaves Windows out.
fn shipped_on_windows(text: &str, code: &str, at: usize) -> bool {
    let first_item = code.find(['{', ';']).unwrap_or(code.len());
    let file = attributes(text, code, 0..first_item)
        .into_iter()
        .filter(|attribute| attribute.starts_with("#!"));
    let around = open_blocks(code, at)
        .into_iter()
        .map(|brace| statement_start(code, brace)..brace)
        .chain(std::iter::once(statement_start(code, at)..at))
        .flat_map(|span| attributes(text, code, span));
    !file.chain(around).any(leaves_out)
}

/// The `{` of every block open at `at`, outermost first.
fn open_blocks(code: &str, at: usize) -> Vec<usize> {
    let mut open = Vec::new();
    for (i, byte) in code.bytes().take(at).enumerate() {
        match byte {
            b'{' => open.push(i),
            b'}' => {
                open.pop();
            }
            _ => {}
        }
    }
    open
}

/// Where the item or statement holding `at` begins: after the last `;`, `{` or `}` before it.
fn statement_start(code: &str, at: usize) -> usize {
    code[..at].rfind([';', '{', '}']).map_or(0, |i| i + 1)
}

/// Where the bracket at `open` (`(`, `[` or `{`) closes.
fn closing(code: &str, open: usize) -> Option<usize> {
    let bytes = code.as_bytes();
    let opening = bytes[open];
    let closing = match opening {
        b'(' => b')',
        b'[' => b']',
        _ => b'}',
    };
    let mut depth = 0usize;
    for (i, &byte) in bytes.iter().enumerate().skip(open) {
        if byte == opening {
            depth += 1;
        } else if byte == closing {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// The attributes (`#[...]` and `#![...]`) in `span` of the code, as their source text.
fn attributes<'a>(text: &'a str, code: &str, span: Range<usize>) -> Vec<&'a str> {
    let mut found = Vec::new();
    let mut at = span.start;
    while let Some(offset) = code.get(at..span.end).and_then(|rest| rest.find('#')) {
        let start = at + offset;
        let open = start + 1 + usize::from(code[start + 1..].starts_with('!'));
        at = start + 1;
        if code[open..].starts_with('[') {
            if let Some(end) = closing(code, open) {
                found.push(&text[start..=end]);
                at = end + 1;
            }
        }
    }
    found
}

/// Whether `attribute` marks test code or keeps its item out of a Windows build.
fn leaves_out(attribute: &str) -> bool {
    let inner = attribute
        .trim_start_matches(['#', '!', '['])
        .trim_end_matches(']')
        .trim();
    let path = inner
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or_default();
    let mut predicate = inner;
    path == "test" || path.ends_with("::test") || (path == "cfg" && !cfg_value(&mut predicate).0)
}

/// Whether the `cfg` predicate at the start of `rest` can hold, and can fail, in a shipped
/// Windows build, where `test` never holds; it is taken off `rest`. A name this doesn't know (a
/// feature, `debug_assertions`) can do both.
fn cfg_value(rest: &mut &str) -> (bool, bool) {
    let input = rest.trim_start();
    let name_end = input
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(input.len());
    let (name, after) = (&input[..name_end], input[name_end..].trim_start());
    if let Some(mut list) = after.strip_prefix('(') {
        let mut values = Vec::new();
        loop {
            list = list.trim_start().trim_start_matches(',').trim_start();
            if let Some(after_list) = list.strip_prefix(')') {
                *rest = after_list;
                break;
            }
            if list.is_empty() {
                *rest = list;
                break;
            }
            values.push(cfg_value(&mut list));
        }
        return match name {
            "any" => (values.iter().any(|v| v.0), values.iter().all(|v| v.1)),
            "not" => values.first().map_or((true, true), |v| (v.1, v.0)),
            // `all`, and `cfg` itself around its one predicate.
            _ => (values.iter().all(|v| v.0), values.iter().any(|v| v.1)),
        };
    }
    if let Some(value) = after.strip_prefix('=') {
        let value = value.trim_start().trim_start_matches('"');
        let end = value.find('"').unwrap_or(value.len());
        *rest = value.get(end + 1..).unwrap_or_default();
        let system = &value[..end];
        return match name {
            "target_os" | "target_family" => (system == "windows", system != "windows"),
            _ => (true, true),
        };
    }
    // Something that is not a predicate is taken whole, so the caller always moves on.
    *rest = if name.is_empty() { "" } else { after };
    match name {
        "test" | "unix" => (false, true),
        "windows" => (true, false),
        _ => (true, true),
    }
}

/// `text` with every comment and the inside of every string and character literal turned into
/// spaces (line breaks kept), so that braces, names and calls in them don't count. Every byte
/// stays where it was.
fn code_of(text: &str) -> String {
    let src = text.as_bytes();
    let mut code = src.to_vec();
    let mut blank = |range: Range<usize>| {
        for byte in &mut code[range] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut i = 0;
    while i < src.len() {
        let start = i;
        if src[i..].starts_with(b"//") {
            i += src[i..]
                .iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(src.len() - i);
            blank(start..i);
        } else if src[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < src.len() {
                if src[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if src[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            blank(start..i.min(src.len()));
        } else if let Some(hashes) = raw_string(src, i) {
            // No escapes: it ends at the first quote followed by as many `#`s.
            let body = i + hashes + 2;
            let closes = |at: usize| {
                src[at] == b'"'
                    && src
                        .get(at + 1..at + 1 + hashes)
                        .is_some_and(|tail| tail.iter().all(|&byte| byte == b'#'))
            };
            let end = (body..src.len())
                .find(|&at| closes(at))
                .unwrap_or(src.len());
            blank(body..end);
            i = end + 1 + hashes;
        } else if src[i] == b'"' {
            i += 1;
            while i < src.len() && src[i] != b'"' {
                i += if src[i] == b'\\' { 2 } else { 1 };
            }
            blank(start + 1..i.min(src.len()));
            i += 1;
        } else if src[i] == b'\'' {
            match char_literal(src, i) {
                Some(len) => {
                    blank(i + 1..i + len - 1);
                    i += len;
                }
                // A lifetime or a label.
                None => i += 1,
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(code).expect("only whole characters were blanked")
}

/// The number of `#`s of the raw string literal (`r"`, `r#"`, `br"`...) whose `r` is at `i`.
fn raw_string(src: &[u8], i: usize) -> Option<usize> {
    if src[i] != b'r' {
        return None;
    }
    let begins_token =
        |at: usize| at == 0 || !(src[at - 1].is_ascii_alphanumeric() || src[at - 1] == b'_');
    let prefixed = i > 0 && matches!(src[i - 1], b'b' | b'c') && begins_token(i - 1);
    if !(begins_token(i) || prefixed) {
        return None;
    }
    let hashes = src[i + 1..]
        .iter()
        .take_while(|&&byte| byte == b'#')
        .count();
    (src.get(i + 1 + hashes) == Some(&b'"')).then_some(hashes)
}

/// The length of the character literal (quotes included) whose opening quote is at `i`; `None`
/// for a lifetime or a label, which have no closing quote.
fn char_literal(src: &[u8], i: usize) -> Option<usize> {
    let first = *src.get(i + 1)?;
    if first == b'\\' {
        // `'\''`, `'\n'`, `'\u{e9}'`: the escaped character, then up to the closing quote.
        return Some(src.get(i + 3..)?.iter().position(|&byte| byte == b'\'')? + 4);
    }
    let width = match first {
        0xF0..=0xFF => 4,
        0xE0..=0xEF => 3,
        0xC0..=0xDF => 2,
        _ => 1,
    };
    (src.get(i + 1 + width) == Some(&b'\'')).then_some(width + 2)
}
