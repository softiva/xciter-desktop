//! "Open with Xciter": a song handed over by the system (a double-click, "Open with", `xciter song.flac`) plays on its own, as the only item in
//! Now Playing. The paths arrive three ways: as arguments of the launch (Windows and Linux), as arguments of a second launch that the
//! single-instance plugin hands to the window already open, and as macOS's "open these files" event. All of them end up in `queue`.

use crate::App;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use xciter_core::sync::lock;

/// Paths that arrived but have not been played yet. The macOS event can come before the player exists, so they wait here.
static WAITING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The file a launch argument names: a plain path, or a `file://` address (how Linux file managers hand a file over). `None` for options
/// such as `--flag` and for anything that is not a file path.
pub fn path_from_argument(argument: &str) -> Option<PathBuf> {
    if argument.is_empty() || argument.starts_with('-') {
        return None;
    }
    match argument.strip_prefix("file://") {
        None => Some(PathBuf::from(argument)),
        Some(rest) => {
            // "file://localhost/home/me/a.mp3" and "file:///home/me/a.mp3" are the same place.
            let path = rest.strip_prefix("localhost").unwrap_or(rest);
            // A Windows address, "file:///C:/Music/a.mp3", has a slash before its drive letter.
            let bytes = path.as_bytes();
            let path = if bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':' {
                &path[1..]
            } else {
                path
            };
            Some(PathBuf::from(percent_decoded(path)))
        }
    }
}

/// `%20` and its kind turned back into the characters they stand for; anything that is not valid is left as it is.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            let pair = text
                .get(at + 1..at + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            if let Some(byte) = pair {
                out.push(byte);
                at += 3;
                continue;
            }
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// The files named by a launch's arguments (the first is the program itself and is skipped by the caller).
pub fn paths_from_arguments<I: IntoIterator<Item = String>>(arguments: I) -> Vec<PathBuf> {
    arguments
        .into_iter()
        .filter_map(|a| path_from_argument(&a))
        .collect()
}

/// Puts paths in line to be played and plays them if the player is ready.
pub fn queue(handle: &AppHandle, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    lock(&WAITING).extend(paths);
    play_waiting(handle);
}

/// Plays the first waiting path that is audio, if the player exists yet; the rest are dropped (it is one song, on its own).
pub fn play_waiting(handle: &AppHandle) {
    let Some(app) = handle.try_state::<App>() else {
        return;
    };
    let paths: Vec<PathBuf> = std::mem::take(&mut *lock(&WAITING));
    if paths.is_empty() {
        return;
    }
    let played = {
        let mut player = lock(&app.player);
        paths.iter().any(|path| player.play_external(path))
    };
    // The window comes to the front and goes to the Playing page, or says that the file could not be played.
    if let Some(window) = handle.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
    let _ = handle.emit(if played { "opened" } else { "open-failed" }, ());
    let _ = handle.emit("changed", ());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_path_is_taken_as_it_is() {
        assert_eq!(
            path_from_argument("/home/me/Music/a.flac"),
            Some(PathBuf::from("/home/me/Music/a.flac"))
        );
        assert_eq!(
            path_from_argument("C:\\Music\\a.mp3"),
            Some(PathBuf::from("C:\\Music\\a.mp3"))
        );
    }

    #[test]
    fn options_and_nothing_are_not_files() {
        assert_eq!(path_from_argument("--flag"), None);
        assert_eq!(path_from_argument("-psn_0_12345"), None);
        assert_eq!(path_from_argument(""), None);
    }

    #[test]
    fn a_file_address_is_turned_into_its_path() {
        assert_eq!(
            path_from_argument("file:///home/me/My%20Music/caf%C3%A9.mp3"),
            Some(PathBuf::from("/home/me/My Music/café.mp3"))
        );
        assert_eq!(
            path_from_argument("file://localhost/tmp/a.wav"),
            Some(PathBuf::from("/tmp/a.wav"))
        );
    }

    #[test]
    fn a_windows_file_address_loses_the_slash_before_the_drive() {
        assert_eq!(
            path_from_argument("file:///C:/Music/a%20b.mp3"),
            Some(PathBuf::from("C:/Music/a b.mp3"))
        );
    }

    #[test]
    fn a_broken_percent_code_is_left_alone() {
        assert_eq!(
            path_from_argument("file:///tmp/100%.mp3"),
            Some(PathBuf::from("/tmp/100%.mp3"))
        );
        assert_eq!(
            path_from_argument("file:///tmp/a%zz.mp3"),
            Some(PathBuf::from("/tmp/a%zz.mp3"))
        );
        assert_eq!(
            path_from_argument("file:///tmp/end%2"),
            Some(PathBuf::from("/tmp/end%2"))
        );
    }

    #[test]
    fn only_the_arguments_that_name_files_are_kept() {
        let kept =
            paths_from_arguments(["--x".to_string(), "/a/b.mp3".to_string(), "".to_string()]);
        assert_eq!(kept, vec![PathBuf::from("/a/b.mp3")]);
    }
}
