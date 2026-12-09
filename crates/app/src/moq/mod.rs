//! MoQ output integration. The browser player remains a preview application.
mod access;
mod demand;
mod http;
mod packets;
mod publisher;
mod relay;

pub use http::routes;
pub(crate) use publisher::AudioMeterSource;
pub use publisher::{OutputAttachment, status};
pub use relay::Server;

pub(crate) use demand::{Demand, watch as watch_demand};

const CHANNEL_NAMESPACE: &str = "channels";

/// A channel owns one flat broadcast name. Relay grants cover the entire
/// prefix, so do not publish independent broadcasts beneath these names.
fn channel_broadcast(channel: i32) -> String {
    format!("channel-{channel}.hang")
}
