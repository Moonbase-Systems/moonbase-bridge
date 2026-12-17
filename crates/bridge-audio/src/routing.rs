//! Where a channel and the overlay bus go: the program mix, the monitor, both, or neither.
//!
//! A port of Studio's `application/audio-routing.ts`. Solo never changes the program send, and
//! mute comes before the sends, so it silences both.

use bridge_project::Monitoring;

/// The two sends of a bus: 1.0 or 0.0 in the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// The bus feeds the program mix (the master input).
    pub program: bool,
    /// The bus feeds the monitor sum.
    pub monitor: bool,
}

/// What [`route_channel`] needs to know about one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelRouteInput {
    /// The channel is `global` or has a visible `audioVisual` in the Program scene.
    pub enabled_in_scene: bool,
    /// The channel's `monitoring`.
    pub monitoring: Monitoring,
    /// The channel's solo.
    pub solo: bool,
    /// Some enabled channel of the scene has solo.
    pub any_solo_in_scene: bool,
}

/// What [`route_overlay_bus`] needs to know about the overlay bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayRouteInput {
    /// The bus's `monitoring`.
    pub monitoring: Monitoring,
    /// The bus's solo.
    pub solo: bool,
    /// Some enabled channel of the scene has solo.
    pub any_channel_solo: bool,
}

/// Everything but `monitor` reaches the program. An unknown value reads as `off`.
fn to_program(monitoring: Monitoring) -> bool {
    !matches!(monitoring, Monitoring::Monitor)
}

/// Only `monitor` and `monitor-and-output` reach the monitor. An unknown value reads as `off`.
fn to_monitor(monitoring: Monitoring) -> bool {
    matches!(monitoring, Monitoring::Monitor | Monitoring::MonitorAndOutput)
}

/// Sends of one mixer channel.
pub fn route_channel(input: ChannelRouteInput) -> Route {
    if !input.enabled_in_scene {
        return Route {
            program: false,
            monitor: false,
        };
    }
    Route {
        program: to_program(input.monitoring),
        monitor: if input.any_solo_in_scene {
            input.solo
        } else {
            to_monitor(input.monitoring)
        },
    }
}

/// Sends of the overlay bus. A solo channel also takes the bus off the monitor.
pub fn route_overlay_bus(input: OverlayRouteInput) -> Route {
    Route {
        program: to_program(input.monitoring),
        monitor: if input.any_channel_solo || input.solo {
            input.solo
        } else {
            to_monitor(input.monitoring)
        },
    }
}

/// `true` when an enabled channel has solo. A channel outside the scene does not count.
pub fn scene_has_solo(channels: &[ChannelRouteInput]) -> bool {
    channels.iter().any(|channel| channel.enabled_in_scene && channel.solo)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn channel(monitoring: Monitoring, solo: bool, any_solo_in_scene: bool) -> ChannelRouteInput {
        ChannelRouteInput {
            enabled_in_scene: true,
            monitoring,
            solo,
            any_solo_in_scene,
        }
    }

    const fn bus(monitoring: Monitoring, solo: bool, any_channel_solo: bool) -> OverlayRouteInput {
        OverlayRouteInput {
            monitoring,
            solo,
            any_channel_solo,
        }
    }

    const fn route(program: bool, monitor: bool) -> Route {
        Route { program, monitor }
    }

    #[test]
    fn enabled_channel_goes_to_program_not_headphones() {
        assert_eq!(
            route_channel(channel(Monitoring::Off, false, false)),
            route(true, false)
        );
    }

    #[test]
    fn monitor_only_channel_stays_off_program() {
        assert_eq!(
            route_channel(channel(Monitoring::Monitor, false, false)),
            route(false, true)
        );
    }

    #[test]
    fn monitor_and_output_goes_to_both() {
        assert_eq!(
            route_channel(channel(Monitoring::MonitorAndOutput, false, false)),
            route(true, true)
        );
    }

    #[test]
    fn solo_never_changes_the_program_send() {
        let without_solo = route_channel(channel(Monitoring::Off, false, false));
        let while_another_is_solo = route_channel(channel(Monitoring::Off, false, true));
        let soloed = route_channel(channel(Monitoring::Off, true, true));

        assert!(without_solo.program);
        assert!(while_another_is_solo.program);
        assert!(soloed.program);
        assert!(!while_another_is_solo.monitor);
        assert!(soloed.monitor);
    }

    #[test]
    fn channel_not_in_scene_is_off_both() {
        let input = ChannelRouteInput {
            enabled_in_scene: false,
            monitoring: Monitoring::MonitorAndOutput,
            solo: true,
            any_solo_in_scene: true,
        };
        assert_eq!(route_channel(input), route(false, false));
    }

    #[test]
    fn solo_counts_only_enabled_channels() {
        let outside = ChannelRouteInput {
            enabled_in_scene: false,
            ..channel(Monitoring::Off, true, false)
        };
        let inside = channel(Monitoring::Off, false, false);
        assert!(!scene_has_solo(&[outside, inside]));
        assert!(scene_has_solo(&[channel(Monitoring::Off, true, false)]));
    }

    #[test]
    fn overlay_bus_routes() {
        assert_eq!(
            route_overlay_bus(bus(Monitoring::Off, false, false)),
            route(true, false)
        );
        assert_eq!(
            route_overlay_bus(bus(Monitoring::MonitorAndOutput, false, true)),
            route(true, false)
        );
        assert_eq!(route_overlay_bus(bus(Monitoring::Off, true, false)), route(true, true));
        assert_eq!(
            route_overlay_bus(bus(Monitoring::Monitor, true, true)),
            route(false, true)
        );
    }

    #[test]
    fn channel_route_ignores_the_overlay_bus() {
        assert_eq!(
            route_channel(channel(Monitoring::MonitorAndOutput, false, false)),
            route(true, true)
        );
    }

    #[test]
    fn unknown_monitoring_reads_as_off() {
        assert_eq!(
            route_channel(channel(Monitoring::Unknown, false, false)),
            route(true, false)
        );
        assert_eq!(
            route_overlay_bus(bus(Monitoring::Unknown, false, false)),
            route(true, false)
        );
    }
}
