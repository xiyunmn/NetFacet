#[cfg(windows)]
pub mod artifacts;
#[cfg(windows)]
pub mod connections;
#[cfg(windows)]
pub mod devices;
pub mod dispatch;
#[cfg(windows)]
pub mod dns;
#[cfg(windows)]
pub mod firewall;
pub mod framing;
#[cfg(windows)]
pub mod jobs;
pub mod live;
pub mod proxy;
#[cfg(windows)]
pub mod srum;
pub fn unix_packet_ms(ticks: i64) -> i64 {
    ticks / 10_000 - 11_644_473_600_000
}
#[cfg(windows)]
pub mod etw;
#[cfg(windows)]
pub mod interfaces;
#[cfg(windows)]
pub mod notifications;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod processes;
#[cfg(windows)]
pub mod runtime;
#[cfg(windows)]
pub mod security;
#[cfg(windows)]
pub mod service;
#[cfg(windows)]
pub mod storage;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub mod timezone;
#[cfg(windows)]
mod win;
