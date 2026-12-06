//! The Linux desktop's dialogs: `zenity` (GNOME and most other desktops) or `kdialog` (KDE),
//! whichever is installed, found on `PATH`. Without either, or when one can't show anything (no
//! display), the caller prints the message to standard error and a question counts as Cancel.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::dialog::{Answer, Buttons, Icon};

/// A dialog program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Tool {
    /// `zenity`, at this path.
    Zenity(PathBuf),
    /// `kdialog`, at this path.
    Kdialog(PathBuf),
}

/// The first of `zenity` and `kdialog` in the folders of `path` (a `PATH` value). Only full
/// folder paths count: a relative one would find a program in whatever folder the game runs in.
pub(crate) fn find_tool(path: Option<&OsStr>) -> Option<Tool> {
    let folders: Vec<PathBuf> = std::env::split_paths(path?)
        .filter(|folder| folder.is_absolute())
        .collect();
    let find = |name: &str| {
        folders
            .iter()
            .map(|folder| folder.join(name))
            .find(|candidate| candidate.is_file())
    };
    find("zenity")
        .map(Tool::Zenity)
        .or_else(|| find("kdialog").map(Tool::Kdialog))
}

/// The tool for this process (its `PATH`).
fn tool() -> Option<Tool> {
    find_tool(std::env::var_os("PATH").as_deref())
}

/// The program and arguments that show `text` titled `title`.
pub(crate) fn message_command(
    tool: &Tool,
    title: &str,
    text: &str,
    icon: Icon,
    buttons: Buttons,
) -> (PathBuf, Vec<OsString>) {
    let args: Vec<&str> = match (tool, buttons) {
        (Tool::Zenity(_), Buttons::Ok) => {
            let kind = match icon {
                Icon::Information | Icon::Question => "--info",
                Icon::Warning => "--warning",
                Icon::Error => "--error",
            };
            vec![kind, "--title", title, "--text", text, "--no-markup"]
        }
        (Tool::Zenity(_), Buttons::OkCancel) => vec![
            "--question",
            "--title",
            title,
            "--text",
            text,
            "--no-markup",
            "--ok-label",
            "OK",
            "--cancel-label",
            "Cancel",
        ],
        (Tool::Zenity(_), Buttons::YesNo) => vec![
            "--question",
            "--title",
            title,
            "--text",
            text,
            "--no-markup",
            "--ok-label",
            "Yes",
            "--cancel-label",
            "No",
        ],
        (Tool::Kdialog(_), Buttons::Ok) => {
            let kind = match icon {
                Icon::Information | Icon::Question => "--msgbox",
                Icon::Warning => "--sorry",
                Icon::Error => "--error",
            };
            vec!["--title", title, kind, text]
        }
        (Tool::Kdialog(_), Buttons::OkCancel) => vec![
            "--title",
            title,
            "--yesno",
            text,
            "--yes-label",
            "OK",
            "--no-label",
            "Cancel",
        ],
        (Tool::Kdialog(_), Buttons::YesNo) => vec!["--title", title, "--yesno", text],
    };
    (
        program(tool),
        args.into_iter().map(OsString::from).collect(),
    )
}

/// The program and arguments of the folder picker titled `title`, starting in `home`.
pub(crate) fn pick_folder_command(
    tool: &Tool,
    title: &str,
    home: Option<&Path>,
) -> (PathBuf, Vec<OsString>) {
    let mut args: Vec<OsString> = match tool {
        Tool::Zenity(_) => ["--file-selection", "--directory", "--title", title]
            .into_iter()
            .map(OsString::from)
            .collect(),
        Tool::Kdialog(_) => ["--title", title, "--getexistingdirectory"]
            .into_iter()
            .map(OsString::from)
            .collect(),
    };
    if let (Tool::Kdialog(_), Some(home)) = (tool, home) {
        args.push(home.as_os_str().to_owned());
    }
    (program(tool), args)
}

fn program(tool: &Tool) -> PathBuf {
    match tool {
        Tool::Zenity(path) | Tool::Kdialog(path) => path.clone(),
    }
}

/// The answer a dialog's exit code means, or `None` when the dialog failed (it could not be
/// shown at all: no display, a broken install). Both programs exit 0 for OK or Yes and 1 for
/// Cancel, No or a closed window; `kdialog` also 2 for Cancel.
pub(crate) fn answer_from_exit(tool: &Tool, buttons: Buttons, code: Option<i32>) -> Option<Answer> {
    let accepted = match (tool, code?) {
        (_, 0) => true,
        (_, 1) | (Tool::Kdialog(_), 2) => false,
        _ => return None,
    };
    Some(match (buttons, accepted) {
        (Buttons::Ok, _) => Answer::Ok,
        (Buttons::OkCancel, true) => Answer::Ok,
        (Buttons::OkCancel, false) => Answer::Cancel,
        (Buttons::YesNo, true) => Answer::Yes,
        (Buttons::YesNo, false) => Answer::No,
    })
}

