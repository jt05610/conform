//! Checks of an analyzed model.

mod clock;
pub mod compositional;
pub mod counts;
mod formula;
mod runner;
pub mod structural;
mod ways;

pub use compositional::{
    compositional_soundness, flux_report, ChannelFluxReport, ChannelFluxStatus, ChannelSoundness,
    CompositionalSoundness, FluxReport, LeafSoundness, TopologyKind, UncoveredAction,
    UncoveredKind,
};
pub use runner::{
    find_counterexample, object_name, search, search_each, Broken, By, Faster, Firing, Message,
    Search, SearchLimits, Step, Than, Until, DURATION, MOST_OBJECTS,
};
pub use ways::Seen;
