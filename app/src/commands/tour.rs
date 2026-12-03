//! The first-run tour and What's new: what to show, and what has been shown.

use crate::App;
use tauri::State;
use xciter_core::sync::lock;
use xciter_core::tour::{self, Show};

/// What to show now. `news` is the id of this release's news (empty when there is none). Someone who already has music or folders is an existing
/// user: they are told what is new instead of being toured.
#[tauri::command]
pub fn tour_decide(app: State<App>, news: String) -> Show {
    let existing = {
        let player = lock(&app.player);
        !player.library.songs.is_empty()
    };
    lock(&app.tour).decide(&news, existing)
}

/// The steps that apply, in order, by name (the music step is left out when there is music).
#[tauri::command]
pub fn tour_steps(has_music: bool) -> Vec<&'static str> {
    tour::steps(has_music)
        .into_iter()
        .map(tour::Step::name)
        .collect()
}

/// The tour was finished or skipped.
#[tauri::command]
pub fn tour_finish(app: State<App>, news: String) {
    lock(&app.tour).finish(&news);
}

/// What's new was shown and closed.
#[tauri::command]
pub fn tour_news_seen(app: State<App>, news: String) {
    lock(&app.tour).news_seen(&news);
}