/// The folder a picker printed, when it was accepted: its output's first line, a full path.
pub(crate) fn picked_folder(code: Option<i32>, stdout: &[u8]) -> Option<PathBuf> {
    if code != Some(0) {
        return None;
    }
    let first = std::str::from_utf8(stdout).ok()?.lines().next()?;
    if !first.starts_with('/') {
        return None;
    }
    let trimmed = first.trim_end_matches('/');
    Some(PathBuf::from(if trimmed.is_empty() {
        "/"
    } else {
        trimmed
    }))
}

/// Shows the message with the desktop's dialog program. `None` when there is none, or it could
/// not show the message.
pub(crate) fn message(title: &str, text: &str, icon: Icon, buttons: Buttons) -> Option<Answer> {
    let tool = tool()?;
    let (program, args) = message_command(&tool, title, text, icon, buttons);
    let status = Command::new(program).args(args).status().ok()?;
    answer_from_exit(&tool, buttons, status.code())
}

/// What a message without a dialog program says about the window it would have had.
pub(crate) fn no_tool_hint(buttons: Buttons) -> &'static str {
    match buttons {
        Buttons::Ok => "(Aero Client shows this in a window when zenity or kdialog is installed.)",
        Buttons::OkCancel | Buttons::YesNo => {
            "(Aero Client asks this in a window when zenity or kdialog is installed. Without \
             either, it can't ask and goes on as if you had cancelled.)"
        }
    }
}

/// `text` on the terminal the game was started from, when standard error goes somewhere else
/// (the packaged start sends it to its log file): there a message without a dialog program would
/// reach no one. Started from a desktop's menu there is no terminal, and nothing is written.
pub(crate) fn tell_terminal(text: &str) {
    use std::io::{IsTerminal as _, Write as _};
    if std::io::stderr().is_terminal() {
        return;
    }
    if let Ok(mut terminal) = std::fs::OpenOptions::new().write(true).open("/dev/tty") {
        let _ = writeln!(terminal, "{text}");
    }
}

