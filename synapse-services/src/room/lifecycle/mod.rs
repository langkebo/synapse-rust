/// The `create` module.
pub mod create;
/// The `create_events` module.
pub mod create_events;
/// The ordered event sequence a fresh room emits (stage 2 of room creation).
pub mod create_sequence;
/// Graph metadata for the linear event sequence a room creation emits.
pub(crate) mod creation_graph;
/// The `service` module.
pub mod service;
#[cfg(test)]
mod tests;
pub mod upgrade;
