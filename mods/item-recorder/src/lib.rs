//! Item Recorder: a Cinnabar packet mod for pack makers. It writes how thrown items, a server's own
//! items, pushes, health and blocks behave to Cinnabar's `client.log`, so they can be measured and
//! copied. It changes no packet, sends nothing to the server, and logs no chat or player names.

pub mod flight;
pub mod log;
pub mod wire;

#[cfg(target_arch = "wasm32")]
mod guest;

// The generated packets have many fields; the tests set the few that matter one by one.
#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests;