/// The desktop's folder picker. The outer `None` when there is none (or it failed), the inner
/// one when the player cancelled.
pub(crate) fn pick_folder(title: &str) -> Option<Option<PathBuf>> {
    let tool = tool()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let (program, args) = pick_folder_command(&tool, title, home.as_deref());
    let output = Command::new(program).args(args).output().ok()?;
    answer_from_exit(&tool, Buttons::OkCancel, output.status.code())?;
    Some(picked_folder(output.status.code(), &output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<&str> {
        args.iter().map(|arg| arg.to_str().unwrap()).collect()
    }

    /// Without a dialog program the player still learns what would show the message, and that a
    /// question goes unanswered.
    #[test]
    fn a_message_without_a_dialog_program_names_the_programs() {
        for buttons in [Buttons::Ok, Buttons::OkCancel, Buttons::YesNo] {
            let hint = no_tool_hint(buttons);
            assert!(
                hint.contains("zenity") && hint.contains("kdialog"),
                "{hint}"
            );
            assert_eq!(hint.contains("cancelled"), buttons != Buttons::Ok, "{hint}");
        }
    }

    /// Zenity first, then kdialog, from full folders of `PATH` only.
    #[test]
    fn zenity_wins_over_kdialog_and_only_full_folders_count() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("kdialog"), "").unwrap();
        let path = std::env::join_paths([&first, &second]).unwrap();
        assert_eq!(
            find_tool(Some(&path)),
            Some(Tool::Kdialog(second.join("kdialog")))
        );
        std::fs::write(second.join("zenity"), "").unwrap();
        assert_eq!(
            find_tool(Some(&path)),
            Some(Tool::Zenity(second.join("zenity")))
        );
        assert_eq!(find_tool(Some(OsStr::new("relative/bin"))), None);
        assert_eq!(find_tool(None), None);
    }

    /// The texts go as one argument each, never through a shell, with zenity's markup off.
    #[test]
    fn messages_and_questions_map_to_each_programs_options() {
        let zenity = Tool::Zenity(PathBuf::from("/usr/bin/zenity"));
        let text = "Can't find <the> files & such";
        let (program, args) =
            message_command(&zenity, "Aero Client", text, Icon::Error, Buttons::Ok);
        assert_eq!(program, PathBuf::from("/usr/bin/zenity"));
        assert_eq!(
            strings(&args),
            [
                "--error",
                "--title",
                "Aero Client",
                "--text",
                text,
                "--no-markup"
            ]
        );
        let (_, args) = message_command(&zenity, "T", "Open?", Icon::Error, Buttons::YesNo);
        assert_eq!(
            strings(&args),
            [
                "--question",
                "--title",
                "T",
                "--text",
                "Open?",
                "--no-markup",
                "--ok-label",
                "Yes",
                "--cancel-label",
                "No"
            ]
        );
        let kdialog = Tool::Kdialog(PathBuf::from("/usr/bin/kdialog"));
        let (_, args) = message_command(&kdialog, "T", "x", Icon::Warning, Buttons::Ok);
        assert_eq!(strings(&args), ["--title", "T", "--sorry", "x"]);
        let (_, args) = message_command(&kdialog, "T", "x", Icon::Question, Buttons::OkCancel);
        assert_eq!(
            strings(&args),
            [
                "--title",
                "T",
                "--yesno",
                "x",
                "--yes-label",
                "OK",
                "--no-label",
                "Cancel"
            ]
        );
    }

    /// 0 is OK or Yes, 1 (and kdialog's 2) Cancel or No; anything else means nothing was shown.
    #[test]
    fn exit_codes_become_answers_and_a_failure_is_no_answer() {
        let zenity = Tool::Zenity(PathBuf::from("/z"));
        let kdialog = Tool::Kdialog(PathBuf::from("/k"));
        assert_eq!(
            answer_from_exit(&zenity, Buttons::OkCancel, Some(0)),
            Some(Answer::Ok)
        );
        assert_eq!(
            answer_from_exit(&zenity, Buttons::OkCancel, Some(1)),
            Some(Answer::Cancel)
        );
        assert_eq!(
            answer_from_exit(&zenity, Buttons::YesNo, Some(0)),
            Some(Answer::Yes)
        );
        assert_eq!(
            answer_from_exit(&zenity, Buttons::YesNo, Some(1)),
            Some(Answer::No)
        );
        assert_eq!(
            answer_from_exit(&zenity, Buttons::Ok, Some(1)),
            Some(Answer::Ok)
        );
        assert_eq!(answer_from_exit(&zenity, Buttons::OkCancel, Some(2)), None);
        assert_eq!(
            answer_from_exit(&zenity, Buttons::OkCancel, Some(255)),
            None
        );
        assert_eq!(answer_from_exit(&zenity, Buttons::OkCancel, None), None);
        assert_eq!(
            answer_from_exit(&kdialog, Buttons::YesNo, Some(2)),
            Some(Answer::No)
        );
        assert_eq!(answer_from_exit(&kdialog, Buttons::YesNo, Some(254)), None);
    }

    /// The picker's folder is its first output line, a full path; a cancel picks nothing.
    #[test]
    fn the_picked_folder_is_the_first_line_when_accepted() {
        assert_eq!(
            picked_folder(Some(0), b"/home/someone/.minecraft/\n"),
            Some(PathBuf::from("/home/someone/.minecraft"))
        );
        assert_eq!(picked_folder(Some(0), b"/\n"), Some(PathBuf::from("/")));
        assert_eq!(picked_folder(Some(1), b"/home/someone\n"), None);
        assert_eq!(picked_folder(Some(0), b"relative\n"), None);
        assert_eq!(picked_folder(Some(0), b"\n"), None);
        assert_eq!(picked_folder(Some(0), b""), None);
        let kdialog = Tool::Kdialog(PathBuf::from("/k"));
        let (_, args) = pick_folder_command(&kdialog, "Pick", Some(Path::new("/home/someone")));
        assert_eq!(
            strings(&args),
            ["--title", "Pick", "--getexistingdirectory", "/home/someone"]
        );
        let zenity = Tool::Zenity(PathBuf::from("/z"));
        let (_, args) = pick_folder_command(&zenity, "Pick", Some(Path::new("/home/someone")));
        assert_eq!(
            strings(&args),
            ["--file-selection", "--directory", "--title", "Pick"]
        );
    }

    /// A real run of a stand-in dialog program: the answer comes from its exit code, the
    /// folder from its output.
    #[test]
    fn a_stand_in_zenity_is_run_and_its_answer_read() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("zenity");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in --file-selection) echo /picked/folder; exit 0;; esac\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let tool = Tool::Zenity(script);
        let (program, args) = message_command(&tool, "T", "Go?", Icon::Question, Buttons::YesNo);
        let status = Command::new(program).args(args).status().unwrap();
        assert_eq!(
            answer_from_exit(&tool, Buttons::YesNo, status.code()),
            Some(Answer::No)
        );
        let (program, args) = pick_folder_command(&tool, "Pick", None);
        let output = Command::new(program).args(args).output().unwrap();
        assert_eq!(
            picked_folder(output.status.code(), &output.stdout),
            Some(PathBuf::from("/picked/folder"))
        );
    }
}
