pub mod external;
pub mod file_claims;
pub mod sessions;

#[derive(Clone, Default)]
pub struct AgentState {
    /// Live chat runs per session (#55): survive browser close, reattach.
    pub runs: sessions::RunHub,
}
