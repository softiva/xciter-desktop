//! Whether finding other devices is working, in terms the window can show, and how long to wait before trying again. The same rules, in the
//! same order, are `DiscoveryRules` on Android and on the iPhone, and all three are tested with the same cases.

use serde::Serialize;
use std::time::Duration;

/// Where finding other devices stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Not looking: no Pro.
    Off,
    /// Looking, and it has not been long yet.
    Looking,
    /// Looking for a while and nothing has answered.
    Nothing,
    /// At least one device is in reach.
    Found,
    /// Should be looking, but cannot (the system refused, or there is no network): it is trying again.
    Trouble,
}

/// After this long without an answer the card stops saying "Looking" and says that nothing was found.
pub const LOOK_FOR: Duration = Duration::from_secs(10);

/// The wait before the next try after `failures` failures in a row: the base, doubled each time, never more than the cap (and never shorter
/// than the base).
pub fn retry_delay(failures: u32, base: Duration, cap: Duration) -> Duration {
    let mut delay = base.max(Duration::from_millis(1));
    for _ in 0..failures {
        if delay >= cap {
            break;
        }
        delay *= 2;
    }
    delay.min(cap.max(base))
}

/// `wanted`: looking is wanted now (Pro). `running`: the system is looking. `running_for`: for how long. `found`: how many devices are in reach.
pub fn status(wanted: bool, running: bool, running_for: Duration, found: usize) -> Status {
    if !wanted {
        Status::Off
    } else if !running {
        Status::Trouble
    } else if found > 0 {
        Status::Found
    } else if running_for < LOOK_FOR {
        Status::Looking
    } else {
        Status::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_wait_doubles_each_time_and_stops_at_the_cap() {
        for (failures, expected) in [(0, 1), (1, 2), (2, 4), (3, 8), (10, 8)] {
            assert_eq!(retry_delay(failures, secs(1), secs(8)), secs(expected));
        }
    }

    #[test]
    fn a_cap_below_the_base_cannot_make_the_wait_shorter_than_the_base() {
        assert_eq!(retry_delay(3, secs(5), secs(2)), secs(5));
    }

    #[test]
    fn not_wanted_is_off_whatever_else_is_true() {
        assert_eq!(status(false, true, secs(60), 3), Status::Off);
        assert_eq!(status(false, false, secs(0), 0), Status::Off);
    }

    #[test]
    fn wanted_but_not_running_is_trouble() {
        assert_eq!(status(true, false, secs(0), 0), Status::Trouble);
    }

    #[test]
    fn just_started_and_nothing_yet_is_looking() {
        assert_eq!(status(true, true, secs(0), 0), Status::Looking);
        assert_eq!(
            status(true, true, Duration::from_millis(9_900), 0),
            Status::Looking
        );
    }

    #[test]
    fn looking_for_a_while_with_no_answer_is_nothing() {
        assert_eq!(status(true, true, secs(10), 0), Status::Nothing);
    }

    #[test]
    fn a_device_in_reach_is_found_even_right_away() {
        assert_eq!(
            status(true, true, Duration::from_millis(100), 1),
            Status::Found
        );
        assert_eq!(status(true, true, secs(60), 2), Status::Found);
    }
}
