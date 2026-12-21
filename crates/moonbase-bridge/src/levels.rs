//! `audio.levels`: the meters of the program mix, 15 times a second (D10, D15).
//!
//! The task runs whenever the mixer does, also without a connected Studio, so peaks do not pile
//! up and the first reading of a new tab is current. Each frame goes out lossy: a socket whose
//! queue is half full misses it instead of being closed. The same readings go to the director.

use std::time::Duration;

use bridge_audio::MixStats;
use bridge_contract::ServerFrame;
use bridge_server::Publisher;
use tokio::time::{MissedTickBehavior, interval};

/// 15 times a second.
const PERIOD: Duration = Duration::from_nanos(66_666_667);

/// Starts the publisher task. It takes the readings of `mix`, so nothing else may call
/// [`MixStats::take_levels`].
pub(crate) fn spawn(publisher: Publisher, mix: MixStats, director: Option<bridge_director::Handle>) {
    tokio::spawn(async move {
        let mut ticks = interval(PERIOD);
        // `Delay` would stretch every late tick into a lower rate on Windows' coarse timers.
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            if let Some(payload) = mix.take_levels() {
                if let Some(director) = &director {
                    director.push_levels(payload.clone());
                }
                publisher.publish_lossy(&ServerFrame::AudioLevels { payload });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_period_is_fifteen_hertz() {
        let per_second = Duration::from_secs(1).as_secs_f64() / PERIOD.as_secs_f64();
        assert!((per_second - 15.0).abs() < 1e-6, "{per_second}");
    }
}
