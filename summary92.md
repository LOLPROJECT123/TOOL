### Sandbox evidence (windows)

| group | filter | passed | required |
|---|---|---|---|
| tier report | `sandbox::tests::os_confinement::sandbox_evidence_report` | 1 | >= 1 |
    SANDBOX_EVIDENCE os=windows tier=WindowsAppContainer filesystem_confined=true network_isolated=true verified_on_platform=true
| data dir token | `principal::tests::real_sandbox_cannot_read_data_dir_token` | 1 | >= 1 |
| agent fork isolation | `worktrees::agent_lifecycle::tests::os_sandbox_keeps_a_leased_agent_out_of_another_fork` | 1 | >= 1 |
| code verifier | `api::code_verify::tests::real_run_escape_attempts_are_contained_or_not_verified` | 1 | >= 1 |
| AppContainer | `sandbox::win_appcontainer::tests::` | 21 | >= 21 |
