pub mod channel;
pub mod external;
pub mod external_registry;
pub mod file_claims;
pub mod mcp;
pub mod model_gate;
pub mod run_manager;
pub mod runs;
pub mod sandbox_launcher;
pub mod sessions;
pub mod team;

#[cfg(test)]
mod external_registry_tests;

#[derive(Clone, Default)]
pub struct AgentState {
    /// Live chat runs per session (#55): survive browser close, reattach.
    pub runs: sessions::RunHub,
}
