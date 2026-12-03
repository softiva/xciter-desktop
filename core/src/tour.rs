//! The first-run tour and "What's new": what to show when the app opens, and what this computer has been shown. The same rules, in the same
//! order, are `TourRules` on Android and iPhone, and all three are tested with the same cases. Kept in the app's own folder; nothing is sent
//! anywhere.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// What to show when the app opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Show {
    /// Nothing.
    Nothing,
    /// The tour, from its first step.
    Tour,
    /// The one-screen "What's new".
    WhatsNew,
}

/// The tour's steps in order. `AddMusic` is left out when there is music already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Welcome.
    Welcome,
    /// Where the music comes from.
    AddMusic,
    /// Playing a song.
    Play,
    /// Effects, Headroom and Audiophile.
    Controls,
    /// The Sound page.
    Sound,
    /// Library and Playlists.
    Lists,
    /// Settings and Pro.
    SettingsAndPro,
}

impl Step {
    /// The name the window knows the step by.
    pub fn name(self) -> &'static str {
        match self {
            Step::Welcome => "welcome",
            Step::AddMusic => "add_music",
            Step::Play => "play",
            Step::Controls => "controls",
            Step::Sound => "sound",
            Step::Lists => "lists",
            Step::SettingsAndPro => "settings_and_pro",
        }
    }
}

const ALL: [Step; 7] = [
    Step::Welcome,
    Step::AddMusic,
    Step::Play,
    Step::Controls,
    Step::Sound,
    Step::Lists,
    Step::SettingsAndPro,
];

fn applies(step: Step, has_music: bool) -> bool {
    step != Step::AddMusic || !has_music
}

/// What to show. `done`: the tour was finished or skipped; `started`: it was begun and not finished; `seen_news` / `news`: the id of the news last
/// shown and of the news in this release (empty: none); `existing_user`: the app was in use before the first launch of a version with a tour.
pub fn next(done: bool, started: bool, seen_news: &str, news: &str, existing_user: bool) -> Show {
    let news_to_show = !news.is_empty() && news != seen_news;
    if done {
        return if news_to_show {
            Show::WhatsNew
        } else {
            Show::Nothing
        };
    }
    if started {
        return Show::Tour;
    }
    // Never toured and not begun: a new install gets the tour; someone who has been using the app is not walked through it, only told what is new.
    if existing_user {
        return if news_to_show {
            Show::WhatsNew
        } else {
            Show::Nothing
        };
    }
    Show::Tour
}

/// The steps that apply: all of them, without the music step when there is music.
pub fn steps(has_music: bool) -> Vec<Step> {
    ALL.iter()
        .copied()
        .filter(|s| applies(*s, has_music))
        .collect()
}

fn index(step: Step) -> usize {
    ALL.iter().position(|s| *s == step).unwrap_or(0)
}

/// The step after this one that applies, or `None` at the end. Works for a step that no longer applies (music appeared while it showed).
pub fn after(step: Step, has_music: bool) -> Option<Step> {
    ALL.iter()
        .copied()
        .skip(index(step) + 1)
        .find(|s| applies(*s, has_music))
}

/// The step before this one that applies, or `None` at the start.
pub fn before(step: Step, has_music: bool) -> Option<Step> {
    ALL.iter()
        .copied()
        .take(index(step))
        .rev()
        .find(|s| applies(*s, has_music))
}

/// "2 of 6": where this step is.
pub fn position(step: Step, has_music: bool) -> String {
    let at = ALL
        .iter()
        .take(index(step) + 1)
        .filter(|s| applies(**s, has_music))
        .count();
    format!("{} of {}", at.max(1), steps(has_music).len())
}

/// What this computer has been shown, saved as `tour.json` in the app's folder.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Tour {
    #[serde(default)]
    done: bool,
    #[serde(default)]
    started: bool,
    #[serde(default)]
    seen_news: String,
    #[serde(skip)]
    path: PathBuf,
}

impl Tour {
    /// Reads what was saved (nothing, on a new install or when the file cannot be read).
    pub fn open(dir: &std::path::Path) -> Self {
        let path = dir.join("tour.json");
        let mut tour: Self = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        tour.path = path;
        tour
    }

    fn save(&self) {
        if let Ok(text) = serde_json::to_string(self) {
            let temp = self.path.with_extension("json.part");
            if fs::write(&temp, text).is_ok() {
                let _ = fs::rename(&temp, &self.path);
            }
        }
    }

    /// What to show on opening, and the bookkeeping that goes with it: a tour about to begin is marked begun (so a closed app carries on with
    /// it), and when nothing is to be shown the release is simply marked as seen.
    pub fn decide(&mut self, news: &str, existing_user: bool) -> Show {
        let show = next(
            self.done,
            self.started,
            &self.seen_news,
            news,
            existing_user,
        );
        match show {
            Show::Tour if !self.started => {
                self.started = true;
                self.save();
            }
            Show::Nothing => self.finish(news),
            _ => {}
        }
        show
    }

