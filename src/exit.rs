// SPDX-License-Identifier: GPL-3.0-or-later
//! Leaving a car with its engine running (double-tap exit). The title keeps its own stations
//! playing from such a car until it stops, changes stations or disappears.
/// The car's state after you left it.
#[derive(Clone, Copy, Default, Debug)]
pub struct Signals {
    pub exists: bool,
    pub engine: bool,
    /// Its receiver is tuned to our station.
    pub ours: bool,
    /// Its receiver is switched on.
    pub enabled: bool,
}
impl Signals {
    pub fn running(&self) -> bool {
        self.exists && self.engine && self.ours && self.enabled
    }
}

#[derive(Default)]
pub struct Exit {
    /// The car our station was playing in when you were last seated.
    vehicle: Option<[u64; 2]>,
    /// Set on every seated tick; taken once you are on foot.
    fresh: bool,
}
pub struct Step {
    /// Keep the station playing from the car.
    pub play: bool,
    /// A line for the log, once per exit.
    pub log: Option<String>,
}
impl Exit {
    /// While seated: remember the car only while our station is playing in it.
    pub fn seated(&mut self, vehicle: Option<[u64; 2]>, playing: bool) {
        self.vehicle = vehicle.filter(|_| playing);
        self.fresh = true;
    }
    /// On foot (or getting out): the car to check, if there is one to follow.
    pub fn candidate(&self) -> Option<[u64; 2]> {
        self.vehicle
    }
    /// After leaving a car: `signals` is None when it couldn't be read.
    pub fn left(&mut self, signals: Option<Signals>, on_foot: bool) -> Step {
        let running = self.vehicle.is_some() && signals.is_some_and(|s| s.running());
        // Announce once you are fully out, or as soon as the car stops.
        let announce = self.fresh && (on_foot || !running);
        let log = announce.then(|| {
            let s = signals.unwrap_or_default();
            format!(
                "left the car: engine running {}, its radio on {}, on this station {}, car exists {} -> {}",
                s.engine,
                s.enabled,
                s.ours,
                s.exists,
                if running { "keep playing" } else { "stop" }
            )
        });
        if announce {
            self.fresh = false;
        }
        if !running {
            // A car switched off or retuned isn't followed again until you're back in one.
            self.vehicle = None;
        }
        Step { play: running, log }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CAR: [u64; 2] = [7, 0];
    const RUNNING: Signals = Signals {
        exists: true,
        engine: true,
        ours: true,
        enabled: true,
    };

    #[test]
    fn a_running_car_keeps_playing_and_announces_once() {
        let mut exit = Exit::default();
        exit.seated(Some(CAR), true);
        assert_eq!(exit.candidate(), Some(CAR));
        // Climbing out: still playing, nothing announced until on foot.
        let step = exit.left(Some(RUNNING), false);
        assert!(step.play && step.log.is_none());
        let step = exit.left(Some(RUNNING), true);
        assert!(step.play && step.log.unwrap().contains("keep playing"));
        let step = exit.left(Some(RUNNING), true);
        assert!(step.play && step.log.is_none());
    }

    #[test]
    fn a_normal_exit_stops_and_the_car_is_not_followed_again() {
        let mut exit = Exit::default();
        exit.seated(Some(CAR), true);
        let off = Signals {
            engine: false,
            ..RUNNING
        };
        let step = exit.left(Some(off), false);
        assert!(!step.play && step.log.unwrap().contains("engine running false"));
        assert_eq!(exit.candidate(), None);
        // Even if the engine is started again by someone else.
        assert!(!exit.left(Some(RUNNING), true).play);
    }

    #[test]
    fn nothing_is_followed_when_the_station_was_not_playing() {
        let mut exit = Exit::default();
        exit.seated(Some(CAR), false);
        assert_eq!(exit.candidate(), None);
    }

    #[test]
    fn the_car_stops_when_retuned_switched_off_or_gone() {
        for signals in [
            Signals {
                ours: false,
                ..RUNNING
            },
            Signals {
                enabled: false,
                ..RUNNING
            },
            Signals {
                exists: false,
                ..RUNNING
            },
        ] {
            let mut exit = Exit::default();
            exit.seated(Some(CAR), true);
            assert!(exit.left(Some(RUNNING), true).play);
            assert!(!exit.left(Some(signals), true).play);
            assert_eq!(exit.candidate(), None);
        }
        let mut exit = Exit::default();
        exit.seated(Some(CAR), true);
        assert!(!exit.left(None, true).play, "unreadable counts as stopped");
    }
}