    /// The tour was finished or skipped: it will not start again by itself, and this release's news counts as seen.
    pub fn finish(&mut self, news: &str) {
        self.done = true;
        self.started = false;
        self.seen_news = news.to_string();
        self.save();
    }

    /// What's new was shown and closed.
    pub fn news_seen(&mut self, news: &str) {
        self.done = true;
        self.seen_news = news.to_string();
        self.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The cases here are the same as in Android's TourRulesTest and the iPhone's TourRulesTests.

    #[test]
    fn a_new_install_gets_the_tour() {
        assert_eq!(next(false, false, "", "2026-12", false), Show::Tour);
    }

    #[test]
    fn a_tour_that_was_begun_carries_on_even_when_its_music_is_there_now() {
        assert_eq!(next(false, true, "", "2026-12", true), Show::Tour);
    }

    #[test]
    fn someone_who_used_the_app_before_is_told_what_is_new_not_toured() {
        assert_eq!(next(false, false, "", "2026-12", true), Show::WhatsNew);
    }

    #[test]
    fn someone_who_used_the_app_before_sees_nothing_when_there_is_no_news() {
        assert_eq!(next(false, false, "", "", true), Show::Nothing);
    }

    #[test]
    fn a_finished_tour_shows_news_once_for_each_release() {
        assert_eq!(
            next(true, false, "2026-06", "2026-12", false),
            Show::WhatsNew
        );
        assert_eq!(
            next(true, false, "2026-12", "2026-12", false),
            Show::Nothing
        );
    }

    #[test]
    fn a_release_with_no_news_shows_nothing() {
        assert_eq!(next(true, false, "2026-06", "", false), Show::Nothing);
    }

    #[test]
    fn a_finished_tour_never_starts_again_by_itself() {
        assert_eq!(next(true, true, "2026-12", "2026-12", false), Show::Nothing);
    }

    #[test]
    fn the_music_step_is_dropped_when_there_is_music() {
        assert_eq!(
            steps(true),
            vec![
                Step::Welcome,
                Step::Play,
                Step::Controls,
                Step::Sound,
                Step::Lists,
                Step::SettingsAndPro
            ]
        );
        assert_eq!(steps(false).len(), 7);
    }

    #[test]
    fn steps_go_forward_and_back_and_stop_at_the_ends() {
        assert_eq!(after(Step::Welcome, true), Some(Step::Play));
        assert_eq!(after(Step::Welcome, false), Some(Step::AddMusic));
        assert_eq!(after(Step::SettingsAndPro, true), None);
        assert_eq!(before(Step::Play, true), Some(Step::Welcome));
        assert_eq!(before(Step::Welcome, true), None);
    }

    #[test]
    fn a_step_that_was_dropped_still_has_a_neighbour_to_leave_by() {
        assert_eq!(after(Step::AddMusic, true), Some(Step::Play));
        assert_eq!(before(Step::AddMusic, true), Some(Step::Welcome));
        assert_eq!(position(Step::AddMusic, true), "1 of 6");
    }

    #[test]
    fn the_position_counts_only_the_steps_that_apply() {
        assert_eq!(position(Step::Welcome, true), "1 of 6");
        assert_eq!(position(Step::Controls, true), "3 of 6");
        assert_eq!(position(Step::Play, false), "3 of 7");
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xciter-tour-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_was_shown_is_remembered_across_launches() {
        let dir = folder("remember");
        let mut first = Tour::open(&dir);
        assert_eq!(first.decide("2026-12", false), Show::Tour);
        // Closed in the middle of the tour: it carries on.
        assert_eq!(Tour::open(&dir).decide("2026-12", true), Show::Tour);
        first.finish("2026-12");
        assert_eq!(Tour::open(&dir).decide("2026-12", false), Show::Nothing);
        // A later release with news.
        assert_eq!(Tour::open(&dir).decide("2027-03", false), Show::WhatsNew);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn news_is_marked_seen_only_when_it_was_shown() {
        let dir = folder("news");
        let mut tour = Tour::open(&dir);
        assert_eq!(tour.decide("2026-12", true), Show::WhatsNew);
        // Not shown yet (the app was closed): it is still due next time.
        assert_eq!(Tour::open(&dir).decide("2026-12", true), Show::WhatsNew);
        tour.news_seen("2026-12");
        assert_eq!(Tour::open(&dir).decide("2026-12", true), Show::Nothing);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_damaged_file_is_a_new_install() {
        let dir = folder("damaged");
        fs::write(dir.join("tour.json"), "{ not json").unwrap();
        assert_eq!(Tour::open(&dir).decide("2026-12", false), Show::Tour);
        let _ = fs::remove_dir_all(dir);
    }
}
